//! Runs external programs (mainly the docker CLI) behind a trait, so that
//! commands can be tested without Docker (port of `internal/execx`).
//!
//! Arguments are always an argv list: no shell is involved.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::ctx::Ctx;

/// How long an interrupted program gets to exit before it is killed (the
/// docker CLI uses it to stop the container it is attached to).
pub const WAIT_DELAY: Duration = Duration::from_secs(15);

/// One program invocation.
#[derive(Default)]
pub struct Cmd<'a> {
    /// The program, looked up in `PATH`.
    pub name: String,
    /// Its arguments.
    pub args: Vec<String>,
    /// Extra `KEY=VALUE` pairs added to the current environment.
    pub env: Vec<String>,
    /// Standard input; none means `/dev/null`.
    pub stdin: Option<&'a mut (dyn Read + Send)>,
    /// Standard output; none means `/dev/null` for [`Runner::run`].
    pub stdout: Option<&'a mut (dyn Write + Send)>,
    /// Standard error; none means `/dev/null` for [`Runner::run`], and is
    /// captured into the error by [`Runner::output`].
    pub stderr: Option<&'a mut (dyn Write + Send)>,
    /// Give the command this process's own standard input, output and
    /// error (the file descriptors, not copies through pipes), so a
    /// terminal stays a terminal: `docker exec -it` needs one. `stdin`,
    /// `stdout` and `stderr` are then ignored by [`Runner::run`].
    pub inherit_stdio: bool,
}

impl<'a> Cmd<'a> {
    /// `name` with `args`.
    pub fn new<I, S>(name: &str, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Cmd { name: name.to_string(), args: args.into_iter().map(Into::into).collect(), ..Cmd::default() }
    }

    /// Add `KEY=VALUE` environment pairs.
    pub fn env<I, S>(mut self, pairs: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.env.extend(pairs.into_iter().map(Into::into));
        self
    }

    /// Read standard input from `r`.
    pub fn stdin(mut self, r: &'a mut (dyn Read + Send)) -> Self {
        self.stdin = Some(r);
        self
    }

    /// Write standard output to `w`.
    pub fn stdout(mut self, w: &'a mut (dyn Write + Send)) -> Self {
        self.stdout = Some(w);
        self
    }

    /// Write standard error to `w`.
    pub fn stderr(mut self, w: &'a mut (dyn Write + Send)) -> Self {
        self.stderr = Some(w);
        self
    }

    /// Use this process's own standard streams (see `inherit_stdio`).
    pub fn inherit_stdio(mut self) -> Self {
        self.inherit_stdio = true;
        self
    }

    /// The command line, for logs and test assertions (never the
    /// environment, which may hold secrets).
    pub fn line(&self) -> String {
        std::iter::once(self.name.as_str()).chain(self.args.iter().map(String::as_str)).collect::<Vec<_>>().join(" ")
    }
}

impl fmt::Display for Cmd<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.line())
    }
}

impl fmt::Debug for Cmd<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Cmd({})", self.line())
    }
}

/// A program that could not be run or did not succeed.
#[derive(Debug)]
pub struct ExecError {
    /// The command line.
    pub line: String,
    /// What went wrong: "exit status 1", "signal: killed", a spawn error,
    /// or the reason the context ended.
    pub reason: String,
    /// Captured standard error ([`Runner::output`] only).
    pub stderr: String,
    /// Captured standard output ([`Runner::output`] only).
    pub stdout: Vec<u8>,
    /// Set when the context ended (Ctrl-C or a timeout).
    pub done: Option<crate::ctx::Done>,
}

impl fmt::Display for ExecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.line, self.reason)?;
        let msg = self.stderr.trim();
        if !msg.is_empty() {
            write!(f, ": {msg}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ExecError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.done.as_ref().map(|d| d as _)
    }
}

