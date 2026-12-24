//! Connects vttctl to Traefik: finds a Traefik already running on the host,
//! renders the Compose override that publishes nginx through it
//! (TRAEFIK=external) or runs vttctl's own Traefik on ports 80 and 443
//! (TRAEFIK=managed), and the managed Traefik's dynamic configuration.

use std::collections::BTreeSet;

use anyhow::{Context, anyhow, bail};
use serde::Deserialize;

use crate::cloudflare;
use crate::config::{Config, TRAEFIK_EXTERNAL, TRAEFIK_MANAGED};
use crate::ctx::Ctx;
use crate::execx::{Cmd, Runner};
use crate::netip::Prefix;

/// The managed Traefik, pinned by digest. Dependabot cannot see it: update
/// it by hand (the docker tests check the pin).
pub const IMAGE: &str = "traefik:v3.8.3@sha256:1b619d8d1a5b81c0669c88bb131d09e8fbf578f5105e6d4bc516121ef7db0a09";
/// Compose service and DNS name of the managed Traefik.
pub const SERVICE: &str = "traefik";
/// Compose profile that enables the managed Traefik.
pub const PROFILE: &str = "traefik";
/// The managed Traefik's Let's Encrypt certificate resolver.
pub const RESOLVER: &str = "letsencrypt";
/// Traefik router and service for FoundryVTT.
pub const ROUTER: &str = "vttctl";

const HTTP_PORT: u16 = 8000;
const HTTPS_PORT: u16 = 8443;

/// Cloudflare ranges as strings, when CLOUDFLARE_ONLY applies.
fn cloudflare_ips(c: &Config, cf: &[Prefix]) -> Option<Vec<String>> {
    (c.cloudflare_only && !cf.is_empty()).then(|| cf.iter().map(|p| p.to_string()).collect())
}

