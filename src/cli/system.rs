//! `vttctl service` and `vttctl system` (port of `internal/cli/system.go`):
//! the host's init system, reached through a short-lived privileged
//! container (`docker::host_run`).

use std::fs;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};

use super::app::{App, GROUP_INFO, GROUP_SETUP};
use super::cmd::{Command, Flag, Matches};
use crate::config;
use crate::ctx::Ctx;
use crate::docker;
use crate::service;

const HOST_NOTE: &str = "Docker access is root access on this server: vttctl reaches the host's
init system (systemd, or OpenRC on Alpine and Gentoo) through a short-lived
privileged container (nsenter into PID 1), so this works without sudo,
from the CLI and from /admin alike.";

fn text(out: anyhow::Result<Vec<u8>>) -> String {
    out.map(|o| String::from_utf8_lossy(&o).trim().to_string()).unwrap_or_default()
}

impl App {
    fn service_options(&self) -> service::Options {
        service::Options {
            user: String::new(),
            home: self.paths.home.display().to_string(),
            binary: self.paths.agent_binary().display().to_string(),
            uid: i64::from(rustix::process::getuid().as_raw()),
            gid: i64::from(rustix::process::getgid().as_raw()),
            docker_gid: i64::from(docker::socket_group()),
            auto_update: false,
        }
    }

