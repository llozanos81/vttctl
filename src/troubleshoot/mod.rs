//! Check, layer by layer, that players can reach FoundryVTT at its public
//! address (HOSTNAME.DOMAIN), the way a player's browser does: the
//! containers, FoundryVTT behind nginx on this server, DNS (the server's
//! resolver and a public one), the TCP port, TLS and the certificate, and
//! the HTTP answer, then a screenshot of the page. Every result reports
//! what was observed, so a failure points at the layer that broke instead
//! of a guess.

pub mod cdp;
pub mod x509;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::io;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::config::{self, Config, TRAEFIK_MANAGED};
use crate::ctx::Ctx;
use crate::docker;
use crate::execx::{Cmd, Runner};
use crate::netip::{self, Prefix};

/// Chromium's headless shell (linux/amd64 and linux/arm64), pinned by
/// digest, renders the page for the screenshot. It is pulled the first
/// time a screenshot is taken.
pub const SCREENSHOT_IMAGE: &str =
    "chromedp/headless-shell:160.0.8195.45@sha256:4e0b5aa7371da0f37d5aec4287254ee074753ad220a25206332a11459ae2e0b0";

/// The public DNS-over-HTTPS resolver used to see what the rest of the
/// internet resolves (JSON API).
pub const DOH_URL: &str = "https://cloudflare-dns.com/dns-query";

/// Marks the Chromium containers of `troubleshoot --screenshot`, so
/// leftovers of an interrupted run are removed.
pub const SCREENSHOT_LABEL: &str = "io.vttctl.screenshot";

/// The report written by `vttctl troubleshoot` in `~/.vttctl/troubleshoot`,
/// read by /admin.
pub const REPORT_FILE: &str = "report.json";
/// The screenshot written next to the report.
pub const SCREENSHOT_FILE: &str = "screenshot.png";

/// A step that passed.
pub const OK: &str = "ok";
/// A step that found something worth fixing.
pub const WARN: &str = "warn";
/// A step that failed.
pub const FAIL: &str = "fail";
/// A step that did not run.
pub const SKIP: &str = "skip";

/// One check and what it observed.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Step {
    /// A stable identifier (`dns`, `tcp`, ...).
    pub id: String,
    /// What was checked.
    pub title: String,
    /// [`OK`], [`WARN`], [`FAIL`] or [`SKIP`].
    pub status: String,
    /// What was observed (addresses, status codes, errors).
    pub detail: String,
    /// What to do about a warning or failure.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hint: String,
    /// Evidence such as a failing container's last log lines.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub log: String,
    /// How long the check took.
    #[serde(rename = "durationMs")]
    pub duration_ms: i64,
}

/// The result of [`run`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    /// The public URL players use.
    pub url: String,
    /// Its host name.
    pub fqdn: String,
    /// `off`, `external`, `managed`, `cloudflare` or `managed+cloudflare`.
    pub mode: String,
    /// When the checks started.
    pub started: jiff::Timestamp,
    /// Every check, in order.
    pub steps: Vec<Step>,
    /// The screenshot's file name, if one was taken.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub screenshot: String,
    /// Whether players can reach FoundryVTT at `url`.
    pub ok: bool,
    /// One sentence about the first failure, or success.
    pub summary: String,
}

/// The state of one Compose service.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Container {
    /// The Compose service.
    pub service: String,
    /// The container ID.
    pub id: String,
    /// running, exited, restarting...
    pub state: String,
    /// The `docker ps` status, e.g. "Up 2 hours".
    pub status: String,
    /// How many times Docker restarted it.
    pub restarts: i64,
}

/// An HTTP answer: status, headers (names lower case) and at most 64 KiB
/// of body.
#[derive(Debug, Clone, Default)]
pub struct Answer {
    /// The status code.
    pub status: u16,
    /// The body, lossily decoded.
    pub body: String,
    /// The headers, names in lower case.
    pub headers: BTreeMap<String, String>,
}

impl Answer {
    /// The header `name` ("" if absent).
    pub fn header(&self, name: &str) -> &str {
        self.headers.get(&name.to_ascii_lowercase()).map_or("", String::as_str)
    }
}

/// A probe returning a value.
pub type Probe<'a, T> = Box<dyn Fn(&Ctx) -> T + 'a>;
/// A probe taking a string (a host, a container ID, a URL).
pub type ProbeArg<'a, T> = Box<dyn Fn(&Ctx, &str) -> T + 'a>;

