//! `vttctl traefik` (port of `internal/cli/traefik.go`).

use std::time::Duration;

use anyhow::{Result, anyhow, bail};

use super::app::{App, GROUP_SETUP, split_list};
use super::cmd::{Command, Flag, Matches};
use crate::config::{self, Config};
use crate::ctx::Ctx;
use crate::docker;
use crate::prompt;
use crate::sysinfo;
use crate::traefik::{self, Entrypoint, Instance};
use crate::troubleshoot;

/// The options of `traefik setup`.
#[derive(Default, Clone)]
pub struct TraefikOpts {
    /// --mode.
    pub mode: String,
    /// --network.
    pub network: String,
    /// --entrypoint.
    pub entrypoint: String,
    /// --certresolver.
    pub resolver: String,
    /// --email.
    pub email: String,
    /// --hostname.
    pub hostname: String,
    /// --domain.
    pub domain: String,
    /// --https.
    pub https: bool,
    /// --no-restart.
    pub no_restart: bool,
    /// Whether --https was given.
    pub https_set: bool,
    /// --port.
    pub port: i64,
    /// --cloudflare.
    pub cloudflare: bool,
    /// Whether --cloudflare was given.
    pub cloudflare_set: bool,
}

/// `traefik setup --mode cloudflare`: no Traefik (TRAEFIK=off), HTTPS
/// terminated by Cloudflare, and CLOUDFLARE_ONLY.
const MODE_CLOUDFLARE: &str = "cloudflare";

/// The HTTP ports Cloudflare proxies without an Origin Rule.
const CLOUDFLARE_PORTS: &[i64] = &[80, 8080, 8880, 2052, 2082, 2086, 2095];

/// One line per Traefik container, each starting with "\n  - ".
pub fn describe_all(found: &[Instance]) -> String {
    found.iter().map(|f| format!("\n  - {}", f.describe())).collect()
}

/// Append items missing from a comma-separated list.
fn merge_list(list: &str, items: &[String]) -> String {
    let mut have = split_list(list);
    for it in items {
        if !have.contains(it) {
            have.push(it.clone());
        }
    }
    have.join(",")
}

fn or_dash(s: &str) -> &str {
    if s.is_empty() { "-" } else { s }
}

/// Whether the Docker daemon runs on this machine, so its published ports
/// are this machine's ports.
fn local_docker() -> bool {
    std::env::var("DOCKER_HOST").map_or(true, |h| h.is_empty() || h.starts_with("unix://"))
}

/// Whether .env sets `key` explicitly.
fn env_has_key(path: &std::path::Path, key: &str) -> bool {
    std::fs::read_to_string(path).is_ok_and(|s| s.split('\n').any(|l| l.trim().starts_with(&format!("{key}="))))
}

