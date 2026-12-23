//! Deadlines and cancellation for blocking work (the role of Go's
//! `context.Context` in the Go implementation).
//!
//! A [`Ctx`] is cheap to clone. Children made with [`Ctx::with_timeout`]
//! share their parent's cancellation and keep the earlier deadline.
//! Processes run through `execx` are interrupted when their `Ctx` ends.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Why a [`Ctx`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Done {
    /// [`Ctx::cancel`] was called, e.g. on Ctrl-C.
    Cancelled,
    /// The deadline passed.
    DeadlineExceeded,
}

impl fmt::Display for Done {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Done::Cancelled => "context canceled",
            Done::DeadlineExceeded => "context deadline exceeded",
        })
    }
}

impl std::error::Error for Done {}

/// A deadline plus a cancellation flag shared with every clone.
#[derive(Clone, Debug, Default)]
pub struct Ctx {
    cancelled: Arc<AtomicBool>,
    deadline: Option<Instant>,
}

impl Ctx {
    /// A context that never ends unless cancelled.
    pub fn background() -> Self {
        Ctx::default()
    }

    /// A child that also ends after `d` (or at the parent's deadline, if
    /// earlier).
    pub fn with_timeout(&self, d: Duration) -> Self {
        let at = Instant::now() + d;
        Ctx { cancelled: Arc::clone(&self.cancelled), deadline: Some(self.deadline.map_or(at, |p| p.min(at))) }
    }

    /// A child with its own cancellation flag but the same deadline: the
    /// parent's cancellation no longer reaches it (Go's
    /// `context.WithoutCancel`, used for clean shutdowns).
    pub fn without_cancel(&self) -> Self {
        Ctx { cancelled: Arc::new(AtomicBool::new(false)), deadline: self.deadline }
    }

    /// End this context and every clone that shares its flag.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    /// The shared cancellation flag, for a signal handler that cancels
    /// this context (and every clone) by setting it.
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancelled)
    }

    /// Why the context ended, if it has.
    pub fn done(&self) -> Option<Done> {
        if self.cancelled.load(Ordering::SeqCst) {
            Some(Done::Cancelled)
        } else if self.deadline.is_some_and(|d| Instant::now() >= d) {
            Some(Done::DeadlineExceeded)
        } else {
            None
        }
    }

    /// `Err` once the context has ended.
    pub fn check(&self) -> Result<(), Done> {
        self.done().map_or(Ok(()), Err)
    }

    /// Time left before the deadline, if there is one.
    pub fn remaining(&self) -> Option<Duration> {
        self.deadline.map(|d| d.saturating_duration_since(Instant::now()))
    }

    /// Sleep for `d`, waking early when the context ends. Returns the
    /// reason it ended, if it did.
    pub fn sleep(&self, d: Duration) -> Result<(), Done> {
        let end = Instant::now() + d;
        loop {
            self.check()?;
            let now = Instant::now();
            if now >= end {
                return Ok(());
            }
            let step = (end - now).min(Duration::from_millis(50));
            std::thread::sleep(self.remaining().map_or(step, |r| step.min(r.max(Duration::from_millis(1)))));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeouts_and_cancellation() {
        let root = Ctx::background();
        assert_eq!(root.done(), None);
        assert_eq!(root.remaining(), None);
        let short = root.with_timeout(Duration::from_millis(30));
        let long = short.with_timeout(Duration::from_secs(60));
        assert!(long.remaining().unwrap() <= Duration::from_millis(30), "a child keeps the earlier deadline");
        assert_eq!(short.sleep(Duration::from_secs(5)), Err(Done::DeadlineExceeded));
        assert_eq!(long.done(), Some(Done::DeadlineExceeded));

        let shut = root.without_cancel();
        root.cancel();
        assert_eq!(root.check(), Err(Done::Cancelled));
        assert_eq!(root.with_timeout(Duration::from_secs(1)).done(), Some(Done::Cancelled));
        assert_eq!(shut.done(), None, "without_cancel is not cancelled with its parent");
        assert_eq!(Done::Cancelled.to_string(), "context canceled");
    }
}