/// Runs commands.
pub trait Runner: Send + Sync {
    /// Run the command, streaming through its readers and writers.
    fn run(&self, ctx: &Ctx, c: Cmd<'_>) -> anyhow::Result<()>;
    /// Run the command and return its standard output. On failure the
    /// error (an [`ExecError`]) includes its standard error.
    fn output(&self, ctx: &Ctx, c: Cmd<'_>) -> anyhow::Result<Vec<u8>>;
    /// Where an executable is found in `PATH`.
    fn look_path(&self, name: &str) -> anyhow::Result<PathBuf>;
}

/// The [`Runner`] backed by `std::process`.
#[derive(Debug, Default, Clone, Copy)]
pub struct Os;

fn status_text(s: ExitStatus) -> String {
    if let Some(code) = s.code() {
        return format!("exit status {code}");
    }
    match s.signal() {
        Some(2) => "signal: interrupt".into(),
        Some(9) => "signal: killed".into(),
        Some(15) => "signal: terminated".into(),
        Some(n) => format!("signal: {n}"),
        None => s.to_string(),
    }
}

fn interrupt(child: &Child) {
    if let Some(pid) = rustix::process::Pid::from_raw(child.id() as i32) {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::INT);
    }
}

fn copy_into(mut r: impl Read, w: &mut dyn Write) {
    let mut buf = [0u8; 32 * 1024];
    loop {
        match r.read(&mut buf) {
            Ok(0) => return,
            Ok(n) => {
                // Keep draining even if the writer fails, so the child is
                // never blocked on a full pipe.
                let _ = w.write_all(&buf[..n]);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// Wait for the child, interrupting it when `ctx` ends and killing it if
/// it is still running [`WAIT_DELAY`] later.
fn wait(ctx: &Ctx, child: &mut Child) -> io::Result<(ExitStatus, Option<crate::ctx::Done>)> {
    let mut interrupted: Option<(Instant, crate::ctx::Done)> = None;
    loop {
        if let Some(s) = child.try_wait()? {
            return Ok((s, interrupted.map(|(_, d)| d)));
        }
        match interrupted {
            None => {
                if let Some(d) = ctx.done() {
                    interrupt(child);
                    interrupted = Some((Instant::now(), d));
                }
            }
            Some((at, _)) if at.elapsed() >= WAIT_DELAY => {
                let _ = child.kill();
            }
            Some(_) => {}
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

impl Os {
    fn exec(&self, ctx: &Ctx, c: Cmd<'_>, capture: bool) -> anyhow::Result<Vec<u8>> {
        let line = c.line();
        let fail = |reason: String, stderr: String, stdout: Vec<u8>, done| ExecError {
            line: line.clone(),
            reason,
            stderr,
            stdout,
            done,
        };
        if let Some(d) = ctx.done() {
            return Err(fail(d.to_string(), String::new(), Vec::new(), Some(d)).into());
        }
        let mut cmd = Command::new(&c.name);
        cmd.args(&c.args);
        for kv in &c.env {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            cmd.env(k, v);
        }
        let Cmd { stdin, stdout, stderr, inherit_stdio, .. } = c;
        let (stdin, stdout, stderr) = if inherit_stdio && !capture {
            cmd.stdin(Stdio::inherit()).stdout(Stdio::inherit()).stderr(Stdio::inherit());
            (None, None, None)
        } else {
            let piped = |on: bool| if on { Stdio::piped() } else { Stdio::null() };
            cmd.stdin(piped(stdin.is_some()));
            cmd.stdout(piped(capture || stdout.is_some()));
            cmd.stderr(piped(capture || stderr.is_some()));
            (stdin, stdout, stderr)
        };
        let mut child = cmd.spawn().map_err(|e| {
            let reason = if e.kind() == io::ErrorKind::NotFound {
                format!("exec: {:?}: executable file not found in $PATH", c.name)
            } else {
                e.to_string()
            };
            ExecError { line: line.clone(), reason, stderr: String::new(), stdout: Vec::new(), done: None }
        })?;

        let mut out_buf = Vec::new();
        let mut err_buf = Vec::new();
        let (child_in, child_out, child_err) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
        let result = std::thread::scope(|s| {
            if let (Some(r), Some(mut w)) = (stdin, child_in) {
                s.spawn(move || {
                    let _ = io::copy(r, &mut w);
                    // Dropping w closes the child's standard input.
                });
            }
            let out_dst: Option<&mut (dyn Write + Send)> = if capture { Some(&mut out_buf) } else { stdout };
            if let (Some(w), Some(r)) = (out_dst, child_out) {
                s.spawn(move || copy_into(r, w));
            }
            let err_dst: Option<&mut (dyn Write + Send)> = match (stderr, capture) {
                (Some(w), _) => Some(w),
                (None, true) => Some(&mut err_buf),
                (None, false) => None,
            };
            if let (Some(w), Some(r)) = (err_dst, child_err) {
                s.spawn(move || copy_into(r, w));
            }
            wait(ctx, &mut child)
        });
        let (status, done) = result.map_err(|e| fail(e.to_string(), String::new(), Vec::new(), None))?;
        if status.success() && done.is_none() {
            return Ok(out_buf);
        }
        let reason = match done {
            Some(d) => d.to_string(),
            None => status_text(status),
        };
        Err(fail(reason, String::from_utf8_lossy(&err_buf).into_owned(), out_buf, done).into())
    }
}

impl Runner for Os {
    fn run(&self, ctx: &Ctx, c: Cmd<'_>) -> anyhow::Result<()> {
        self.exec(ctx, c, false).map(|_| ())
    }

    fn output(&self, ctx: &Ctx, c: Cmd<'_>) -> anyhow::Result<Vec<u8>> {
        self.exec(ctx, c, true)
    }

    fn look_path(&self, name: &str) -> anyhow::Result<PathBuf> {
        look_path(name, std::env::var_os("PATH").unwrap_or_default())
    }
}

fn executable(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Find `name` in the directories of `path` (a `PATH` value). A name with
/// a slash is checked as it is.
pub fn look_path(name: &str, path: impl AsRef<std::ffi::OsStr>) -> anyhow::Result<PathBuf> {
    if name.contains('/') {
        let p = PathBuf::from(name);
        return if executable(&p) { Ok(p) } else { anyhow::bail!("exec: {name:?}: not an executable file") };
    }
    std::env::split_paths(path.as_ref())
        .map(|d| if d.as_os_str().is_empty() { PathBuf::from(".") } else { d }.join(name))
        .find(|p| executable(p))
        .ok_or_else(|| anyhow::anyhow!("exec: {name:?}: executable file not found in $PATH"))
}

/// Wraps a [`Runner`] and reports every command line before running it
/// (for `--debug`). Environment values are never reported.
pub struct Traced<R> {
    /// The wrapped runner.
    pub inner: R,
    /// Receives each command line.
    pub log: Box<dyn Fn(&str) + Send + Sync>,
}

impl<R: Runner> Runner for Traced<R> {
    fn run(&self, ctx: &Ctx, c: Cmd<'_>) -> anyhow::Result<()> {
        (self.log)(&c.line());
        self.inner.run(ctx, c)
    }

    fn output(&self, ctx: &Ctx, c: Cmd<'_>) -> anyhow::Result<Vec<u8>> {
        (self.log)(&c.line());
        self.inner.output(ctx, c)
    }

    fn look_path(&self, name: &str) -> anyhow::Result<PathBuf> {
        self.inner.look_path(name)
    }
}

impl<R: Runner + ?Sized> Runner for Arc<R> {
    fn run(&self, ctx: &Ctx, c: Cmd<'_>) -> anyhow::Result<()> {
        (**self).run(ctx, c)
    }

    fn output(&self, ctx: &Ctx, c: Cmd<'_>) -> anyhow::Result<Vec<u8>> {
        (**self).output(ctx, c)
    }

    fn look_path(&self, name: &str) -> anyhow::Result<PathBuf> {
        (**self).look_path(name)
    }
}

/// What a [`Fake`] returns for a matching command.
#[derive(Debug, Clone, Default)]
pub struct Response {
    /// Written to standard output.
    pub stdout: Vec<u8>,
    /// When set, the command fails with this message.
    pub err: Option<String>,
}

impl Response {
    /// A successful response printing `s`.
    pub fn out(s: impl Into<Vec<u8>>) -> Self {
        Response { stdout: s.into(), err: None }
    }

    /// A failure with message `msg`.
    pub fn fail(msg: impl Into<String>) -> Self {
        Response { stdout: Vec::new(), err: Some(msg.into()) }
    }
}

/// One command recorded by a [`Fake`].
#[derive(Debug, Clone)]
pub struct Call {
    /// The program.
    pub name: String,
    /// Its arguments.
    pub args: Vec<String>,
    /// Its extra environment.
    pub env: Vec<String>,
    /// Everything it would have read on standard input.
    pub stdin: Vec<u8>,
    /// Whether it got this process's own standard streams.
    pub inherit_stdio: bool,
}

impl Call {
    /// The command line.
    pub fn line(&self) -> String {
        std::iter::once(self.name.as_str()).chain(self.args.iter().map(String::as_str)).collect::<Vec<_>>().join(" ")
    }
}

/// A cloneable, shared writer (e.g. the process's stdout), so several
/// commands can stream to it in turn.
#[derive(Clone)]
pub struct Out(Arc<Mutex<Box<dyn Write + Send>>>);

impl Out {
    /// Wraps `w`.
    pub fn new(w: impl Write + Send + 'static) -> Self {
        Out(Arc::new(Mutex::new(Box::new(w))))
    }
    /// The process's standard output.
    pub fn stdout() -> Self {
        Out::new(io::stdout())
    }
    /// The process's standard error.
    pub fn stderr() -> Self {
        Out::new(io::stderr())
    }
    /// Discards everything.
    pub fn sink() -> Self {
        Out::new(io::sink())
    }
}

impl fmt::Debug for Out {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Out")
    }
}

impl Write for Out {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).flush()
    }
}

/// A cloneable, shared reader (e.g. the process's stdin).
#[derive(Clone)]
pub struct Input(Arc<Mutex<Box<dyn Read + Send>>>);

impl Input {
    /// Wraps `r`.
    pub fn new(r: impl Read + Send + 'static) -> Self {
        Input(Arc::new(Mutex::new(Box::new(r))))
    }
    /// The process's standard input.
    pub fn stdin() -> Self {
        Input::new(io::stdin())
    }
}

impl fmt::Debug for Input {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Input")
    }
}

impl Read for Input {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).read(b)
    }
}

/// A cloneable in-memory buffer: pass clones as stdout and stderr to
/// capture both, in order.
#[derive(Clone, Default, Debug)]
pub struct Capture(Arc<Mutex<Vec<u8>>>);

impl Capture {
    /// An empty buffer.
    pub fn new() -> Self {
        Capture::default()
    }
    /// What was written so far.
    pub fn bytes(&self) -> Vec<u8> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    /// What was written so far, as text.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes()).into_owned()
    }
}

impl Write for Capture {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct FakeState {
    calls: Vec<Call>,
    responses: BTreeMap<String, Response>,
    missing: HashSet<String>,
}

/// A [`Runner`] for tests. It records every command and answers with the
/// response whose key is the longest prefix of the command line. Commands
/// without a matching key succeed with empty output.
#[derive(Default)]
pub struct Fake {
    state: Mutex<FakeState>,
}

impl Fake {
    /// An empty Fake.
    pub fn new() -> Self {
        Fake::default()
    }

    fn lock(&self) -> MutexGuard<'_, FakeState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Answer commands starting with `prefix` with `r`.
    pub fn on(&self, prefix: &str, r: Response) -> &Self {
        self.lock().responses.insert(prefix.to_string(), r);
        self
    }

    /// Make [`Runner::look_path`] fail for `name`.
    pub fn missing(&self, name: &str) -> &Self {
        self.lock().missing.insert(name.to_string());
        self
    }

    fn record(&self, c: Cmd<'_>) -> Response {
        let mut stdin = Vec::new();
        if let Some(r) = c.stdin {
            let _ = r.read_to_end(&mut stdin);
        }
        let call = Call { name: c.name, args: c.args, env: c.env, stdin, inherit_stdio: c.inherit_stdio };
        let line = call.line();
        let mut st = self.lock();
        st.calls.push(call);
        st.responses
            .iter()
            .filter(|(k, _)| line.starts_with(k.as_str()))
            .max_by_key(|(k, _)| k.len())
            .map(|(_, r)| r.clone())
            .unwrap_or_default()
    }

    /// Every recorded call, in order.
    pub fn calls(&self) -> Vec<Call> {
        self.lock().calls.clone()
    }

    /// Forget the recorded calls.
    pub fn clear(&self) {
        self.lock().calls.clear();
    }

    /// The recorded command lines.
    pub fn commands(&self) -> Vec<String> {
        self.lock().calls.iter().map(Call::line).collect()
    }

    /// The first recorded call whose command line starts with `prefix`.
    pub fn find(&self, prefix: &str) -> Option<Call> {
        self.lock().calls.iter().find(|c| c.line().starts_with(prefix)).cloned()
    }
}

impl Runner for Fake {
    fn run(&self, _ctx: &Ctx, mut c: Cmd<'_>) -> anyhow::Result<()> {
        let out = c.stdout.take();
        let r = self.record(c);
        if let Some(w) = out
            && !r.stdout.is_empty()
        {
            w.write_all(&r.stdout)?;
        }
        match r.err {
            Some(e) => Err(anyhow::anyhow!(e)),
            None => Ok(()),
        }
    }

    fn output(&self, _ctx: &Ctx, c: Cmd<'_>) -> anyhow::Result<Vec<u8>> {
        let r = self.record(c);
        match r.err {
            Some(e) => Err(anyhow::anyhow!(e)),
            None => Ok(r.stdout),
        }
    }

    fn look_path(&self, name: &str) -> anyhow::Result<PathBuf> {
        if self.lock().missing.contains(name) {
            anyhow::bail!("{name}: not found");
        }
        Ok(PathBuf::from("/usr/bin").join(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traced_reports_commands() {
        let f = Fake::new();
        f.on("docker ps", Response::out("id\n"));
        let lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = Arc::clone(&lines);
        let r = Traced { inner: f, log: Box::new(move |l| seen.lock().unwrap().push(l.to_string())) };
        let ctx = Ctx::background();
        r.run(&ctx, Cmd::new("docker", ["compose", "up"]).env(["VARS=secret"])).unwrap();
        assert_eq!(r.output(&ctx, Cmd::new("docker", ["ps"])).unwrap(), b"id\n");
        assert_eq!(*lines.lock().unwrap(), ["docker compose up", "docker ps"]);
        assert_eq!(r.look_path("docker").unwrap(), PathBuf::from("/usr/bin/docker"));
        assert_eq!(r.inner.calls()[0].env, ["VARS=secret"]);
    }

    #[test]
    fn fake_uses_the_longest_prefix() {
        let f = Fake::new();
        f.on("docker", Response::out("short")).on("docker image ls", Response::fail("boom"));
        let ctx = Ctx::background();
        assert_eq!(f.output(&ctx, Cmd::new("docker", ["ps"])).unwrap(), b"short");
        assert_eq!(f.output(&ctx, Cmd::new("docker", ["image", "ls", "-q"])).unwrap_err().to_string(), "boom");
        let mut input: &[u8] = b"data";
        f.run(&ctx, Cmd::new("docker", ["load"]).stdin(&mut input)).unwrap();
        assert_eq!(f.find("docker load").unwrap().stdin, b"data");
        f.missing("cosign");
        assert!(f.look_path("cosign").is_err());
        assert_eq!(f.commands().len(), 3);
    }

    #[test]
    fn os_runs_with_argv_and_streams() {
        let ctx = Ctx::background();
        let out = Os.output(&ctx, Cmd::new("sh", ["-c", "printf '%s' \"$1-$X\"", "sh", "a b"]).env(["X=y"])).unwrap();
        assert_eq!(out, b"a b-y");

        let mut input: &[u8] = b"hello\n";
        let mut got = Vec::new();
        Os.run(&ctx, Cmd::new("cat", Vec::<String>::new()).stdin(&mut input).stdout(&mut got)).unwrap();
        assert_eq!(got, b"hello\n");

        let err = Os.output(&ctx, Cmd::new("sh", ["-c", "echo oops >&2; exit 3"])).unwrap_err();
        assert_eq!(err.to_string(), "sh -c echo oops >&2; exit 3: exit status 3: oops");
        let e = err.downcast_ref::<ExecError>().unwrap();
        assert_eq!((e.reason.as_str(), e.done), ("exit status 3", None));

        let err = Os.run(&ctx, Cmd::new("vttctl-no-such-program", Vec::<String>::new())).unwrap_err();
        assert!(err.to_string().contains("executable file not found in $PATH"), "{err}");
    }

    #[test]
    fn os_interrupts_on_timeout() {
        let ctx = Ctx::background().with_timeout(Duration::from_millis(200));
        let started = Instant::now();
        let err = Os.run(&ctx, Cmd::new("sleep", ["30"])).unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(5), "not interrupted: {:?}", started.elapsed());
        let e = err.downcast_ref::<ExecError>().unwrap();
        assert_eq!(e.done, Some(crate::ctx::Done::DeadlineExceeded), "{err}");
    }

    #[test]
    fn look_path_searches_path() {
        let dir = std::env::temp_dir().join(format!("vttctl-rs-path-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tool = dir.join("tool");
        std::fs::write(&tool, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(look_path("tool", &dir).is_err(), "not executable");
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(look_path("tool", &dir).unwrap(), tool);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
