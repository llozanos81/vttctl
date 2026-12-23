//! The development instance (port of `internal/cli/dev.go`).

use anyhow::{Context as _, Result, bail};

use super::app::{App, GROUP_RUN};
use super::cmd::{Args, Command, Flag, Matches};
use super::data::{base_name, or_unknown};
use crate::backup::{self, Manifest};
use crate::config;
use crate::ctx::Ctx;
use crate::docker;
use crate::foundry;

fn dev_help() -> String {
    format!(
        "The development instance is a second FoundryVTT with its own user data
(volume {}), on NGINX_DEV_PORT over plain HTTP. Use it to
try modules, systems, world changes or a new FoundryVTT version without
touching the players' server:

  vttctl dev import             copy production's data into dev
  vttctl dev version 14.360     run dev on another FoundryVTT version
  vttctl dev start              then work at http://<host>:NGINX_DEV_PORT
  vttctl dev diff               what differs from production
  vttctl dev promote            back up production, then copy dev into it

Check FoundryVTT's license terms before running two instances with the
same license key.",
        docker::DEV_VOLUME
    )
}

/// Aligns tab-separated cells like Go's text/tabwriter with minwidth 0,
/// padding 2 and spaces: every cell but the last of a line is padded to
/// its column's widest cell plus 2.
pub fn tabulate(text: &str) -> String {
    let rows: Vec<Vec<&str>> = text.lines().map(|l| l.split('\t').collect()).collect();
    let mut widths: Vec<usize> = Vec::new();
    for r in &rows {
        for (i, c) in r.iter().enumerate().take(r.len().saturating_sub(1)) {
            let n = c.chars().count();
            if widths.len() <= i {
                widths.push(0);
            }
            widths[i] = widths[i].max(n);
        }
    }
    let mut out = String::new();
    for r in rows {
        for (i, c) in r.iter().enumerate() {
            out.push_str(c);
            if i + 1 < r.len() {
                out.push_str(&" ".repeat(widths[i] + 2 - c.chars().count()));
            }
        }
        out.push('\n');
    }
    out
}

fn or_dash(s: &str) -> &str {
    if s.is_empty() { "-" } else { s }
}

/// What `dev import` and `dev promote` copy.
#[derive(Default)]
struct CopyOpts {
    worlds: Vec<String>,
    packages: bool,
    pause: bool,
    no_backup: bool,
    keep_version: bool,
    force: bool,
}

impl CopyOpts {
    fn from(m: &Matches) -> Self {
        CopyOpts {
            worlds: m.strings("world"),
            packages: m.bool("packages"),
            pause: m.bool("pause"),
            no_backup: m.bool("no-backup"),
            keep_version: m.bool("keep-version"),
            force: m.bool("force"),
        }
    }
}

impl App {
    fn running(&self, ctx: &Ctx, project: &str, service: &str) -> String {
        self.docker.container(ctx, project, service).unwrap_or_default()
    }

    fn dev_url(&self) -> String {
        format!("http://{}:{}", self.cfg.fqdn(), self.cfg.nginx_dev_port)
    }

    fn dev_status(&self, ctx: &Ctx) -> Result<()> {
        let state = if self.running(ctx, docker::DEV_PROJECT, docker::APP_SERVICE).is_empty() {
            "stopped".to_string()
        } else {
            format!("running at {}", self.dev_url())
        };
        let mut t = format!("Development:\t{state}\n");
        t.push_str(&format!(
            "Version:\tdev {}, production {}\n",
            or_unknown(self.cfg.dev_version()),
            or_unknown(&self.cfg.default_ver)
        ));
        t.push_str(&format!("Starts with vttctl start:\t{} (DEV_ENABLED)\n", self.cfg.dev_enabled));
        for (name, volume) in [("dev", docker::DEV_VOLUME), ("production", docker::VOLUME)] {
            if !self.docker.volume_exists(ctx, volume) {
                t.push_str(&format!("Data ({name}):\tnone yet\n"));
                continue;
            }
            let c = backup::volumes::volume_contents(ctx, &self.docker, volume)?;
            t.push_str(&format!(
                "Data ({name}):\t{} worlds, {} systems, {} modules\n",
                c.worlds.len(),
                c.systems.len(),
                c.modules.len()
            ));
        }
        self.out(tabulate(&t));
        Ok(())
    }

    fn dev_image(&mut self, ctx: &Ctx) -> Result<()> {
        let v = self.cfg.dev_version().to_string();
        if v.is_empty() {
            bail!("DEFAULT_VER is not set; run `vttctl build` or `vttctl default`");
        }
        self.prepare_version(ctx, &v)
    }