impl App {
    /// Choose a TRAEFIK mode, save it and apply it.
    pub fn traefik_setup(&mut self, ctx: &Ctx, o: TraefikOpts) -> Result<()> {
        let found = traefik::detect(ctx, self.runner.as_ref(), docker::PROD_PROJECT)
            .map_err(|e| anyhow!("{e:#} (is Docker running?)"))?;
        let mut cfg = self.cfg.clone();
        if !o.hostname.is_empty() {
            cfg.hostname = o.hostname.clone();
        }
        if !o.domain.is_empty() {
            cfg.domain = o.domain.clone();
        }
        let interactive = self.prompt.interactive && !self.yes;
        let mut inst: Option<Instance> = None;
        let mut mode = o.mode.to_lowercase();
        if !mode.is_empty() {
            if mode == config::TRAEFIK_EXTERNAL && o.network.is_empty() {
                if found.len() != 1 {
                    bail!("found {} Traefik containers: name the network with --network", found.len());
                }
                inst = Some(found[0].clone());
            }
        } else if !interactive {
            bail!(
                "give --mode external, managed, cloudflare or off (found {} Traefik containers){}",
                found.len(),
                describe_all(&found)
            );
        } else if !found.is_empty() {
            self.log.info(format!("Traefik is running on this server:{}", describe_all(&found)));
            let mut items: Vec<String> =
                found.iter().map(|f| format!("Publish FoundryVTT through {}", f.name)).collect();
            items.push(format!("Do not use Traefik (players use port {})", cfg.nginx_prod_port));
            let i = self.prompt.choose("How should players reach FoundryVTT?", &items, "")?;
            if i == found.len() {
                mode = config::TRAEFIK_OFF.into();
            } else {
                mode = config::TRAEFIK_EXTERNAL.into();
                inst = Some(found[i].clone());
            }
        } else {
            self.log.info("No Traefik is running on this server.");
            let ok = self.prompt.confirm(
                "Set up Traefik for vttctl on ports 80 (HTTP, redirected to HTTPS) and 443 (HTTPS with a free Let's Encrypt certificate)?",
            )?;
            if !ok {
                self.log.info("Nothing changed. Run `vttctl traefik setup` any time.");
                return Ok(());
            }
            mode = config::TRAEFIK_MANAGED.into();
        }

        if o.port != 0 {
            if mode != config::TRAEFIK_OFF && mode != MODE_CLOUDFLARE {
                bail!("--port is only for --mode cloudflare or off");
            }
            cfg.nginx_prod_port = o.port;
        }
        if o.cloudflare_set && mode != config::TRAEFIK_MANAGED {
            bail!("--cloudflare is only for --mode managed; use --mode cloudflare without Traefik");
        }
        match mode.as_str() {
            config::TRAEFIK_EXTERNAL => {
                cfg.cloudflare_only = false;
                self.setup_external(ctx, &mut cfg, inst.as_ref(), &o, interactive)?;
            }
            config::TRAEFIK_MANAGED => {
                if o.cloudflare_set {
                    cfg.cloudflare_only = o.cloudflare;
                }
                self.setup_managed(ctx, &mut cfg, &o, interactive)?;
            }
            MODE_CLOUDFLARE => self.setup_cloudflare(&mut cfg, interactive)?,
            config::TRAEFIK_OFF => {
                // Players use plain HTTP on nginx's port, unless --https says
                // another proxy in front serves HTTPS.
                let was_https = cfg.traefik == config::TRAEFIK_MANAGED || cfg.cloudflare_only;
                cfg.traefik = config::TRAEFIK_OFF.into();
                cfg.cloudflare_only = false;
                if o.https_set && o.https {
                    cfg.ssl_enabled = true;
                    cfg.public_prod_port = 443;
                } else if o.https_set || was_https || o.port != 0 {
                    cfg.ssl_enabled = false;
                    cfg.public_prod_port = cfg.nginx_prod_port;
                }
            }
            _ => bail!("--mode {:?} must be external, managed, cloudflare or off", o.mode),
        }
        cfg.validate()?;
        self.save_traefik(ctx, cfg, &o)
    }

    fn setup_external(
        &mut self,
        ctx: &Ctx,
        cfg: &mut Config,
        inst: Option<&Instance>,
        o: &TraefikOpts,
        interactive: bool,
    ) -> Result<()> {
        cfg.traefik = config::TRAEFIK_EXTERNAL.into();
        cfg.traefik_network = self.choose_network(inst, o, &cfg.traefik_network, interactive)?;
        if !self.docker.network_exists(ctx, &cfg.traefik_network) {
            bail!("network {} does not exist", cfg.traefik_network);
        }
        if let Some(i) = inst
            && !i.docker_provider
        {
            self.log.warn(format!(
                "{} does not seem to read Docker labels: add --providers.docker=true to its arguments.",
                i.name
            ));
        }
        let ep = self.choose_entrypoint(inst, o, &cfg.traefik_entrypoint, interactive)?;
        cfg.traefik_entrypoint = ep.name.clone();
        let mut https = ep.https();
        if o.https_set {
            https = o.https;
        } else if ep.address.is_empty() && interactive {
            https = self.prompt.confirm(&format!("Does entry point {} serve HTTPS?", ep.name))?;
        }
        cfg.ssl_enabled = https;
        cfg.public_prod_port = if https { 443 } else { 80 };
        cfg.traefik_cert_resolver = String::new();
        if https {
            cfg.traefik_cert_resolver = self.choose_resolver(inst, o, interactive)?;
        }
        let need_public = https && !cfg.traefik_cert_resolver.is_empty();
        self.ask_public_name(cfg, interactive, need_public)?;
        // The login lockout must see clients, not Traefik.
        let subnets = self
            .docker
            .network_subnets(ctx, &cfg.traefik_network)
            .map_err(|e| anyhow!("inspect network {}: {e:#}", cfg.traefik_network))?;
        cfg.trusted_proxies = merge_list(&cfg.trusted_proxies, &subnets);
        Ok(())
    }