/// The probes. Each one is replaced in tests.
pub struct Env<'a> {
    /// The configuration being checked.
    pub cfg: Config,
    /// The CLOUDFLARE_ONLY address list.
    pub cloudflare: Vec<Prefix>,
    /// The production services.
    pub containers: Probe<'a, anyhow::Result<Vec<Container>>>,
    /// A container's last log lines.
    pub logs: ProbeArg<'a, String>,
    /// FoundryVTT's /api/status fetched inside the Docker network, from
    /// the web container (nginx to FoundryVTT).
    pub app_status: Probe<'a, anyhow::Result<String>>,
    /// The managed or external Traefik as (status, detail); status "" if
    /// unused.
    pub traefik: Option<Probe<'a, (String, String)>>,
    /// The server's resolver.
    pub lookup_host: ProbeArg<'a, anyhow::Result<Vec<String>>>,
    /// A public resolver (DNS over HTTPS).
    pub public_lookup: Option<ProbeArg<'a, anyhow::Result<Vec<String>>>>,
    /// This server's address as seen from the internet ("" if unknown).
    pub public_ip: Option<Probe<'a, String>>,
    /// Open a TCP connection to `ip:port` before the context ends.
    pub dial: ProbeArg<'a, io::Result<TcpStream>>,
    /// nginx on this server, e.g. `http://127.0.0.1:30000`.
    pub local_url: String,
    /// GET a URL without following redirects.
    pub http: ProbeArg<'a, anyhow::Result<Answer>>,
    /// Trust anchors for the certificate; `None` uses Mozilla's roots.
    pub root_certs: Option<Arc<rustls::RootCertStore>>,
    /// Render a URL to the PNG file named `name`; `None` skips it.
    #[allow(clippy::type_complexity)]
    pub screenshot: Option<Box<dyn Fn(&Ctx, &str, &str) -> anyhow::Result<()> + 'a>>,
    /// The PNG file name passed to `screenshot`.
    pub screenshot_name: String,
    /// The clock.
    pub now: Box<dyn Fn() -> jiff::Timestamp + 'a>,
}

struct Runr<'e, 'a> {
    env: &'e Env<'a>,
    rep: Report,
}

impl Runr<'_, '_> {
    fn step(&mut self, id: &str, title: &str, f: impl FnOnce(&mut Self, &mut Step)) -> &Step {
        let mut s = Step { id: id.into(), title: title.into(), status: OK.into(), ..Step::default() };
        let start = (self.env.now)();
        f(self, &mut s);
        s.duration_ms = i64::try_from((self.env.now)().duration_since(start).as_millis()).unwrap_or(0);
        self.rep.steps.push(s);
        &self.rep.steps[self.rep.steps.len() - 1]
    }
}

fn mode(c: &Config) -> String {
    match (c.cloudflare_only, c.traefik == TRAEFIK_MANAGED) {
        (true, false) => "cloudflare".into(),
        (true, true) => "managed+cloudflare".into(),
        _ => c.traefik.clone(),
    }
}

fn set(s: &mut Step, status: &str, detail: impl Into<String>) {
    s.status = status.into();
    s.detail = detail.into();
}

