//! `vttctl serve` (the /admin agent) and `vttctl serve-auth` (the login
//! checker) (port of `internal/cli/serve.go` and `internal/cli/authserve.go`).

use std::collections::HashMap;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result};
use serde::Serialize;
use serde_json::{Value, json};

use super::app::{App, Clock, GROUP_SETUP, Latest, split_list};
use super::cmd::{Command, Flag, Matches};
use super::data::RestoreChecker;
use crate::agent;
use crate::auth;
use crate::backup::{self, World};
use crate::cloudflare;
use crate::config::{self, Config, Paths};
use crate::ctx::Ctx;
use crate::docker;
use crate::execx::Runner;
use crate::foundry;
use crate::httpd;
use crate::selfupdate;
use crate::status;
use crate::traefik;
use crate::troubleshoot;

/// Turn Go's ":8080" into an address std can bind.
fn listen_addr(listen: &str) -> String {
    if listen.starts_with(':') { format!("0.0.0.0{listen}") } else { listen.to_string() }
}

#[derive(Serialize)]
struct BackupView {
    name: String,
    version: String,
    date: String,
    size: u64,
    md5: String,
    /// `None` when the archive has no manifest yet: vttctl reads it when
    /// restoring.
    worlds: Option<Vec<World>>,
    /// The installed versions that can run this backup; `blocked` explains
    /// why the others cannot.
    targets: Vec<String>,
    blocked: Vec<String>,
}

#[derive(Serialize)]
struct ContainerView {
    service: String,
    status: String,
}

#[derive(Serialize)]
struct TraefikInstanceView {
    name: String,
    image: String,
    networks: Vec<String>,
    entrypoints: Vec<traefik::Entrypoint>,
    resolvers: Vec<String>,
    docker: bool,
    #[serde(rename = "fromFile")]
    from_file: bool,
}

/// What the /admin dashboard reads, shared with the agent's threads.
#[derive(Clone)]
pub struct Overview {
    paths: Paths,
    version: String,
    runner: Arc<dyn Runner>,
    docker: Arc<docker::Client>,
    status_url: String,
    release_api: String,
    latest: Arc<Mutex<Latest>>,
    now: Clock,
}

