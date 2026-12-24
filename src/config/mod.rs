//! Loads, validates and writes the vttctl `.env` file, and resolves the
//! paths of the vttctl home directory, `~/.vttctl` by default (port of
//! `internal/config`).

mod dotenv;
mod help;
mod paths;
#[cfg(test)]
mod tests;

use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::Context;
use regex::Regex;

use crate::netip::{self, Prefix};

pub use help::{HELP, KeyInfo};
pub use paths::{DIR_NAME, Paths, resolve_home, resolve_home_with};

/// The `.env` file does not exist (`load` returns the defaults with it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotFound(pub String);

impl fmt::Display for NotFound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: .env file not found", self.0)
    }
}

impl std::error::Error for NotFound {}

/// Whether `err` (or its cause) is a [`NotFound`].
pub fn is_not_found(err: &anyhow::Error) -> bool {
    err.chain().any(|e| e.is::<NotFound>())
}

/// Keys in the order they are written to `.env`.
pub const KEYS: [&str; 21] = [
    "NGINX_PROD_PORT",
    "NGINX_DEV_PORT",
    "PUBLIC_PROD_PORT",
    "SSL_ENABLED",
    "HOSTNAME",
    "DOMAIN",
    "DEFAULT_VER",
    "TIMEZONE",
    "FOUNDRY_UID",
    "FOUNDRY_GID",
    "DEV_ENABLED",
    "WEB_ADMIN",
    "TRUSTED_PROXIES",
    "TRAEFIK",
    "TRAEFIK_NETWORK",
    "TRAEFIK_ENTRYPOINT",
    "TRAEFIK_CERTRESOLVER",
    "ACME_EMAIL",
    "ACME_CA_SERVER",
    "CLOUDFLARE_ONLY",
    "DEV_VER",
];

/// TRAEFIK=external: FoundryVTT is published through a Traefik that vttctl
/// does not manage, with Docker labels. The default; with the default
/// network and entry point it matches vttctl before 1.0.
pub const TRAEFIK_EXTERNAL: &str = "external";
/// TRAEFIK=managed: vttctl runs Traefik on ports 80 and 443 with a Let's
/// Encrypt certificate.
pub const TRAEFIK_MANAGED: &str = "managed";
/// TRAEFIK=off: FoundryVTT is published only on NGINX_PROD_PORT.
pub const TRAEFIK_OFF: &str = "off";

/// Let's Encrypt's production directory.
pub const DEFAULT_ACME_SERVER: &str = "https://acme-v02.api.letsencrypt.org/directory";

static VERSION_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d+\.\d+$").unwrap());
static DOMAIN_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]+(\.[A-Za-z0-9_-]+)*\.?$").unwrap());
static NETWORK_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$").unwrap());
static NAME_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$").unwrap());
static EMAIL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)+$").unwrap());
static URL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^https?://[A-Za-z0-9.-]+(:[0-9]+)?(/[A-Za-z0-9._~/-]*)?$").unwrap());