/// The Compose override for the production project. The values come from a
/// validated config and parsed ranges, so they cannot break out of the YAML
/// strings or the Host rule.
pub fn override_file(c: &Config, cf: &[Prefix]) -> anyhow::Result<Vec<u8>> {
    c.validate()?;
    let r = ROUTER;
    let mut l: Vec<String> = vec![
        format!("# Managed by vttctl: generated from .env (TRAEFIK={}) by", c.traefik),
        "# `vttctl start`. Do not edit; your changes will be overwritten.".into(),
    ];
    if c.traefik == TRAEFIK_EXTERNAL {
        l.extend([
            "services:".into(),
            "  web:".into(),
            "    labels:".into(),
            "      - \"traefik.enable=true\"".into(),
            format!("      - \"traefik.docker.network={}\"", c.traefik_network),
            format!("      - \"traefik.http.routers.{r}.entrypoints={}\"", c.traefik_entrypoint),
            format!("      - \"traefik.http.routers.{r}.rule=Host(`{}`)\"", c.fqdn()),
            format!("      - \"traefik.http.routers.{r}.service={r}\""),
        ]);
        if c.ssl_enabled {
            l.push(format!("      - \"traefik.http.routers.{r}.tls=true\""));
        }
        if !c.traefik_cert_resolver.is_empty() {
            l.push(format!("      - \"traefik.http.routers.{r}.tls.certresolver={}\"", c.traefik_cert_resolver));
        }
        l.push(format!("      - \"traefik.http.services.{r}.loadbalancer.server.port=80\""));
        if c.traefik_network != "frontend" {
            l.extend([
                "    networks:".into(),
                "      - traefik".into(),
                "networks:".into(),
                "  traefik:".into(),
                "    external: true".into(),
                format!("    name: {}", c.traefik_network),
            ]);
        }
    } else if c.traefik == TRAEFIK_MANAGED {
        let res = RESOLVER;
        l.extend(
            [
                "services:",
                "  traefik:",
                "    # Terminates HTTPS for FoundryVTT with a Let's Encrypt certificate and",
                "    # redirects HTTP to HTTPS. Its routes come from a file that vttctl",
                "    # writes, so it has no Docker socket. Ports 80 and 443 are published",
                "    # to unprivileged container ports.",
                "    profiles: [\"traefik\"]",
            ]
            .map(String::from),
        );
        l.push(format!("    image: {IMAGE}"));
        l.extend(
            [
                "    restart: always",
                "    user: \"${VTTCTL_UID}:${VTTCTL_GID}\"",
                "    read_only: true",
                "    cap_drop: [\"ALL\"]",
                "    security_opt: [\"no-new-privileges:true\"]",
                "    command:",
                "      - \"--global.checknewversion=false\"",
                "      - \"--global.sendanonymoususage=false\"",
                "      - \"--log.level=INFO\"",
            ]
            .map(String::from),
        );
        l.extend([
            format!("      - \"--entrypoints.web.address=:{HTTP_PORT}\""),
            "      - \"--entrypoints.web.http.redirections.entrypoint.to=:443\"".into(),
            "      - \"--entrypoints.web.http.redirections.entrypoint.scheme=https\"".into(),
            "      - \"--entrypoints.web.http.redirections.entrypoint.permanent=true\"".into(),
            format!("      - \"--entrypoints.websecure.address=:{HTTPS_PORT}\""),
        ]);
        if let Some(ips) = cloudflare_ips(c, cf) {
            let ips = ips.join(",");
            l.extend([
                "      # CLOUDFLARE_ONLY: keep Cloudflare's X-Forwarded-For so nginx and the".into(),
                "      # login lockout see the player's address.".into(),
                format!("      - \"--entrypoints.web.forwardedheaders.trustedips={ips}\""),
                format!("      - \"--entrypoints.websecure.forwardedheaders.trustedips={ips}\""),
            ]);
        }
        l.extend([
            "      # /admin upload chunks and big /backups downloads take a while on".into(),
            "      # slow links; Traefik's 60 s default read timeout would cut them.".into(),
            "      - \"--entrypoints.websecure.transport.respondingtimeouts.readtimeout=15m\"".into(),
            format!("      - \"--certificatesresolvers.{res}.acme.storage=/acme/acme.json\""),
            format!("      - \"--certificatesresolvers.{res}.acme.httpchallenge.entrypoint=web\""),
            format!("      - \"--certificatesresolvers.{res}.acme.caserver={}\"", c.acme_server()),
        ]);
        if !c.acme_email.is_empty() {
            l.push(format!("      - \"--certificatesresolvers.{res}.acme.email={}\"", c.acme_email));
        }
        l.extend([
            "      - \"--providers.file.directory=/dynamic\"".into(),
            "      - \"--providers.file.watch=true\"".into(),
            "    ports:".into(),
            format!("      - \"80:{HTTP_PORT}/tcp\""),
            format!("      - \"443:{HTTPS_PORT}/tcp\""),
        ]);
        l.extend(
            [
                "    volumes:",
                "      - ${VTTCTL_HOME}/traefik/dynamic:/dynamic:ro",
                "      - ${VTTCTL_HOME}/traefik/acme:/acme",
                "    networks:",
                "      - backend",
                "  auth:",
                "    environment:",
                "      # The login lockout trusts X-Forwarded-For only from this Traefik.",
            ]
            .map(String::from),
        );
        l.push(format!("      - TRUSTED_PROXY_HOSTS={SERVICE}"));
    } else {
        l.push("services: {}".into());
    }
    Ok((l.join("\n") + "\n").into_bytes())
}

/// The managed Traefik's routes to nginx.
pub fn dynamic(c: &Config, cf: &[Prefix]) -> anyhow::Result<Vec<u8>> {
    c.validate()?;
    let r = ROUTER;
    let ips = cloudflare_ips(c, cf);
    let mw = if ips.is_some() { format!("\"{r}-cloudflare\", \"{r}-hsts\"") } else { format!("\"{r}-hsts\"") };
    let mut l = vec![
        "# Managed by vttctl: generated from .env by `vttctl start`. Do not edit.".to_string(),
        "http:".into(),
        "  routers:".into(),
        format!("    {r}:"),
        format!("      rule: \"Host(`{}`)\"", c.fqdn()),
        "      entryPoints: [\"websecure\"]".into(),
        format!("      service: {r}"),
        format!("      middlewares: [{mw}]"),
        "      tls:".into(),
        format!("        certResolver: {RESOLVER}"),
        "  middlewares:".into(),
        format!("    {r}-hsts:"),
        "      headers:".into(),
        "        stsSeconds: 31536000".into(),
    ];
    if let Some(ips) = ips {
        l.extend([
            "    # CLOUDFLARE_ONLY: only Cloudflare's proxies, this server and private".into(),
            "    # networks may connect.".into(),
            format!("    {r}-cloudflare:"),
            "      ipAllowList:".into(),
            "        sourceRange:".into(),
        ]);
        for s in cloudflare::LOCAL.iter().map(|s| s.to_string()).chain(ips) {
            l.push(format!("          - \"{s}\""));
        }
    }
    l.extend([
        "  services:".into(),
        format!("    {r}:"),
        "      loadBalancer:".into(),
        "        servers:".into(),
        "          - url: \"http://web:80\"".into(),
    ]);
    Ok((l.join("\n") + "\n").into_bytes())
}

