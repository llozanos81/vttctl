//! End-to-end suite: runs the vttctl binary against a throwaway
//! Docker-in-Docker daemon, so the host's containers, volumes and networks
//! are never touched.
//!
//! ```text
//! make e2e                                   # fake releases for every major
//! VTTCTL_E2E_ZIPS=~/foundry-zips make e2e    # real FoundryVTT zips where present
//! make e2e E2E_RUN=TestDistros               # install.sh on every supported distribution
//! make e2e E2E_RUN=TestEndToEnd/admin-web    # one group: each runs after the base install
//! make e2e-bg; make e2e-wait                 # detached from the calling session (detach.sh)
//! ```
//!
//! Environment:
//!
//! ```text
//! VTTCTL_E2E=1            run the suite (set by make; plain `cargo test` skips it)
//! E2E_RUN                 tests to run: regexps per level, e.g. ^TestEndToEnd/^(upgrades|teardown)
//! E2E_TIMEOUT             the whole run's limit (default 45m)
//! VTTCTL_E2E_ZIPS         directory with FoundryVTT[-Node|-Linux]-<version>.zip files
//! VTTCTL_E2E_MAJORS       majors to chain, e.g. "11,12,13" (default: all supported)
//! VTTCTL_E2E_DOCKER_HOST  use this daemon instead of starting Docker-in-Docker
//! VTTCTL_E2E_WORKDIR      work directory (default: a new dir in /var/tmp)
//! VTTCTL_E2E_KEEP=1       keep the daemon and work directory for debugging
//! VTTCTL_E2E_PLAYWRIGHT   directory with node_modules/playwright and browsers/
//!                         (Chromium): also drive /admin in a real browser
//! VTTCTL_E2E_SCREENS      keep the browser's screenshots there (default: work dir)
//! VTTCTL_E2E_DISTROS      images for TestDistros (install.sh + status per distribution)
//! ```
//!
//! Nothing waits without a limit: every command has a deadline (exec.rs)
//! and long ones log "still running" every minute. Ctrl-C or SIGTERM removes
//! this run's Docker-in-Docker daemon and work directory before exiting; a
//! run killed with SIGKILL is cleaned up by the next one.
//!
//! The output follows `go test -v` (`=== RUN`, `--- PASS/FAIL/SKIP`), which
//! `detach.sh status` summarizes.

mod distros;
mod exec;
mod features;
mod harness;
mod http;
mod release;
mod suite;
mod t;
mod traefik;

use std::path::Path;
use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Label on the host's Docker-in-Docker containers: the PID of the test
/// process that owns them.
pub const PID_LABEL: &str = "io.vttctl.e2e.pid";
/// Label with the owner's work directory.
pub const WORK_LABEL: &str = "io.vttctl.e2e.work";
/// Prefix of the work directories.
pub const WORK_DIRS: &str = "/var/tmp/vttctl-e2e-";

fn main() -> ExitCode {
    if std::env::var("VTTCTL_E2E").as_deref() != Ok("1") {
        println!("e2e: skipped (run it with make e2e)");
        return ExitCode::SUCCESS;
    }
    t::install_panic_hook();
    reap(|pid| !alive(pid));
    watch_signals();
    watchdog(parse_duration(&std::env::var("E2E_TIMEOUT").unwrap_or_default()).unwrap_or(Duration::from_secs(45 * 60)));

    let start = Instant::now();
    let tests: [(&str, fn()); 4] = [
        ("TestReapOnlyTouchesLabelledDaemons", reap_self_test),
        ("TestCombinedKillsHungCommands", exec::self_test),
        ("TestDistros", distros::run),
        ("TestEndToEnd", suite::run),
    ];
    let mut ok = true;
    for (name, f) in tests {
        ok &= t::run(name, f);
    }
    let secs = start.elapsed().as_secs_f64();
    if ok {
        println!("PASS\nok  \tvttctl/e2e\t{secs:.3}s");
        ExitCode::SUCCESS
    } else {
        println!("FAIL\nFAIL\tvttctl/e2e\t{secs:.3}s");
        ExitCode::FAILURE
    }
}

/// Removes the labelled e2e daemons whose owner matches, with their work
/// directories. Nothing without the label is touched.
pub fn reap(owned: impl Fn(i32) -> bool) {
    let format = format!("{{{{.ID}}}}\t{{{{.Label \"{PID_LABEL}\"}}}}\t{{{{.Label \"{WORK_LABEL}\"}}}}");
    let mut cmd = Command::new("docker");
    cmd.args(["ps", "-a", "--filter", &format!("label={PID_LABEL}"), "--format", &format]);
    let r = exec::combined(Duration::from_secs(60), false, &mut cmd, None);
    if r.err.is_some() {
        return; // no Docker on this host: nothing to reap
    }
    for line in r.out.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() != 3 {
            continue;
        }
        let Ok(pid) = f[1].parse::<i32>() else { continue };
        if !owned(pid) {
            continue;
        }
        eprintln!("e2e: removing daemon {} left by process {pid}", f[0]);
        let _ =
            exec::combined(Duration::from_secs(60), false, Command::new("docker").args(["rm", "-f", "-v", f[0]]), None);
        let dir = Path::new(f[2]);
        if f[2].starts_with(WORK_DIRS) && !f[2].contains("..") {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// Whether a process exists (EPERM means it does, as another user's).
pub fn alive(pid: i32) -> bool {
    let Some(p) = rustix::process::Pid::from_raw(pid) else { return false };
    match rustix::process::test_kill_process(p) {
        Ok(()) => true,
        Err(e) => e == rustix::io::Errno::PERM,
    }
}

fn reap_self_test() {
    if !alive(std::process::id() as i32) {
        t::fatal("alive(self) = false");
    }
    if alive(1 << 22) {
        // above the kernel's maximum PID
        t::error("alive(nonexistent) = true");
    }
}

/// Ctrl-C, SIGTERM or SIGHUP removes this run's daemons and work
/// directories, then exits.
fn watch_signals() {
    let flag = Arc::new(AtomicBool::new(false));
    for sig in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM, signal_hook::consts::SIGHUP] {
        if let Err(e) = signal_hook::flag::register(sig, Arc::clone(&flag)) {
            eprintln!("e2e: signal {sig}: {e}");
        }
    }
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_millis(200));
            if flag.load(Ordering::SeqCst) {
                eprintln!("e2e: signal: removing this run's Docker-in-Docker daemons and work directories");
                let me = std::process::id() as i32;
                reap(|pid| pid == me);
                std::process::exit(1);
            }
        }
    });
}

/// Ends the run after `limit`, like `go test -timeout`, cleaning up first.
fn watchdog(limit: Duration) {
    std::thread::spawn(move || {
        std::thread::sleep(limit);
        println!("panic: test timed out after {}", t::round(limit));
        let me = std::process::id() as i32;
        reap(|pid| pid == me);
        println!("FAIL\tvttctl/e2e");
        std::process::exit(1);
    });
}

/// "45m", "2h", "90s" or a number of seconds.
pub fn parse_duration(s: &str) -> Option<Duration> {
    let s = s.trim();
    let (n, unit) = match s.char_indices().last()? {
        (i, 'h') => (&s[..i], 3600),
        (i, 'm') => (&s[..i], 60),
        (i, 's') => (&s[..i], 1),
        _ => (s, 1),
    };
    n.parse::<u64>().ok().map(|n| Duration::from_secs(n * unit))
}
