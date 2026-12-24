//! A small HTTP/1.1 server on `std::net` for the login service and the
//! `/admin` agent, which sit behind nginx: one thread per connection (at
//! most [`Limits::max_conns`]), bounded headers, read and write timeouts,
//! Content-Length and chunked request bodies, chunked streaming responses
//! (server-sent events, downloads) and connection upgrades (WebSockets).

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crate::ctx::Ctx;

/// Server limits.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Time to read the request line and headers.
    pub header_timeout: Duration,
    /// Time between reads of a body, and between requests on a kept-alive
    /// connection.
    pub read_timeout: Duration,
    /// Time a write may block.
    pub write_timeout: Duration,
    /// Request line plus headers.
    pub max_header_bytes: usize,
    /// Concurrent connections; more are answered 503.
    pub max_conns: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            header_timeout: Duration::from_secs(10),
            read_timeout: Duration::from_secs(120),
            write_timeout: Duration::from_secs(120),
            max_header_bytes: 64 << 10,
            max_conns: 256,
        }
    }
}

/// A request. The body is read through [`Request::body`].
pub struct Request<'a> {
    /// GET, PUT, …
    pub method: String,
    /// The percent-decoded path, e.g. "/auth/admin".
    pub path: String,
    /// The raw query string (without '?').
    pub query: String,
    /// Header names as sent; look them up with [`Request::header`].
    pub headers: Vec<(String, String)>,
    /// The peer (nginx).
    pub remote: SocketAddr,
    /// Cancelled when the server stops.
    pub ctx: Ctx,
    body: Box<dyn Read + Send + 'a>,
}

impl Request<'_> {
    /// The first header named `name` (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// The header or "".
    pub fn header_or_empty(&self, name: &str) -> &str {
        self.header(name).unwrap_or("")
    }

    /// The request body.
    pub fn body(&mut self) -> &mut (dyn Read + Send + '_) {
        &mut *self.body
    }

    /// Reads the whole body, failing when it is longer than `limit`.
    pub fn read_body(&mut self, limit: u64) -> io::Result<Vec<u8>> {
        let mut b = Vec::new();
        (&mut self.body).take(limit + 1).read_to_end(&mut b)?;
        if b.len() as u64 > limit {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "request body too large"));
        }
        Ok(b)
    }

    /// The first value of a query parameter, decoded.
    pub fn query_param(&self, name: &str) -> Option<String> {
        parse_query(&self.query).into_iter().find(|(k, _)| k == name).map(|(_, v)| v)
    }
}

/// Decodes `application/x-www-form-urlencoded` pairs.
pub fn parse_query(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|kv| !kv.is_empty())
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (percent_decode(&k.replace('+', " ")), percent_decode(&v.replace('+', " ")))
        })
        .collect()
}