/// A Traefik entry point found in a container's arguments.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Entrypoint {
    /// Name.
    pub name: String,
    /// Address, e.g. ":443".
    pub address: String,
}

impl Entrypoint {
    /// Whether it listens on port 443.
    pub fn https(&self) -> bool {
        self.address.ends_with(":443")
    }
}

/// A Traefik container found on the host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Instance {
    /// Container ID.
    pub id: String,
    /// Name without '/'.
    pub name: String,
    /// Image.
    pub image: String,
    /// Networks (not host or none), sorted.
    pub networks: Vec<String>,
    /// Entry points from its flags.
    pub entrypoints: Vec<Entrypoint>,
    /// Certificate resolvers from its flags.
    pub resolvers: Vec<String>,
    /// False when the flags show Traefik does not read Docker labels.
    pub docker_provider: bool,
    /// Traefik reads a configuration file: entry points and resolvers are
    /// not known.
    pub from_file: bool,
}

impl Instance {
    /// A one-line summary for prompts.
    pub fn describe(&self) -> String {
        let eps: Vec<String> = self.entrypoints.iter().map(|e| format!("{}({})", e.name, e.address)).collect();
        let mut s = format!("{} ({}), networks: {}", self.name, self.image, self.networks.join(", "));
        if !eps.is_empty() {
            s += &format!("; entry points: {}", eps.join(", "));
        }
        if !self.resolvers.is_empty() {
            s += &format!("; certificate resolvers: {}", self.resolvers.join(", "));
        }
        if self.from_file {
            s += "; configured with a file";
        }
        s
    }
}

/// Running Traefik containers other than vttctl's own.
pub fn detect(ctx: &Ctx, r: &dyn Runner, own_project: &str) -> anyhow::Result<Vec<Instance>> {
    let out = r
        .output(
            ctx,
            Cmd::new("docker", ["ps", "--format", "{{.ID}}\t{{.Image}}\t{{.Label \"com.docker.compose.project\"}}"]),
        )
        .map_err(|e| anyhow!("list containers: {e:#}"))?;
    let mut found = Vec::new();
    for line in String::from_utf8_lossy(&out).trim().lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 2 || !is_traefik_image(f[1]) || (f.len() > 2 && f[2] == own_project) {
            continue;
        }
        let raw =
            r.output(ctx, Cmd::new("docker", ["inspect", f[0]])).map_err(|e| anyhow!("inspect {}: {e:#}", f[0]))?;
        found.push(parse_inspect(&raw)?);
    }
    Ok(found)
}

