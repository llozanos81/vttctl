//! A minimal Chrome DevTools Protocol client over a hand-written
//! WebSocket (RFC 6455), enough to load a page and capture a screenshot.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use crate::backup::htpasswd::random_bytes;
use crate::ctx::Ctx;
use crate::encoding::{base64_decode, base64_encode};

/// The screenshot's width in CSS pixels.
pub const VIEWPORT_WIDTH: u32 = 1366;
/// The screenshot's height in CSS pixels.
pub const VIEWPORT_HEIGHT: u32 = 768;

const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const MAX_MESSAGE: usize = 64 << 20;
const POLL: Duration = Duration::from_millis(200);

/// Render `page_url` in the Chromium whose DevTools endpoint is `base`
/// (`http://127.0.0.1:<port>`) and return a PNG. It waits for the
/// endpoint, opens a tab, loads the page, gives its scripts `settle` to
/// draw, and captures the viewport. Navigation errors (DNS, refused,
/// certificate) are returned as Chromium reports them.
pub fn capture(ctx: &Ctx, base: &str, page_url: &str, settle: Duration) -> anyhow::Result<Vec<u8>> {
    let ws = new_tab(ctx, base)?;
    let mut c = Conn::dial(ctx, &ws)?;
    c.call(
        ctx,
        "Emulation.setDeviceMetricsOverride",
        json!({"width": VIEWPORT_WIDTH, "height": VIEWPORT_HEIGHT, "deviceScaleFactor": 1, "mobile": false}),
    )?;
    c.call(ctx, "Page.enable", Value::Null)?;
    let nav = c.call(ctx, "Page.navigate", json!({"url": page_url}))?;
    if let Some(e) = nav.get("errorText").and_then(Value::as_str)
        && !e.is_empty()
    {
        bail!("chromium could not open {page_url}: {e}");
    }
    let loaded = c.wait_event(&ctx.with_timeout(Duration::from_secs(30)), "Page.loadEventFired");
    if let Err(e) = loaded
        && ctx.done().is_some()
    {
        return Err(e);
    }
    // The page draws with JavaScript after the load event.
    ctx.sleep(settle)?;
    let shot = c.call(ctx, "Page.captureScreenshot", json!({"format": "png"}))?;
    let data = shot.get("data").and_then(Value::as_str).ok_or_else(|| anyhow!("screenshot reply: no data"))?;
    base64_decode(data).ok_or_else(|| anyhow!("screenshot reply: invalid base64"))
}

/// Wait for the DevTools endpoint and open a blank tab, returning its
/// WebSocket URL.
fn new_tab(ctx: &Ctx, base: &str) -> anyhow::Result<String> {
    let url = format!("{base}/json/new?about:blank");
    loop {
        let last = match crate::http::put_empty(&ctx.with_timeout(Duration::from_secs(10)), &url) {
            Ok(resp) => {
                let status = resp.status();
                match crate::http::read_limited(resp, 1 << 20)
                    .and_then(|b| serde_json::from_slice::<Value>(&b).context("decode the tab"))
                {
                    Ok(v) => match v.get("webSocketDebuggerUrl").and_then(Value::as_str) {
                        Some(ws) if !ws.is_empty() => return Ok(ws.to_string()),
                        _ => anyhow!("DevTools answered {status} without a tab"),
                    },
                    Err(e) => e,
                }
            }
            Err(e) => e,
        };
        if ctx.sleep(Duration::from_millis(300)).is_err() {
            bail!("chromium's DevTools endpoint did not answer: {last:#}");
        }
    }
}

/// Reads from the socket in short slices so that the [`Ctx`] (deadline or
/// Ctrl-C) interrupts a blocking read without losing buffered data.
struct CtxReader {
    s: TcpStream,
    ctx: Ctx,
}

impl Read for CtxReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if let Some(d) = self.ctx.done() {
                return Err(io::Error::new(io::ErrorKind::TimedOut, d));
            }
            let step = self.ctx.remaining().map_or(POLL, |r| r.min(POLL)).max(Duration::from_millis(1));
            self.s.set_read_timeout(Some(step))?;
            match self.s.read(buf) {
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
                r => return r,
            }
        }
    }
}