    fn dev_start(&mut self, ctx: &Ctx) -> Result<()> {
        self.dev_image(ctx)?;
        self.ensure_runtime(ctx)?;
        self.docker.ensure_volume(ctx, docker::DEV_VOLUME)?;
        self.docker.compose(ctx, true, &["up", "-d", "--remove-orphans"])?;
        self.log.ok(format!(
            "Development instance (FoundryVTT {}) started: {}",
            self.cfg.dev_version(),
            self.dev_url()
        ));
        Ok(())
    }

    fn dev_stop(&self, ctx: &Ctx) -> Result<()> {
        let id = self.running(ctx, docker::DEV_PROJECT, docker::APP_SERVICE);
        if !id.is_empty()
            && let Err(e) = self.docker.exec_output(ctx, &id, &["pm2", "stop", "all"])
        {
            self.log.debug(format!("pm2 stop: {e:#}"));
        }
        self.docker.compose(ctx, true, &["stop"])?;
        self.log.ok("Development instance stopped.");
        Ok(())
    }

    fn dev_diff(&self, ctx: &Ctx) -> Result<()> {
        let mut c = [backup::volumes::Contents::default(), backup::volumes::Contents::default()];
        for (i, v) in [docker::DEV_VOLUME, docker::VOLUME].into_iter().enumerate() {
            if self.docker.volume_exists(ctx, v) {
                c[i] = backup::volumes::volume_contents(ctx, &self.docker, v)?;
            }
        }
        let changes = backup::volumes::diff(&c[0], &c[1]);
        if changes.is_empty() {
            self.out("Dev and production have the same worlds, systems and modules (contents may still differ).\n");
            return Ok(());
        }
        let mut t = String::from("KIND\tID\tDEV\tPRODUCTION\n");
        for ch in changes {
            t.push_str(&format!("{}\t{}\t{}\t{}\n", ch.kind, ch.id, or_dash(&ch.from), or_dash(&ch.to)));
        }
        self.out(tabulate(&t));
        Ok(())
    }

    /// Fail if the worlds in `volume` cannot run on `version`.
    fn check_volume_worlds(&self, ctx: &Ctx, volume: &str, version: &str) -> Result<()> {
        let worlds = match backup::manifest::volume_worlds(ctx, &self.docker, volume) {
            Ok(w) if !w.is_empty() => w,
            _ => return Ok(()),
        };
        let compat = foundry::load_compat(&self.paths.foundry_json())?;
        let m = Manifest { worlds, ..Manifest::default() };
        foundry::check_restore(&compat, &m.newest(), &m.oldest(), version)?;
        Ok(())
    }

    fn dev_version(&mut self, ctx: &Ctx, version: &str) -> Result<()> {
        if !version.is_empty() {
            if !foundry::valid_version(version) {
                bail!("invalid version {version:?}, expected e.g. 13.351");
            }
            if self.docker.volume_exists(ctx, docker::DEV_VOLUME) {
                self.check_volume_worlds(ctx, docker::DEV_VOLUME, version)
                    .with_context(|| format!("dev's worlds cannot run on FoundryVTT {version}"))?;
            }
            self.prepare_version(ctx, version)?;
        }
        config::set_key(&self.paths.env(), "DEV_VER", version)?;
        self.reload_config()?;
        self.log.ok(format!("The development instance runs FoundryVTT {}.", self.cfg.dev_version()));
        if !self.running(ctx, docker::DEV_PROJECT, docker::WEB_SERVICE).is_empty() {
            return self.dev_start(ctx);
        }
        self.log.info("Start it with `vttctl dev start`.");
        Ok(())
    }

    fn dev_import(&mut self, ctx: &Ctx, o: &CopyOpts) -> Result<()> {
        if !self.docker.volume_exists(ctx, docker::VOLUME) {
            bail!("volume {} does not exist: production has no data yet", docker::VOLUME);
        }
        let (dev, prod) = (self.cfg.dev_version().to_string(), self.cfg.default_ver.clone());
        if foundry::compare(&dev, &prod).is_lt() && !o.force {
            bail!(
                "dev runs FoundryVTT {dev}, older than production's {prod}, and could not read the data: run `vttctl dev version {prod}` first"
            );
        }
        let what = if o.worlds.is_empty() {
            "ALL of dev's user data with production's".to_string()
        } else {
            format!("dev's worlds {} with production's", o.worlds.join(", "))
        };
        self.confirm_or_cancel(&format!("Replace {what}? Production is not changed."))?;
        self.docker.ensure_volume(ctx, docker::DEV_VOLUME)?;
        let dev_app = self.running(ctx, docker::DEV_PROJECT, docker::APP_SERVICE);
        if !dev_app.is_empty() {
            self.docker.compose(ctx, true, &["stop", docker::APP_SERVICE])?;
        }
        let prod_app = self.running(ctx, docker::PROD_PROJECT, docker::APP_SERVICE);
        let paused = !prod_app.is_empty() && o.pause;
        if paused {
            self.log.info("Pausing production during the copy ...");
            self.docker.pause(ctx, &prod_app)?;
        }
        let log = std::sync::Arc::clone(&self.log);
        let logf = |s: &str| log.info(s);
        let opts = backup::volumes::CopyOptions { worlds: o.worlds.clone(), packages: o.packages, log: Some(&logf) };
        let r = backup::volumes::copy_volume(ctx, &self.docker, docker::VOLUME, docker::DEV_VOLUME, &opts);
        let bg = ctx.without_cancel();
        if paused && let Err(e) = self.docker.unpause(&bg, &prod_app) {
            self.log.error(format!("Could not resume production: {e:#} (run `docker unpause {prod_app}`)"));
        }
        if !dev_app.is_empty()
            && let Err(e) = self.docker.compose(&bg, true, &["start", docker::APP_SERVICE])
        {
            self.log.error(format!("Could not start dev again: {e:#}"));
        }
        r?;
        self.log
            .ok(format!("Imported production's data into dev. Start it with `vttctl dev start`: {}", self.dev_url()));
        Ok(())
    }