/// traefik, library/traefik, any registry's .../traefik, with a tag or
/// digest.
pub fn is_traefik_image(r: &str) -> bool {
    let mut r = r.split('@').next().unwrap_or("");
    if let Some(i) = r.rfind(':')
        && r.rfind('/').is_none_or(|s| i > s)
    {
        r = &r[..i];
    }
    r == "traefik" || r.ends_with("/traefik")
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Inspect {
    #[serde(rename = "Id", default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    args: Option<Vec<String>>,
    #[serde(default)]
    config: InspectConfig,
    #[serde(default)]
    network_settings: InspectNet,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
struct InspectConfig {
    #[serde(default)]
    image: String,
    #[serde(default)]
    cmd: Option<Vec<String>>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
struct InspectNet {
    #[serde(default)]
    networks: Option<serde_json::Map<String, serde_json::Value>>,
}

fn parse_inspect(raw: &[u8]) -> anyhow::Result<Instance> {
    let v: Vec<Inspect> = serde_json::from_slice(raw).context("parse docker inspect")?;
    if v.len() != 1 {
        bail!("docker inspect returned {} containers", v.len());
    }
    let c = v.into_iter().next().ok_or_else(|| anyhow!("docker inspect returned no container"))?;
    let mut inst = Instance {
        id: c.id,
        name: c.name.trim_start_matches('/').to_string(),
        image: c.config.image,
        docker_provider: true,
        ..Default::default()
    };
    inst.networks = c
        .network_settings
        .networks
        .unwrap_or_default()
        .keys()
        .filter(|n| *n != "host" && *n != "none")
        .cloned()
        .collect();
    inst.networks.sort();
    let args = match c.args {
        Some(a) if !a.is_empty() => a,
        _ => c.config.cmd.unwrap_or_default(),
    };
    let mut flags = 0;
    let mut resolvers = BTreeSet::new();
    let mut docker = false;
    for a in &args {
        let a = a.trim_start_matches('-');
        let (key, val) = a.split_once('=').unwrap_or((a, ""));
        let lk = key.to_lowercase();
        if lk.starts_with("configfile") {
            inst.from_file = true;
        } else if lk.starts_with("entrypoints.") && lk.ends_with(".address") && key.len() >= 20 {
            let name = &key["entrypoints.".len()..key.len() - ".address".len()];
            if !name.contains('.') {
                inst.entrypoints.push(Entrypoint { name: name.into(), address: val.into() });
            }
        } else if lk.starts_with("certificatesresolvers.") {
            if let Some((name, _)) = key["certificatesresolvers.".len()..].split_once('.') {
                resolvers.insert(name.to_string());
            }
        } else if lk.starts_with("providers.docker") {
            docker = true;
        }
        if key.contains('.') {
            flags += 1;
        }
    }
    // Without flags Traefik reads /etc/traefik/traefik.y(a)ml or .toml.
    if flags == 0 {
        inst.from_file = true;
    }
    if !inst.from_file && !docker {
        inst.docker_provider = false;
    }
    inst.resolvers = resolvers.into_iter().collect();
    Ok(inst)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{DEFAULT_ACME_SERVER, TRAEFIK_OFF};
    use crate::execx::{Fake, Response};

    fn cfg(mode: &str) -> Config {
        let mut c =
            Config { traefik: mode.into(), hostname: "vtt".into(), domain: "example.com".into(), ..Config::default() };
        if mode == TRAEFIK_MANAGED {
            c.ssl_enabled = true;
            c.public_prod_port = 443;
        }
        c
    }

    fn s(b: anyhow::Result<Vec<u8>>) -> String {
        String::from_utf8(b.unwrap()).unwrap()
    }

    fn golden(name: &str) -> String {
        std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/traefik").join(name))
            .unwrap()
    }

    /// Byte-identical to what the Go implementation wrote.
    #[test]
    fn matches_go_goldens() {
        let cf = cloudflare::parse("173.245.48.0/20\n2400:cb00::/32").unwrap();
        let mut ext2 = cfg(TRAEFIK_EXTERNAL);
        ext2.traefik_network = "src_default".into();
        ext2.traefik_entrypoint = "websecure".into();
        ext2.traefik_cert_resolver = "le".into();
        ext2.ssl_enabled = true;
        ext2.public_prod_port = 443;
        let mut man = cfg(TRAEFIK_MANAGED);
        man.acme_email = "gm@example.com".into();
        let mut mancf = cfg(TRAEFIK_MANAGED);
        mancf.cloudflare_only = true;
        for (name, c) in [
            ("external", cfg(TRAEFIK_EXTERNAL)),
            ("external-https", ext2),
            ("managed", man),
            ("managed-cloudflare", mancf),
            ("off", cfg(TRAEFIK_OFF)),
        ] {
            assert_eq!(s(override_file(&c, &cf)), golden(&format!("override-{name}.yml")), "override {name}");
            assert_eq!(s(dynamic(&c, &cf)), golden(&format!("dynamic-{name}.yml")), "dynamic {name}");
        }
    }

    #[test]
    fn external_defaults_and_https() {
        let out = s(override_file(&cfg(TRAEFIK_EXTERNAL), &[]));
        for want in [
            "\"traefik.enable=true\"",
            "\"traefik.docker.network=frontend\"",
            "\"traefik.http.routers.vttctl.entrypoints=web\"",
            "\"traefik.http.routers.vttctl.rule=Host(`vtt.example.com`)\"",
            "\"traefik.http.services.vttctl.loadbalancer.server.port=80\"",
        ] {
            assert!(out.contains(want), "{want}");
        }
        assert!(!out.contains(".tls") && !out.contains("networks:"));
    }

    #[test]
    fn managed() {
        let mut c = cfg(TRAEFIK_MANAGED);
        c.acme_email = "gm@example.com".into();
        let out = s(override_file(&c, &[]));
        for want in [
            format!("image: {IMAGE}"),
            "profiles: [\"traefik\"]".into(),
            "read_only: true".into(),
            "cap_drop: [\"ALL\"]".into(),
            "\"80:8000/tcp\"".into(),
            "\"443:8443/tcp\"".into(),
            format!("acme.caserver={DEFAULT_ACME_SERVER}"),
            "acme.email=gm@example.com".into(),
            "TRUSTED_PROXY_HOSTS=traefik".into(),
        ] {
            assert!(out.contains(&want), "{want}");
        }
        assert!(!out.contains("docker.sock") && !out.contains("traefik.enable"));
        c.acme_email.clear();
        assert!(!s(override_file(&c, &[])).contains("acme.email"));
        assert!(s(override_file(&cfg(TRAEFIK_OFF), &[])).ends_with("services: {}\n"));
    }

    #[test]
    fn rejects_injection() {
        let muts: [fn(&mut Config); 5] = [
            |c| c.domain = "example.com`) || Host(`evil".into(),
            |c| c.traefik_entrypoint = "web\"\n      - x".into(),
            |c| c.traefik_network = "a b".into(),
            |c| c.acme_email = "a@b.c\"\n".into(),
            |c| c.acme_ca_server = "https://x/${HOME}".into(),
        ];
        for m in muts {
            let mut c = cfg(TRAEFIK_EXTERNAL);
            m(&mut c);
            assert!(override_file(&c, &[]).is_err(), "accepted {c:?}");
        }
    }

    #[test]
    fn traefik_images() {
        for (img, want) in [
            ("traefik:v3.0.2", true),
            ("traefik", true),
            ("docker.io/library/traefik:v3@sha256:abc", true),
            ("ghcr.io/x/traefik:3", true),
            ("traefik/whoami", false),
            ("nginx:alpine", false),
            ("my-traefik:1", false),
        ] {
            assert_eq!(is_traefik_image(img), want, "{img}");
        }
    }

    const INSPECT: &str = r#"[{"Id":"abc123","Name":"/src-vttos-router-1",
 "Args":["--providers.docker=true","--providers.docker.exposedbydefault=false","--entrypoints.web.address=:80","--entrypoints.websecure=:443","--certificatesresolvers.le.acme.storage=/a.json","--certificatesresolvers.le.acme.tlschallenge=true","--api.insecure=true"],
 "Config":{"Image":"traefik:v3.0.2","Cmd":["--providers.docker=true"]},
 "NetworkSettings":{"Networks":{"src_default":{}}}}]"#;

    #[test]
    fn detects() {
        let f = Fake::new();
        f.on(
            "docker ps",
            Response::out("abc123\ttraefik:v3.0.2\tsrc\nown1\ttraefik:v3.8.3\tfoundryvtt_prod\nnn\tnginx:1\tx\n"),
        )
        .on("docker inspect abc123", Response::out(INSPECT));
        let got = detect(&Ctx::background(), &f, "foundryvtt_prod").unwrap();
        assert_eq!(got.len(), 1);
        let i = &got[0];
        assert_eq!(
            (i.name.as_str(), i.networks.join(","), i.docker_provider, i.from_file),
            ("src-vttos-router-1", "src_default".into(), true, false)
        );
        assert_eq!(i.entrypoints, [Entrypoint { name: "web".into(), address: ":80".into() }]);
        assert_eq!(i.resolvers, ["le"]);
        assert!(i.describe().contains("web(:80)"));
        let f = Fake::new();
        f.on("docker ps", Response::out("x1\ttraefik:v3\t\n")).on(
            "docker inspect x1",
            Response::out(r#"[{"Id":"x1","Name":"/t","Args":[],"Config":{"Image":"traefik:v3"},"NetworkSettings":{"Networks":{"proxy":{},"host":{}}}}]"#),
        );
        let got = detect(&Ctx::background(), &f, "foundryvtt_prod").unwrap();
        assert!(got.len() == 1 && got[0].from_file && got[0].docker_provider && got[0].networks == ["proxy"]);
    }

    #[test]
    fn managed_cloudflare_only() {
        let mut c = cfg(TRAEFIK_MANAGED);
        c.cloudflare_only = true;
        let cf = cloudflare::parse("173.245.48.0/20\n2400:cb00::/32").unwrap();
        assert!(
            s(override_file(&c, &cf))
                .contains("--entrypoints.websecure.forwardedheaders.trustedips=173.245.48.0/20,2400:cb00::/32")
        );
        let dy = s(dynamic(&c, &cf));
        for want in [
            "middlewares: [\"vttctl-cloudflare\", \"vttctl-hsts\"]",
            "ipAllowList:",
            "- \"173.245.48.0/20\"",
            "- \"127.0.0.0/8\"",
        ] {
            assert!(dy.contains(want), "{want}");
        }
        c.cloudflare_only = false;
        assert!(!s(dynamic(&c, &cf)).contains("ipAllowList"));
    }
}