/// A DevTools connection.
struct Conn {
    w: TcpStream,
    r: BufReader<CtxReader>,
    next_id: u64,
    events: Vec<String>,
}

impl Conn {
    fn dial(ctx: &Ctx, ws_url: &str) -> anyhow::Result<Conn> {
        let rest = ws_url.strip_prefix("ws://").ok_or_else(|| anyhow!("unexpected DevTools URL {ws_url:?}"))?;
        let (host, path) = rest.split_once('/').map_or((rest, "/".to_string()), |(h, p)| (h, format!("/{p}")));
        let addr = host
            .to_socket_addrs()
            .ok()
            .and_then(|mut a| a.next())
            .ok_or_else(|| anyhow!("unexpected DevTools URL {ws_url:?}"))?;
        ctx.check()?;
        let timeout = ctx.remaining().unwrap_or(Duration::from_secs(10)).max(Duration::from_millis(1));
        let s = TcpStream::connect_timeout(&addr, timeout).with_context(|| format!("dial {addr}"))?;
        s.set_write_timeout(Some(Duration::from_secs(10)))?;
        let key = base64_encode(&random_bytes(16)?);
        let mut w = s.try_clone()?;
        write!(
            w,
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )?;
        let mut r = BufReader::new(CtxReader { s, ctx: ctx.clone() });
        let mut status = String::new();
        r.read_line(&mut status).context("DevTools handshake")?;
        let status = status.trim_end().split_once(' ').map_or("", |(_, s)| s).to_string();
        let mut accept = String::new();
        loop {
            let mut line = String::new();
            if r.read_line(&mut line).context("DevTools handshake")? == 0 {
                bail!("DevTools handshake: unexpected EOF");
            }
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((k, v)) = line.split_once(':')
                && k.trim().eq_ignore_ascii_case("sec-websocket-accept")
            {
                accept = v.trim().to_string();
            }
        }
        let want = base64_encode(&Sha1::digest(format!("{key}{WS_GUID}").as_bytes()));
        if !status.starts_with("101") || accept != want {
            bail!("DevTools handshake: {status}");
        }
        Ok(Conn { w, r, next_id: 0, events: Vec::new() })
    }