/// The content of `.env`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// NGINX_PROD_PORT: host port nginx listens on.
    pub nginx_prod_port: i64,
    /// NGINX_DEV_PORT: host port of the development instance.
    pub nginx_dev_port: i64,
    /// PUBLIC_PROD_PORT: port players connect to.
    pub public_prod_port: i64,
    /// SSL_ENABLED: a proxy in front terminates HTTPS.
    pub ssl_enabled: bool,
    /// HOSTNAME: host part of the public name (read only from `.env`).
    pub hostname: String,
    /// DOMAIN: domain part of the public name.
    pub domain: String,
    /// DEFAULT_VER: the FoundryVTT version `start` runs.
    pub default_ver: String,
    /// TIMEZONE baked into the image.
    pub timezone: String,
    /// FOUNDRY_UID FoundryVTT runs as.
    pub foundry_uid: i64,
    /// FOUNDRY_GID FoundryVTT runs as.
    pub foundry_gid: i64,
    /// DEV_ENABLED: also run the development instance.
    pub dev_enabled: bool,
    /// WEB_ADMIN: run the agent behind the /admin web interface.
    pub web_admin: bool,
    /// TRUSTED_PROXIES: reverse proxies (addresses or CIDRs, comma
    /// separated) whose X-Forwarded-For identifies the client for the
    /// failed-login lockout. Empty trusts no proxy.
    pub trusted_proxies: String,
    /// TRAEFIK: [`TRAEFIK_EXTERNAL`], [`TRAEFIK_MANAGED`] or [`TRAEFIK_OFF`].
    pub traefik: String,
    /// TRAEFIK_NETWORK: the Docker network an external Traefik reaches
    /// nginx on.
    pub traefik_network: String,
    /// TRAEFIK_ENTRYPOINT: the external Traefik's entry point.
    pub traefik_entrypoint: String,
    /// TRAEFIK_CERTRESOLVER: the external Traefik's certificate resolver;
    /// empty uses Traefik's default certificate.
    pub traefik_cert_resolver: String,
    /// ACME_EMAIL: optional Let's Encrypt contact (managed Traefik).
    pub acme_email: String,
    /// ACME_CA_SERVER: overrides the ACME directory (managed Traefik).
    pub acme_ca_server: String,
    /// CLOUDFLARE_ONLY: accept connections only from Cloudflare's proxies
    /// (and loopback and private addresses).
    pub cloudflare_only: bool,
    /// DEV_VER: the development instance's version; empty runs DEFAULT_VER.
    pub dev_ver: String,
}

impl Default for Config {
    /// The configuration used for keys missing from `.env`.
    fn default() -> Self {
        Config {
            nginx_prod_port: 30000,
            nginx_dev_port: 9043,
            public_prod_port: 30000,
            ssl_enabled: false,
            hostname: "vtt".into(),
            domain: "localhost".into(),
            default_ver: String::new(),
            timezone: "UTC".into(),
            foundry_uid: 3000,
            foundry_gid: 3000,
            dev_enabled: false,
            web_admin: true,
            trusted_proxies: String::new(),
            traefik: TRAEFIK_EXTERNAL.into(),
            traefik_network: "frontend".into(),
            traefik_entrypoint: "web".into(),
            traefik_cert_resolver: String::new(),
            acme_email: String::new(),
            acme_ca_server: String::new(),
            cloudflare_only: false,
            dev_ver: String::new(),
        }
    }
}

fn parse_bool(key: &str, v: &str) -> anyhow::Result<bool> {
    match v.to_lowercase().as_str() {
        "1" | "t" | "true" => Ok(true),
        "0" | "f" | "false" => Ok(false),
        _ => anyhow::bail!("{key}: {v:?} is not true or false"),
    }
}

fn parse_int(key: &str, v: &str) -> anyhow::Result<i64> {
    v.parse().map_err(|_| anyhow::anyhow!("{key}: {v:?} is not a number"))
}

impl Config {
    /// The configuration used for keys missing from `.env`.
    pub fn defaults() -> Self {
        Config::default()
    }

    /// The FoundryVTT version the development instance runs.
    pub fn dev_version(&self) -> &str {
        if self.dev_ver.is_empty() { &self.default_ver } else { &self.dev_ver }
    }

    /// ACME_CA_SERVER, or Let's Encrypt's production directory.
    pub fn acme_server(&self) -> &str {
        if self.acme_ca_server.is_empty() { DEFAULT_ACME_SERVER } else { &self.acme_ca_server }
    }

    /// The public host name: HOSTNAME.DOMAIN, or whichever is set. It never
    /// falls back to the machine's host name.
    pub fn fqdn(&self) -> String {
        match (self.hostname.is_empty(), self.domain.is_empty()) {
            (false, false) => format!("{}.{}", self.hostname, self.domain),
            (_, false) => self.domain.clone(),
            (false, true) => self.hostname.clone(),
            (true, true) => "localhost".into(),
        }
    }