    /// The network shared by Traefik and nginx: the flag, Traefik's only
    /// network, or the user's choice; `cur` when nothing is known.
    pub(super) fn choose_network(
        &mut self,
        inst: Option<&Instance>,
        o: &TraefikOpts,
        cur: &str,
        interactive: bool,
    ) -> Result<String> {
        if !o.network.is_empty() {
            return Ok(o.network.clone());
        }
        let Some(i) = inst.filter(|i| !i.networks.is_empty()) else {
            return Ok(cur.to_string());
        };
        if i.networks.len() == 1 {
            return Ok(i.networks[0].clone());
        }
        if interactive {
            let k = self.prompt.choose("Network shared by Traefik and nginx:", &i.networks, cur)?;
            return Ok(i.networks[k].clone());
        }
        bail!("{} is on several networks ({}): choose one with --network", i.name, i.networks.join(", "))
    }

    /// Traefik's entry point for FoundryVTT: the flag, the user's choice,
    /// or the HTTPS one (the first if none is). A named entry point gets
    /// its address from Traefik when Traefik has it.
    pub(super) fn choose_entrypoint(
        &mut self,
        inst: Option<&Instance>,
        o: &TraefikOpts,
        cur: &str,
        interactive: bool,
    ) -> Result<Entrypoint> {
        let eps: Vec<Entrypoint> = inst.map(|i| i.entrypoints.clone()).unwrap_or_default();
        let mut ep = Entrypoint { name: o.entrypoint.clone(), address: String::new() };
        if ep.name.is_empty() {
            if eps.is_empty() && interactive {
                ep.name = self.prompt.ask("Traefik entry point for FoundryVTT", cur)?;
            } else if eps.is_empty() {
                ep.name = cur.to_string();
            } else if interactive && eps.len() > 1 {
                let items: Vec<String> = eps.iter().map(|e| format!("{} ({})", e.name, e.address)).collect();
                let i = self.prompt.choose("Traefik entry point for FoundryVTT:", &items, "")?;
                ep = eps[i].clone();
            } else {
                ep = eps[0].clone();
                for e in &eps {
                    if e.https() {
                        ep = e.clone();
                    }
                }
            }
        }
        for e in &eps {
            if e.name == ep.name {
                ep = e.clone();
            }
        }
        Ok(ep)
    }

    /// The certificate resolver for an HTTPS entry point; "" means
    /// Traefik's default or file certificates.
    pub(super) fn choose_resolver(
        &mut self,
        inst: Option<&Instance>,
        o: &TraefikOpts,
        interactive: bool,
    ) -> Result<String> {
        let resolvers: Vec<String> = inst.map(|i| i.resolvers.clone()).unwrap_or_default();
        if o.resolver == "none" {
            return Ok(String::new());
        }
        if !o.resolver.is_empty() {
            return Ok(o.resolver.clone());
        }
        if resolvers.len() == 1 && !interactive {
            return Ok(resolvers[0].clone());
        }
        if !resolvers.is_empty() && interactive {
            let mut items = resolvers.clone();
            items.push("None (Traefik's default or file certificates)".into());
            let i = self.prompt.choose("Certificate resolver:", &items, "")?;
            return Ok(resolvers.get(i).cloned().unwrap_or_default());
        }
        if resolvers.len() > 1 {
            let name = inst.map(|i| i.name.as_str()).unwrap_or("");
            bail!(
                "{name} has several certificate resolvers ({}): choose one with --certresolver",
                resolvers.join(", ")
            );
        }
        Ok(String::new())
    }

