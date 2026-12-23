//! A small HTTP/1.1 client for the suite (plain or TLS accepting any
//! certificate, custom Host header, no redirects followed) and a static
//! file server for release mirrors.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;

/// A response, or code 0 with the error in `body`.
pub struct Resp {
    /// Status code; 0 when the request failed.
    pub code: u16,
    /// The body.
    pub body: Vec<u8>,
    /// The body parsed as JSON (Null if it is not).
    pub json: Value,
    headers: Vec<(String, String)>,
}

impl Resp {
    /// The first value of a header, or "".
    pub fn header(&self, name: &str) -> &str {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map_or("", |(_, v)| v.as_str())
    }

    /// The body as text.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// All headers, for messages.
    pub fn headers(&self) -> String {
        self.headers.iter().map(|(k, v)| format!("{k}: {v}")).collect::<Vec<_>>().join("; ")
    }

    /// Whether the body contains `s`.
    pub fn contains(&self, s: &str) -> bool {
        self.text().contains(s)
    }
}

/// One request.
pub struct Request<'a> {
    /// GET, POST...
    pub method: &'a str,
    /// "http" or "https".
    pub scheme: &'a str,
    /// host:port to connect to.
    pub addr: String,
    /// Path and query.
    pub path: &'a str,
    /// Host header (and TLS server name) if not the address.
    pub host: Option<&'a str>,
    /// Basic auth.
    pub auth: Option<(&'a str, &'a str)>,
    /// Extra headers.
    pub headers: Vec<(&'a str, String)>,
    /// Request body.
    pub body: Option<Vec<u8>>,
    /// Connect, read and write limit.
    pub timeout: Duration,
}

impl<'a> Request<'a> {
    /// A request with no body, auth or extra headers.
    pub fn new(method: &'a str, scheme: &'a str, addr: String, path: &'a str) -> Self {
        Request {
            method,
            scheme,
            addr,
            path,
            host: None,
            auth: None,
            headers: Vec::new(),
            body: None,
            timeout: Duration::from_secs(5 * 60),
        }
    }
}

trait Stream: Read + Write + Send {}
impl<T: Read + Write + Send> Stream for T {}

type Head = (u16, Vec<(String, String)>);

fn connect(req: &Request<'_>) -> io::Result<(Box<dyn Stream>, TcpStream)> {
    let addr: SocketAddr = req.addr.parse().map_err(|e| io::Error::other(format!("{}: {e}", req.addr)))?;
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(10))?;
    tcp.set_read_timeout(Some(req.timeout))?;
    tcp.set_write_timeout(Some(req.timeout))?;
    let handle = tcp.try_clone()?;
    if req.scheme != "https" {
        return Ok((Box::new(tcp), handle));
    }
    let provider = vttctl::http::provider();
    let builder = rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?;
    let cfg = vttctl::http::accept_any_certificate(builder, provider);
    let name = rustls::pki_types::ServerName::try_from(req.host.unwrap_or("localhost").to_string())
        .map_err(io::Error::other)?;
    let conn = rustls::ClientConnection::new(Arc::new(cfg), name).map_err(io::Error::other)?;
    Ok((Box::new(rustls::StreamOwned::new(conn, tcp)), handle))
}

fn write_request(s: &mut dyn Stream, req: &Request<'_>) -> io::Result<()> {
    let mut head = format!(
        "{} {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nUser-Agent: vttctl-e2e\r\n",
        req.method,
        req.path,
        req.host.unwrap_or(&req.addr)
    );
    if let Some((u, p)) = req.auth {
        head.push_str(&format!(
            "Authorization: Basic {}\r\n",
            vttctl::encoding::base64_encode(format!("{u}:{p}").as_bytes())
        ));
    }
    for (k, v) in &req.headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(b) = &req.body {
        head.push_str(&format!("Content-Length: {}\r\n", b.len()));
    } else if matches!(req.method, "POST" | "PUT") {
        head.push_str("Content-Length: 0\r\n");
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes())?;
    if let Some(b) = &req.body {
        s.write_all(b)?;
    }
    s.flush()
}