    /// "https" when SSL is enabled, else "http".
    pub fn web_proto(&self) -> &'static str {
        if self.ssl_enabled { "https" } else { "http" }
    }

    /// The URL players use to reach FoundryVTT.
    pub fn public_url(&self) -> String {
        let mut u = format!("{}://{}", self.web_proto(), self.fqdn());
        let default_port = if self.ssl_enabled { 443 } else { 80 };
        if self.public_prod_port != default_port {
            u.push_str(&format!(":{}", self.public_prod_port));
        }
        u
    }

    /// The configuration as `.env` values, in [`KEYS`] order.
    pub fn values(&self) -> Vec<(&'static str, String)> {
        KEYS.iter().map(|k| (*k, self.get(k).unwrap_or_default())).collect()
    }

    /// One key in its `.env` form (`None` for unknown keys).
    pub fn get(&self, key: &str) -> Option<String> {
        Some(match key {
            "NGINX_PROD_PORT" => self.nginx_prod_port.to_string(),
            "NGINX_DEV_PORT" => self.nginx_dev_port.to_string(),
            "PUBLIC_PROD_PORT" => self.public_prod_port.to_string(),
            "SSL_ENABLED" => self.ssl_enabled.to_string(),
            "HOSTNAME" => self.hostname.clone(),
            "DOMAIN" => self.domain.clone(),
            "DEFAULT_VER" => self.default_ver.clone(),
            "TIMEZONE" => self.timezone.clone(),
            "FOUNDRY_UID" => self.foundry_uid.to_string(),
            "FOUNDRY_GID" => self.foundry_gid.to_string(),
            "DEV_ENABLED" => self.dev_enabled.to_string(),
            "WEB_ADMIN" => self.web_admin.to_string(),
            "TRUSTED_PROXIES" => self.trusted_proxies.clone(),
            "TRAEFIK" => self.traefik.clone(),
            "TRAEFIK_NETWORK" => self.traefik_network.clone(),
            "TRAEFIK_ENTRYPOINT" => self.traefik_entrypoint.clone(),
            "TRAEFIK_CERTRESOLVER" => self.traefik_cert_resolver.clone(),
            "ACME_EMAIL" => self.acme_email.clone(),
            "ACME_CA_SERVER" => self.acme_ca_server.clone(),
            "CLOUDFLARE_ONLY" => self.cloudflare_only.to_string(),
            "DEV_VER" => self.dev_ver.clone(),
            _ => return None,
        })
    }

    /// Assign one key from its string form. An empty value keeps the
    /// default; unknown keys are ignored.
    pub fn set(&mut self, key: &str, value: &str) -> anyhow::Result<()> {
        let v = value.trim();
        if v.is_empty() {
            return Ok(());
        }
        match key {
            "NGINX_PROD_PORT" => self.nginx_prod_port = parse_int(key, v)?,
            "NGINX_DEV_PORT" => self.nginx_dev_port = parse_int(key, v)?,
            "PUBLIC_PROD_PORT" => self.public_prod_port = parse_int(key, v)?,
            "SSL_ENABLED" => self.ssl_enabled = parse_bool(key, v)?,
            "HOSTNAME" => self.hostname = v.into(),
            "DOMAIN" => self.domain = v.into(),
            "DEFAULT_VER" => self.default_ver = v.into(),
            "TIMEZONE" => self.timezone = v.into(),
            "FOUNDRY_UID" => self.foundry_uid = parse_int(key, v)?,
            "FOUNDRY_GID" => self.foundry_gid = parse_int(key, v)?,
            "DEV_ENABLED" => self.dev_enabled = parse_bool(key, v)?,
            "WEB_ADMIN" => self.web_admin = parse_bool(key, v)?,
            "TRUSTED_PROXIES" => self.trusted_proxies = v.into(),
            "TRAEFIK" => self.traefik = v.to_lowercase(),
            "TRAEFIK_NETWORK" => self.traefik_network = v.into(),
            "TRAEFIK_ENTRYPOINT" => self.traefik_entrypoint = v.into(),
            "TRAEFIK_CERTRESOLVER" => self.traefik_cert_resolver = v.into(),
            "ACME_EMAIL" => self.acme_email = v.into(),
            "ACME_CA_SERVER" => self.acme_ca_server = v.into(),
            "CLOUDFLARE_ONLY" => self.cloudflare_only = parse_bool(key, v)?,
            "DEV_VER" => self.dev_ver = v.into(),
            _ => {}
        }
        Ok(())
    }

    /// Check value ranges and formats. All problems are reported, one per
    /// line.
    pub fn validate(&self) -> anyhow::Result<()> {
        let mut errs: Vec<String> = Vec::new();
        for (name, p) in [
            ("NGINX_PROD_PORT", self.nginx_prod_port),
            ("NGINX_DEV_PORT", self.nginx_dev_port),
            ("PUBLIC_PROD_PORT", self.public_prod_port),
        ] {
            if !(1..=65535).contains(&p) {
                errs.push(format!("{name}: {p} is not a valid port"));
            }
        }
        for (name, id) in [("FOUNDRY_UID", self.foundry_uid), ("FOUNDRY_GID", self.foundry_gid)] {
            if !(1000..=65535).contains(&id) {
                errs.push(format!("{name}: {id} must be between 1000 and 65535"));
            }
        }
        if !self.default_ver.is_empty() && !VERSION_RE.is_match(&self.default_ver) {
            errs.push(format!("DEFAULT_VER: {:?} must look like 13.346", self.default_ver));
        }
        if !self.dev_ver.is_empty() && !VERSION_RE.is_match(&self.dev_ver) {
            errs.push(format!("DEV_VER: {:?} must look like 13.346", self.dev_ver));
        }
        if !self.hostname.is_empty() && !self.hostname.chars().all(|c| c == '-' || c.is_ascii_alphanumeric()) {
            errs.push(format!("HOSTNAME: {:?} may only contain letters, digits and '-'", self.hostname));
        }
        if !self.domain.is_empty() && !DOMAIN_RE.is_match(&self.domain) {
            errs.push(format!("DOMAIN: {:?} may only contain letters, digits, '-', '_' and '.'", self.domain));
        }
        if let Err(e) = parse_trusted_proxies(&self.trusted_proxies) {
            errs.push(format!("TRUSTED_PROXIES: {e}"));
        }
        errs.extend(self.validate_traefik());
        if errs.is_empty() { Ok(()) } else { Err(anyhow::anyhow!(errs.join("\n"))) }
    }

    fn validate_traefik(&self) -> Vec<String> {
        let mut errs = Vec::new();
        if ![TRAEFIK_EXTERNAL, TRAEFIK_MANAGED, TRAEFIK_OFF].contains(&self.traefik.as_str()) {
            errs.push(format!("TRAEFIK: {:?} must be external, managed or off", self.traefik));
        }
        if !NETWORK_RE.is_match(&self.traefik_network) {
            errs.push(format!("TRAEFIK_NETWORK: {:?} is not a Docker network name", self.traefik_network));
        }
        if !NAME_RE.is_match(&self.traefik_entrypoint) {
            errs.push(format!(
                "TRAEFIK_ENTRYPOINT: {:?} may only contain letters, digits, '-' and '_'",
                self.traefik_entrypoint
            ));
        }
        if !self.traefik_cert_resolver.is_empty() && !NAME_RE.is_match(&self.traefik_cert_resolver) {
            errs.push(format!(
                "TRAEFIK_CERTRESOLVER: {:?} may only contain letters, digits, '-' and '_'",
                self.traefik_cert_resolver
            ));
        }
        if !self.acme_email.is_empty() && !EMAIL_RE.is_match(&self.acme_email) {
            errs.push(format!("ACME_EMAIL: {:?} is not an email address", self.acme_email));
        }
        if !self.acme_ca_server.is_empty() && !URL_RE.is_match(&self.acme_ca_server) {
            errs.push(format!("ACME_CA_SERVER: {:?} is not an http(s) URL", self.acme_ca_server));
        }
        if self.cloudflare_only && self.traefik == TRAEFIK_EXTERNAL {
            errs.push(
                "CLOUDFLARE_ONLY needs TRAEFIK=off or managed: with your own Traefik, restrict the source addresses there (ipAllowList)"
                    .into(),
            );
        }
        if self.traefik == TRAEFIK_MANAGED {
            if !self.ssl_enabled || self.public_prod_port != 443 {
                errs.push(
                    "TRAEFIK=managed serves HTTPS on port 443: set SSL_ENABLED=true and PUBLIC_PROD_PORT=443".into(),
                );
            }
            let f = self.fqdn();
            if !public_name(&f) {
                errs.push(format!(
                    "TRAEFIK=managed needs a public DNS name for the Let's Encrypt certificate, not {f:?}: set HOSTNAME and DOMAIN"
                ));
            }
            if self.nginx_prod_port == 80 || self.nginx_prod_port == 443 {
                errs.push(format!("NGINX_PROD_PORT: {} is used by Traefik with TRAEFIK=managed", self.nginx_prod_port));
            }
        }
        errs
    }
}

