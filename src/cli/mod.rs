//! The vttctl commands (port of `internal/cli`). Commands only parse flags,
//! call the other modules and print; the logic lives in those modules.
//!
//! The command-line framework ([`cmd`]) reproduces cobra and pflag, which
//! the Go version used, so the help screens, `docs/commands.md` and error
//! messages stay the same.

pub mod admin;
pub mod app;
pub mod cloudflare;
pub mod cmd;
pub mod data;
pub mod dev;
pub mod info;
pub mod release;
pub mod run;
pub mod selfupdate;
pub mod serve;
pub mod setup;
pub mod system;
pub mod traefik;

#[cfg(test)]
mod tests;

use anyhow::Result;

pub use app::App;
use app::{GROUP_DATA, GROUP_INFO, GROUP_RELEASE, GROUP_RUN, GROUP_SETUP};
use cmd::{Command, Flag, Parsed};

use crate::ctx::Ctx;

/// The command tree.
pub fn root(version: &str) -> Command<App> {
    let mut root = Command::new("vttctl", "Install and operate FoundryVTT with Docker").long(
        "vttctl downloads FoundryVTT releases, builds version-specific Docker
images, runs them behind nginx with Docker Compose, and backs up and restores
user data.

All files live in ~/.vttctl (override with --home or VTTCTL_HOME).",
    );
    root.version = Some(version.to_string());
    root.persistent = vec![
        Flag::string("home", "", "vttctl home directory (default ~/.vttctl, or $VTTCTL_HOME)"),
        Flag::bool("yes", "answer yes to confirmations (for scripts)").short('y'),
        Flag::bool("debug", "print debug messages"),
    ];
    root.groups = vec![
        (GROUP_SETUP, "Setup:"),
        (GROUP_RELEASE, "Releases and images:"),
        (GROUP_RUN, "Running FoundryVTT:"),
        (GROUP_DATA, "Backups and data:"),
        (GROUP_INFO, "Information:"),
    ];
    let mut subs = Vec::new();
    subs.extend(setup::commands());
    subs.extend(run::commands());
    subs.extend([
        selfupdate::self_update_cmd(),
        traefik::traefik_cmd(),
        cloudflare::cloudflare_cmd(),
        admin::config_cmd(),
        admin::admin_cmd(),
        dev::dev_cmd(),
    ]);
    subs.extend(release::commands());
    subs.extend(data::commands());
    subs.extend(serve::commands());
    subs.extend(info::commands());
    subs.extend(system::commands());
    root.subs(subs)
}

/// Parse `app.args` and run the command. Text such as help is printed on
/// standard output.
pub fn execute(app: &mut App, ctx: &Ctx) -> Result<()> {
    let root = root(&app.version);
    let (path, m) = match cmd::parse(&root, &app.args)? {
        Parsed::Print(text) => {
            app.out(text);
            return Ok(());
        }
        Parsed::Run(path, m) => (path, m),
    };
    app.home_flag = m.str("home");
    app.yes = m.bool("yes");
    app.debug = m.bool("debug");
    app.setup(&m.path, m.needs_env)?;
    let c = cmd::command_at(&root, &path);
    match c.run {
        Some(run) => run(app, ctx, &m),
        None => Ok(()),
    }
}
