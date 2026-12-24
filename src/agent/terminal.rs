//! Web terminals: the catalog's `Terminal` actions (fixed argv) in
//! containers with a TTY, streamed to the page as server-sent events. At
//! most two at a time, with idle and total time limits. Input is never
//! logged.

use std::io::{self, Read, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use super::{JOB_ID_RE, JobRequest, Server, decode, find, lock, write_error, write_json};
use crate::ctx::Ctx;
use crate::encoding::base64_encode;
use crate::httpd::{Body, Request, Response};

const MAX_TERMINALS: usize = 2;
const TERMINAL_IDLE: Duration = Duration::from_secs(15 * 60);
const TERMINAL_MAX_LIFE: Duration = Duration::from_secs(4 * 3600);
const TERMINAL_BUFFER: usize = 256 << 10;
const MAX_INPUT: u64 = 16 << 10;
const HEARTBEAT: Duration = Duration::from_secs(20);

/// An attached terminal: its output, its input, and a way to close both.
pub struct TermConn {
    /// The container's output.
    pub reader: Box<dyn Read + Send>,
    /// The container's input.
    pub writer: Box<dyn Write + Send>,
    /// Closes the connection (unblocks the reader).
    pub close: Box<dyn Fn() + Send + Sync>,
}

/// Runs interactive vttctl commands with a TTY ([`crate::docker::Terminals`]).
pub trait TerminalBackend: Send + Sync {
    /// Create (without starting) the session's container.
    fn create(&self, ctx: &Ctx, id: &str, action: &str, args: &[String]) -> anyhow::Result<()>;
    /// Attach to its TTY (before start, so no output is missed).
    fn attach(&self, ctx: &Ctx, id: &str) -> anyhow::Result<TermConn>;
    /// Start it.
    fn start(&self, ctx: &Ctx, id: &str) -> anyhow::Result<()>;
    /// Resize its TTY.
    fn resize(&self, ctx: &Ctx, id: &str, cols: u16, rows: u16) -> anyhow::Result<()>;
    /// Remove its container.
    fn remove(&self, ctx: &Ctx, id: &str) -> anyhow::Result<()>;
    /// Remove every session container (left by a previous agent).
    fn remove_all(&self, ctx: &Ctx) -> anyhow::Result<()>;
}

/// [`TerminalBackend`] backed by Docker.
pub struct DockerTerminals {
    /// The Docker client.
    pub client: Arc<crate::docker::Client>,
}

impl DockerTerminals {
    fn t(&self) -> crate::docker::Terminals<'_> {
        crate::docker::Terminals { c: &self.client, socket: String::new() }
    }
}

impl TerminalBackend for DockerTerminals {
    fn create(&self, ctx: &Ctx, id: &str, action: &str, args: &[String]) -> anyhow::Result<()> {
        self.t().create(ctx, id, action, args)
    }
    fn attach(&self, ctx: &Ctx, id: &str) -> anyhow::Result<TermConn> {
        let (r, w) = self.t().attach(ctx, id)?;
        let closer = w.try_clone()?;
        Ok(TermConn {
            reader: Box::new(r),
            writer: Box::new(w),
            close: Box::new(move || {
                let _ = closer.shutdown(std::net::Shutdown::Both);
            }),
        })
    }
    fn start(&self, ctx: &Ctx, id: &str) -> anyhow::Result<()> {
        self.t().start(ctx, id)
    }
    fn resize(&self, ctx: &Ctx, id: &str, cols: u16, rows: u16) -> anyhow::Result<()> {
        self.t().resize(ctx, id, cols, rows)
    }
    fn remove(&self, ctx: &Ctx, id: &str) -> anyhow::Result<()> {
        self.t().remove(ctx, id)
    }
    fn remove_all(&self, ctx: &Ctx) -> anyhow::Result<()> {
        self.t().remove_all(ctx)
    }
}

#[derive(Default)]
struct Output {
    buf: Vec<u8>, // the last TERMINAL_BUFFER bytes
    end: u64,     // total bytes so far
    done: bool,
    last_used: Option<jiff::Timestamp>,
}

/// One terminal session.
pub(super) struct Session {
    id: String,
    action: String,
    title: String,
    created: jiff::Timestamp,
    out: Mutex<Output>,
    changed: Condvar,
    writer: Mutex<Option<Box<dyn Write + Send>>>,
    close: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

impl Session {
    /// Output from offset `from` on, the offset it ends at, and whether the
    /// session ended.
    fn snapshot(&self, from: u64) -> (Vec<u8>, u64, bool) {
        let o = lock(&self.out);
        let start = o.end - o.buf.len() as u64;
        let from = from.clamp(start, o.end);
        let skip = usize::try_from(from - start).unwrap_or(0);
        (o.buf[skip..].to_vec(), o.end, o.done)
    }