/// Whether `name` can have a public certificate: a DNS name with a dot
/// that is not an IP address or a local-only name.
pub fn public_name(name: &str) -> bool {
    let lower = name.to_lowercase();
    let name = lower.strip_suffix('.').unwrap_or(&lower);
    if netip::parse_addr(name).is_some() || !name.contains('.') {
        return false;
    }
    ![".localhost", ".local", ".internal", ".lan", ".home.arpa", ".test", ".invalid", ".example"]
        .iter()
        .any(|l| name.ends_with(l))
}

/// Parse a comma-separated list of IP addresses and CIDR prefixes. An
/// empty string is an empty list.
pub fn parse_trusted_proxies(s: &str) -> Result<Vec<Prefix>, String> {
    let mut out = Vec::new();
    for f in s.split(',').map(str::trim).filter(|f| !f.is_empty()) {
        if let Some(p) = Prefix::parse(f) {
            out.push(p.masked());
        } else if let Some(a) = netip::parse_addr(f) {
            out.push(Prefix::host(a));
        } else {
            return Err(format!("{f:?} is not an IP address or CIDR"));
        }
    }
    Ok(out)
}

/// Read `path`. Missing keys keep their defaults. The configuration is
/// returned even with an error: a missing file gives the defaults and a
/// [`NotFound`] error.
pub fn load(path: &Path) -> (Config, anyhow::Result<()>) {
    let mut c = Config::default();
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return (c, Err(NotFound(path.display().to_string()).into()));
        }
        Err(e) => return (c, Err(anyhow::anyhow!("read {}: {e}", path.display()))),
    };
    let m = match dotenv::parse(&text) {
        Ok(m) => m,
        Err(e) => return (c, Err(anyhow::anyhow!("{}: {e}", path.display()))),
    };
    for k in KEYS {
        if let Err(e) = c.set(k, m.get(k).map_or("", String::as_str)) {
            return (c, Err(e.context(path.display().to_string())));
        }
    }
    let r = c.validate().with_context(|| path.display().to_string());
    (c, r)
}