impl Overview {
    /// The dashboard data. Errors in one part are reported in that part, so
    /// the page still renders.
    pub fn get(&self, ctx: &Ctx) -> Result<Value> {
        let (cfg, err) = config::load(&self.paths.env());
        err?;
        // The page refreshes this every 10 seconds: the slow parts (Docker,
        // FoundryVTT's status, the release lookup) are independent, so they
        // run together and the answer takes as long as the slowest one.
        let (traefik_v, st, (extracted, images), containers, dev_volume, update) = std::thread::scope(|s| {
            let t = s.spawn(|| self.traefik_view(ctx, &cfg));
            let st =
                s.spawn(|| status::fetch(&ctx.with_timeout(Duration::from_secs(4)), &self.status_url, (self.now)()));
            let inst = s.spawn(|| {
                (
                    foundry::extracted_versions(&self.paths.foundry()).unwrap_or_default(),
                    self.docker.image_versions(ctx).unwrap_or_default(),
                )
            });
            let cont = s.spawn(|| docker::containers(&self.docker, ctx).unwrap_or_default());
            let vol = s.spawn(|| self.docker.volume_exists(ctx, docker::DEV_VOLUME));
            let upd = s.spawn(|| self.latest_release(ctx));
            (
                t.join().unwrap_or(Value::Null),
                st.join().ok(),
                inst.join().unwrap_or_default(),
                cont.join().unwrap_or_default(),
                vol.join().unwrap_or(false),
                upd.join().unwrap_or(Value::Null),
            )
        });

        let settings: serde_json::Map<String, Value> =
            cfg.values().into_iter().map(|(k, v)| (k.to_string(), Value::String(v))).collect();
        let mut versions = serde_json::Map::new();
        if let Ok(v) = foundry::downloaded_versions(&self.paths.downloads()) {
            versions.insert("downloaded".into(), json!(v));
        }
        if !extracted.is_empty() {
            versions.insert("extracted".into(), json!(extracted));
        }
        if !images.is_empty() {
            versions.insert("images".into(), json!(images));
        }
        let mut disk = serde_json::Map::new();
        if let Ok(free) = agent::free_bytes(&self.paths.backups()) {
            disk.insert("free".into(), json!(free));
        }
        let mut cf = serde_json::Map::new();
        cf.insert("enabled".into(), json!(cfg.cloudflare_only));
        cf.insert("local".into(), json!(cloudflare::LOCAL));
        match cloudflare::load(&self.paths.cloudflare_ips()) {
            Ok(l) => {
                cf.insert("source".into(), json!(l.source));
                cf.insert("ranges".into(), json!(l.strings()));
                if let Some(u) = l.updated {
                    cf.insert("updated".into(), json!(status::rfc3339(u)));
                }
            }
            Err(e) => {
                cf.insert("error".into(), json!(format!("{e:#}")));
            }
        }
        let mut out = json!({
            "vttctl": self.version,
            "home": self.paths.home.display().to_string(),
            "publicURL": cfg.public_url(),
            "defaultVersion": cfg.default_ver,
            "devEnabled": cfg.dev_enabled,
            "settings": settings,
            "settingsKeys": config::KEYS,
            "settingsHelp": &*config::HELP,
            "disk": disk,
            "cloudflare": cf,
            "traefik": traefik_v,
            "status": st,
            "update": update,
            "versions": versions,
        });

        let checker = RestoreChecker::new(&self.paths.foundry_json(), &extracted, &images);
        let mut backups = Vec::new();
        if let Ok(files) = backup::list(&self.paths.backups()) {
            if let Some(newest) = files.iter().map(|f| f.mod_time).max() {
                let now: std::time::SystemTime = (self.now)().into();
                let days = now.duration_since(newest).map(|d| d.as_secs() / 86_400).unwrap_or(0);
                out["lastBackupDays"] = json!(days);
            }
            for f in files.iter().rev() {
                let m = f.manifest.clone().unwrap_or_else(|| backup::Manifest {
                    foundry_version: f.version.clone(),
                    ..backup::Manifest::default()
                });
                let (targets, blocked) = checker.targets(&m);
                backups.push(BackupView {
                    name: f.name.clone(),
                    version: f.version.clone(),
                    date: backup::format_date(&f.date),
                    size: f.size,
                    md5: f.md5.clone(),
                    worlds: f.manifest.as_ref().map(|m| m.worlds.clone()),
                    targets,
                    blocked,
                });
            }
        }
        out["backups"] = json!(backups);

        let mut views = Vec::new();
        let mut dev_running = false;
        for c in containers {
            let mut service = c.service.clone();
            if c.project == docker::DEV_PROJECT {
                service = format!("dev {service}");
                dev_running = dev_running || (c.service == docker::APP_SERVICE && c.state == "running");
            }
            views.push(ContainerView { service, status: c.status.clone() });
        }
        out["containers"] = json!(views);
        out["dev"] = json!({
            "running": dev_running,
            "version": cfg.dev_version(),
            "devVer": cfg.dev_ver,
            "url": format!("http://{}:{}", cfg.fqdn(), cfg.nginx_dev_port),
            "volume": dev_volume,
        });
        Ok(out)
    }

    /// Ask GitHub for the latest vttctl at most every 6 hours.
    fn latest_release(&self, ctx: &Ctx) -> Value {
        let mut l = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        let now = (self.now)();
        let stale = l.at.is_none_or(|at| now.duration_since(at).as_secs_f64() > 6.0 * 3600.0);
        if stale {
            let api = if self.release_api.is_empty() { selfupdate::LATEST_API } else { self.release_api.as_str() };
            let r =
                selfupdate::latest(&ctx.with_timeout(Duration::from_secs(5)), api, &format!("vttctl/{}", self.version));
            l.at = Some(now);
            match r {
                Ok(tag) => l.tag = tag,
                Err(_) if l.tag.is_empty() => {
                    // Retry in an hour.
                    l.at = now.checked_sub(jiff::SignedDuration::from_hours(5)).ok();
                }
                Err(_) => {}
            }
        }
        json!({"current": self.version, "latest": l.tag, "available": selfupdate::newer(&l.tag, &self.version)})
    }