    /// Plain HTTP to Cloudflare, which serves HTTPS to players; every other
    /// source is refused.
    fn setup_cloudflare(&mut self, cfg: &mut Config, interactive: bool) -> Result<()> {
        cfg.traefik = config::TRAEFIK_OFF.into();
        cfg.cloudflare_only = true;
        cfg.ssl_enabled = true;
        cfg.public_prod_port = 443;
        self.ask_public_name(cfg, interactive, true)?;
        if !CLOUDFLARE_PORTS.contains(&cfg.nginx_prod_port) {
            self.log.warn(format!(
                "Cloudflare proxies HTTP only to ports 80, 8080, 8880, 2052, 2082, 2086 and 2095: use --port 80, or add an Origin Rule in Cloudflare that sends {} to port {}.",
                cfg.fqdn(),
                cfg.nginx_prod_port
            ));
        }
        let l = self.cloudflare_list()?;
        self.log.info(format!(
            "In Cloudflare: proxy the DNS record of {} (orange cloud) and set SSL/TLS to Flexible. Allowed sources: {} Cloudflare ranges ({} list), this server and private networks.",
            cfg.fqdn(),
            l.ranges.len(),
            l.source
        ));
        Ok(())
    }

    fn setup_managed(&mut self, ctx: &Ctx, cfg: &mut Config, o: &TraefikOpts, interactive: bool) -> Result<()> {
        for port in [80u16, 443] {
            let name = self.docker.port_publisher(ctx, i64::from(port))?;
            let own = name.starts_with(&format!("{}-{}-", docker::PROD_PROJECT, traefik::SERVICE));
            if !name.is_empty() && !own {
                bail!(
                    "port {port} is used by the container {name}: stop it, or use it with `vttctl traefik setup --mode external`"
                );
            }
            if name.is_empty() && local_docker() && (self.port_answers)(port) {
                bail!("another program on this server listens on port {port}: stop it first");
            }
        }
        cfg.traefik = config::TRAEFIK_MANAGED.into();
        cfg.ssl_enabled = true;
        cfg.public_prod_port = 443;
        if cfg.nginx_prod_port == 80 || cfg.nginx_prod_port == 443 {
            cfg.nginx_prod_port = 30000;
        }
        self.ask_public_name(cfg, interactive, true)?;
        if !o.email.is_empty() {
            cfg.acme_email = o.email.clone();
        } else if interactive {
            let email = self
                .prompt
                .ask("Contact email for Let's Encrypt (optional, '-' for none)", or_dash(&cfg.acme_email))?;
            cfg.acme_email = email.strip_prefix('-').unwrap_or(&email).to_string();
        }
        self.check_dns(ctx, &cfg.fqdn());
        Ok(())
    }

    /// Make sure HOSTNAME.DOMAIN is a public DNS name when a certificate is
    /// requested for it.
    fn ask_public_name(&mut self, cfg: &mut Config, interactive: bool, need_public: bool) -> Result<()> {
        if interactive {
            self.err(format!("Players will use {}://{}\n", cfg.web_proto(), cfg.fqdn()));
            loop {
                let ok = self.prompt.confirm(&format!("Is {} the right public name?", cfg.fqdn()))?;
                if ok && (!need_public || config::public_name(&cfg.fqdn())) {
                    return Ok(());
                }
                if ok {
                    self.err(format!("A Let's Encrypt certificate needs a public DNS name, not {}.\n", cfg.fqdn()));
                }
                cfg.hostname = self.prompt.ask("Host name (empty for none, e.g. vtt)", &cfg.hostname)?;
                cfg.domain = self.prompt.ask("Domain (e.g. example.com)", &cfg.domain)?;
            }
        }
        if need_public && !config::public_name(&cfg.fqdn()) {
            bail!("{} is not a public DNS name: give --hostname and --domain", cfg.fqdn());
        }
        Ok(())
    }

