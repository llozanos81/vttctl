//! vttctl's human-readable log lines (port of `internal/logx`):
//!
//! ```text
//! [2026-01-02 03:04:05] [INFO] * message
//! ```
//!
//! Colors are used only when the output is a terminal. Every line can also
//! go, uncolored and tagged with the command, to a shared log file.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const RESET: &str = "\x1b[0m";
const CYAN: &str = "\x1b[36m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const RED: &str = "\x1b[31m";

/// Size at which a log file is rotated to `<path>.1`.
pub const MAX_FILE_SIZE: u64 = 10 << 20;

/// Returns the timestamp printed on each line.
pub type Clock = Box<dyn Fn() -> String + Send + Sync>;

/// The local time as `YYYY-MM-DD HH:MM:SS`.
pub fn local_now() -> String {
    jiff::Zoned::now().strftime("%Y-%m-%d %H:%M:%S").to_string()
}

struct Sinks {
    out: Box<dyn Write + Send>,
    file: Option<Box<dyn Write + Send>>,
}

/// Writes leveled log lines.
pub struct Logger {
    sinks: Mutex<Sinks>,
    tag: String,
    color: bool,
    debug: bool,
    now: Clock,
}

impl Logger {
    /// A Logger writing to `out`.
    pub fn new(out: impl Write + Send + 'static, color: bool, debug: bool) -> Self {
        Logger {
            sinks: Mutex::new(Sinks {
                out: Box::new(out),
                file: None,
            }),
            tag: String::new(),
            color,
            debug,
            now: Box::new(local_now),
        }
    }

    /// Also write every line, without colors, to `file`, tagged with the
    /// command that wrote it (several vttctl processes share the file).
    pub fn with_file(mut self, file: impl Write + Send + 'static, tag: &str) -> Self {
        self.sinks.get_mut().unwrap_or_else(|e| e.into_inner()).file = Some(Box::new(file));
        self.tag = tag.to_string();
        self
    }

    /// Replace the clock (tests).
    pub fn with_clock(mut self, now: Clock) -> Self {
        self.now = now;
        self
    }

    fn paint(&self, color: &str, s: &str) -> String {
        if self.color {
            format!("{color}{s}{RESET}")
        } else {
            s.to_string()
        }
    }

    fn line(&self, level: &str, color: &str, ok: bool, msg: &str) {
        let ts = (self.now)();
        let suffix = if ok {
            format!(" [{}]", self.paint(GREEN, "OK"))
        } else {
            String::new()
        };
        let mut sinks = self.sinks.lock().unwrap_or_else(|e| e.into_inner());
        // A log line never fails a command.
        let _ = writeln!(
            sinks.out,
            "[{ts}] [{level}] {} {msg}{suffix}",
            self.paint(color, "*")
        );
        if let Some(f) = sinks.file.as_mut() {
            let plain = if ok { " [OK]" } else { "" };
            let _ = writeln!(f, "[{ts}] [{level}] [{}] * {msg}{plain}", self.tag);
        }
    }

    /// Log only when debug output is enabled.
    pub fn debug(&self, msg: impl AsRef<str>) {
        if self.debug {
            self.line("DEBUG", CYAN, false, msg.as_ref());
        }
    }

    /// An informational message.
    pub fn info(&self, msg: impl AsRef<str>) {
        self.line("INFO", GREEN, false, msg.as_ref());
    }

    /// A warning.
    pub fn warn(&self, msg: impl AsRef<str>) {
        self.line("WARN", YELLOW, false, msg.as_ref());
    }

    /// An error.
    pub fn error(&self, msg: impl AsRef<str>) {
        self.line("ERROR", RED, false, msg.as_ref());
    }

    /// A successful step, ending the line with `[OK]`.
    pub fn ok(&self, msg: impl AsRef<str>) {
        self.line("INFO", GREEN, true, msg.as_ref());
    }
}

/// An append-only log file under the vttctl home. It is opened on the first
/// write, so commands that log nothing create nothing; it only writes once
/// the home exists; and it never fails a command: when the file cannot be
/// written (a read-only container, a full disk) the line still reaches the
/// terminal.
pub struct LogFile {
    path: PathBuf,
    f: Option<File>,
    failed: bool,
}

impl LogFile {
    /// A LogFile writing to `path`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        LogFile {
            path: path.into(),
            f: None,
            failed: false,
        }
    }

    fn open(&mut self) -> io::Result<File> {
        // Create logs/, but never the vttctl home itself: a command run
        // before `vttctl validate` must not leave an empty install behind.
        let dir = self.path.parent().unwrap_or(Path::new("."));
        fs::metadata(dir.parent().unwrap_or(Path::new(".")))?;
        match fs::create_dir(dir) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        if fs::metadata(&self.path).is_ok_and(|m| m.len() > MAX_FILE_SIZE) {
            // Several vttctl processes may race here; losing one rotation
            // is harmless.
            let mut rotated = self.path.clone().into_os_string();
            rotated.push(".1");
            let _ = fs::rename(&self.path, rotated);
        }
        OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o640)
            .open(&self.path)
    }
}