/// Check every layer and return the report. It never stops at the first
/// failure: later checks show whether the problem is local, DNS, the
/// network path or the proxy.
pub fn run(ctx: &Ctx, env: &Env<'_>) -> Report {
    let c = &env.cfg;
    let url = c.public_url();
    let fqdn = c.fqdn();
    let https = url.starts_with("https://");
    let rep = Report {
        url: url.clone(),
        fqdn: fqdn.clone(),
        mode: mode(c),
        started: (env.now)(),
        steps: Vec::new(),
        screenshot: String::new(),
        ok: false,
        summary: String::new(),
    };
    let after_scheme = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
    let port = after_scheme
        .rsplit_once(':')
        .map(|(_, p)| p.to_string())
        .unwrap_or_else(|| if https { "443".into() } else { "80".into() });
    let mut r = Runr { env, rep };

    r.step("address", "Public address", |r, s| {
        s.detail = format!(
            "Players use {} (HOSTNAME={}, DOMAIN={}, mode {}).",
            r.rep.url, c.hostname, c.domain, r.rep.mode
        );
        if !config::public_name(&r.rep.fqdn) {
            s.status = FAIL.into();
            s.hint = format!(
                "Set HOSTNAME and DOMAIN (Settings) to a DNS name you own, e.g. vtt.example.com: {} only works on this machine or network.",
                r.rep.fqdn
            );
        }
    });

    r.step("containers", "Containers", |r, s| r.containers(ctx, s));

    r.step("foundry", "FoundryVTT inside Docker", |_, s| match (env.app_status)(ctx) {
        Err(e) => {
            set(s, FAIL, format!("nginx cannot reach FoundryVTT at app:30000: {e:#}"));
            s.hint = "FoundryVTT is not answering: see the app container's log above, or run Server → Reload.".into();
        }
        Ok(body) => s.detail = format!("FoundryVTT answers: {}", describe_status(&body)),
    });

    r.step("nginx", "nginx on this server", |r, s| {
        let local = &env.local_url;
        match r.get(ctx, &format!("{local}/api/status")) {
            Err(e) => {
                set(s, FAIL, format!("GET {local}/api/status: {e:#}"));
                s.hint = "nginx does not answer on NGINX_PROD_PORT: check the web container above, and that no other program uses the port.".into();
            }
            Ok(a) if a.status == 403 && a.body.contains("Cloudflare") => {
                set(s, FAIL, "nginx refused this server's own address (CLOUDFLARE_ONLY).");
                s.hint = "Run `vttctl refresh` to rewrite the allowed sources.".into();
            }
            Ok(a) if a.status != 200 => {
                set(s, FAIL, format!("GET {local}/api/status answered {} {}", a.status, a.header("Server")));
                s.hint = "nginx answers but cannot reach FoundryVTT (502/504): see the FoundryVTT step.".into();
            }
            Ok(a) => s.detail = format!("{local}/api/status answers 200: {}", describe_status(&a.body)),
        }
    });

    if let Some(t) = &env.traefik {
        let (st, detail) = t(ctx);
        if !st.is_empty() {
            r.step("traefik", "Traefik", |_, s| {
                set(s, &st, detail);
                if st != OK {
                    s.hint = "See `vttctl traefik` and the HTTPS tab.".into();
                }
            });
        }
    }

    let mut addrs = Vec::new();
    r.step("dns", &format!("DNS for {fqdn}"), |r, s| addrs = r.dns(ctx, s, &fqdn));

    let mut reachable = Vec::new();
    r.step("tcp", &format!("TCP port {port}"), |r, s| reachable = r.tcp(ctx, s, &addrs, &port));

    if https {
        r.step("tls", "HTTPS certificate", |r, s| match reachable.first() {
            None => set(s, SKIP, "no address accepted the connection"),
            Some(a) => r.tls(ctx, s, &fqdn, &join_host_port(a, &port)),
        });
    }

    let http_ok = r
        .step("http", &format!("HTTP answer at {url}"), |r, s| {
            if reachable.is_empty() {
                set(s, SKIP, "no address accepted the connection");
                return;
            }
            r.http(ctx, s, &url);
        })
        .status
        == OK;

    if https && c.traefik == TRAEFIK_MANAGED {
        r.step("redirect", "HTTP redirects to HTTPS", |r, s| match r.get(ctx, &format!("http://{fqdn}/")) {
            Err(e) => {
                set(s, WARN, format!("http://{fqdn}/: {e:#}"));
                s.hint = "Port 80 must be open for Let's Encrypt renewals and the redirect.".into();
            }
            Ok(a) if (300..400).contains(&a.status) && a.header("Location").starts_with("https://") => {
                s.detail = format!("{} to {}", a.status, a.header("Location"));
            }
            Ok(a) => set(s, WARN, format!("answered {} without a redirect to HTTPS", a.status)),
        });
    }

    let mut shot = String::new();
    r.step("screenshot", "Screenshot", |_, s| match &env.screenshot {
        None => set(s, SKIP, "not requested"),
        Some(_) if !http_ok => set(s, SKIP, "the public address does not work yet"),
        Some(take) => {
            // The first run pulls Chromium.
            let sctx = ctx.with_timeout(Duration::from_secs(6 * 60));
            match take(&sctx, &url, &env.screenshot_name) {
                Err(e) => set(s, WARN, format!("could not take a screenshot: {e:#}")),
                Ok(()) => {
                    shot = env.screenshot_name.clone();
                    s.detail = format!("rendered {url} in Chromium");
                }
            }
        }
    });

    let mut rep = r.rep;
    rep.screenshot = shot;
    rep.ok = http_ok;
    rep.summary = if http_ok {
        format!("Players can reach FoundryVTT at {}.", rep.url)
    } else {
        rep.steps
            .iter()
            .find(|s| s.status == FAIL)
            .map(|s| format!("{}: {}", s.title, s.detail))
            .unwrap_or_else(|| format!("FoundryVTT is not reachable at {}.", rep.url))
    };
    rep
}

fn join_host_port(host: &str, port: &str) -> String {
    if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") }
}

/// Summarize FoundryVTT's /api/status JSON.
fn describe_status(body: &str) -> String {
    #[derive(Deserialize)]
    struct St {
        #[serde(default)]
        active: Option<bool>,
        #[serde(default)]
        version: Option<String>,
        #[serde(default)]
        world: Option<String>,
    }
    match serde_json::from_str::<St>(body) {
        Ok(St { active, version: Some(v), world }) if !v.is_empty() => {
            if active.unwrap_or(false) {
                format!("FoundryVTT {v}, world {} is active", world.unwrap_or_default())
            } else {
                format!("FoundryVTT {v}, no world launched")
            }
        }
        _ => format!("an answer that is not FoundryVTT's status ({})", clip(body, 80)),
    }
}

fn clip(s: &str, n: usize) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.len() <= n {
        return s;
    }
    let mut end = n;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &s[..end])
}

/// Cloudflare's 52x answers explained.
fn cloudflare_error(code: u16) -> Option<&'static str> {
    Some(match code {
        520 => "Cloudflare got an empty or invalid answer from this server.",
        521 => {
            "Cloudflare could not connect to this server: nginx is not reachable on the origin port, or the server's firewall blocks Cloudflare."
        }
        522 => {
            "Cloudflare's connection to this server timed out: a firewall drops it, or the origin port is wrong (Cloudflare proxies HTTP to 80, 8080, 8880, 2052, 2082, 2086, 2095 unless an Origin Rule says otherwise)."
        }
        523 => "Cloudflare cannot route to this server's address: check the DNS record's address.",
        524 => "This server took too long to answer Cloudflare.",
        525 => {
            "Cloudflare's HTTPS handshake with this server failed: with HTTPS → Cloudflare set SSL/TLS to Flexible, or Full with vttctl's Traefik."
        }
        526 => {
            "Cloudflare does not accept this server's certificate: set SSL/TLS to Full (not strict) until Traefik has a valid one."
        }
        _ => return None,
    })
}

