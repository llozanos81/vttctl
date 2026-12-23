//! info, status, diag, web, version, docs and troubleshoot (port of
//! `internal/cli/info.go` and `internal/cli/troubleshoot.go`).

use std::path::PathBuf;

use anyhow::{Result, bail};

use super::app::{App, GROUP_INFO, or_na};
use super::cmd::{Command, Flag, Matches};
use crate::config;
use crate::ctx::Ctx;
use crate::docker;
use crate::encoding;
use crate::sysinfo;
use crate::traefik;
use crate::troubleshoot::{self, Report};

fn info(a: &mut App, ctx: &Ctx, _: &Matches) -> Result<()> {
    let st = a.fetch_status(ctx);
    if !st.up() {
        bail!("FoundryVTT is not running");
    }
    if !st.active {
        a.log.ok(format!("FoundryVTT {} is running; no world is active.", st.version_str()));
        return Ok(());
    }
    a.log.ok(format!("FoundryVTT {} is running.", st.version_str()));
    a.log.info(format!(" System: {}", st.system_str()));
    a.log.info(format!(" World: {}", st.world_str().replace('-', " ")));
    Ok(())
}

fn status(a: &mut App, ctx: &Ctx, m: &Matches) -> Result<()> {
    if m.bool("json") {
        let st = a.fetch_status(ctx);
        a.out(format!("{}\n", encoding::go_json(&st)?));
        return Ok(());
    }
    let info = sysinfo::collect(ctx, &a.public_ip_url);
    let dv = a.docker.server_version(ctx).unwrap_or_else(|_| "unreachable".into());
    let cv = a.docker.compose_version(ctx).unwrap_or_else(|_| "missing".into());
    let mut s = format!("vttctl:      {} (home {})\n", a.version, a.paths.home.display());
    s.push_str(&format!("OS:          {} {} [{}]\n", info.os.name, info.os.version_id, info.support));
    s.push_str(&format!("Arch:        {}\n", info.arch));
    s.push_str(&format!("CPU cores:   {}\n", info.cpus));
    s.push_str(&format!("RAM:         {}\n", info.ram));
    s.push_str(&format!("Interface:   {}\n", or_na(&info.iface)));
    s.push_str(&format!("Local IP:    {}\n", or_na(&info.local_ip)));
    s.push_str(&format!("Public IP:   {}\n", info.public_ip));
    s.push_str(&format!("Docker:      {dv} (Compose {cv})\n"));
    s.push_str(&format!("Default ver: {}\n", or_na(&a.cfg.default_ver)));
    s.push_str(&format!("URL:         {}\n", a.cfg.public_url()));
    a.out(s);
    Ok(())
}

/// Where FoundryVTT versions keep diagnostics.json.
const DIAGNOSTICS_PATHS: &[&str] = &[
    "/home/foundry/userdata/Logs/diagnostics.json",
    "/home/foundry/userdata/diagnostics.json",
    "/home/foundry/userdata/diagnostics/diagnostics.json",
    "/home/foundry/diagnostics.json",
];

fn print_json(a: &App, raw: &[u8]) {
    let trimmed = String::from_utf8_lossy(raw).trim().to_string();
    match serde_json::from_str::<serde_json::Value>(&trimmed) {
        Ok(v) => match encoding::go_json_pretty(&v) {
            Ok(s) => a.out(format!("{s}\n")),
            Err(_) => a.out(String::from_utf8_lossy(raw)),
        },
        Err(_) => a.out(String::from_utf8_lossy(raw)),
    }
}

fn diag(a: &mut App, ctx: &Ctx, _: &Matches) -> Result<()> {
    let id = a.app_container(ctx)?;
    for p in DIAGNOSTICS_PATHS {
        if let Ok(out) = a.docker.exec_output(ctx, &id, &["cat", p]) {
            print_json(a, &out);
            return Ok(());
        }
    }
    if let Ok(out) = a.docker.exec_output(ctx, &id, &["wget", "-qO-", "http://localhost:30000/diagnostics.json"])
        && !String::from_utf8_lossy(&out).trim().is_empty()
    {
        print_json(a, &out);
        return Ok(());
    }
    bail!("diagnostics.json not found in the container")
}

fn web(a: &mut App, ctx: &Ctx, _: &Matches) -> Result<()> {
    let id = a.docker.container(ctx, docker::PROD_PROJECT, docker::WEB_SERVICE)?;
    if id.is_empty() {
        bail!("the nginx container is not running; run `vttctl start`");
    }
    let out = a.docker.exec_output(ctx, &id, &["curl", "-s", "http://localhost/basic_status"])?;
    a.out(String::from_utf8_lossy(&out));
    Ok(())
}

