//! Starting, stopping and looking into FoundryVTT (port of
//! `internal/cli/run.go`).

use std::time::Duration;

use anyhow::{Result, bail};

use super::app::{App, GROUP_RUN, GROUP_SETUP};
use super::cmd::{Command, Flag, Matches};
use crate::config;
use crate::ctx::Ctx;
use crate::docker;
use crate::traefik;

impl App {
    /// Start FoundryVTT (and the dev instance if DEV_ENABLED).
    pub fn start(&mut self, ctx: &Ctx) -> Result<()> {
        let v = self.cfg.default_ver.clone();
        if v.is_empty() {
            bail!("DEFAULT_VER is not set; run `vttctl build` or `vttctl default`");
        }
        if !self.docker.image_exists(ctx, &docker::image(&v)) {
            bail!("image {} does not exist; run `vttctl build {v}`", docker::image(&v));
        }
        self.ensure_runtime(ctx)?;
        self.log.info(format!("Starting FoundryVTT {v} ..."));
        self.docker.compose(ctx, false, &["up", "-d", "--remove-orphans"])?;
        self.remove_disabled_agent(ctx);
        if self.cfg.dev_enabled {
            self.docker.compose(ctx, true, &["up", "-d", "--remove-orphans"])?;
        }
        self.log.ok(format!("FoundryVTT {v} started: {}", self.cfg.public_url()));
        Ok(())
    }

    /// Remove an /admin agent left running from when WEB_ADMIN was true:
    /// profiles hide a disabled service from Compose.
    fn remove_disabled_agent(&self, ctx: &Ctx) {
        if self.cfg.web_admin {
            return;
        }
        if let Ok(id) = self.docker.container(ctx, docker::PROD_PROJECT, docker::AGENT_SERVICE)
            && !id.is_empty()
            && let Err(e) = self.docker.remove_container(ctx, &id)
        {
            self.log.warn(format!("Could not remove the /admin agent: {e:#}"));
        }
    }

    fn refresh(&mut self, ctx: &Ctx) -> Result<()> {
        if self.env_missing() {
            self.log.info(format!(
                "No vttctl install in {} yet; nothing to update. Run `vttctl validate` to set one up.",
                self.paths.home.display()
            ));
            return Ok(());
        }
        if let Some(e) = self.cfg_err.take() {
            return Err(e);
        }
        self.ensure_runtime(ctx)?;
        if self.apply_services(ctx)? {
            self.log.warn(
                "FoundryVTT's container settings changed; run `vttctl restart` when no one is playing to apply them.",
            );
        }
        self.log.ok(format!("vttctl {} is in use.", self.version));
        Ok(())
    }

    /// Recreate the running nginx, login service, ddb proxy, /admin agent
    /// and Traefik if their configuration changed, without touching
    /// FoundryVTT. Reports whether FoundryVTT's own container is outdated.
    /// Call [`App::ensure_runtime`] first.
    pub fn apply_services(&self, ctx: &Ctx) -> Result<bool> {
        let mut restart_needed = false;
        for dev in [false, true] {
            if dev && !self.cfg.dev_enabled {
                continue;
            }
            let project = if dev { docker::DEV_PROJECT } else { docker::PROD_PROJECT };
            if self.docker.container(ctx, project, docker::WEB_SERVICE)?.is_empty() {
                if !dev {
                    self.log.info("FoundryVTT is not running; the update applies at the next `vttctl start`.");
                }
                continue;
            }
            let mut args = vec!["up", "-d", "--no-deps", docker::WEB_SERVICE, docker::AUTH_SERVICE];
            if !dev {
                args.push(docker::DDB_SERVICE);
                if self.cfg.web_admin {
                    args.push(docker::AGENT_SERVICE);
                }
                if self.cfg.traefik == config::TRAEFIK_MANAGED {
                    args.push(traefik::SERVICE);
                }
            }
            // --no-deps keeps Compose away from the app service: recreating
            // it would disconnect the players.
            self.docker.compose(ctx, dev, &args)?;
            if self.app_outdated(ctx, dev, project) {
                restart_needed = true;
            }
        }
        self.remove_disabled_agent(ctx);
        Ok(restart_needed)
    }

    /// Whether the running app container differs from what the Compose
    /// file now describes, so `up` would recreate it.
    fn app_outdated(&self, ctx: &Ctx, dev: bool, project: &str) -> bool {
        let id = match self.docker.container(ctx, project, docker::APP_SERVICE) {
            Ok(id) if !id.is_empty() => id,
            _ => return false,
        };
        let want = match self.docker.service_config_hash(ctx, dev, docker::APP_SERVICE) {
            Ok(h) => h,
            Err(e) => {
                self.log.debug(format!("compose config --hash: {e:#}"));
                return false;
            }
        };
        match self.docker.container_label(ctx, &id, "com.docker.compose.config-hash") {
            Ok(have) if !have.is_empty() => have != want,
            _ => false,
        }
    }

    /// Stop FoundryVTT gracefully.
    pub fn stop(&self, ctx: &Ctx) -> Result<()> {
        for dev in [false, true] {
            if dev && !self.cfg.dev_enabled {
                continue;
            }
            let project = if dev { docker::DEV_PROJECT } else { docker::PROD_PROJECT };
            // Let PM2 stop Node.js cleanly so worlds are flushed to disk.
            if let Ok(id) = self.docker.container(ctx, project, docker::APP_SERVICE)
                && !id.is_empty()
                && let Err(e) = self.docker.exec_output(ctx, &id, &["pm2", "stop", "all"])
            {
                self.log.debug(format!("pm2 stop: {e:#}"));
            }
            self.docker.compose(ctx, dev, &["stop"])?;
        }
        self.log.ok("FoundryVTT stopped.");
        Ok(())
    }