    /// The HTTPS tab's data: the TRAEFIK settings, the Traefik containers on
    /// the host and the managed certificate.
    fn traefik_view(&self, ctx: &Ctx, cfg: &Config) -> Value {
        let mut v = json!({
            "mode": cfg.traefik, "network": cfg.traefik_network, "entrypoint": cfg.traefik_entrypoint,
            "certResolver": cfg.traefik_cert_resolver, "email": cfg.acme_email,
            "hostname": cfg.hostname, "domain": cfg.domain, "fqdn": cfg.fqdn(),
            "publicName": config::public_name(&cfg.fqdn()),
            "https": cfg.ssl_enabled, "url": cfg.public_url(),
        });
        let mut instances = Vec::new();
        match traefik::detect(ctx, self.runner.as_ref(), docker::PROD_PROJECT) {
            Ok(found) => {
                for f in found {
                    instances.push(TraefikInstanceView {
                        name: f.name,
                        image: f.image,
                        networks: f.networks,
                        entrypoints: f.entrypoints,
                        resolvers: f.resolvers,
                        docker: f.docker_provider,
                        from_file: f.from_file,
                    });
                }
            }
            Err(e) => v["detectError"] = json!(format!("{e:#}")),
        }
        v["instances"] = json!(instances);
        if cfg.traefik == config::TRAEFIK_MANAGED {
            let id = self.docker.container(ctx, docker::PROD_PROJECT, traefik::SERVICE).unwrap_or_default();
            v["running"] = json!(!id.is_empty());
            v["certificate"] = json!(troubleshoot::certificate_state(
                &self.paths.traefik_acme().join("acme.json"),
                &cfg.fqdn(),
                (self.now)()
            ));
        }
        v
    }
}

impl App {
    /// The dashboard data source for the agent.
    pub fn overview(&self) -> Overview {
        Overview {
            paths: self.paths.clone(),
            version: self.version.clone(),
            runner: Arc::clone(&self.runner),
            docker: Arc::clone(&self.docker),
            status_url: self.status_url(),
            release_api: self.release_api.clone(),
            latest: Arc::clone(&self.latest),
            now: Arc::clone(&self.now),
        }
    }
}

fn serve(a: &mut App, ctx: &Ctx, m: &Matches) -> Result<()> {
    // The agent shares the Compose backend network with FoundryVTT.
    if a.status_url.is_empty() {
        a.status_url = format!("http://{}:30000/api/status", docker::APP_SERVICE);
    }
    let client = Arc::clone(&a.docker);
    let mut srv = agent::Server::new(
        a.paths.backups(),
        a.paths.uploads(),
        a.paths.secrets(),
        Box::new(agent::DockerJobs { client: Arc::clone(&client) }),
    );
    srv.dev_enabled = a.cfg.dev_enabled;
    srv.version = a.version.clone();
    srv.terminals = Some(Box::new(agent::DockerTerminals { client: Arc::clone(&client) }));
    srv.reports = Some(a.troubleshoot_dir());
    srv.log_dir = Some(a.paths.logs());
    srv.container_logs = Some(Box::new(Arc::clone(&client)));
    let ov = a.overview();
    srv.overview = Some(Box::new(move |ctx| ov.get(ctx)));
    let (dir, url, major, version) = (a.paths.backups(), a.cfg.public_url(), a.page_major(""), a.version.clone());
    srv.refresh = Some(Box::new(move || backup::refresh(&dir, &url, major, &version)));
    let now = Arc::clone(&a.now);
    srv.now = Box::new(move || now());
    // The agent's own messages go through vttctl's logger: the container
    // log and ~/.vttctl/logs/vttctl.log.
    let log = Arc::clone(&a.log);
    srv.logf = Box::new(move |s| log.info(s));
    let srv = Arc::new(srv);

    let listen = m.str("listen");
    let l = TcpListener::bind(listen_addr(&listen)).with_context(|| format!("serve: listen tcp {listen}"))?;
    a.log.info(format!("Admin agent listening on {listen} (home {}).", a.paths.home.display()));
    let limits = httpd::Limits { header_timeout: Duration::from_secs(10), ..httpd::Limits::default() };
    httpd::serve(ctx, l, limits, srv.handler()).context("serve")?;
    a.log.info("Shutting down the admin agent ...");
    Ok(())
}