    fn dev_promote(&mut self, ctx: &Ctx, o: &CopyOpts) -> Result<()> {
        if !self.docker.volume_exists(ctx, docker::DEV_VOLUME) {
            bail!("volume {} does not exist: the development instance has no data", docker::DEV_VOLUME);
        }
        let mut target = self.cfg.default_ver.clone();
        let dev_ver = self.cfg.dev_version().to_string();
        if foundry::compare(&dev_ver, &target).is_gt() && !o.keep_version {
            target = dev_ver;
        }
        let worlds = backup::manifest::volume_worlds(ctx, &self.docker, docker::DEV_VOLUME)?;
        if !worlds.is_empty() {
            let compat = foundry::load_compat(&self.paths.foundry_json())?;
            let m = Manifest { worlds, ..Manifest::default() };
            if let Err(e) = foundry::check_restore(&compat, &m.newest(), &m.oldest(), &target) {
                if !o.force {
                    bail!(
                        "production's FoundryVTT {target} cannot read dev's worlds: {e} (promote without --keep-version, or --force)"
                    );
                }
                self.log.warn(format!("Promoting anyway (--force): {e}"));
            }
        }
        let mut what = "ALL of production's user data with dev's".to_string();
        if !o.worlds.is_empty() {
            what = format!("production's worlds {} with dev's", o.worlds.join(", "));
            if o.packages {
                what.push_str(", and overwrite its systems and modules with dev's");
            }
        }
        if target != self.cfg.default_ver {
            what.push_str(&format!(", and upgrade production to FoundryVTT {target}"));
        }
        self.confirm_or_cancel(&format!("Replace {what}? Players are disconnected for a moment."))?;
        let mut safety = String::new();
        if !o.no_backup && self.docker.volume_exists(ctx, docker::VOLUME) {
            self.log.info("Backing up production first ...");
            let f = self.backup(ctx, false, ".before-promote").context("backup before promote")?;
            safety = base_name(&f.path);
        }
        self.docker.ensure_volume(ctx, docker::VOLUME)?;
        let dev_app = self.running(ctx, docker::DEV_PROJECT, docker::APP_SERVICE);
        if !dev_app.is_empty() {
            self.docker.compose(ctx, true, &["stop", docker::APP_SERVICE])?;
        }
        let mut prod_app = self.running(ctx, docker::PROD_PROJECT, docker::APP_SERVICE);
        if !prod_app.is_empty() {
            self.log.info("Stopping production during the copy ...");
            if let Err(e) = self.docker.exec_output(ctx, &prod_app, &["pm2", "stop", "all"]) {
                self.log.debug(format!("pm2 stop: {e:#}"));
            }
            self.docker.compose(ctx, false, &["stop", docker::APP_SERVICE])?;
        }
        let log = std::sync::Arc::clone(&self.log);
        let logf = |s: &str| log.info(s);
        let opts = backup::volumes::CopyOptions { worlds: o.worlds.clone(), packages: o.packages, log: Some(&logf) };
        let mut r = backup::volumes::copy_volume(ctx, &self.docker, docker::DEV_VOLUME, docker::VOLUME, &opts);
        let bg = ctx.without_cancel();
        if r.is_ok() && target != self.cfg.default_ver {
            r = config::set_key(&self.paths.env(), "DEFAULT_VER", &target).and_then(|_| self.reload_config());
            if r.is_ok() {
                self.log.info(format!("Production now runs FoundryVTT {target}."));
                r = self.start(&bg);
                prod_app.clear();
            }
        }
        if !prod_app.is_empty()
            && let Err(e) = self.docker.compose(&bg, false, &["start", docker::APP_SERVICE])
        {
            self.log.error(format!("Could not start production again: {e:#}"));
        }
        if !dev_app.is_empty()
            && let Err(e) = self.docker.compose(&bg, true, &["start", docker::APP_SERVICE])
        {
            self.log.error(format!("Could not start dev again: {e:#}"));
        }
        if let Err(e) = r {
            if !safety.is_empty() {
                self.log.error(format!(
                    "Promotion failed. Production's previous data is in {safety}: `vttctl restore {safety}` puts it back."
                ));
            }
            return Err(e);
        }
        let mut msg = "Promoted dev to production.".to_string();
        if !safety.is_empty() {
            msg.push_str(&format!(" To undo it: vttctl restore {safety}"));
        }
        self.log.ok(msg);
        Ok(())
    }
}