/// Decodes %XX escapes (invalid ones are kept as is).
pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(h) = b.get(i + 1..i + 3)
            && let Ok(v) = u8::from_str_radix(std::str::from_utf8(h).unwrap_or("zz"), 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// An upgraded connection (after a 101 response).
pub struct Upgraded {
    /// Reads from the client (may hold bytes already buffered).
    pub reader: BufReader<TcpStream>,
    /// Writes to the client.
    pub writer: TcpStream,
}

/// A streaming body writer: called with the connection; its writes are
/// sent chunked. Flush to push data (e.g. after each SSE event).
pub type StreamFn = Box<dyn FnOnce(&mut dyn Write) -> io::Result<()> + Send>;
/// Takes over an upgraded connection.
pub type UpgradeFn = Box<dyn FnOnce(Upgraded) + Send>;

/// A response body.
pub enum Body {
    /// No body.
    Empty,
    /// A complete body.
    Bytes(Vec<u8>),
    /// A body written as it is produced (chunked).
    Stream(StreamFn),
    /// Switch protocols: the 101 response is sent, then the function owns
    /// the connection.
    Upgrade(UpgradeFn),
}

/// A response.
pub struct Response {
    /// Status code.
    pub status: u16,
    /// Headers.
    pub headers: Vec<(String, String)>,
    /// Body.
    pub body: Body,
}

impl Response {
    /// An empty response with `status`.
    pub fn status(status: u16) -> Self {
        Response { status, headers: Vec::new(), body: Body::Empty }
    }

    /// A text/plain response.
    pub fn text(status: u16, text: impl Into<String>) -> Self {
        Response::status(status).header("Content-Type", "text/plain; charset=utf-8").bytes(text.into().into_bytes())
    }

    /// A JSON response.
    pub fn json(status: u16, json: impl Into<String>) -> Self {
        Response::status(status).header("Content-Type", "application/json").bytes(json.into().into_bytes())
    }

    /// Adds a header.
    pub fn header(mut self, k: &str, v: impl Into<String>) -> Self {
        self.headers.push((k.to_string(), v.into()));
        self
    }

    /// Sets a complete body.
    pub fn bytes(mut self, b: Vec<u8>) -> Self {
        self.body = Body::Bytes(b);
        self
    }

    /// The first header named `name` (case-insensitive).
    pub fn get_header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// `text/plain` error like Go's `http.Error`: the message and a newline.
pub fn error(status: u16, msg: &str) -> Response {
    Response::text(status, format!("{msg}\n")).header("X-Content-Type-Options", "nosniff")
}

/// The reason phrase of a status code.
pub fn reason(status: u16) -> &'static str {
    ureq::http::StatusCode::from_u16(status).ok().and_then(|s| s.canonical_reason()).unwrap_or("")
}

/// Handles requests.
pub type Handler = Arc<dyn Fn(&mut Request<'_>) -> Response + Send + Sync>;

/// Serves `listener` until `ctx` is done, one thread per connection.
pub fn serve(ctx: &Ctx, listener: TcpListener, limits: Limits, handler: Handler) -> io::Result<()> {
    listener.set_nonblocking(true)?;
    let active = Arc::new(AtomicUsize::new(0));
    loop {
        if ctx.done().is_some() {
            return Ok(());
        }
        match listener.accept() {
            Ok((stream, remote)) => {
                stream.set_nonblocking(false)?;
                if active.load(Ordering::SeqCst) >= limits.max_conns {
                    let mut s = stream;
                    let _ = s.set_write_timeout(Some(Duration::from_secs(1)));
                    let _ = s.write_all(
                        b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    continue;
                }
                active.fetch_add(1, Ordering::SeqCst);
                let (h, a, c) = (handler.clone(), active.clone(), ctx.clone());
                let spawned = std::thread::Builder::new().name("httpd-conn".into()).spawn(move || {
                    let _ = connection(&c, stream, remote, limits, &h);
                    a.fetch_sub(1, Ordering::SeqCst);
                });
                if spawned.is_err() {
                    active.fetch_sub(1, Ordering::SeqCst);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if ctx.sleep(Duration::from_millis(50)).is_err() {
                    return Ok(());
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => {
                // Out of file descriptors and similar: back off.
                if ctx.sleep(Duration::from_millis(200)).is_err() {
                    return Ok(());
                }
            }
        }
    }
}

fn read_line_limited(r: &mut BufReader<TcpStream>, budget: &mut usize) -> io::Result<Option<String>> {
    let mut line = Vec::new();
    loop {
        let buf = r.fill_buf()?;
        if buf.is_empty() {
            return if line.is_empty() { Ok(None) } else { Err(io::ErrorKind::UnexpectedEof.into()) };
        }
        let (take, done) = match buf.iter().position(|&c| c == b'\n') {
            Some(i) => (i + 1, true),
            None => (buf.len(), false),
        };
        if take > *budget {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "headers too large"));
        }
        *budget -= take;
        line.extend_from_slice(&buf[..take]);
        r.consume(take);
        if done {
            while line.last().is_some_and(|c| *c == b'\n' || *c == b'\r') {
                line.pop();
            }
            return Ok(Some(String::from_utf8_lossy(&line).into_owned()));
        }
    }
}

/// Reads a chunked body.
struct Chunked<'a> {
    r: &'a mut BufReader<TcpStream>,
    left: u64,
    done: bool,
}

impl Read for Chunked<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done {
            return Ok(0);
        }
        if self.left == 0 {
            let mut budget = 4096;
            let line = read_line_limited(self.r, &mut budget)?.ok_or(io::ErrorKind::UnexpectedEof)?;
            let size = line.split(';').next().unwrap_or("").trim();
            self.left = u64::from_str_radix(size, 16)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad chunk size"))?;
            if self.left == 0 {
                // Trailers until the empty line.
                loop {
                    let mut budget = 8192;
                    match read_line_limited(self.r, &mut budget)? {
                        Some(l) if !l.is_empty() => continue,
                        _ => break,
                    }
                }
                self.done = true;
                return Ok(0);
            }
        }
        let n = buf.len().min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let n = self.r.read(&mut buf[..n])?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= n as u64;
        if self.left == 0 {
            let mut crlf = String::new();
            self.r.read_line(&mut crlf)?;
        }
        Ok(n)
    }
}

/// Writes a chunked body.
struct ChunkedWriter<'a> {
    w: &'a mut TcpStream,
}

