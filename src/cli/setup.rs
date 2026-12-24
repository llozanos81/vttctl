//! validate, wizard, migrate, default and upgrade (port of
//! `internal/cli/setup.go`).

use anyhow::{Context as _, Result, bail};

use super::app::{App, GROUP_SETUP};
use super::cmd::{Args, Command, Flag, Matches};
use super::traefik::TraefikOpts;
use crate::config::{self, Config};
use crate::ctx::Ctx;
use crate::foundry;
use crate::home;
use crate::sysinfo;

fn validate(a: &mut App, ctx: &Ctx, _: &Matches) -> Result<()> {
    a.log.info(format!("vttctl home: {}", a.paths.home.display()));
    home::ensure_dirs(&a.paths)?;
    home::sync_assets(&a.paths)?;
    let fresh = a.env_missing();
    if fresh {
        if a.prompt.interactive && !a.yes {
            a.run_wizard()?;
        } else {
            config::save(&a.paths.env(), &Config::defaults(), "vttctl configuration (defaults). Review and edit.")?;
            a.log.warn(format!("Created {} with defaults; review it or run `vttctl wizard`.", a.paths.env().display()));
        }
    }
    a.reload_config()?;
    a.log.ok(format!("Configuration {} is valid.", a.paths.env().display()));

    let mut problems = Vec::new();
    if a.runner.look_path("docker").is_err() {
        problems.push("docker is not installed: https://docs.docker.com/engine/install/");
    } else {
        match a.docker.server_version(ctx) {
            Err(_) => problems.push(
                "cannot reach the Docker daemon; start it or add your user to the docker group (sudo usermod -aG docker $USER, then log in again)",
            ),
            Ok(v) => {
                a.log.ok(format!("Docker Engine {v}."));
                match a.docker.compose_version(ctx) {
                    Err(_) => problems.push("the Docker Compose v2 plugin is missing: install docker-compose-plugin"),
                    Ok(cv) => a.log.ok(format!("Docker Compose {cv}.")),
                }
            }
        }
    }
    if !problems.is_empty() {
        for p in problems {
            a.log.error(p);
        }
        bail!("host is not ready");
    }
    a.ensure_runtime(ctx)?;
    let info = sysinfo::collect(ctx, "");
    if info.support == sysinfo::SUPPORTED {
        a.log.ok(format!("{} {} on {} is supported.", info.os.name, info.os.version_id, info.arch));
    } else {
        a.log.warn(format!("{} {} on {} is {}.", info.os.name, info.os.version_id, info.arch, info.support));
    }
    if fresh && a.prompt.interactive && !a.yes {
        // HTTPS: use the host's Traefik, or offer to run one.
        if let Err(e) = a.traefik_setup(ctx, TraefikOpts { no_restart: true, ..TraefikOpts::default() }) {
            a.log.warn(format!("Traefik setup: {e:#}. Run `vttctl traefik setup` later."));
        }
    } else if !a.cfg.ssl_enabled {
        a.log.info("For HTTPS, run `vttctl traefik setup`.");
    }
    if a.cfg.default_ver.is_empty() {
        a.log.info("Next: copy a Linux/Node.js timed URL from foundryvtt.com and run `vttctl download \"<url>\"`.");
    }
    a.log.ok("Validation complete.");
    Ok(())
}

fn wizard(a: &mut App, _: &Ctx, _: &Matches) -> Result<()> {
    home::ensure_dirs(&a.paths)?;
    a.run_wizard()
}

impl App {
    fn ask_int(&mut self, q: &str, cur: i64, lo: i64, hi: i64) -> Result<i64> {
        loop {
            let s = self.prompt.ask(q, &cur.to_string())?;
            match s.parse::<i64>() {
                Ok(n) if (lo..=hi).contains(&n) => return Ok(n),
                _ => self.err(format!("Enter a number between {lo} and {hi}.\n")),
            }
        }
    }

    fn ask_bool(&mut self, q: &str, cur: bool) -> Result<bool> {
        loop {
            let s = self.prompt.ask(&format!("{q} (true/false)"), &cur.to_string())?;
            match s.to_lowercase().as_str() {
                "1" | "t" | "true" => return Ok(true),
                "0" | "f" | "false" => return Ok(false),
                _ => self.err("Enter true or false.\n"),
            }
        }
    }