fn serve_auth(a: &mut App, ctx: &Ctx, m: &Matches) -> Result<()> {
    let env_or = |flag: &str, env: &str| {
        if m.changed(flag) { m.str(flag) } else { std::env::var(env).unwrap_or_default() }
    };
    let trusted = env_or("trusted-proxies", "TRUSTED_PROXIES");
    let trusted_hosts = env_or("trusted-proxy-hosts", "TRUSTED_PROXY_HOSTS");
    let proxies = config::parse_trusted_proxies(&trusted).map_err(anyhow::Error::msg)?;
    let mut dir = PathBuf::from(m.str("dir"));
    if dir.as_os_str().is_empty() {
        dir = a.paths.htpasswd().parent().map(PathBuf::from).unwrap_or_default();
    }
    let file = |p: PathBuf| dir.join(p.file_name().unwrap_or_default());
    let realms = HashMap::from([
        ("admin".to_string(), auth::Realm { name: "VTTctl admin".into(), file: file(a.paths.admin_htpasswd()) }),
        ("backups".to_string(), auth::Realm { name: "VTTctl backups".into(), file: file(a.paths.htpasswd()) }),
    ]);
    let mut srv = auth::Server::new(realms);
    srv.trusted_proxies = proxies;
    srv.trusted_hosts = split_list(&trusted_hosts);
    let err = a.stderr.clone();
    srv.logf = Box::new(move |s| {
        use std::io::Write;
        let mut e = err.clone();
        let _ = writeln!(e, "{} {s}", jiff::Timestamp::now().strftime("%Y/%m/%d %H:%M:%S"));
    });
    let (n_proxies, n_hosts) = (srv.trusted_proxies.len(), srv.trusted_hosts.len());
    let srv = Arc::new(srv);
    let listen = m.str("listen");
    let l = TcpListener::bind(listen_addr(&listen)).with_context(|| format!("serve-auth: listen tcp {listen}"))?;
    a.log.info(format!(
        "Login checker listening on {listen} ({n_proxies} trusted proxies, {n_hosts} trusted proxy names)."
    ));
    let limits = httpd::Limits {
        header_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(10),
        write_timeout: Duration::from_secs(10),
        max_header_bytes: 32 << 10,
        ..httpd::Limits::default()
    };
    httpd::serve(ctx, l, limits, srv.handler()).context("serve-auth")?;
    Ok(())
}

/// The commands of this group.
pub fn commands() -> Vec<Command<App>> {
    vec![
        Command::new("serve", "Run the /admin web interface agent (Compose starts it; see WEB_ADMIN)")
            .group(GROUP_SETUP)
            .long(
                "Serve the /admin web interface. Compose runs this as the \"agent\" service
when WEB_ADMIN=true (the default); you do not normally run it by hand.

Each action on the page runs this same vttctl binary in a short-lived job
container, so it behaves like the CLI and survives nginx restarts. Backup
uploads are chunked and resumable, so archives of tens of GiB are fine.
The page is only reachable through nginx, behind the /admin login
(`vttctl admin password`).",
            )
            .env()
            .flag(Flag::string("listen", ":8080", "address to listen on"))
            .run(serve),
        Command::new("serve-auth", "Check /admin and /backups logins for nginx (Compose starts it)")
            .group(GROUP_SETUP)
            .long(
                "Check the /admin and /backups logins for nginx. Compose runs this as the
\"auth\" service; you do not normally run it by hand. It has no Docker access
and only reads the htpasswd files.

nginx asks it about every request to /admin and /backups. After 5
consecutive failed logins from one address, that address is locked out for
1 minute; each further failure doubles the lockout, up to 1 hour. While
locked out, every login from that address is refused, even a correct one,
and nginx answers 429 with Retry-After. A successful login, or 24 hours
without failures, clears the count. `vttctl restart` clears all lockouts.

Behind a reverse proxy, every client seems to come from the proxy. List
the proxy's addresses in TRUSTED_PROXIES so the real client address in
X-Forwarded-For is used instead. With TRAEFIK=managed, vttctl also trusts
its own Traefik by name (--trusted-proxy-hosts).",
            )
            .flag(Flag::string("listen", ":8081", "address to listen on"))
            .flag(Flag::string(
                "dir",
                "",
                "directory with admin.htpasswd and backups.htpasswd (default <home>/docker/nginx/auth)",
            ))
            .flag(Flag::string(
                "trusted-proxies",
                "",
                "comma-separated reverse proxy addresses or CIDRs whose X-Forwarded-For is trusted",
            ))
            .flag(Flag::string(
                "trusted-proxy-hosts",
                "",
                "comma-separated DNS names of trusted reverse proxies, resolved every 30 seconds",
            ))
            .run(serve_auth),
    ]
}
