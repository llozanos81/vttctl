//! A small test runner with `go test -v` output: nested tests, errors that
//! let a test go on, fatal errors and skips that end it.

use std::panic::{self, AssertUnwindSafe};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static FAILED: AtomicBool = AtomicBool::new(false);
static NAMES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Ends a test as failed (payload of the panic).
struct Fatal(String);
/// Ends a test as skipped.
struct Skip;

/// Prints fatal messages without the panic boilerplate; real panics keep
/// their location.
pub fn install_panic_hook() {
    let default = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        let p = info.payload();
        if p.is::<Skip>() {
            return;
        }
        if let Some(Fatal(msg)) = p.downcast_ref::<Fatal>() {
            println!("{}", indent(msg));
            return;
        }
        default(info);
    }));
}

fn indent(msg: &str) -> String {
    let depth = NAMES.lock().map(|n| n.len()).unwrap_or(1);
    let pad = "    ".repeat(depth.max(1));
    msg.lines().map(|l| format!("{pad}{l}")).collect::<Vec<_>>().join("\n")
}

/// Runs `f` as the test `name` (a subtest when called inside another) if
/// E2E_RUN selects it; returns false when it failed.
pub fn run(name: &str, f: impl FnOnce()) -> bool {
    let depth = NAMES.lock().map(|n| n.len()).unwrap_or(0);
    if !selected_at(depth, name) {
        return true;
    }
    let full = {
        let mut n = NAMES.lock().unwrap_or_else(|e| e.into_inner());
        n.push(name.to_string());
        n.join("/")
    };
    println!("=== RUN   {full}");
    let parent = FAILED.swap(false, Ordering::SeqCst);
    let start = Instant::now();
    let r = panic::catch_unwind(AssertUnwindSafe(f));
    let (status, ok) = match r {
        Ok(()) if !FAILED.load(Ordering::SeqCst) => ("PASS", true),
        Ok(()) => ("FAIL", false),
        Err(p) if p.is::<Skip>() && !FAILED.load(Ordering::SeqCst) => ("SKIP", true),
        Err(_) => ("FAIL", false),
    };
    println!("{}--- {status}: {full} ({:.2}s)", "    ".repeat(depth), start.elapsed().as_secs_f64());
    NAMES.lock().unwrap_or_else(|e| e.into_inner()).pop();
    FAILED.store(parent || !ok, Ordering::SeqCst);
    ok
}

/// Whether E2E_RUN selects the test `name` at nesting `depth` (0 for
/// TestEndToEnd, 1 for its groups...). An empty pattern selects all.
pub fn selected_at(depth: usize, name: &str) -> bool {
    let pattern = std::env::var("E2E_RUN").unwrap_or_default();
    if pattern.is_empty() {
        return true;
    }
    let parts: Vec<&str> = pattern.split('/').collect();
    let Some(p) = parts.get(depth).filter(|p| !p.is_empty()) else { return true };
    match regex::Regex::new(p) {
        Ok(re) => re.is_match(name),
        Err(e) => fatal(format!("E2E_RUN {pattern:?}: {e}")),
    }
}

/// Whether E2E_RUN selects the group `name` of the current test.
pub fn selected(name: &str) -> bool {
    let depth = NAMES.lock().map(|n| n.len()).unwrap_or(1);
    selected_at(depth, name)
}

/// Logs a line under the current test.
pub fn log(msg: impl AsRef<str>) {
    let now = jiff::Zoned::now().strftime("%H:%M:%S").to_string();
    println!("{}", indent(&format!("[{now}] {}", msg.as_ref())));
}

/// Marks the current test failed and goes on.
pub fn error(msg: impl AsRef<str>) {
    println!("{}", indent(msg.as_ref()));
    FAILED.store(true, Ordering::SeqCst);
}

/// Whether the current test has failed so far.
pub fn failed() -> bool {
    FAILED.load(Ordering::SeqCst)
}

/// Fails and ends the current test.
pub fn fatal(msg: impl Into<String>) -> ! {
    FAILED.store(true, Ordering::SeqCst);
    panic::panic_any(Fatal(msg.into()))
}

/// Skips the rest of the current test.
pub fn skip(msg: impl AsRef<str>) -> ! {
    println!("{}", indent(msg.as_ref()));
    panic::panic_any(Skip)
}

/// A duration like Go's: 1h2m3s, 45m0s, 1m0s.
pub fn round(d: Duration) -> String {
    let s = d.as_secs();
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h}h{m}m{s}s")
    } else if m > 0 {
        format!("{m}m{s}s")
    } else {
        format!("{s}s")
    }
}