impl Runr<'_, '_> {
    fn containers(&mut self, ctx: &Ctx, s: &mut Step) {
        let list = match (self.env.containers)(ctx) {
            Ok(l) => l,
            Err(e) => return set(s, FAIL, format!("docker: {e:#}")),
        };
        let mut want = vec!["app", "web", "auth"];
        if self.env.cfg.traefik == TRAEFIK_MANAGED {
            want.push("traefik");
        }
        let mut parts = Vec::new();
        for svc in want {
            let Some(c) = list.iter().rev().find(|c| c.service == svc) else {
                s.status = FAIL.into();
                parts.push(format!("{svc}: missing"));
                s.hint = "Start everything with Server → Start (vttctl start).".into();
                continue;
            };
            if c.state != "running" {
                s.status = FAIL.into();
                parts.push(format!("{svc}: {} ({})", c.state, c.status));
                s.log += &format!("--- {svc} ---\n{}\n", (self.env.logs)(ctx, &c.id));
                s.hint = "A container is not running: its log is below.".into();
            } else if c.restarts > 0 && c.status.contains("second") {
                if s.status == OK {
                    s.status = WARN.into();
                }
                parts.push(format!("{svc}: running, restarted {} times", c.restarts));
                s.log += &format!("--- {svc} ---\n{}\n", (self.env.logs)(ctx, &c.id));
            } else {
                parts.push(format!("{svc}: {}", c.status));
            }
        }
        s.detail = parts.join("; ");
    }

    fn in_cloudflare(&self, addr: &str) -> bool {
        netip::parse_addr(addr).is_some_and(|a| {
            let a = netip::unmap(a);
            self.env.cloudflare.iter().any(|p| p.contains(a))
        })
    }

    fn dns(&mut self, ctx: &Ctx, s: &mut Step, fqdn: &str) -> Vec<String> {
        let local = (self.env.lookup_host)(ctx, fqdn);
        let public = self.env.public_lookup.as_ref().map(|f| f(ctx, fqdn));
        let ip = self.env.public_ip.as_ref().map(|f| f(ctx)).unwrap_or_default();
        let mut notes = vec![match &local {
            Err(e) => format!("this server's resolver: {e:#}"),
            Ok(l) => format!("this server's resolver: {}", l.join(", ")),
        }];
        match &public {
            None => {}
            Some(Err(e)) => notes.push(format!("public DNS (1.1.1.1): {e:#}")),
            Some(Ok(p)) => notes.push(format!("public DNS (1.1.1.1): {}", p.join(", "))),
        }
        if !ip.is_empty() {
            notes.push(format!("this server's public address: {ip}"));
        }
        s.detail = notes.join("; ");
        let local = local.unwrap_or_default();
        let public = public.and_then(Result::ok).unwrap_or_default();
        let addrs = if public.is_empty() { local.clone() } else { public.clone() };
        if addrs.is_empty() {
            s.status = FAIL.into();
            s.hint = format!(
                "Create a DNS A record (and AAAA for IPv6) for {fqdn} pointing to this server's public address"
            );
            if !ip.is_empty() {
                s.hint += &format!(" {ip}");
            }
            s.hint += ". New records can take a few minutes to appear.";
            return Vec::new();
        }
        if self.env.cfg.cloudflare_only {
            if let Some(a) = addrs.iter().find(|a| !self.in_cloudflare(a)) {
                s.status = FAIL.into();
                s.hint = format!(
                    "{fqdn} resolves to {a}, which is not Cloudflare: turn the DNS record's proxy on (orange cloud), or this server refuses the players (CLOUDFLARE_ONLY)."
                );
                return addrs;
            }
            s.detail += "; the name is proxied by Cloudflare";
            return addrs;
        }
        if !ip.is_empty() && !addrs.contains(&ip) {
            s.status = WARN.into();
            s.hint = if addrs.iter().all(|a| self.in_cloudflare(a)) {
                "The name is proxied by Cloudflare, but CLOUDFLARE_ONLY is off: use HTTPS → Cloudflare so that invitation links and the source check match.".into()
            } else {
                format!(
                    "{fqdn} does not point to this server's public address {ip}. That is fine behind a load balancer or a NAT with another address; otherwise fix the DNS record."
                )
            };
        }
        if !local.is_empty() && !public.is_empty() && !same_set(&local, &public) {
            if s.status == OK {
                s.status = WARN.into();
            }
            s.hint = format!(
                "{} This server's resolver and the public DNS disagree (split DNS or a record that just changed).",
                s.hint
            )
            .trim()
            .to_string();
        }
        addrs
    }