    /// Send a command and return its result, skipping events meanwhile
    /// (remembering their names for [`Conn::wait_event`]).
    fn call(&mut self, ctx: &Ctx, method: &str, params: Value) -> anyhow::Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        let mut msg = json!({"id": id, "method": method});
        if !params.is_null() {
            msg["params"] = params;
        }
        self.write(0x1, msg.to_string().as_bytes()).with_context(|| method.to_string())?;
        loop {
            let m = self.read_message(ctx).with_context(|| method.to_string())?;
            if let Some(ev) = m.get("method").and_then(Value::as_str)
                && !ev.is_empty()
            {
                self.events.push(ev.to_string());
                continue;
            }
            if m.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(e) = m.get("error") {
                bail!("{method}: {}", e.get("message").and_then(Value::as_str).unwrap_or_default());
            }
            return Ok(m.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    /// Return when the event `name` arrived, possibly already.
    fn wait_event(&mut self, ctx: &Ctx, name: &str) -> anyhow::Result<()> {
        if self.events.iter().any(|e| e == name) {
            return Ok(());
        }
        loop {
            let m = self.read_message(ctx)?;
            if m.get("method").and_then(Value::as_str) == Some(name) {
                return Ok(());
            }
        }
    }

    /// Read one complete text message. The context interrupts the read.
    fn read_message(&mut self, ctx: &Ctx) -> anyhow::Result<Value> {
        self.r.get_mut().ctx = ctx.clone();
        let mut msg = Vec::new();
        loop {
            let (fin, op, payload) = match self.read_frame() {
                Ok(f) => f,
                Err(e) => {
                    if let Some(d) = ctx.done() {
                        return Err(d.into());
                    }
                    return Err(e);
                }
            };
            match op {
                0x8 => bail!("chromium closed the DevTools connection"),
                0x9 => {
                    self.write(0xA, &payload)?;
                    continue;
                }
                0xA => continue,
                _ => {}
            }
            msg.extend_from_slice(&payload);
            if msg.len() > MAX_MESSAGE {
                bail!("DevTools message too large");
            }
            if fin {
                return serde_json::from_slice(&msg).context("decode a DevTools message");
            }
        }
    }

    fn read_frame(&mut self) -> anyhow::Result<(bool, u8, Vec<u8>)> {
        let mut h = [0u8; 2];
        self.r.read_exact(&mut h)?;
        let (fin, op) = (h[0] & 0x80 != 0, h[0] & 0x0f);
        let mut n = u64::from(h[1] & 0x7f);
        if n == 126 {
            let mut b = [0u8; 2];
            self.r.read_exact(&mut b)?;
            n = u64::from(u16::from_be_bytes(b));
        } else if n == 127 {
            let mut b = [0u8; 8];
            self.r.read_exact(&mut b)?;
            n = u64::from_be_bytes(b);
        }
        if n > MAX_MESSAGE as u64 {
            bail!("DevTools frame too large");
        }
        let mut mask = [0u8; 4];
        let masked = h[1] & 0x80 != 0;
        if masked {
            self.r.read_exact(&mut mask)?;
        }
        let mut payload = vec![0u8; usize::try_from(n)?];
        self.r.read_exact(&mut payload)?;
        if masked {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
        }
        Ok((fin, op, payload))
    }

    /// Send one final, masked frame (clients must mask).
    fn write(&mut self, op: u8, p: &[u8]) -> anyhow::Result<()> {
        let mut b = vec![0x80 | op];
        match p.len() {
            n if n < 126 => b.push(0x80 | n as u8),
            n if n <= 0xffff => {
                b.push(0x80 | 126);
                b.extend_from_slice(&(n as u16).to_be_bytes());
            }
            n => {
                b.push(0x80 | 127);
                b.extend_from_slice(&(n as u64).to_be_bytes());
            }
        }
        let mask = random_bytes(4)?;
        b.extend_from_slice(&mask);
        b.extend(p.iter().enumerate().map(|(i, x)| x ^ mask[i % 4]));
        self.w.write_all(&b)?;
        Ok(())
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        let _ = self.w.shutdown(std::net::Shutdown::Both);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    /// A fake DevTools endpoint: it answers every command, sends
    /// Page.loadEventFired after Page.navigate, and returns `nav_err` as
    /// the navigation's errorText. Methods received go to `got`.
    fn fake_devtools(nav_err: &'static str, got: Arc<Mutex<Vec<String>>>) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for conn in l.incoming() {
                let Ok(c) = conn else { continue };
                let got = Arc::clone(&got);
                std::thread::spawn(move || serve(c, addr.to_string(), nav_err, &got));
            }
        });
        format!("http://{addr}")
    }

