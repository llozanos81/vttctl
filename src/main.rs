//! vttctl installs and operates FoundryVTT with Docker.

use std::process::ExitCode;

use vttctl::cli::{self, App};
use vttctl::ctx::{Ctx, Done};
use vttctl::prompt;

/// Set at build time (`VTTCTL_VERSION=v1.2.3 cargo build`, see the Makefile).
const VERSION: &str = match option_env!("VTTCTL_VERSION") {
    Some(v) => v,
    None => "dev",
};

fn main() -> ExitCode {
    let ctx = Ctx::background();
    // Ctrl-C, SIGTERM and SIGHUP cancel the command: running programs are
    // interrupted, partial files removed, and FoundryVTT started again
    // where a command stopped it.
    for sig in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM, signal_hook::consts::SIGHUP] {
        let _ = signal_hook::flag::register(sig, ctx.cancel_flag());
    }
    let mut app = App::new(VERSION);
    let r = cli::execute(&mut app, &ctx);
    app.close();
    let Err(err) = r else { return ExitCode::SUCCESS };
    if prompt::is_cancelled(&err) {
        app.err("Cancelled.\n");
    } else if err.chain().any(|e| matches!(e.downcast_ref::<Done>(), Some(Done::Cancelled))) {
        app.err("Interrupted.\n");
    } else if app.set_up {
        app.log.error(format!("{err:#}"));
    } else {
        app.err(format!("Error: {err:#}\n"));
    }
    ExitCode::FAILURE
}