    /// The host's init system: systemd or OpenRC.
    fn host_init(&self, ctx: &Ctx) -> Result<&'static str> {
        self.docker.host_output(ctx, &["cat", "/proc/1/comm"]).context("cannot reach the host through Docker")?;
        // sd_booted(3): systemd is PID 1 when this directory exists.
        if self.docker.host_output(ctx, &["test", "-d", "/run/systemd/system"]).is_ok() {
            return Ok(service::SYSTEMD);
        }
        if self.docker.host_output(ctx, &["test", "-x", "/sbin/openrc-run"]).is_ok() {
            return Ok(service::OPENRC);
        }
        bail!(
            "this server runs neither systemd nor OpenRC; FoundryVTT still starts at boot through Docker's restart policies, but is not stopped cleanly at shutdown"
        )
    }

    /// The host's login name for this user ID.
    fn host_user(&self, ctx: &Ctx) -> Result<String> {
        let out = self.docker.host_output(ctx, &["cat", "/etc/passwd"])?;
        let uid = rustix::process::getuid().as_raw().to_string();
        for line in String::from_utf8_lossy(&out).split('\n') {
            let f: Vec<&str> = line.split(':').collect();
            if f.len() > 2 && f[2] == uid {
                return Ok(f[0].to_string());
            }
        }
        bail!("user ID {uid} is not in the server's /etc/passwd")
    }

    fn service_install(&mut self, ctx: &Ctx, auto_update: bool) -> Result<()> {
        let mut o = self.service_options();
        o.auto_update = auto_update;
        let init = self.host_init(ctx)?;
        let files = if init == service::OPENRC {
            o.user = self.host_user(ctx)?;
            service::render_openrc(&o)?
        } else {
            service::render_systemd(&o)?
        };
        self.install_agent_binary()?;
        let dests: Vec<&str> = files.iter().map(|f| f.dest.as_str()).collect();
        self.confirm_or_cancel(&format!("Install the vttctl service ({init}) on this server: {}?", dests.join(", ")))?;
        fs::create_dir_all(self.paths.systemd())?;
        for f in &files {
            let src = self.paths.systemd().join(&f.name);
            config::write_file_atomic(&src, &f.content, 0o644)?;
            let src = src.display().to_string();
            self.docker
                .host_run(ctx, &["install", "-D", "-m", &f.mode, &src, &f.dest])
                .with_context(|| format!("install {}", f.dest))?;
        }
        let running = self.docker.container(ctx, docker::PROD_PROJECT, docker::WEB_SERVICE).unwrap_or_default();
        if init == service::OPENRC {
            if !auto_update {
                self.remove_files(ctx, &[service::OPENRC_UPDATE]);
            }
            self.docker.host_run(ctx, &["rc-update", "add", "vttctl", "default"])?;
            // Mark it started (it runs `vttctl start`, a no-op while running)
            // so that OpenRC stops FoundryVTT cleanly at shutdown.
            if !running.is_empty() {
                self.docker.host_run(ctx, &["rc-service", "vttctl", "start"])?;
            }
            self.log.ok(
                "vttctl runs as an OpenRC service: FoundryVTT starts at boot and stops cleanly at shutdown. `rc-service vttctl status` shows it; crond runs the daily jobs.",
            );
            return Ok(());
        }
        // Drop units installed before but not wanted now (--auto-update off).
        let stale: Vec<&str> = service::ALL.iter().copied().filter(|n| !files.iter().any(|f| f.name == *n)).collect();
        self.remove_units(ctx, &stale);
        self.docker.host_run(ctx, &["systemctl", "daemon-reload"])?;
        let mut timers = vec!["systemctl", "enable", "--now", service::CLOUDFLARE_TMR];
        if auto_update {
            timers.push(service::UPDATE_TMR);
        }
        self.docker.host_run(ctx, &timers)?;
        // Starting vttctl.service runs `vttctl start`: only do it now if
        // FoundryVTT is running anyway, so the unit is active and stops it
        // cleanly at shutdown.
        if running.is_empty() {
            self.docker.host_run(ctx, &["systemctl", "enable", service::MAIN])?;
        } else {
            self.docker.host_run(ctx, &["systemctl", "enable", "--now", service::MAIN])?;
        }
        self.log.ok(
            "vttctl runs as a systemd service: FoundryVTT starts at boot and stops cleanly at shutdown. `systemctl status vttctl` shows it.",
        );
        Ok(())
    }

    fn remove_files(&self, ctx: &Ctx, paths: &[&str]) {
        let mut argv = vec!["rm", "-f"];
        argv.extend(paths);
        if let Err(e) = self.docker.host_output(ctx, &argv) {
            self.log.warn(format!("Could not remove {}: {e:#}", paths.join(", ")));
        }
    }

    /// Disable and delete systemd units; vttctl.service is not stopped,
    /// which would stop FoundryVTT.
    fn remove_units(&self, ctx: &Ctx, names: &[&str]) {
        if names.is_empty() {
            return;
        }
        let mut paths = Vec::new();
        for n in names {
            let args: Vec<&str> = if n.ends_with(".timer") {
                vec!["systemctl", "disable", "--now", n]
            } else {
                vec!["systemctl", "disable", n]
            };
            if let Err(e) = self.docker.host_output(ctx, &args) {
                self.log.debug(format!("{}: {e:#}", args.join(" ")));
            }
            paths.push(format!("{}/{n}", service::DIR));
        }
        let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
        self.remove_files(ctx, &refs);
    }

    fn service_uninstall(&mut self, ctx: &Ctx) -> Result<()> {
        let init = self.host_init(ctx)?;
        self.confirm_or_cancel("Remove the vttctl service? FoundryVTT keeps running.")?;
        if init == service::OPENRC {
            if let Err(e) = self.docker.host_output(ctx, &["rc-update", "del", "vttctl", "default"]) {
                self.log.debug(format!("rc-update del: {e:#}"));
            }
            self.remove_files(ctx, service::OPENRC_ALL);
        } else {
            self.remove_units(ctx, service::ALL);
            self.docker.host_run(ctx, &["systemctl", "daemon-reload"])?;
        }
        self.log.ok("Removed the vttctl service.");
        Ok(())
    }

    /// systemctl's is-enabled and is-active answers for a unit.
    fn unit_state(&self, ctx: &Ctx, unit: &str) -> (String, String) {
        let q = |verb: &str| {
            let s = text(self.docker.host_output(ctx, &["systemctl", verb, unit]).or_else(|e| {
                // systemctl answers on stdout even when it exits non-zero.
                match e.downcast_ref::<crate::execx::ExecError>() {
                    Some(x) => Ok(x.stdout.clone()),
                    None => Err(e),
                }
            }));
            if s.is_empty() { "unknown".to_string() } else { s }
        };
        (q("is-enabled"), q("is-active"))
    }

    /// The vttctl service in one line.
    pub fn service_state(&self, ctx: &Ctx) -> String {
        let init = match self.host_init(ctx) {
            Ok(i) => i,
            Err(e) => return format!("{e:#}"),
        };
        if init == service::OPENRC {
            if self.docker.host_output(ctx, &["test", "-e", service::OPENRC_SCRIPT]).is_err() {
                return "not installed (OpenRC)".into();
            }
            let out = self.docker.host_output(ctx, &["rc-service", "vttctl", "status"]).or_else(|e| {
                match e.downcast_ref::<crate::execx::ExecError>() {
                    Some(x) => Ok(x.stdout.clone()),
                    None => Err(e),
                }
            });
            return format!("installed (OpenRC): {}", text(out));
        }
        let (enabled, active) = self.unit_state(ctx, service::MAIN);
        if enabled == "not-found" || enabled == "unknown" {
            return "not installed (systemd)".into();
        }
        format!("{enabled}, {active} (systemd)")
    }

    fn service_status(&self, ctx: &Ctx) -> Result<()> {
        let init = self.host_init(ctx)?;
        let mut s = String::new();
        if init == service::OPENRC {
            s.push_str(&format!("vttctl (OpenRC): {}\n", self.service_state(ctx)));
            for f in &service::OPENRC_ALL[1..] {
                let state = if self.docker.host_output(ctx, &["test", "-e", f]).is_ok() {
                    "installed"
                } else {
                    "not installed"
                };
                s.push_str(&format!("{f:<40} {state}\n"));
            }
            self.out(s);
            return Ok(());
        }
        for u in service::ALL {
            let (mut enabled, active) = self.unit_state(ctx, u);
            if enabled == "not-found" || enabled == "unknown" {
                enabled = "not installed".into();
            }
            s.push_str(&format!("{u:<27} {enabled}, {active}\n"));
        }
        self.out(s);
        Ok(())
    }

    fn system_status(&self, ctx: &Ctx) -> Result<()> {
        let out =
            self.docker.host_output(ctx, &["cat", "/proc/uptime"]).context("cannot reach the host through Docker")?;
        let mut s = String::new();
        if let Some(secs) = String::from_utf8_lossy(&out).split_whitespace().next().and_then(|f| f.parse::<f64>().ok())
        {
            // Rounded to the minute, like Go's Duration.Round(time.Minute).
            let mins = ((secs.trunc() / 60.0) + 0.5).floor() as u64;
            s.push_str(&format!("Uptime:         {}\n", crate::auth::go_duration(Duration::from_secs(mins * 60))));
        }
        let reboot = match self.docker.host_output(ctx, &["cat", "/var/run/reboot-required.pkgs"]) {
            Ok(out) => {
                format!("yes, for: {}", String::from_utf8_lossy(&out).split_whitespace().collect::<Vec<_>>().join(", "))
            }
            Err(_) if self.docker.host_output(ctx, &["cat", "/var/run/reboot-required"]).is_ok() => {
                "yes (system updates)".into()
            }
            Err(_) => "no".into(),
        };
        s.push_str(&format!("Reboot needed:  {reboot}\n"));
        s.push_str(&format!("vttctl service: {}\n", self.service_state(ctx)));
        self.out(s);
        Ok(())
    }

    fn reboot(&mut self, ctx: &Ctx) -> Result<()> {
        let name = text(self.docker.host_output(ctx, &["cat", "/proc/sys/kernel/hostname"]));
        if name.is_empty() {
            return Err(anyhow!("cannot reach the host through Docker"));
        }
        self.confirm_or_cancel(&format!("Reboot the server {name} now? Players are disconnected until it is back."))?;
        let init = self.host_init(ctx).unwrap_or("");
        // Let FoundryVTT save its worlds; the containers start again at boot.
        if let Ok(id) = self.docker.container(ctx, docker::PROD_PROJECT, docker::APP_SERVICE)
            && !id.is_empty()
        {
            self.log.info("Stopping FoundryVTT cleanly ...");
            if let Err(e) = self.docker.exec_output(ctx, &id, &["pm2", "stop", "all"]) {
                self.log.warn(format!("pm2 stop: {e:#}"));
            }
        }
        self.log.info(format!("Rebooting {name} ..."));
        // systemctl reboot, or the init system's own reboot (OpenRC, SysV).
        let argv: &[&str] = if init == service::SYSTEMD { &["systemctl", "reboot"] } else { &["reboot"] };
        self.docker.host_run(ctx, argv).context("reboot")?;
        self.log.ok("The server is rebooting.");
        Ok(())
    }
}

