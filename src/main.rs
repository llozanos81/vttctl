//! Entry point of the Rust port. It only reports its version until the
//! command tree is ported (docs/rust-migration-plan.md).

use std::process::ExitCode;

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        Some("version") | Some("--version") => {
            println!(
                "vttctl {} (rust port, {}/{})",
                env!("CARGO_PKG_VERSION"),
                std::env::consts::OS,
                std::env::consts::ARCH
            );
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("vttctl (rust port): commands are not ported yet; use the Go binary");
            ExitCode::FAILURE
        }
    }
}