    fn run_wizard(&mut self) -> Result<()> {
        if !self.prompt.interactive {
            bail!("the wizard needs a terminal; edit .env directly instead");
        }
        let mut c = self.cfg.clone(); // defaults or current values
        self.err("vttctl configuration wizard. Press Enter to keep the value in brackets.\n\n");
        c.nginx_prod_port = self.ask_int("Nginx production port", c.nginx_prod_port, 1, 65535)?;
        c.public_prod_port = self.ask_int("Public port players connect to", c.public_prod_port, 1, 65535)?;
        c.ssl_enabled = self.ask_bool("Served over HTTPS by a proxy", c.ssl_enabled)?;
        c.hostname = self.prompt.ask("Host name (FQDN prefix)", &c.hostname)?;
        c.domain = self.prompt.ask("Domain", &c.domain)?;
        c.timezone = self.prompt.ask("Time zone", &c.timezone)?;
        c.foundry_uid = self.ask_int("FoundryVTT user ID", c.foundry_uid, 1000, 65535)?;
        c.foundry_gid = self.ask_int("FoundryVTT group ID", c.foundry_gid, 1000, 65535)?;
        c.dev_enabled = self.ask_bool("Also run the development instance", c.dev_enabled)?;
        if c.dev_enabled {
            c.nginx_dev_port = self.ask_int("Nginx development port", c.nginx_dev_port, 1, 65535)?;
        }
        c.validate()?;
        let mut s = String::from("\nSummary:\n");
        for (k, v) in c.values() {
            s.push_str(&format!("  {k}={v}\n"));
        }
        self.err(s);
        if !self.prompt.confirm("Save this configuration?")? {
            self.log.warn("Configuration not saved.");
            return Ok(());
        }
        let when = self.now().to_zoned(self.tz.clone()).strftime("%Y-%m-%d %H:%M:%S").to_string();
        config::save(&self.paths.env(), &c, &format!("vttctl configuration generated by the wizard on {when}"))?;
        self.log.ok(format!("Saved {}.", self.paths.env().display()));
        self.reload_config()
    }
}

fn migrate(a: &mut App, _: &Ctx, m: &Matches) -> Result<()> {
    let from = m.str("from");
    if from.is_empty() {
        bail!("--from is required");
    }
    home::ensure_dirs(&a.paths)?;
    a.confirm_or_cancel(&format!("Move vttctl data from {from} to {}?", a.paths.home.display()))?;
    let log = std::sync::Arc::clone(&a.log);
    let logf = move |s: &str| log.info(s);
    home::Migration { from: from.into(), to: a.paths.clone(), log: Some(&logf) }.run()?;
    home::sync_assets(&a.paths)?;
    a.reload_config().context("migrated, but .env needs attention")?;
    a.log.ok("Migration complete. Run `vttctl validate`, then `vttctl restart`.");
    Ok(())
}

fn default(a: &mut App, _: &Ctx, m: &Matches) -> Result<()> {
    let versions = foundry::extracted_versions(&a.paths.foundry())?;
    let v = a.choose_version(m.arg0(), &versions, "set as default")?;
    config::set_key(&a.paths.env(), "DEFAULT_VER", &v)?;
    a.log.ok(format!("Default version set to {v}. Run `vttctl restart` to apply it."));
    Ok(())
}

fn upgrade(a: &mut App, ctx: &Ctx, m: &Matches) -> Result<()> {
    let target = m.arg0().to_string();
    if !foundry::valid_version(&target) {
        bail!("invalid version {target:?}, expected e.g. 13.346");
    }
    let cur = a.cfg.default_ver.clone();
    if !cur.is_empty() && foundry::compare(&target, &cur).is_le() {
        bail!("{target} is not newer than the current default {cur}; use `vttctl default` to switch versions");
    }
    if let Err(e) = a.check_upgrade(ctx, &target) {
        if !m.bool("force") {
            bail!("cannot upgrade to {target}: {e:#} (--force upgrades anyway)");
        }
        a.log.warn(format!("Upgrading anyway (--force): {e:#}"));
    }
    if !a.paths.version_dir(&target).exists() {
        if foundry::find_zip(&a.paths.downloads(), &target).is_err() {
            bail!("FoundryVTT {target} is not downloaded; run `vttctl download <url>` first");
        }
        a.extract(&target)?;
    }
    a.build(ctx, &target, false)?;
    config::set_key(&a.paths.env(), "DEFAULT_VER", &target)?;
    a.reload_config()?;
    a.restart(ctx)?;
    a.log.ok(format!("Upgraded to FoundryVTT {target}. Each world migrates the first time it is launched."));
    Ok(())
}

/// The commands of this group.
pub fn commands() -> Vec<Command<App>> {
    vec![
        Command::new("validate", "Check the host and prepare ~/.vttctl (run this first)")
            .group(GROUP_SETUP)
            .long(
                "Check Docker and the Compose plugin, create the ~/.vttctl layout and the
managed files, create .env (with the wizard on a terminal, otherwise with
defaults), the backups page password, and the Docker volume and network.
Safe to run any time.",
            )
            .run(validate),
        Command::new("wizard", "Create or edit .env interactively").group(GROUP_SETUP).run(wizard),
        Command::new(
            "migrate --from <old vttctl directory>",
            "Move .env, downloads, releases and backups from a vttctl.sh checkout",
        )
        .group(GROUP_SETUP)
        .long(
            "Move the runtime data of an installation made with the old vttctl.sh
(a git checkout) into ~/.vttctl: .env, downloads/, FoundryVTT/<version>/ and
backups/FoundryVTT/. Existing files in ~/.vttctl are never overwritten.
Docker volumes and images are not touched.",
        )
        .example("  vttctl migrate --from ~/vttctl")
        .flag(Flag::string("from", "", "old vttctl directory (the git checkout)"))
        .run(migrate),
        Command::new("default [version]", "Set DEFAULT_VER, the FoundryVTT version `start` runs")
            .group(GROUP_SETUP)
            .args(Args::Max(1))
            .env()
            .run(default),
        Command::new("upgrade <version>", "Build a newer version, make it the default and restart")
            .group(GROUP_SETUP)
            .args(Args::Exact(1))
            .env()
            .flag(Flag::bool("force", "upgrade even if the current worlds are too old for the target version"))
            .run(upgrade),
    ]
}