/// The compiler that built this binary, e.g. "rustc 1.100.1".
const RUSTC: &str = match option_env!("VTTCTL_RUSTC") {
    Some(v) => v,
    None => "rustc",
};

fn version(a: &mut App, _: &Ctx, _: &Matches) -> Result<()> {
    a.out(format!("vttctl {} (linux/{}, {RUSTC})\n", a.version, crate::selfupdate::arch()));
    Ok(())
}

fn docs(a: &mut App, _: &Ctx, _: &Matches) -> Result<()> {
    a.out(super::cmd::docs(&super::root(&a.version)));
    Ok(())
}

impl App {
    /// `~/.vttctl/troubleshoot`.
    pub fn troubleshoot_dir(&self) -> PathBuf {
        self.paths.home.join("troubleshoot")
    }

    fn troubleshoot_traefik(&self, ctx: &Ctx) -> (String, String) {
        let s = |a: &str, b: String| (a.to_string(), b);
        match self.cfg.traefik.as_str() {
            config::TRAEFIK_MANAGED => {
                let state = troubleshoot::certificate_state(
                    &self.paths.traefik_acme().join("acme.json"),
                    &self.cfg.fqdn(),
                    self.now(),
                );
                let status = if state.starts_with("valid") { troubleshoot::OK } else { troubleshoot::WARN };
                s(status, format!("vttctl's Traefik; certificate {state}"))
            }
            config::TRAEFIK_EXTERNAL => {
                let found = match traefik::detect(ctx, self.runner.as_ref(), docker::PROD_PROJECT) {
                    Ok(f) => f,
                    Err(e) => return s(troubleshoot::WARN, format!("{e:#}")),
                };
                if found.is_empty() {
                    return s("", String::new()); // labels only; nginx is reached directly
                }
                if let Some(f) = found.iter().find(|f| f.networks.contains(&self.cfg.traefik_network)) {
                    return s(troubleshoot::OK, f.describe());
                }
                s(
                    troubleshoot::FAIL,
                    format!(
                        "no Traefik is on network {}:{}",
                        self.cfg.traefik_network,
                        super::traefik::describe_all(&found)
                    ),
                )
            }
            _ => s("", String::new()),
        }
    }

    /// Run the checks and save the report.
    pub fn troubleshoot(&self, ctx: &Ctx, screenshot: bool) -> Result<Report> {
        self.troubleshoot_with(ctx, screenshot, |_| {})
    }