    fn tcp(&mut self, ctx: &Ctx, s: &mut Step, addrs: &[String], port: &str) -> Vec<String> {
        if addrs.is_empty() {
            set(s, SKIP, "no address to connect to");
            return Vec::new();
        }
        let (mut ok, mut notes) = (Vec::new(), Vec::new());
        let (mut refused, mut timed_out) = (false, false);
        for a in addrs {
            let hp = join_host_port(a, port);
            match (self.env.dial)(&ctx.with_timeout(Duration::from_secs(6)), &hp) {
                Ok(_) => {
                    ok.push(a.clone());
                    notes.push(format!("{hp}: connected"));
                }
                Err(e) => {
                    notes.push(format!("{hp}: {e}"));
                    if e.kind() == io::ErrorKind::ConnectionRefused || e.to_string().contains("refused") {
                        refused = true;
                    } else if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) {
                        timed_out = true;
                    }
                }
            }
        }
        s.detail = notes.join("; ");
        if ok.len() == addrs.len() {
        } else if !ok.is_empty() {
            s.status = WARN.into();
            s.hint = "Some addresses do not accept connections (often IPv6): players on those fail. Fix the firewall for them or remove their DNS records.".into();
        } else {
            s.status = FAIL.into();
            s.hint = if timed_out {
                format!(
                    "The connection timed out: a firewall drops it. Open port {port} in the server's firewall (ufw/firewalld) and in your cloud provider's security group, and forward it on your router if the server is at home."
                )
            } else if refused {
                format!(
                    "The connection was refused: nothing listens on port {port} at that address, or a firewall rejects it. Check that nginx/Traefik publishes the port and that the DNS record points to this server."
                )
            } else {
                "Players cannot open a connection to the server.".into()
            };
            if self.env.cfg.traefik == TRAEFIK_MANAGED && port == "443" {
                s.hint += " With vttctl's Traefik, ports 80 and 443 must both be open.";
            }
        }
        ok
    }

    fn tls(&mut self, ctx: &Ctx, s: &mut Step, fqdn: &str, addr: &str) {
        let err = match handshake(ctx, self.env, fqdn, addr, true) {
            Ok(cert) => {
                s.detail = format!(
                    "valid for {}, issued by {}, expires {}",
                    cert.dns_names.join(", "),
                    cert.issuer_cn,
                    cert.not_after.strftime("%Y-%m-%d")
                );
                let left = cert.not_after.duration_since((self.env.now)());
                if left < jiff::SignedDuration::from_hours(14 * 24) {
                    s.status = WARN.into();
                    s.hint = format!(
                        "The certificate expires in {} days and should have been renewed: check Traefik's log.",
                        left.as_hours() / 24
                    );
                }
                return;
            }
            Err(e) => e,
        };
        set(s, FAIL, format!("{err:#}"));
        // Look at the certificate anyway to say what is wrong with it.
        if let Ok(cert) = handshake(ctx, self.env, fqdn, addr, false) {
            let mut names = vec![cert.subject_cn.clone()];
            names.extend(cert.dns_names.iter().cloned());
            s.detail +=
                &format!(" (the server sent a certificate for {}, issued by {})", names.join(", "), cert.issuer_cn);
            if cert.subject_cn.contains("TRAEFIK DEFAULT CERT") {
                s.hint = format!(
                    "Traefik has no certificate for {fqdn} yet and serves its default one: Let's Encrypt could not validate the name. Check that DNS points here and port 80 is open, then see `docker logs foundryvtt_prod-traefik-1`."
                );
                return;
            }
        }
        use rustls::CertificateError as C;
        s.hint = match cert_error(&err) {
            Some(C::NotValidForName | C::NotValidForNameContext { .. }) => format!(
                "The certificate is for another name: the DNS record may point to another site, or the proxy has no certificate for {fqdn}."
            ),
            Some(C::UnknownIssuer) => "The certificate is not from a trusted authority (self-signed or a staging CA): players get a security warning.".into(),
            _ => "The HTTPS handshake failed: is something other than HTTPS listening on this port?".into(),
        };
    }

    fn get(&self, ctx: &Ctx, url: &str) -> anyhow::Result<Answer> {
        (self.env.http)(&ctx.with_timeout(Duration::from_secs(15)), url)
    }

    fn http(&mut self, ctx: &Ctx, s: &mut Step, base: &str) {
        let a = match self.get(ctx, &format!("{}/api/status", base.trim_end_matches('/'))) {
            Ok(a) => a,
            Err(e) => {
                set(s, FAIL, format!("{e:#}"));
                s.hint =
                    "The connection opens but the request fails: see the TLS step, or a proxy in front of the server."
                        .into();
                return;
            }
        };
        let via = match (a.header("Cf-Ray"), a.header("Server")) {
            (ray, _) if !ray.is_empty() => format!(" via Cloudflare (cf-ray {ray})"),
            (_, srv) if !srv.is_empty() => format!(" from {srv}"),
            _ => String::new(),
        };
        let code = a.status;
        if code == 200 {
            let desc = describe_status(&a.body);
            if desc.starts_with("an answer that is not") {
                set(s, FAIL, format!("200{via}, but {desc}"));
                s.hint =
                    "Another web site answers at this address: the DNS record or the proxy route points elsewhere."
                        .into();
                return;
            }
            s.detail = format!("200{via}: {desc}");
        } else if let Some(h) = cloudflare_error(code) {
            set(s, FAIL, format!("{code}{via}"));
            s.hint = h.into();
        } else if code == 403 && a.body.contains("Cloudflare") {
            set(s, FAIL, "403: nginx refused the connection (CLOUDFLARE_ONLY)");
            s.hint = "The request did not come through Cloudflare: proxy the DNS record (orange cloud).".into();
        } else if (300..400).contains(&code) {
            set(s, FAIL, format!("{code}{via}, redirect to {}", a.header("Location")));
            s.hint =
                "The address redirects elsewhere: check SSL_ENABLED and PUBLIC_PROD_PORT, and the proxy's settings."
                    .into();
        } else if code == 404 {
            set(s, FAIL, format!("404{via}"));
            s.hint = format!(
                "The proxy has no route for {}: with your own Traefik, check its network, entry point and that it reads Docker labels (`vttctl traefik`).",
                self.rep.fqdn
            );
        } else if matches!(code, 502..=504) {
            set(s, FAIL, format!("{code}{via}"));
            s.hint = "The proxy cannot reach FoundryVTT: see the containers and FoundryVTT steps.".into();
        } else {
            set(s, FAIL, format!("{code}{via}: {}", clip(&a.body, 120)));
        }
    }
}