    /// Warn when the name does not resolve to this server's public address,
    /// because Let's Encrypt would then fail.
    fn check_dns(&self, ctx: &Ctx, fqdn: &str) {
        let ctx = ctx.with_timeout(Duration::from_secs(5));
        let addrs = match (self.lookup_host)(&ctx, fqdn) {
            Ok(a) if !a.is_empty() => a,
            _ => {
                self.log.warn(format!(
                    "{fqdn} does not resolve yet: create a DNS A (and AAAA) record pointing to this server before players connect."
                ));
                return;
            }
        };
        if self.public_ip_url.is_empty() {
            return;
        }
        let ip = sysinfo::public_ip(&ctx, &self.public_ip_url);
        if ip != "N/A" && !addrs.contains(&ip) {
            self.log.warn(format!(
                "{fqdn} resolves to {}, but this server's public address is {ip}: Let's Encrypt will fail until DNS points here.",
                addrs.join(", ")
            ));
        }
    }

    /// Write the changed keys, then restart FoundryVTT to apply them if it
    /// is running.
    fn save_traefik(&mut self, ctx: &Ctx, cfg: Config, o: &TraefikOpts) -> Result<()> {
        let before = self.cfg.values();
        let after = cfg.values();
        let env = self.paths.env();
        let keys: Vec<(&str, String)> = after
            .iter()
            .zip(before.iter())
            .filter(|((k, a), (_, b))| a != b || (*k == "TRAEFIK" && !env_has_key(&env, k)))
            .map(|((k, a), _)| (*k, a.clone()))
            .collect();
        if keys.is_empty() {
            self.log.ok(format!("Nothing to change: TRAEFIK={} is already set up.", cfg.traefik));
            return Ok(());
        }
        let mut s = String::from("Changes to .env:\n");
        for (k, v) in &keys {
            s.push_str(&format!("  {k}={v}\n"));
        }
        self.err(s);
        let ok = match self.prompt.confirm("Save these settings?") {
            Ok(ok) => ok,
            Err(prompt::Error::NotInteractive) => bail!("add --yes to save the settings without a terminal"),
            Err(e) => return Err(e.into()),
        };
        if !ok {
            self.log.warn("Nothing saved.");
            return Ok(());
        }
        for (k, v) in &keys {
            config::set_key(&env, k, v)?;
        }
        self.reload_config()?;
        self.log.ok(format!("Saved {}.", env.display()));
        if cfg.traefik == config::TRAEFIK_MANAGED {
            self.log.info(
                "Allow ports 80 and 443 in the server's firewall. The certificate is requested on the first HTTPS visit; `vttctl traefik` shows it.",
            );
        }
        if cfg.cloudflare_only {
            self.log.info(
                "Only Cloudflare, this server and private networks can connect now. Keep the address list current with `vttctl cloudflare update` (the vttctl service does it daily).",
            );
        }
        let running = self.docker.container(ctx, docker::PROD_PROJECT, docker::WEB_SERVICE).unwrap_or_default();
        if running.is_empty() {
            self.log.info(format!("Run `vttctl start` to use it: {}", cfg.public_url()));
            return Ok(());
        }
        if o.no_restart {
            self.log.info("Run `vttctl restart` when no one is playing to apply it.");
            return Ok(());
        }
        let ok = match self.prompt.confirm("Restart FoundryVTT now to apply it? Players are disconnected for a moment.")
        {
            Ok(ok) => ok,
            Err(prompt::Error::NotInteractive) => false,
            Err(e) => return Err(e.into()),
        };
        if !ok {
            self.log.info("Run `vttctl restart` when no one is playing to apply it.");
            return Ok(());
        }
        self.restart(ctx)?;
        self.log.ok(format!("Players now use {}", self.cfg.public_url()));
        Ok(())
    }