impl Write for ChunkedWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        write!(self.w, "{:x}\r\n", buf.len())?;
        self.w.write_all(buf)?;
        self.w.write_all(b"\r\n")?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.w.flush()
    }
}

fn connection(ctx: &Ctx, stream: TcpStream, remote: SocketAddr, limits: Limits, handler: &Handler) -> io::Result<()> {
    stream.set_write_timeout(Some(limits.write_timeout))?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::with_capacity(64 << 10, stream);
    let mut first = true;
    loop {
        reader.get_ref().set_read_timeout(Some(if first { limits.header_timeout } else { limits.read_timeout }))?;
        first = false;
        let mut budget = limits.max_header_bytes;
        let Some(line) = read_line_limited(&mut reader, &mut budget)? else { return Ok(()) };
        if line.is_empty() {
            continue; // tolerate a stray CRLF between requests
        }
        reader.get_ref().set_read_timeout(Some(limits.header_timeout))?;
        let parts: Vec<&str> = line.split(' ').collect();
        if parts.len() != 3 || !parts[2].starts_with("HTTP/1.") {
            writer.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
            return Ok(());
        }
        let (method, target, version) = (parts[0].to_string(), parts[1].to_string(), parts[2].to_string());
        let mut headers = Vec::new();
        loop {
            let h = match read_line_limited(&mut reader, &mut budget) {
                Ok(Some(h)) => h,
                Ok(None) => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                    writer.write_all(b"HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
                    return Ok(());
                }
                Err(e) => return Err(e),
            };
            if h.is_empty() {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                headers.push((k.trim().to_string(), v.trim().to_string()));
            }
        }
        reader.get_ref().set_read_timeout(Some(limits.read_timeout))?;
        let get = |n: &str| headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.clone());
        let http11 = version == "HTTP/1.1";
        let conn_hdr = get("Connection").unwrap_or_default().to_ascii_lowercase();
        let mut keep_alive = if http11 { !conn_hdr.contains("close") } else { conn_hdr.contains("keep-alive") };
        let chunked = get("Transfer-Encoding").is_some_and(|t| t.to_ascii_lowercase().contains("chunked"));
        let length: u64 = match get("Content-Length") {
            Some(l) if !chunked => match l.parse() {
                Ok(n) => n,
                Err(_) => {
                    writer.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
                    return Ok(());
                }
            },
            _ => 0,
        };
        if get("Expect").is_some_and(|e| e.eq_ignore_ascii_case("100-continue")) {
            writer.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
        }
        let (raw_path, query) = target.split_once('?').unwrap_or((&target, ""));
        let path = percent_decode(raw_path);
        let query = query.to_string();

        let (resp, drained) = {
            let body: Box<dyn Read + Send + '_> = if chunked {
                Box::new(Chunked { r: &mut reader, left: 0, done: false })
            } else {
                Box::new((&mut reader).take(length))
            };
            let mut req = Request { method: method.clone(), path, query, headers, remote, ctx: ctx.clone(), body };
            let resp = handler(&mut req);
            // Drain what the handler did not read (bounded), so the next
            // request on this connection starts at the right place.
            let drained = io::copy(&mut (&mut req.body).take(1 << 20), &mut io::sink()).is_ok()
                && req.body.read(&mut [0u8; 1]).map(|n| n == 0).unwrap_or(false);
            (resp, drained)
        };
        if !drained {
            keep_alive = false;
        }
        let is_head = method == "HEAD";
        let mut head = format!("{version} {} {}\r\n", resp.status, reason(resp.status));
        if http11 && resp.status == 101 {
            head = format!("HTTP/1.1 101 {}\r\n", reason(101));
        }
        for (k, v) in &resp.headers {
            if v.contains(['\r', '\n']) || k.contains(['\r', '\n', ':']) {
                continue; // never let a value split the headers
            }
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        let has_length = resp.get_header("Content-Length").is_some();
        match resp.body {
            Body::Upgrade(f) => {
                head.push_str("\r\n");
                writer.write_all(head.as_bytes())?;
                writer.set_write_timeout(None)?;
                reader.get_ref().set_read_timeout(None)?;
                f(Upgraded { reader, writer });
                return Ok(());
            }
            Body::Stream(f) => {
                if !http11 {
                    keep_alive = false;
                    head.push_str("Connection: close\r\n\r\n");
                    writer.write_all(head.as_bytes())?;
                    if !is_head {
                        let _ = f(&mut writer);
                    }
                } else {
                    head.push_str("Transfer-Encoding: chunked\r\n");
                    head.push_str(if keep_alive { "\r\n" } else { "Connection: close\r\n\r\n" });
                    writer.write_all(head.as_bytes())?;
                    if !is_head {
                        let r = f(&mut ChunkedWriter { w: &mut writer });
                        if r.is_err() {
                            let _ = writer.shutdown(Shutdown::Both);
                            return Ok(());
                        }
                        writer.write_all(b"0\r\n\r\n")?;
                    }
                }
            }
            body => {
                let data = match body {
                    Body::Bytes(b) => b,
                    _ => Vec::new(),
                };
                if resp.status != 204 && resp.status != 304 && !has_length {
                    head.push_str(&format!("Content-Length: {}\r\n", data.len()));
                }
                if !keep_alive {
                    head.push_str("Connection: close\r\n");
                }
                head.push_str("\r\n");
                writer.write_all(head.as_bytes())?;
                if !is_head && resp.status != 204 && resp.status != 304 {
                    writer.write_all(&data)?;
                }
            }
        }
        writer.flush()?;
        if !keep_alive {
            let _ = writer.shutdown(Shutdown::Write);
            return Ok(());
        }
    }
}