/// Write the whole configuration to `path`, with `header` as comments.
pub fn save(path: &Path, c: &Config, header: &str) -> anyhow::Result<()> {
    let mut b = String::new();
    if !header.is_empty() {
        for line in header.trim_end_matches('\n').split('\n') {
            b.push_str(&format!("# {line}\n"));
        }
    }
    for (k, v) in c.values() {
        b.push_str(&format!("{k}={v}\n"));
    }
    write_file_atomic(path, b.as_bytes(), 0o644)
}

/// Update one key in an existing `.env`, keeping every other line
/// (comments included). The key is appended if absent.
pub fn set_key(path: &Path, key: &str, value: &str) -> anyhow::Result<()> {
    let data = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let mut out = String::with_capacity(data.len() + key.len() + value.len() + 2);
    let mut found = false;
    for line in data.lines() {
        let t = line.trim();
        let t = t.strip_prefix("export ").unwrap_or(t).trim();
        if !found && t.starts_with(&format!("{key}=")) {
            out.push_str(&format!("{key}={value}\n"));
            found = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !found {
        out.push_str(&format!("{key}={value}\n"));
    }
    let perm = fs::metadata(path)?.permissions().mode() & 0o7777;
    write_file_atomic(path, out.as_bytes(), perm)
}

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Write `data` to a temporary file in the same directory and rename it
/// over `path`, so readers never see a partial file.
pub fn write_file_atomic(path: &Path, data: &[u8], mode: u32) -> anyhow::Result<()> {
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let base = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (tmp, mut f) = loop {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
        let tmp = dir.join(format!(".{base}.{}{nanos:09}{n}.tmp", std::process::id()));
        match fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(f) => break (tmp, f),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("create {}", tmp.display())),
        }
    };
    let result = (|| -> io::Result<()> {
        f.write_all(data)?;
        f.set_permissions(fs::Permissions::from_mode(mode))?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.with_context(|| format!("write {}", path.display()))
}