    fn traefik_status(&self, ctx: &Ctx) -> Result<()> {
        let c = &self.cfg;
        let mut s = String::new();
        if c.traefik == config::TRAEFIK_MANAGED {
            s.push_str("Mode:        managed (Traefik run by vttctl on ports 80 and 443)\n");
        } else if c.traefik == config::TRAEFIK_EXTERNAL {
            s.push_str(&format!(
                "Mode:        external (labels for a Traefik on network {}, entry point {}",
                c.traefik_network, c.traefik_entrypoint
            ));
            if !c.traefik_cert_resolver.is_empty() {
                s.push_str(&format!(", certificate resolver {}", c.traefik_cert_resolver));
            }
            s.push_str(")\n");
        } else if c.cloudflare_only {
            s.push_str(&format!(
                "Mode:        cloudflare (Cloudflare serves HTTPS and connects to nginx on port {})\n",
                c.nginx_prod_port
            ));
        } else {
            s.push_str(&format!("Mode:        off (nginx on port {} only)\n", c.nginx_prod_port));
        }
        if c.cloudflare_only {
            let l = self.cloudflare_list()?;
            s.push_str(&format!(
                "Sources:     only Cloudflare ({} ranges, {} list), this server and private networks\n",
                l.ranges.len(),
                l.source
            ));
        }
        s.push_str(&format!("URL:         {}\n", c.public_url()));
        let found = match traefik::detect(ctx, self.runner.as_ref(), docker::PROD_PROJECT) {
            Ok(f) => f,
            Err(e) => {
                self.out(s);
                return Err(e);
            }
        };
        if c.traefik == config::TRAEFIK_MANAGED {
            let id = self.docker.container(ctx, docker::PROD_PROJECT, traefik::SERVICE).unwrap_or_default();
            let state = if id.is_empty() { "not running; run `vttctl start`" } else { "running" };
            s.push_str(&format!("Traefik:     {state}\n"));
            s.push_str(&format!(
                "Certificate: {}\n",
                troubleshoot::certificate_state(&self.paths.traefik_acme().join("acme.json"), &c.fqdn(), self.now())
            ));
            if !found.is_empty() {
                s.push_str(&format!("Other Traefik containers:{}\n", describe_all(&found)));
            }
            self.out(s);
            return Ok(());
        }
        if found.is_empty() {
            s.push_str("Traefik:     none running on this server\n");
            if c.traefik == config::TRAEFIK_EXTERNAL {
                s.push_str("             (the labels have no effect; `vttctl traefik setup` can run one)\n");
            }
            self.out(s);
            return Ok(());
        }
        s.push_str(&format!("Traefik:{}\n", describe_all(&found)));
        self.out(s);
        if c.traefik == config::TRAEFIK_EXTERNAL && !found.iter().any(|f| f.networks.contains(&c.traefik_network)) {
            self.log.warn(format!("No Traefik is on network {}: run `vttctl traefik setup`.", c.traefik_network));
        }
        Ok(())
    }
}

fn status(a: &mut App, ctx: &Ctx, _: &Matches) -> Result<()> {
    a.traefik_status(ctx)
}

fn setup(a: &mut App, ctx: &Ctx, m: &Matches) -> Result<()> {
    let o = TraefikOpts {
        mode: m.str("mode"),
        network: m.str("network"),
        entrypoint: m.str("entrypoint"),
        resolver: m.str("certresolver"),
        email: m.str("email"),
        hostname: m.str("hostname"),
        domain: m.str("domain"),
        https: m.bool("https"),
        no_restart: m.bool("no-restart"),
        https_set: m.changed("https"),
        port: m.int("port"),
        cloudflare: m.bool("cloudflare"),
        cloudflare_set: m.changed("cloudflare"),
    };
    a.traefik_setup(ctx, o)
}

