//! A description of every `.env` key, for forms such as the /admin
//! Settings tab.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde::Serialize;

use super::{TRAEFIK_EXTERNAL, TRAEFIK_MANAGED, TRAEFIK_OFF};

/// How a key is shown and edited.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct KeyInfo {
    /// The section the key is shown in.
    pub group: &'static str,
    /// One sentence for the user.
    pub help: &'static str,
    /// "port", "bool", "choice", "text" or "list".
    #[serde(rename = "type")]
    pub kind: &'static str,
    /// The values of a "choice" key.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<&'static str>,
    /// Whether the change needs `vttctl restart`.
    pub restart: bool,
}

fn k(group: &'static str, kind: &'static str, restart: bool, help: &'static str) -> KeyInfo {
    KeyInfo { group, help, kind, options: Vec::new(), restart }
}

/// Every key in [`super::KEYS`], sorted by name.
pub static HELP: LazyLock<BTreeMap<&'static str, KeyInfo>> = LazyLock::new(|| {
    BTreeMap::from([
        (
            "HOSTNAME",
            k(
                "Public address",
                "text",
                true,
                "Host part of the public name (vtt in vtt.example.com). Empty: just DOMAIN.",
            ),
        ),
        ("DOMAIN", k("Public address", "text", true, "Domain part of the public name.")),
        (
            "SSL_ENABLED",
            k(
                "Public address",
                "bool",
                true,
                "A proxy in front (Traefik or Cloudflare) terminates HTTPS; invitation links use https://.",
            ),
        ),
        ("PUBLIC_PROD_PORT", k("Public address", "port", true, "Port players connect to (443 behind HTTPS).")),
        ("NGINX_PROD_PORT", k("Ports", "port", true, "Host port nginx listens on.")),
        ("NGINX_DEV_PORT", k("Ports", "port", true, "Host port of the development instance.")),
        (
            "DEFAULT_VER",
            k("FoundryVTT", "text", true, "FoundryVTT version that start runs (use Releases → Make default)."),
        ),
        (
            "DEV_ENABLED",
            k("FoundryVTT", "bool", true, "Also run a development instance with its own user data (the Dev tab)."),
        ),
        (
            "DEV_VER",
            k(
                "FoundryVTT",
                "text",
                true,
                "FoundryVTT version of the development instance; empty runs DEFAULT_VER. Try a new version in dev before upgrading production.",
            ),
        ),
        (
            "TIMEZONE",
            k("FoundryVTT", "text", false, "Time zone baked into the image at the next build (e.g. Europe/Madrid)."),
        ),
        (
            "FOUNDRY_UID",
            k("FoundryVTT", "port", true, "User ID FoundryVTT runs as (1000-65535); restores chown to it."),
        ),
        ("FOUNDRY_GID", k("FoundryVTT", "port", true, "Group ID FoundryVTT runs as (1000-65535).")),
        (
            "WEB_ADMIN",
            k(
                "Security",
                "bool",
                true,
                "Run this /admin page. Setting it to false turns this page off after the restart.",
            ),
        ),
        (
            "TRUSTED_PROXIES",
            k(
                "Security",
                "list",
                true,
                "Reverse proxies in front of vttctl (IPs or CIDRs, comma-separated), so the login lockout sees the players' addresses.",
            ),
        ),
        (
            "TRAEFIK",
            KeyInfo {
                options: vec![TRAEFIK_EXTERNAL, TRAEFIK_MANAGED, TRAEFIK_OFF],
                ..k(
                    "HTTPS (Traefik)",
                    "choice",
                    true,
                    "external: a Traefik already on the server; managed: vttctl runs Traefik on 80/443 with Let's Encrypt; off: no Traefik. The HTTPS tab sets this up for you.",
                )
            },
        ),
        ("TRAEFIK_NETWORK", k("HTTPS (Traefik)", "text", true, "external: Docker network shared with your Traefik.")),
        ("TRAEFIK_ENTRYPOINT", k("HTTPS (Traefik)", "text", true, "external: your Traefik's entry point.")),
        (
            "TRAEFIK_CERTRESOLVER",
            k(
                "HTTPS (Traefik)",
                "text",
                true,
                "external: your Traefik's certificate resolver; empty uses its default certificate.",
            ),
        ),
        ("ACME_EMAIL", k("HTTPS (Traefik)", "text", true, "managed: optional contact email for Let's Encrypt.")),
        (
            "ACME_CA_SERVER",
            k("HTTPS (Traefik)", "text", true, "managed: ACME directory; empty is Let's Encrypt production."),
        ),
        (
            "CLOUDFLARE_ONLY",
            k(
                "Security",
                "bool",
                true,
                "Accept connections only from Cloudflare's proxies (plus this server and private networks). For a DNS record proxied by Cloudflare; needs TRAEFIK off or managed. Edit the address list below.",
            ),
        ),
    ])
});
