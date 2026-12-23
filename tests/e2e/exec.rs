//! Time limits for external commands. Every command the suite runs gets
//! one, so a stuck docker, node or install.sh fails the test with its
//! output instead of hanging the run.

use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use crate::t;

/// docker CLI (pulls included).
pub const DOCKER_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// cargo build of a release binary (LTO).
pub const BUILD_TIMEOUT: Duration = Duration::from_secs(20 * 60);
/// install.sh, self-update.
pub const SCRIPT_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// vttctl (builds FoundryVTT images).
pub const VTTCTL_TIMEOUT: Duration = Duration::from_secs(20 * 60);
/// The /admin page in Chromium (waits for jobs).
pub const BROWSER_TIMEOUT: Duration = Duration::from_secs(20 * 60);
/// How long to wait for the output pipe after the process exits or is
/// killed, even if a child still holds it.
const WAIT_DELAY: Duration = Duration::from_secs(5);
/// How often a long command reports that it still runs.
pub const HEARTBEAT: Duration = Duration::from_secs(60);

/// A finished command: its combined output and, if it failed, why.
pub struct Run {
    /// stdout and stderr, interleaved.
    pub out: String,
    /// None on success.
    pub err: Option<String>,
}

impl Run {
    /// Whether the command succeeded.
    pub fn ok(&self) -> bool {
        self.err.is_none()
    }
}

/// Names a command for messages: program and first arguments.
pub fn describe(cmd: &Command) -> String {
    let mut parts = vec![cmd.get_program().to_string_lossy().into_owned()];
    let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    parts.extend(args.iter().take(3).cloned());
    if args.len() > 3 {
        parts.push("…".into());
    }
    parts.join(" ")
}

/// Runs `cmd` with a time limit and returns its combined output. With
/// `heartbeat`, a line is logged every minute while the command runs.
pub fn combined(timeout: Duration, heartbeat: bool, cmd: &mut Command, stdin: Option<&str>) -> Run {
    let name = describe(cmd);
    let (mut reader, writer) = match std::io::pipe() {
        Ok(p) => p,
        Err(e) => return Run { out: String::new(), err: Some(format!("pipe: {e}")) },
    };
    let w2 = match writer.try_clone() {
        Ok(w) => w,
        Err(e) => return Run { out: String::new(), err: Some(format!("pipe: {e}")) },
    };
    cmd.stdout(w2).stderr(writer);
    cmd.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() });
    let spawned = cmd.spawn();
    // Close the parent's copies of the write end, or the reader never ends.
    cmd.stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => return Run { out: String::new(), err: Some(format!("{name}: {e}")) },
    };
    if let (Some(s), Some(mut pipe)) = (stdin, child.stdin.take()) {
        let s = s.to_string();
        std::thread::spawn(move || {
            let _ = pipe.write_all(s.as_bytes());
        });
    }
    let buf = Arc::new(Mutex::new(Vec::new()));
    let (done_tx, done_rx) = mpsc::channel();
    {
        let buf = Arc::clone(&buf);
        std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            while let Ok(n) = reader.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                buf.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(&chunk[..n]);
            }
            let _ = done_tx.send(());
        });
    }
    let start = Instant::now();
    let mut next = start + HEARTBEAT;
    let mut killed = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) => {}
            Err(e) => break Err(e),
        }
        if start.elapsed() >= timeout && !killed {
            killed = true;
            let _ = child.kill();
        }
        if heartbeat && Instant::now() >= next {
            t::log(format!("still running {name} ({})", t::round(start.elapsed())));
            next += HEARTBEAT;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let _ = done_rx.recv_timeout(WAIT_DELAY);
    let out = String::from_utf8_lossy(&buf.lock().unwrap_or_else(|e| e.into_inner())).into_owned();
    let err = match status {
        _ if killed => Some(format!("{name} timed out after {} and was killed", t::round(timeout))),
        Ok(st) if st.success() => None,
        Ok(st) => Some(format!("{name}: {st}")),
        Err(e) => Some(format!("{name}: {e}")),
    };
    Run { out, err }
}

/// The background sleep keeps the output pipe open after sh is killed:
/// without the wait delay, collecting the output would block for a minute.
pub fn self_test() {
    let start = Instant::now();
    let r = combined(
        Duration::from_secs(1),
        false,
        Command::new("sh").args(["-c", "echo started; sleep 60 & sleep 60"]),
        None,
    );
    match &r.err {
        Some(e) if e.contains("timed out after 1s") => {}
        other => t::fatal(format!("err = {other:?}")),
    }
    if !r.out.contains("started") {
        t::error(format!("output before the timeout is lost: {:?}", r.out));
    }
    let d = start.elapsed();
    if d > Duration::from_secs(1) + WAIT_DELAY + Duration::from_secs(2) {
        t::error(format!("returned after {d:?}"));
    }
    let r = combined(Duration::from_secs(60), false, Command::new("sh").args(["-c", "echo ok"]), None);
    if !r.ok() || r.out != "ok\n" {
        t::error(format!("normal command: {:?}, {:?}", r.out, r.err));
    }
    let r = combined(Duration::from_secs(60), false, &mut Command::new("cat"), Some("in\n"));
    if r.out != "in\n" {
        t::error(format!("stdin: {:?}", r.out));
    }
}