fn same_set(a: &[String], b: &[String]) -> bool {
    let (mut a, mut b) = (a.to_vec(), b.to_vec());
    a.sort();
    b.sort();
    a == b
}

fn cert_error(err: &anyhow::Error) -> Option<&rustls::CertificateError> {
    err.chain().find_map(|e| {
        let rustls_err = e
            .downcast_ref::<rustls::Error>()
            .or_else(|| e.downcast_ref::<io::Error>().and_then(|io| io.get_ref()?.downcast_ref::<rustls::Error>()));
        match rustls_err? {
            rustls::Error::InvalidCertificate(c) => Some(c),
            _ => None,
        }
    })
}

/// Accepts any certificate: only used to describe a broken one.
#[derive(Debug)]
struct AcceptAny(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for AcceptAny {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// Mozilla's root certificates (the ones the HTTP client trusts).
pub fn mozilla_roots() -> rustls::RootCertStore {
    rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() }
}

/// A TLS handshake with `addr` for `fqdn`; returns the server's
/// certificate. With `verify` false any certificate is accepted.
fn handshake(ctx: &Ctx, env: &Env<'_>, fqdn: &str, addr: &str, verify: bool) -> anyhow::Result<x509::CertInfo> {
    let ctx = ctx.with_timeout(Duration::from_secs(10));
    let provider = crate::http::provider();
    let builder = rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .context("TLS configuration")?;
    let cfg = if verify {
        let roots = env.root_certs.clone().unwrap_or_else(|| Arc::new(mozilla_roots()));
        builder.with_root_certificates(roots).with_no_client_auth()
    } else {
        builder.dangerous().with_custom_certificate_verifier(Arc::new(AcceptAny(provider))).with_no_client_auth()
    };
    let name = rustls::pki_types::ServerName::try_from(fqdn.to_string()).context("server name")?;
    let mut conn = rustls::ClientConnection::new(Arc::new(cfg), name).context("TLS")?;
    let mut sock = (env.dial)(&ctx, addr).with_context(|| format!("dial {addr}"))?;
    let timeout = ctx.remaining().unwrap_or(Duration::from_secs(10)).max(Duration::from_millis(1));
    sock.set_read_timeout(Some(timeout))?;
    sock.set_write_timeout(Some(timeout))?;
    while conn.is_handshaking() {
        conn.complete_io(&mut sock).map_err(|e| {
            let tls = e.get_ref().and_then(|i| i.downcast_ref::<rustls::Error>()).cloned();
            match tls {
                Some(t) => anyhow::Error::new(t),
                None => anyhow::Error::new(e),
            }
        })?;
    }
    let der = conn.peer_certificates().and_then(|c| c.first()).ok_or_else(|| anyhow!("no certificate"))?;
    x509::parse(der).ok_or_else(|| anyhow!("the server's certificate cannot be read"))
}

/// The server's resolver: the addresses of `host`, without duplicates.
pub fn lookup_host(_ctx: &Ctx, host: &str) -> anyhow::Result<Vec<String>> {
    let addrs = (host, 0).to_socket_addrs().with_context(|| format!("lookup {host}"))?;
    let mut out: Vec<String> = Vec::new();
    for a in addrs {
        let ip = a.ip().to_string();
        if !out.contains(&ip) {
            out.push(ip);
        }
    }
    if out.is_empty() {
        bail!("lookup {host}: no such host");
    }
    Ok(out)
}

/// Open a TCP connection to `ip:port` (or `[ip6]:port`) before `ctx` ends.
pub fn dial(ctx: &Ctx, addr: &str) -> io::Result<TcpStream> {
    let sa: SocketAddr =
        addr.parse().map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, format!("bad address {addr}")))?;
    if let Some(d) = ctx.done() {
        return Err(io::Error::new(io::ErrorKind::TimedOut, d));
    }
    let timeout = ctx.remaining().unwrap_or(Duration::from_secs(30)).max(Duration::from_millis(1));
    TcpStream::connect_timeout(&sa, timeout)
}