fn service_status(a: &mut App, ctx: &Ctx, _: &Matches) -> Result<()> {
    a.service_status(ctx)
}

fn service_install(a: &mut App, ctx: &Ctx, m: &Matches) -> Result<()> {
    a.service_install(ctx, m.bool("auto-update"))
}

fn service_uninstall(a: &mut App, ctx: &Ctx, _: &Matches) -> Result<()> {
    a.service_uninstall(ctx)
}

fn system_status(a: &mut App, ctx: &Ctx, _: &Matches) -> Result<()> {
    a.system_status(ctx)
}

fn reboot(a: &mut App, ctx: &Ctx, _: &Matches) -> Result<()> {
    a.reboot(ctx)
}

/// The commands of this group.
pub fn commands() -> Vec<Command<App>> {
    vec![
        Command::new("service", "Show whether vttctl runs as a systemd service")
            .group(GROUP_SETUP)
            .long(format!("Show the state of the systemd units installed by `vttctl service install`.\n\n{HOST_NOTE}"))
            .env()
            .run(service_status)
            .subs([
                Command::new("install", "Run FoundryVTT, /admin and everything else as a systemd service")
                    .long(format!(
                        "Install systemd units so that the whole stack (FoundryVTT, nginx, the
login service, /admin, Traefik) starts when the server boots, after Docker,
and stops cleanly when it shuts down (worlds are saved first):

  vttctl.service             vttctl start / vttctl stop / vttctl refresh (reload)
  vttctl-cloudflare.timer    daily `vttctl cloudflare update --if-enabled`
  vttctl-update.timer        weekly `vttctl self-update` (with --auto-update)

The units run ~/.vttctl/bin/vttctl as you, not as root. Manage them with
systemctl as usual (systemctl status vttctl).

{HOST_NOTE}"
                    ))
                    .env()
                    .flag(Flag::bool("auto-update", "also upgrade vttctl to the latest release every week"))
                    .run(service_install),
                Command::new("uninstall", "Remove the vttctl systemd units (FoundryVTT keeps running)")
                    .long(format!(
                        "Disable and remove the systemd units. FoundryVTT and the other containers
keep running; Docker still restarts them after a reboot (restart policies),
but nothing stops them cleanly before a shutdown.

{HOST_NOTE}"
                    ))
                    .env()
                    .run(service_uninstall),
            ]),
        Command::new("system", "Show the server's uptime, pending reboot and vttctl service")
            .group(GROUP_INFO)
            .env()
            .run(system_status)
            .subs([Command::new("reboot", "Reboot the whole Linux server")
                .long(format!(
                    "Reboot the server. FoundryVTT saves its worlds and stops first; players
are disconnected until the server is back (usually one or two minutes).
FoundryVTT, nginx and /admin start again with Docker (and the vttctl
service, if installed).

{HOST_NOTE}"
                ))
                .env()
                .run(reboot)]),
    ]
}