impl Write for LogFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.failed {
            return Ok(buf.len());
        }
        if self.f.is_none() {
            match self.open() {
                Ok(f) => self.f = Some(f),
                Err(_) => {
                    self.failed = true;
                    return Ok(buf.len());
                }
            }
        }
        if let Some(f) = self.f.as_mut()
            && f.write_all(buf).is_err()
        {
            self.failed = true;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// A cloneable in-memory writer.
    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);
    impl Write for Buf {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl Buf {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    fn fixed() -> Clock {
        Box::new(|| "2026-01-02 03:04:05".to_string())
    }

    fn tempdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("vttctl-rs-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn lines() {
        let b = Buf::default();
        let l = Logger::new(b.clone(), false, false).with_clock(fixed());
        l.debug("hidden");
        l.info(format!("hello {}", 1));
        l.warn("careful");
        l.error("broken");
        l.ok("done");
        assert_eq!(
            b.text(),
            "[2026-01-02 03:04:05] [INFO] * hello 1\n\
             [2026-01-02 03:04:05] [WARN] * careful\n\
             [2026-01-02 03:04:05] [ERROR] * broken\n\
             [2026-01-02 03:04:05] [INFO] * done [OK]\n"
        );
    }

    #[test]
    fn debug_and_color() {
        let b = Buf::default();
        let l = Logger::new(b.clone(), true, true);
        l.debug("shown");
        assert!(
            b.text().contains(&format!("[DEBUG] {CYAN}*{RESET} shown")),
            "{}",
            b.text()
        );
    }

    #[test]
    fn file_gets_plain_tagged_lines() {
        let dir = tempdir("logfile");
        let path = dir.join("logs").join("vttctl.log");
        let term = Buf::default();
        let l = Logger::new(term.clone(), true, false)
            .with_file(LogFile::new(&path), "backup")
            .with_clock(fixed());
        assert!(!path.exists(), "file created before the first line");
        l.ok("Backup done");
        l.error("oops");
        drop(l);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "[2026-01-02 03:04:05] [INFO] [backup] * Backup done [OK]\n\
             [2026-01-02 03:04:05] [ERROR] [backup] * oops\n"
        );
        assert!(
            term.text().contains("\x1b["),
            "the terminal lost its colors"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn file_rotates_and_never_fails() {
        let dir = tempdir("rotate");
        let path = dir.join("vttctl.log");
        fs::write(&path, vec![b'x'; MAX_FILE_SIZE as usize + 1]).unwrap();
        let mut f = LogFile::new(&path);
        f.write_all(b"new\n").unwrap();
        drop(f);
        assert_eq!(fs::read_to_string(&path).unwrap(), "new\n");
        assert_eq!(
            fs::metadata(dir.join("vttctl.log.1")).unwrap().len(),
            MAX_FILE_SIZE + 1
        );

        // No home yet: nothing is created.
        LogFile::new(dir.join("home/logs/vttctl.log"))
            .write_all(b"x\n")
            .unwrap();
        assert!(!dir.join("home").exists(), "the log created the home");

        // A path that cannot be created is ignored.
        let mut bad = LogFile::new(path.join("not-a-dir/x.log"));
        assert_eq!(bad.write(b"line\n").unwrap(), 5);
        fs::remove_dir_all(dir).unwrap();
    }
}