    /// `troubleshoot` with changes to its environment (tests replace the
    /// network).
    pub(super) fn troubleshoot_with(
        &self,
        ctx: &Ctx,
        screenshot: bool,
        adjust: impl FnOnce(&mut troubleshoot::Env<'_>),
    ) -> Result<Report> {
        let dir = self.troubleshoot_dir();
        std::fs::create_dir_all(&dir)?;
        let _ = std::fs::remove_file(dir.join(troubleshoot::SCREENSHOT_FILE));
        let cf = self.cloudflare_list().map(|l| l.ranges).unwrap_or_default();
        let runner = self.runner.as_ref();
        let doh = if self.doh_url.is_empty() { troubleshoot::DOH_URL.to_string() } else { self.doh_url.clone() };
        let local_url = if self.status_url.is_empty() {
            format!("http://127.0.0.1:{}", self.cfg.nginx_prod_port)
        } else {
            self.status_url.trim_end_matches("/api/status").to_string()
        };
        let public_ip_url = self.public_ip_url.clone();
        let docker = std::sync::Arc::clone(&self.docker);
        let mut env = troubleshoot::Env {
            cfg: self.cfg.clone(),
            cloudflare: cf,
            containers: Box::new(move |ctx| troubleshoot::prod_containers(ctx, runner)),
            logs: Box::new(move |ctx, id| troubleshoot::container_logs(ctx, runner, id)),
            app_status: Box::new(move |ctx| {
                let web = docker.container(ctx, docker::PROD_PROJECT, docker::WEB_SERVICE).unwrap_or_default();
                if web.is_empty() {
                    bail!("the web container is not running");
                }
                let url = format!("http://{}:30000/api/status", docker::APP_SERVICE);
                let out = docker.exec_output(ctx, &web, &["wget", "-qO-", "-T", "5", &url])?;
                Ok(String::from_utf8_lossy(&out).into_owned())
            }),
            traefik: Some(Box::new(|ctx| self.troubleshoot_traefik(ctx))),
            lookup_host: Box::new(troubleshoot::lookup_host),
            public_lookup: Some(Box::new(troubleshoot::doh_lookup(doh))),
            public_ip: Some(Box::new(move |ctx| {
                if public_ip_url.is_empty() {
                    return String::new();
                }
                let ip = sysinfo::public_ip(ctx, &public_ip_url);
                if ip == "N/A" { String::new() } else { ip }
            })),
            dial: Box::new(troubleshoot::dial),
            local_url,
            http: Box::new(troubleshoot::http_get),
            root_certs: self.root_certs.clone(),
            screenshot: None,
            screenshot_name: String::new(),
            now: Box::new(|| self.now()),
        };
        if screenshot {
            env.screenshot_name = troubleshoot::SCREENSHOT_FILE.to_string();
            let dir = dir.clone();
            env.screenshot = Some(Box::new(move |ctx, url, name| {
                let path = dir.join(name);
                if let Some(f) = &self.screenshot {
                    return f(ctx, url, &path);
                }
                let ids = (rustix::process::getuid().as_raw(), rustix::process::getgid().as_raw());
                troubleshoot::screenshot(ctx, runner, &self.log, url, &path, ids)
            }));
        }
        adjust(&mut env);
        let rep = troubleshoot::run(ctx, &env);
        let data = encoding::go_json_pretty(&rep)?;
        config::write_file_atomic(&dir.join(troubleshoot::REPORT_FILE), data.as_bytes(), 0o644)?;
        Ok(rep)
    }
}

fn troubleshoot_cmd(a: &mut App, ctx: &Ctx, m: &Matches) -> Result<()> {
    let rep = a.troubleshoot(ctx, m.bool("screenshot"))?;
    if m.bool("json") {
        a.out(format!("{}\n", encoding::go_json_pretty(&rep)?));
    } else {
        a.out(troubleshoot::format_report(&rep, &a.troubleshoot_dir()));
    }
    if !rep.ok {
        bail!("{}", rep.summary);
    }
    Ok(())
}

/// The commands of this group.
pub fn commands() -> Vec<Command<App>> {
    vec![
        Command::new("info", "Show whether FoundryVTT is running and which world is active")
            .group(GROUP_INFO)
            .env()
            .run(info),
        Command::new("status", "Show host information (--json: FoundryVTT status as JSON)")
            .group(GROUP_INFO)
            .long(
                "Without flags, print host information: OS support, CPU, memory, network,
Docker. With --json, print FoundryVTT's status in vttctl's stable schema:
running, http, active, version, world, system, systemVersion, timestamp.",
            )
            .env()
            .flag(Flag::bool("json", "print FoundryVTT status as JSON"))
            .run(status),
        Command::new("diag", "Print FoundryVTT's diagnostics.json from the container")
            .group(GROUP_INFO)
            .env()
            .run(diag),
        Command::new("web", "Show nginx connection statistics").group(GROUP_INFO).env().run(web),
        Command::new("version", "Print the vttctl version").group(GROUP_INFO).run(version),
        Command::new("docs", "Print the command reference as Markdown").hidden().run(docs),
        Command::new("troubleshoot", "Check that players can reach FoundryVTT at its public address, layer by layer")
            .group(GROUP_INFO)
            .long(
                "Connect to FoundryVTT the way a player does, at HOSTNAME.DOMAIN, and check
each layer on the way, reporting what it observed:

  containers   app, web, auth (and traefik) are running; logs of those that are not
  FoundryVTT   nginx reaches FoundryVTT inside Docker
  nginx        nginx answers on NGINX_PROD_PORT on this server
  traefik      the Traefik container and its certificate (TRAEFIK=managed)
  DNS          the name, from this server's resolver and from public DNS,
               compared with this server's public address (or Cloudflare's)
  TCP          the public port accepts connections at those addresses
  HTTPS        the certificate is valid for the name and not about to expire
  HTTP         the public URL answers with FoundryVTT's status (and what
               Cloudflare's 52x errors mean, if it is in front)
  screenshot   with --screenshot, Chromium renders the public page

The report is saved to ~/.vttctl/troubleshoot (the /admin Troubleshoot tab
shows it, with the screenshot). These checks run from this server: a router
without NAT loopback can make the TCP check fail although players outside
connect fine; /admin also checks from your own browser.",
            )
            .env()
            .flag(Flag::bool("screenshot", "render the public page with Chromium (downloads its image the first time)"))
            .flag(Flag::bool("json", "print the report as JSON"))
            .run(troubleshoot_cmd),
    ]
}