/// GET `url` with vttctl's HTTP client, not following redirects.
pub fn http_get(ctx: &Ctx, url: &str) -> anyhow::Result<Answer> {
    let resp = crate::http::get_once(ctx, url, &[("User-Agent", "vttctl-troubleshoot")])?;
    let status = resp.status().as_u16();
    let headers = resp
        .headers()
        .iter()
        .map(|(k, v)| (k.as_str().to_ascii_lowercase(), String::from_utf8_lossy(v.as_bytes()).into_owned()))
        .collect();
    let body = crate::http::read_limited(resp, 64 << 10)?;
    Ok(Answer { status, body: String::from_utf8_lossy(&body).into_owned(), headers })
}

fn query_escape(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(char::from(b)),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// A resolver that asks the DNS-over-HTTPS server at `endpoint` (JSON API)
/// for A and AAAA records.
pub fn doh_lookup(endpoint: String) -> impl Fn(&Ctx, &str) -> anyhow::Result<Vec<String>> {
    move |ctx, host| {
        #[derive(Deserialize)]
        struct Rec {
            #[serde(rename = "type", default)]
            typ: i64,
            #[serde(default)]
            data: String,
        }
        #[derive(Deserialize)]
        struct Ans {
            #[serde(rename = "Status", default)]
            status: i64,
            #[serde(rename = "Answer", default)]
            answer: Vec<Rec>,
        }
        let mut out = Vec::new();
        for typ in ["A", "AAAA"] {
            let url = format!("{endpoint}?name={}&type={typ}", query_escape(host));
            let resp = crate::http::get_with(
                &ctx.with_timeout(Duration::from_secs(10)),
                &url,
                &[("Accept", "application/dns-json")],
            )?;
            let body = crate::http::read_limited(resp, 1 << 20)?;
            let ans: Ans = serde_json::from_slice(&body).context("parse DNS answer")?;
            if ans.status == 3 {
                bail!("no such name (NXDOMAIN)");
            }
            out.extend(
                ans.answer
                    .into_iter()
                    .filter(|a| (a.typ == 1 || a.typ == 28) && netip::parse_addr(&a.data).is_some())
                    .map(|a| a.data),
            );
        }
        if out.is_empty() {
            bail!("no A or AAAA record");
        }
        Ok(out)
    }
}

/// The production services from `docker ps`, with their restart counts.
pub fn prod_containers(ctx: &Ctx, r: &dyn Runner) -> anyhow::Result<Vec<Container>> {
    let out = r.output(
        ctx,
        Cmd::new(
            "docker",
            [
                "ps".to_string(),
                "-a".into(),
                "--filter".into(),
                format!("label=com.docker.compose.project={}", docker::PROD_PROJECT),
                "--format".into(),
                format!(
                    "{{{{.ID}}}}|{{{{.Label \"{}\"}}}}|{{{{.State}}}}|{{{{.Status}}}}",
                    docker::COMPOSE_SERVICE_LABEL
                ),
            ],
        ),
    )?;
    let mut list = Vec::new();
    for line in String::from_utf8_lossy(&out).trim().lines() {
        let f: Vec<&str> = line.splitn(4, '|').collect();
        if f.len() != 4 {
            continue;
        }
        let mut c =
            Container { id: f[0].into(), service: f[1].into(), state: f[2].into(), status: f[3].into(), restarts: 0 };
        if let Ok(n) = r.output(ctx, Cmd::new("docker", ["inspect", "--format", "{{.RestartCount}}", &c.id])) {
            c.restarts = String::from_utf8_lossy(&n).trim().parse().unwrap_or(0);
        }
        list.push(c);
    }
    Ok(list)
}

/// A container's last 30 log lines (standard output and error).
pub fn container_logs(ctx: &Ctx, r: &dyn Runner, id: &str) -> String {
    let buf = crate::execx::Capture::new();
    let (mut o, mut e) = (buf.clone(), buf.clone());
    let mut cmd = Cmd::new("docker", ["logs", "--tail", "30", id]);
    cmd.stdout = Some(&mut o);
    cmd.stderr = Some(&mut e);
    let _ = r.run(ctx, cmd);
    buf.text()
}

/// Render `url` with headless Chromium on the host network (so it reaches
/// the public name exactly like this server does) and write a PNG to
/// `path`. Chromium's DevTools endpoint listens on a random port of
/// 127.0.0.1 only, for the few seconds the container lives. `uid`/`gid`
/// are the user Chromium runs as.
pub fn screenshot(
    ctx: &Ctx,
    r: &dyn Runner,
    log: &crate::logx::Logger,
    url: &str,
    path: &Path,
    (uid, gid): (u32, u32),
) -> anyhow::Result<()> {
    if let Ok(old) = r.output(ctx, Cmd::new("docker", ["ps", "-aq", "--filter", &format!("label={SCREENSHOT_LABEL}")]))
    {
        for id in String::from_utf8_lossy(&old).split_whitespace() {
            let _ = r.output(ctx, Cmd::new("docker", ["rm", "-f", id]));
        }
    }
    let port = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    let name = format!("vttctl-shot-{port}");
    log.info(format!("Rendering {url} with Chromium (the first time downloads its image) ..."));
    r.output(
        ctx,
        Cmd::new(
            "docker",
            [
                "run".to_string(),
                "-d".into(),
                "--rm".into(),
                "--name".into(),
                name.clone(),
                "--label".into(),
                format!("{SCREENSHOT_LABEL}=1"),
                "--network".into(),
                "host".into(),
                "--user".into(),
                format!("{uid}:{gid}"),
                "-e".into(),
                "HOME=/tmp".into(),
                "--entrypoint".into(),
                "/headless-shell/headless-shell".into(),
                SCREENSHOT_IMAGE.into(),
                "--no-sandbox".into(),
                "--disable-dev-shm-usage".into(),
                "--hide-scrollbars".into(),
                format!("--remote-debugging-port={port}"),
                "about:blank".into(),
            ],
        ),
    )
    .context("start chromium")?;
    let png = cdp::capture(
        &ctx.with_timeout(Duration::from_secs(90)),
        &format!("http://127.0.0.1:{port}"),
        url,
        Duration::from_secs(3),
    );
    let _ = r.output(&ctx.without_cancel(), Cmd::new("docker", ["rm", "-f", &name]));
    config::write_file_atomic(path, &png?, 0o644)
}

/// The state of `fqdn`'s certificate in Traefik's `acme.json`.
pub fn certificate_state(path: &Path, fqdn: &str, now: jiff::Timestamp) -> String {
    #[derive(Deserialize)]
    struct Domain {
        #[serde(default)]
        main: String,
    }
    #[derive(Deserialize)]
    struct Cert {
        domain: Domain,
        #[serde(default)]
        certificate: String,
    }
    #[derive(Deserialize)]
    struct Resolver {
        #[serde(rename = "Certificates", default)]
        certificates: Option<Vec<Cert>>,
    }
    let raw = match std::fs::read(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return format!("unknown: {e}"),
        Ok(b) => b,
    };
    if raw.is_empty() {
        return "not requested yet (it is requested on the first HTTPS visit)".into();
    }
    let store: BTreeMap<String, Resolver> = match serde_json::from_slice(&raw) {
        Ok(s) => s,
        Err(e) => return format!("unknown: {e}"),
    };
    let logs = format!("`docker logs {}-traefik-1`", docker::PROD_PROJECT);
    let mut names = Vec::new();
    for r in store.into_values() {
        for cert in r.certificates.unwrap_or_default() {
            if cert.domain.main != fqdn {
                names.push(cert.domain.main);
                continue;
            }
            let Some(pem) = crate::encoding::base64_decode(&cert.certificate) else {
                return "unreadable".into();
            };
            let Some(info) = pem_first_der(&pem).and_then(|d| x509::parse(&d)) else {
                return "unreadable".into();
            };
            let day = info.not_after.strftime("%Y-%m-%d");
            if now > info.not_after {
                return format!("expired on {day} (check {logs})");
            }
            return format!("valid until {day} (Traefik renews it)");
        }
    }
    names.sort();
    let mut msg = format!("not issued yet for {fqdn}: check DNS, ports 80/443 and {logs}");
    if !names.is_empty() {
        msg += &format!(" (has: {})", names.join(", "));
    }
    msg
}

/// The first PEM block's DER bytes.
fn pem_first_der(pem: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(pem).ok()?;
    let start = text.find("-----BEGIN ")?;
    let body = &text[start..];
    let body = &body[body.find('\n')? + 1..];
    let end = body.find("-----END ")?;
    let b64: String = body[..end].chars().filter(|c| !c.is_whitespace()).collect();
    crate::encoding::base64_decode(&b64)
}

/// The report as `vttctl troubleshoot` prints it; `dir` is where the
/// screenshot was saved.
pub fn format_report(rep: &Report, dir: &Path) -> String {
    let mut w = format!("Checking {} (mode {})\n\n", rep.url, rep.mode);
    for s in &rep.steps {
        let mark = match s.status.as_str() {
            OK => "OK  ",
            WARN => "WARN",
            FAIL => "FAIL",
            SKIP => "SKIP",
            _ => "",
        };
        w += &format!("[{mark}] {}: {}\n", s.title, s.detail);
        if !s.hint.is_empty() {
            w += &format!("       -> {}\n", s.hint);
        }
        if !s.log.is_empty() {
            for l in s.log.trim_end_matches('\n').split('\n') {
                w += &format!("       | {l}\n");
            }
        }
    }
    w += &format!("\n{}\n", rep.summary);
    if !rep.screenshot.is_empty() {
        w += &format!("Screenshot: {}\n", dir.join(&rep.screenshot).display());
    }
    w
}