fn read_head(r: &mut dyn BufRead) -> io::Result<Head> {
    let mut line = String::new();
    r.read_line(&mut line)?;
    let code = line
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .ok_or_else(|| io::Error::other(format!("bad status line {line:?}")))?;
    let mut headers = Vec::new();
    loop {
        line.clear();
        if r.read_line(&mut line)? == 0 {
            break;
        }
        let l = line.trim_end();
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    Ok((code, headers))
}

/// Decodes a chunked body.
struct Chunked<R> {
    r: R,
    left: usize,
    done: bool,
}

impl<R: BufRead> Read for Chunked<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done || buf.is_empty() {
            return Ok(0);
        }
        if self.left == 0 {
            let mut line = String::new();
            self.r.read_line(&mut line)?;
            let size = line.trim().split(';').next().unwrap_or("");
            self.left =
                usize::from_str_radix(size, 16).map_err(|e| io::Error::other(format!("chunk size {line:?}: {e}")))?;
            if self.left == 0 {
                self.done = true;
                loop {
                    line.clear();
                    if self.r.read_line(&mut line)? == 0 || line.trim().is_empty() {
                        break;
                    }
                }
                return Ok(0);
            }
        }
        let want = buf.len().min(self.left);
        let n = self.r.read(&mut buf[..want])?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= n;
        if self.left == 0 {
            let mut crlf = String::new();
            self.r.read_line(&mut crlf)?;
        }
        Ok(n)
    }
}

/// An open response with a streaming body.
pub struct Open {
    /// Status code.
    pub code: u16,
    headers: Vec<(String, String)>,
    /// The body.
    pub body: BufReader<Box<dyn Read + Send>>,
    /// The socket, to close the stream from another thread.
    pub socket: TcpStream,
}

impl Open {
    /// The first value of a header, or "".
    pub fn header(&self, name: &str) -> &str {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map_or("", |(_, v)| v.as_str())
    }
}

/// Sends a request and returns the response with its body unread.
pub fn open(req: &Request<'_>) -> io::Result<Open> {
    let (mut s, socket) = connect(req)?;
    write_request(&mut *s, req)?;
    let mut r = BufReader::new(s);
    let (code, headers) = read_head(&mut r)?;
    let header = |n: &str| headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.to_ascii_lowercase());
    let body: Box<dyn Read + Send> = if req.method == "HEAD" || code == 204 || code == 304 {
        Box::new(io::empty())
    } else if header("transfer-encoding").is_some_and(|v| v.contains("chunked")) {
        Box::new(Chunked { r, left: 0, done: false })
    } else if let Some(n) = header("content-length").and_then(|v| v.parse::<u64>().ok()) {
        Box::new(r.take(n))
    } else {
        Box::new(r)
    };
    Ok(Open { code, headers, body: BufReader::new(body), socket })
}

/// Sends a request and reads the whole response.
pub fn send(req: &Request<'_>) -> Resp {
    let read = || -> io::Result<Resp> {
        let mut o = open(req)?;
        let mut body = Vec::new();
        o.body.read_to_end(&mut body)?;
        let json = serde_json::from_slice(&body).unwrap_or(Value::Null);
        Ok(Resp { code: o.code, body, json, headers: o.headers })
    };
    read().unwrap_or_else(|e| Resp {
        code: 0,
        body: e.to_string().into_bytes(),
        json: Value::Null,
        headers: Vec::new(),
    })
}

/// Serves the files of a directory over HTTP until dropped.
pub struct FileServer {
    /// http://127.0.0.1:<port>
    pub url: String,
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
}

impl Drop for FileServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_secs(1));
    }
}

/// Starts a file server for `dir`.
pub fn serve_dir(dir: &Path) -> FileServer {
    let l = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| crate::t::fatal(format!("listen: {e}")));
    let addr = l.local_addr().unwrap_or_else(|e| crate::t::fatal(format!("listen: {e}")));
    let stop = Arc::new(AtomicBool::new(false));
    let (dir, flag) = (dir.to_path_buf(), Arc::clone(&stop));
    std::thread::spawn(move || {
        for conn in l.incoming() {
            if flag.load(Ordering::SeqCst) {
                return;
            }
            if let Ok(c) = conn {
                let dir = dir.clone();
                std::thread::spawn(move || {
                    let _ = serve_file(c, &dir);
                });
            }
        }
    });
    FileServer { url: format!("http://{addr}"), addr, stop }
}

fn serve_file(mut c: TcpStream, dir: &Path) -> io::Result<()> {
    c.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut r = BufReader::new(c.try_clone()?);
    let mut line = String::new();
    r.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("/");
    let path = target.split('?').next().unwrap_or("/").trim_start_matches('/').to_string();
    loop {
        let mut h = String::new();
        if r.read_line(&mut h)? == 0 || h.trim().is_empty() {
            break;
        }
    }
    let rel = PathBuf::from(&path);
    let safe = rel.components().all(|c| matches!(c, Component::Normal(_)));
    let file = dir.join(&rel);
    match std::fs::read(&file) {
        Ok(b) if safe && file.is_file() => {
            write!(
                c,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
                b.len()
            )?;
            if method != "HEAD" {
                c.write_all(&b)?;
            }
        }
        _ => write!(c, "HTTP/1.1 404 Not Found\r\nContent-Length: 10\r\nConnection: close\r\n\r\nnot found\n")?,
    }
    c.flush()
}