/// `vttctl traefik`.
pub fn traefik_cmd() -> Command<App> {
    Command::new("traefik", "Show how FoundryVTT is published through Traefik (HTTPS)")
        .group(GROUP_SETUP)
        .long(
            "Show the TRAEFIK mode, the Traefik containers on this host and, for the
Traefik run by vttctl, its certificate.

TRAEFIK in .env selects how players reach FoundryVTT:

  external  through a Traefik you already run, with Docker labels on nginx
            (TRAEFIK_NETWORK, TRAEFIK_ENTRYPOINT, TRAEFIK_CERTRESOLVER)
  managed   through a Traefik run by vttctl on ports 80 and 443, with a
            Let's Encrypt certificate; HTTP redirects to HTTPS
  off       only on NGINX_PROD_PORT

`vttctl traefik setup` chooses one for you.",
        )
        .env()
        .run(status)
        .subs([Command::new("setup", "Publish FoundryVTT over HTTPS through an existing or a new Traefik")
            .long(
                "Find the Traefik containers on this host and configure vttctl for them.

If one is running, vttctl publishes nginx through it with Docker labels
(TRAEFIK=external): it joins nginx to Traefik's network and uses its entry
point and certificate resolver. It also trusts that network in
TRUSTED_PROXIES so the login lockout sees the real client address.

If none is running, it offers to run one for vttctl (TRAEFIK=managed) on
ports 80 and 443: HTTP redirects to HTTPS, and the certificate comes from
Let's Encrypt. This needs a DNS name (HOSTNAME.DOMAIN) that points to this
server, and ports 80 and 443 reachable from the internet. nginx is then
published only on 127.0.0.1.

--mode cloudflare is for a DNS record proxied by Cloudflare: Cloudflare
serves HTTPS to players and connects to nginx over HTTP on NGINX_PROD_PORT
(--port; Cloudflare proxies 80, 8080, 8880, 2052, 2082, 2086 and 2095, or
any port with an Origin Rule). There is no Traefik, invitation links use
https://, and CLOUDFLARE_ONLY=true refuses connections that do not come
from Cloudflare (or from this server and private networks). With
--mode managed, --cloudflare does the same in front of vttctl's Traefik
(set Cloudflare's SSL mode to Full (strict)).

--mode off turns HTTPS off: players use http:// on NGINX_PROD_PORT.

Without a terminal, give --mode and --yes. FoundryVTT is restarted to apply
the change unless --no-restart.",
            )
            .example(
                "  vttctl traefik setup
  vttctl traefik setup --mode managed --hostname vtt --domain example.com --yes
  vttctl traefik setup --mode external --network proxy --entrypoint websecure --certresolver le --yes
  vttctl traefik setup --mode cloudflare --hostname vtt --domain example.com --port 80 --yes
  vttctl traefik setup --mode off --yes",
            )
            .env()
            .flag(Flag::string("mode", "", "external, managed, cloudflare or off (default: ask)"))
            .flag(Flag::int("port", "cloudflare, off: host port nginx listens on (NGINX_PROD_PORT)"))
            .flag(Flag::bool("cloudflare", "managed: accept only connections from Cloudflare (CLOUDFLARE_ONLY)"))
            .flag(Flag::string("network", "", "external: Docker network shared with Traefik"))
            .flag(Flag::string("entrypoint", "", "external: Traefik entry point"))
            .flag(Flag::string(
                "certresolver",
                "",
                "external: Traefik certificate resolver (\"none\" for Traefik's default certificate)",
            ))
            .flag(Flag::bool("https", "external: the entry point serves HTTPS (default: when it listens on :443)"))
            .flag(Flag::string("email", "", "managed: contact email for Let's Encrypt (optional)"))
            .flag(Flag::string("hostname", "", "public host name (HOSTNAME)"))
            .flag(Flag::string("domain", "", "public domain (DOMAIN)"))
            .flag(Flag::bool("no-restart", "save the settings without restarting FoundryVTT"))
            .run(setup)])
}