    fn serve(c: TcpStream, addr: String, nav_err: &str, got: &Mutex<Vec<String>>) {
        let mut w = c.try_clone().unwrap();
        let mut r = BufReader::new(c);
        let mut first = String::new();
        r.read_line(&mut first).unwrap();
        let mut key = String::new();
        loop {
            let mut h = String::new();
            r.read_line(&mut h).unwrap();
            if h.trim().is_empty() {
                break;
            }
            if let Some(v) = h.strip_prefix("Sec-WebSocket-Key:") {
                key = v.trim().to_string();
            }
        }
        let mut parts = first.split_whitespace();
        let (method, path) = (parts.next().unwrap(), parts.next().unwrap());
        if path.starts_with("/json/new") {
            let (code, body) = if method == "PUT" {
                ("200 OK", format!(r#"{{"webSocketDebuggerUrl":"ws://{addr}/devtools/page/1"}}"#))
            } else {
                ("405 Method Not Allowed", "use PUT".to_string())
            };
            write!(w, "HTTP/1.1 {code}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            return;
        }
        let accept = base64_encode(&Sha1::digest(format!("{key}{WS_GUID}").as_bytes()));
        write!(
            w,
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        )
        .unwrap();
        let send = |w: &mut TcpStream, op: u8, fin: bool, p: &[u8]| {
            let mut h = vec![if fin { op | 0x80 } else { op }];
            if p.len() < 126 {
                h.push(p.len() as u8);
            } else {
                h.push(126);
                h.extend_from_slice(&(p.len() as u16).to_be_bytes());
            }
            h.extend_from_slice(p);
            let _ = w.write_all(&h);
        };
        while let Some(msg) = read_client_frame(&mut r) {
            let m: Value = serde_json::from_slice(&msg).unwrap();
            let id = m["id"].as_u64().unwrap();
            let method = m["method"].as_str().unwrap().to_string();
            got.lock().unwrap().push(method.clone());
            match method.as_str() {
                "Page.navigate" => {
                    send(&mut w, 0x9, true, b"ping");
                    let reply = json!({"id": id, "result": {"frameId": "1", "errorText": nav_err}}).to_string();
                    send(&mut w, 0x1, true, reply.as_bytes());
                    send(&mut w, 0x1, true, br#"{"method":"Page.loadEventFired","params":{}}"#);
                }
                "Page.captureScreenshot" => {
                    let mut data = b"\x89PNG fake image ".to_vec();
                    data.extend(std::iter::repeat_n(b'x', 300));
                    let reply = json!({"id": id, "result": {"data": base64_encode(&data)}}).to_string();
                    // Fragmented on purpose.
                    send(&mut w, 0x1, false, &reply.as_bytes()[..10]);
                    send(&mut w, 0x0, true, &reply.as_bytes()[10..]);
                }
                _ => {
                    send(&mut w, 0x1, true, br#"{"method":"Some.event"}"#);
                    send(&mut w, 0x1, true, json!({"id": id, "result": {}}).to_string().as_bytes());
                }
            }
        }
    }

    fn read_client_frame(r: &mut impl Read) -> Option<Vec<u8>> {
        loop {
            let mut h = [0u8; 2];
            r.read_exact(&mut h).ok()?;
            let mut n = usize::from(h[1] & 0x7f);
            if n == 126 {
                let mut b = [0u8; 2];
                r.read_exact(&mut b).ok()?;
                n = usize::from(u16::from_be_bytes(b));
            } else if n == 127 {
                let mut b = [0u8; 8];
                r.read_exact(&mut b).ok()?;
                n = usize::try_from(u64::from_be_bytes(b)).ok()?;
            }
            assert!(h[1] & 0x80 != 0, "clients must mask");
            let mut mask = [0u8; 4];
            r.read_exact(&mut mask).ok()?;
            let mut p = vec![0u8; n];
            r.read_exact(&mut p).ok()?;
            for (i, b) in p.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
            if h[0] & 0x0f != 0xA {
                return Some(p); // pongs are skipped
            }
        }
    }

    #[test]
    fn captures() {
        let got = Arc::new(Mutex::new(Vec::new()));
        let base = fake_devtools("", Arc::clone(&got));
        let ctx = Ctx::background().with_timeout(Duration::from_secs(10));
        let png = capture(&ctx, &base, "https://vtt.example.com/", Duration::from_millis(10)).unwrap();
        assert!(png.starts_with(b"\x89PNG"), "{png:?}");
        assert_eq!(
            got.lock().unwrap().join(" "),
            "Emulation.setDeviceMetricsOverride Page.enable Page.navigate Page.captureScreenshot"
        );
    }

    #[test]
    fn navigation_error() {
        let base = fake_devtools("net::ERR_NAME_NOT_RESOLVED", Arc::new(Mutex::new(Vec::new())));
        let ctx = Ctx::background().with_timeout(Duration::from_secs(10));
        let err = capture(&ctx, &base, "https://vtt.example.com/", Duration::from_millis(1)).unwrap_err();
        assert!(format!("{err:#}").contains("net::ERR_NAME_NOT_RESOLVED"), "{err:#}");
    }

    #[test]
    fn no_endpoint() {
        let ctx = Ctx::background().with_timeout(Duration::from_millis(700));
        let err =
            capture(&ctx, "http://127.0.0.1:1", "https://vtt.example.com/", Duration::from_millis(1)).unwrap_err();
        assert!(format!("{err:#}").contains("DevTools endpoint did not answer"), "{err:#}");
    }
}