#[cfg(test)]
pub(crate) mod testing {
    //! Starts a server on 127.0.0.1 for tests.
    use super::*;

    /// A running test server; stops when dropped.
    pub struct TestServer {
        /// http://127.0.0.1:<port>
        pub url: String,
        ctx: Ctx,
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.ctx.cancel();
        }
    }

    /// Serves `handler` on an ephemeral port.
    pub fn start(handler: Handler) -> TestServer {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let ctx = Ctx::background();
        let c = ctx.clone();
        std::thread::spawn(move || serve(&c, l, Limits::default(), handler));
        TestServer { url, ctx }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(addr: &str, req: &str) -> String {
        let mut s = TcpStream::connect(addr.trim_start_matches("http://")).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(req.as_bytes()).unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        out
    }

    #[test]
    fn requests_bodies_and_streams() {
        let srv = testing::start(Arc::new(|r: &mut Request<'_>| match r.path.as_str() {
            "/echo" => {
                let b = r.read_body(1 << 10).unwrap_or_default();
                Response::text(
                    200,
                    format!("{} {} q={:?} {}", r.method, r.path, r.query_param("a"), String::from_utf8_lossy(&b)),
                )
            }
            "/stream" => Response {
                status: 200,
                headers: vec![("Content-Type".into(), "text/event-stream".into())],
                body: Body::Stream(Box::new(|w| {
                    w.write_all(b"data: 1\n\n")?;
                    w.flush()?;
                    w.write_all(b"data: 2\n\n")
                })),
            },
            _ => error(404, "404 page not found"),
        }));
        let r = raw(
            &srv.url,
            "PUT /echo?a=x%20y HTTP/1.1\r\nHost: x\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello",
        );
        assert!(r.starts_with("HTTP/1.1 200 OK\r\n") && r.ends_with("PUT /echo q=Some(\"x y\") hello"), "{r}");
        let r = raw(
            &srv.url,
            "POST /echo HTTP/1.1\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n",
        );
        assert!(r.ends_with("POST /echo q=None abcde"), "{r}");
        let r = raw(&srv.url, "GET /stream HTTP/1.1\r\nConnection: close\r\n\r\n");
        assert!(
            r.contains("Transfer-Encoding: chunked") && r.contains("9\r\ndata: 1\n\n\r\n") && r.ends_with("0\r\n\r\n"),
            "{r:?}"
        );
        // Two requests on one kept-alive connection.
        let r = raw(&srv.url, "GET /nope HTTP/1.1\r\n\r\nGET /echo HTTP/1.1\r\nConnection: close\r\n\r\n");
        assert!(r.contains("404 Not Found") && r.ends_with("GET /echo q=None "), "{r}");
        let big = format!("GET / HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(70 << 10));
        assert!(raw(&srv.url, &big).starts_with("HTTP/1.1 431"));
        assert!(raw(&srv.url, "BAD\r\n\r\n").starts_with("HTTP/1.1 400"));
    }
}