fn status(a: &mut App, ctx: &Ctx, _: &Matches) -> Result<()> {
    a.dev_status(ctx)
}

fn start(a: &mut App, ctx: &Ctx, _: &Matches) -> Result<()> {
    a.dev_start(ctx)
}

fn stop(a: &mut App, ctx: &Ctx, _: &Matches) -> Result<()> {
    a.dev_stop(ctx)
}

fn diff(a: &mut App, ctx: &Ctx, _: &Matches) -> Result<()> {
    a.dev_diff(ctx)
}

fn version(a: &mut App, ctx: &Ctx, m: &Matches) -> Result<()> {
    if m.bool("reset") == (m.args.len() == 1) {
        bail!("give a version, or --reset");
    }
    let v = m.arg0().to_string();
    a.dev_version(ctx, &v)
}

fn import(a: &mut App, ctx: &Ctx, m: &Matches) -> Result<()> {
    a.dev_import(ctx, &CopyOpts::from(m))
}

fn promote(a: &mut App, ctx: &Ctx, m: &Matches) -> Result<()> {
    a.dev_promote(ctx, &CopyOpts::from(m))
}

fn copy_flags(c: Command<App>) -> Command<App> {
    c.flag(Flag::array("world", "copy only this world (repeat for several); default: all user data"))
        .flag(Flag::bool("packages", "with --world, also copy every system and module"))
}

/// `vttctl dev`.
pub fn dev_cmd() -> Command<App> {
    Command::new("dev", "Development instance: status, import from production, promote to production")
        .group(GROUP_RUN)
        .long(format!("Show the development instance.\n\n{}", dev_help()))
        .env()
        .run(status)
        .subs([
            Command::new("start", "Start the development instance").env().run(start),
            Command::new("stop", "Stop the development instance").env().run(stop),
            Command::new("diff", "Show the worlds, systems and modules that differ between dev and production")
                .env()
                .run(diff),
            Command::new("version [version]", "Run the development instance on another FoundryVTT version (DEV_VER)")
                .long(
                    "Set DEV_VER, build its image if needed and restart dev on it. Use it to
try a FoundryVTT upgrade on a copy of the worlds first; `vttctl dev promote`
then moves the data and the version to production. --reset runs dev on
DEFAULT_VER again.",
                )
                .args(Args::Max(1))
                .env()
                .flag(Flag::bool("reset", "run dev on DEFAULT_VER"))
                .run(version),
            copy_flags(
                Command::new("import", "Copy production's user data (or some worlds) into the development instance")
                    .long(
                        "Copy production's user data into dev, replacing dev's (or, with --world,
only those worlds). Production keeps running; --pause freezes it for the
few seconds of the copy so the worlds' databases are copied consistently.",
                    )
                    .env()
                    .run(import),
            )
            .flag(Flag::bool("pause", "pause production during the copy")),
            copy_flags(
                Command::new("promote", "Back up production, then replace its user data (or some worlds) with dev's")
                    .long(
                        "Move the development instance's data to production:

 1. back up production (`vttctl restore` of that backup undoes the promotion);
 2. stop dev and production, so both are consistent;
 3. copy dev's user data over production's (with --world, only those
    worlds, and with --packages also every system and module);
 4. if dev runs a newer FoundryVTT (DEV_VER), make it production's
    DEFAULT_VER too, unless --keep-version;
 5. start production (and dev) again.",
                    )
                    .env()
                    .run(promote),
            )
            .flag(Flag::bool("no-backup", "do not back up production first (no way back)"))
            .flag(Flag::bool("keep-version", "keep production's FoundryVTT version even if dev runs a newer one"))
            .flag(Flag::bool("force", "skip the version compatibility check")),
        ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabulate_like_tabwriter() {
        assert_eq!(tabulate("KIND\tID\tDEV\nworld\tw\t1.0\n"), "KIND   ID  DEV\nworld  w   1.0\n");
    }
}