    /// Stop and start FoundryVTT.
    pub fn restart(&mut self, ctx: &Ctx) -> Result<()> {
        self.stop(ctx)?;
        ctx.sleep(Duration::from_secs(2))?;
        self.start(ctx)
    }

    /// The running production app container.
    pub fn app_container(&self, ctx: &Ctx) -> Result<String> {
        let id = self.docker.container(ctx, docker::PROD_PROJECT, docker::APP_SERVICE)?;
        if id.is_empty() {
            bail!("the FoundryVTT app container is not running; run `vttctl start`");
        }
        Ok(id)
    }
}

fn start(a: &mut App, ctx: &Ctx, _: &Matches) -> Result<()> {
    a.start(ctx)
}

fn refresh(a: &mut App, ctx: &Ctx, _: &Matches) -> Result<()> {
    a.refresh(ctx)
}

fn stop(a: &mut App, ctx: &Ctx, _: &Matches) -> Result<()> {
    a.stop(ctx)
}

fn restart(a: &mut App, ctx: &Ctx, _: &Matches) -> Result<()> {
    a.restart(ctx)
}

fn reload(a: &mut App, ctx: &Ctx, _: &Matches) -> Result<()> {
    let id = a.app_container(ctx)?;
    a.docker.exec_output(ctx, &id, &["pm2", "restart", "foundry"])?;
    a.log.ok("FoundryVTT application reloaded.");
    Ok(())
}

fn logs(a: &mut App, ctx: &Ctx, m: &Matches) -> Result<()> {
    let tail = m.str("tail");
    let mut args = vec!["logs", "--tail", tail.as_str()];
    if m.bool("follow") || m.bool("live") {
        args.push("-f");
    }
    a.docker.compose(ctx, false, &args)
}

fn attach(a: &mut App, ctx: &Ctx, _: &Matches) -> Result<()> {
    if !a.prompt.interactive {
        bail!("attach needs a terminal; use `docker exec` for scripted commands");
    }
    let id = a.app_container(ctx)?;
    a.docker.shell(ctx, &id, docker::CONTAINER_HOME)
}

fn monitor(a: &mut App, ctx: &Ctx, _: &Matches) -> Result<()> {
    if !a.prompt.interactive {
        bail!("monitor needs a terminal; use `vttctl logs` or `vttctl info` instead");
    }
    let id = a.app_container(ctx)?;
    a.docker.exec(ctx, &id, true, &["pm2", "monit"])
}

fn clean(a: &mut App, ctx: &Ctx, m: &Matches) -> Result<()> {
    let all = m.bool("all");
    let q = if all {
        format!(
            "Remove the containers AND the volumes {} and {}? This permanently deletes worlds, modules and settings not in a backup.",
            docker::VOLUME,
            docker::DEV_VOLUME
        )
    } else {
        "Stop and remove the FoundryVTT containers? User data is kept.".to_string()
    };
    a.confirm_or_cancel(&q)?;
    for dev in [false, true] {
        a.docker.compose(ctx, dev, &["down", "--remove-orphans"])?;
    }
    if all {
        for v in [docker::VOLUME, docker::DEV_VOLUME] {
            if a.docker.volume_exists(ctx, v) {
                a.docker.remove_volume(ctx, v)?;
                a.log.info(format!("Deleted volume {v}."));
            }
        }
    }
    a.log.ok("Containers removed.");
    Ok(())
}

/// The commands of this group.
pub fn commands() -> Vec<Command<App>> {
    vec![
        Command::new("start", "Start FoundryVTT (and the dev instance if DEV_ENABLED)")
            .group(GROUP_RUN)
            .env()
            .run(start),
        Command::new("refresh", "Apply a newly installed vttctl to this install, without stopping FoundryVTT")
            .group(GROUP_SETUP)
            .long(
                "Apply a newly installed vttctl to this install. install.sh runs it for you
after an upgrade.

It rewrites the managed files in ~/.vttctl and installs the new binary for
the login service and the /admin agent. If FoundryVTT is running, it
recreates nginx, the login service, the ddb proxy and the /admin agent when
they changed. FoundryVTT itself keeps running: if its container settings
changed, vttctl says so and they apply at the next `vttctl restart`.

Without a vttctl install (no .env yet) it does nothing.",
            )
            .run(refresh),
        Command::new("stop", "Stop FoundryVTT gracefully").group(GROUP_RUN).env().run(stop),
        Command::new("restart", "Stop and start FoundryVTT (applies .env and DEFAULT_VER changes)")
            .group(GROUP_RUN)
            .env()
            .run(restart),
        Command::new("reload", "Restart the FoundryVTT Node.js process inside the container")
            .alias("force-reload")
            .group(GROUP_RUN)
            .env()
            .run(reload),
        Command::new("logs", "Show container logs (-f to follow)")
            .group(GROUP_RUN)
            .env()
            .flag(Flag::bool("follow", "follow the logs").short('f'))
            .flag(Flag::bool("live", "same as --follow"))
            .flag(Flag::string("tail", "all", "number of lines to show from the end of each log"))
            .run(logs),
        Command::new("attach", "Open a shell in the FoundryVTT container").group(GROUP_RUN).env().run(attach),
        Command::new("monitor", "Open the PM2 process monitor in the container").group(GROUP_RUN).env().run(monitor),
        Command::new("clean", "Remove the containers (--all also deletes the user data volume)")
            .group(GROUP_RUN)
            .env()
            .flag(Flag::bool("all", "also delete the user data volumes"))
            .run(clean),
    ]
}