    /// Wait until the output passes `end` or the session ends, at most `d`.
    fn wait(&self, end: u64, d: Duration) {
        let o = lock(&self.out);
        if o.end != end || o.done {
            return;
        }
        let _ = self.changed.wait_timeout_while(o, d, |o| o.end == end && !o.done);
    }

    fn view(&self) -> Value {
        let done = lock(&self.out).done;
        json!({"id": self.id, "action": self.action, "title": self.title, "created": self.created, "done": done})
    }

    fn append(&self, p: &[u8]) {
        let mut o = lock(&self.out);
        o.buf.extend_from_slice(p);
        let over = o.buf.len().saturating_sub(TERMINAL_BUFFER);
        if over > 0 {
            o.buf.drain(..over);
        }
        o.end += p.len() as u64;
        drop(o);
        self.changed.notify_all();
    }

    fn finish(&self) {
        lock(&self.out).done = true;
        self.changed.notify_all();
    }

    fn close_conn(&self) {
        if let Some(c) = lock(&self.close).as_ref() {
            c();
        }
        *lock(&self.writer) = None;
    }
}

#[derive(Deserialize)]
struct Size {
    #[serde(default, alias = "Cols")]
    cols: i64,
    #[serde(default, alias = "Rows")]
    rows: i64,
}

impl Server {
    /// Remove terminal containers left by a previous agent, then close
    /// idle or expired sessions every minute.
    fn start_reaper(self: &Arc<Self>) {
        let s = Arc::clone(self);
        self.reaper.call_once(move || {
            let Some(t) = &s.terminals else { return };
            if let Err(e) = t.remove_all(&Ctx::background()) {
                (s.logf)(&format!("remove old terminal sessions: {e:#}"));
            }
            let weak = Arc::downgrade(&s);
            std::thread::spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_secs(60));
                    let Some(s) = weak.upgrade() else { return };
                    let now = s.now();
                    let stale: Vec<Arc<Session>> = lock(&s.terms)
                        .values()
                        .filter(|ss| {
                            let last = lock(&ss.out).last_used.unwrap_or(ss.created);
                            now.duration_since(last).unsigned_abs() > TERMINAL_IDLE
                                || now.duration_since(ss.created).unsigned_abs() > TERMINAL_MAX_LIFE
                        })
                        .cloned()
                        .collect();
                    for ss in stale {
                        s.close_session(&ss, "closed after 15m0s without input");
                    }
                }
            });
        });
    }

    fn close_session(&self, ss: &Session, why: &str) {
        lock(&self.terms).remove(&ss.id);
        let done = lock(&ss.out).done;
        if !done && !why.is_empty() {
            ss.append(format!("\r\n[{why}]\r\n").as_bytes());
        }
        ss.close_conn();
        ss.finish();
        if let Some(t) = &self.terminals {
            let _ = t.remove(&Ctx::background(), &ss.id);
        }
    }

    fn session(&self, id: &str) -> Result<Arc<Session>, Response> {
        if !JOB_ID_RE.is_match(id) {
            return Err(write_error(400, "invalid terminal id"));
        }
        lock(&self.terms)
            .get(id)
            .cloned()
            .ok_or_else(|| write_error(404, "terminal session not found: it ended or the agent restarted"))
    }

    pub(super) fn list_terminals(&self) -> Response {
        let list: Vec<Value> = lock(&self.terms).values().map(|s| s.view()).collect();
        write_json(200, &json!({"terminals": list}))
    }

    pub(super) fn start_terminal(self: &Arc<Self>, req: &mut Request<'_>) -> Response {
        let Some(backend) = &self.terminals else {
            return write_error(501, "terminals are not available");
        };
        self.start_reaper();
        let jr: JobRequest = match decode(req, 64 << 10) {
            Ok(j) => j,
            Err(r) => return r,
        };
        let act = match find(&jr.action, self.dev_enabled) {
            Some(a) if a.terminal => a,
            _ => return write_error(400, format!("{:?} is not a terminal command", jr.action)),
        };
        let mut p = jr.params.unwrap_or_default();
        if let Err(e) = act.check(&mut p, &self.dir) {
            return write_error(400, format!("{e:#}"));
        }
        let ss = {
            let mut terms = lock(&self.terms);
            if terms.len() >= MAX_TERMINALS {
                return write_error(409, format!("at most {MAX_TERMINALS} terminals at a time: close one first"));
            }
            let id = match self.new_id() {
                Ok(id) => id,
                Err(e) => return write_error(500, format!("{e:#}")),
            };
            let now = self.now();
            let ss = Arc::new(Session {
                id: id.clone(),
                action: act.id.into(),
                title: act.title_for(&p),
                created: now,
                out: Mutex::new(Output { last_used: Some(now), ..Output::default() }),
                changed: Condvar::new(),
                writer: Mutex::new(None),
                close: Mutex::new(None),
            });
            terms.insert(id, Arc::clone(&ss));
            ss
        };
        let id = ss.id.clone();
        let fail = |e: anyhow::Error| {
            lock(&self.terms).remove(&id);
            let _ = backend.remove(&Ctx::background(), &id);
            write_error(500, format!("{e:#}"))
        };
        let ctx = &req.ctx;
        if let Err(e) = backend.create(ctx, &id, act.id, &act.argv(&p)) {
            return fail(e);
        }
        let conn = match backend.attach(ctx, &id) {
            Ok(c) => c,
            Err(e) => return fail(e),
        };
        *lock(&ss.writer) = Some(conn.writer);
        *lock(&ss.close) = Some(conn.close);
        if let Err(e) = backend.start(ctx, &id) {
            ss.close_conn();
            return fail(e);
        }
        let reader_ss = Arc::clone(&ss);
        let mut reader = conn.reader;
        std::thread::spawn(move || {
            let mut b = vec![0u8; 32 << 10];
            loop {
                match reader.read(&mut b) {
                    Ok(n) if n > 0 => reader_ss.append(&b[..n]),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    _ => {
                        reader_ss.append(b"\r\n[session ended]\r\n");
                        reader_ss.finish();
                        return;
                    }
                }
            }
        });
        (self.logf)(&format!("terminal {id} started: {}", act.id));
        write_json(201, &json!({"terminal": ss.view()}))
    }

    /// The session's output as server-sent events. Each event carries
    /// base64 bytes and its end offset as the event ID, so a reconnecting
    /// EventSource resumes where it stopped (Last-Event-ID).
    pub(super) fn stream_terminal(&self, req: &mut Request<'_>, id: &str) -> Response {
        let ss = match self.session(id) {
            Ok(s) => s,
            Err(r) => return r,
        };
        let mut from = 0u64;
        for v in [req.header_or_empty("Last-Event-ID").to_string(), req.query_param("from").unwrap_or_default()] {
            if let Ok(n) = v.parse::<u64>() {
                from = n;
                break;
            }
        }
        let ctx = req.ctx.clone();
        let mut resp =
            Response::status(200).header("Content-Type", "text/event-stream").header("X-Accel-Buffering", "no");
        resp.body = Body::Stream(Box::new(move |w: &mut dyn Write| {
            loop {
                let (data, end, done) = ss.snapshot(from);
                if !data.is_empty() {
                    write!(w, "id: {end}\ndata: {}\n\n", base64_encode(&data))?;
                    w.flush()?;
                    from = end;
                    continue;
                }
                if done {
                    w.write_all(b"event: exit\ndata: {}\n\n")?;
                    return w.flush();
                }
                if ctx.done().is_some() {
                    return Ok(());
                }
                ss.wait(end, HEARTBEAT);
                if ss.snapshot(from).1 == end && !ss.snapshot(from).2 {
                    // Keeps proxies (Cloudflare, Traefik) from closing the
                    // stream.
                    w.write_all(b": keep-alive\n\n")?;
                    w.flush()?;
                }
            }
        }));
        resp
    }

    pub(super) fn input_terminal(&self, req: &mut Request<'_>, id: &str) -> Response {
        let ss = match self.session(id) {
            Ok(s) => s,
            Err(r) => return r,
        };
        let data = match req.read_body(MAX_INPUT) {
            Ok(d) => d,
            Err(e) => return write_error(400, e),
        };
        lock(&ss.out).last_used = Some(self.now());
        let mut w = lock(&ss.writer);
        let ok = w.as_mut().is_some_and(|w| w.write_all(&data).and_then(|()| w.flush()).is_ok());
        if !ok {
            return write_error(410, "the session ended");
        }
        Response::status(204)
    }

    pub(super) fn resize_terminal(&self, req: &mut Request<'_>, id: &str) -> Response {
        let ss = match self.session(id) {
            Ok(s) => s,
            Err(r) => return r,
        };
        let size: Option<Size> = decode(req, 1024).ok();
        let Some(Size { cols, rows }) = size.filter(|s| (10..=500).contains(&s.cols) && (3..=300).contains(&s.rows))
        else {
            return write_error(400, "cols must be 10-500 and rows 3-300");
        };
        let Some(t) = &self.terminals else { return write_error(501, "terminals are not available") };
        match t.resize(&req.ctx, &ss.id, cols as u16, rows as u16) {
            Ok(()) => Response::status(204),
            Err(e) => write_error(409, format!("{e:#}")),
        }
    }

    pub(super) fn close_terminal(&self, id: &str) -> Response {
        let ss = match self.session(id) {
            Ok(s) => s,
            Err(r) => return r,
        };
        self.close_session(&ss, "closed");
        (self.logf)(&format!("terminal {} closed", ss.id));
        Response::status(204)
    }
}
