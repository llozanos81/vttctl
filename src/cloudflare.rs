//! Keeps the list of Cloudflare's proxy addresses and renders the nginx
//! rules that accept connections only from them (CLOUDFLARE_ONLY).
//!
//! With a DNS record proxied by Cloudflare, Cloudflare terminates HTTPS and
//! connects to this server over HTTP. Restricting the published port to its
//! addresses keeps scanners and attackers from bypassing Cloudflare (its
//! WAF, rate limits and DDoS protection) by connecting to the server
//! directly.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use serde::Deserialize;

use crate::ctx::Ctx;
use crate::netip::Prefix;

/// Lists Cloudflare's IPv4 and IPv6 ranges.
pub const API_URL: &str = "https://api.cloudflare.com/client/v4/ips";

/// Cloudflare's published list when this vttctl was released, used until
/// `vttctl cloudflare update` saves a newer one.
pub const DEFAULT: &[&str] = &[
    "173.245.48.0/20",
    "103.21.244.0/22",
    "103.22.200.0/22",
    "103.31.4.0/22",
    "141.101.64.0/18",
    "108.162.192.0/18",
    "190.93.240.0/20",
    "188.114.96.0/20",
    "197.234.240.0/22",
    "198.41.128.0/17",
    "162.158.0.0/15",
    "104.16.0.0/13",
    "104.24.0.0/14",
    "172.64.0.0/13",
    "131.0.72.0/22",
    "2400:cb00::/32",
    "2606:4700::/32",
    "2803:f800::/32",
    "2405:b500::/32",
    "2405:8100::/32",
    "2a06:98c0::/29",
    "2c0f:f248::/32",
];

/// Always accepted with CLOUDFLARE_ONLY: this server (the CLI and admin
/// jobs reach nginx through Docker's port proxy, on a private bridge
/// network), the LAN or VPN, and CGNAT ranges such as Tailscale's. None of
/// them is routable from the internet.
pub const LOCAL: &[&str] = &[
    "127.0.0.0/8",
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "100.64.0.0/10",
    "::1/128",
    "fc00::/7",
    "fe80::/10",
];

/// At most this many ranges, so a broken download cannot produce a huge
/// config.
pub const MAX_RANGES: usize = 200;
const MIN_BITS_V4: u8 = 8;
const MIN_BITS_V6: u8 = 16;

/// Validates a list of CIDR ranges. Blank lines and `#` comments are
/// ignored; ranges may also be separated by commas or spaces.
pub fn parse(text: &str) -> anyhow::Result<Vec<Prefix>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("");
        for f in line.split([',', ' ', '\t']).filter(|f| !f.is_empty()) {
            let p =
                Prefix::parse(f).ok_or_else(|| anyhow!("{f:?} is not a CIDR range such as 173.245.48.0/20"))?.masked();
            let v4 = p.addr().is_ipv4();
            if (v4 && p.bits() < MIN_BITS_V4) || (!v4 && p.bits() < MIN_BITS_V6) {
                bail!("{p} is too wide (at least /{MIN_BITS_V4} for IPv4, /{MIN_BITS_V6} for IPv6)");
            }
            if seen.insert(p) {
                out.push(p);
            }
        }
    }
    if out.is_empty() {
        bail!("the list is empty");
    }
    if out.len() > MAX_RANGES {
        bail!("the list has {} ranges (at most {MAX_RANGES})", out.len());
    }
    Ok(out)
}

/// The address list in use and where it came from.
#[derive(Debug, Clone, PartialEq)]
pub struct List {
    /// The ranges.
    pub ranges: Vec<Prefix>,
    /// "built-in", "cloudflare" or "custom".
    pub source: String,
    /// When the list was saved; `None` for the built-in list.
    pub updated: Option<jiff::Timestamp>,
}

impl List {
    /// The ranges as strings.
    pub fn strings(&self) -> Vec<String> {
        self.ranges.iter().map(|p| p.to_string()).collect()
    }
}

const HEADER_PREFIX: &str = "# vttctl: ";

/// The built-in list.
pub fn builtin() -> List {
    let ranges = DEFAULT.iter().filter_map(|s| Prefix::parse(s)).map(Prefix::masked).collect();
    List { ranges, source: "built-in".into(), updated: None }
}

/// Reads the saved list at `path`, or the built-in list if there is none.
pub fn load(path: &Path) -> anyhow::Result<List> {
    let data = match std::fs::read_to_string(path) {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(builtin()),
        Err(e) => return Err(e).with_context(|| format!("open {}", path.display())),
    };
    let ranges = parse(&data).map_err(|e| anyhow!("{}: {e:#}", path.display()))?;
    let mut l = List { ranges, source: "custom".into(), updated: None };
    let first = data.split('\n').next().unwrap_or("");
    if let Some(rest) = first.strip_prefix(HEADER_PREFIX) {
        let (src, when) = rest.split_once(' ').unwrap_or((rest, ""));
        l.source = src.to_string();
        l.updated = when.trim().parse().ok();
    }
    Ok(l)
}

/// The file content for a list saved from `source` at `now`.
pub fn format(ranges: &[Prefix], source: &str, now: jiff::Timestamp) -> Vec<u8> {
    let mut b = format!("{HEADER_PREFIX}{source} {}\n", crate::status::rfc3339(now));
    b.push_str("# Addresses allowed with CLOUDFLARE_ONLY=true. Edit with `vttctl cloudflare set`\n");
    b.push_str("# or the /admin Settings tab; `vttctl cloudflare update` downloads Cloudflare's list.\n");
    for p in ranges {
        let _ = writeln!(b, "{p}");
    }
    b.into_bytes()
}

#[derive(Deserialize)]
struct ApiBody {
    #[serde(default)]
    success: bool,
    #[serde(default)]
    result: ApiResult,
}

#[derive(Deserialize, Default)]
struct ApiResult {
    #[serde(default)]
    ipv4_cidrs: Vec<String>,
    #[serde(default)]
    ipv6_cidrs: Vec<String>,
}

/// `"404 Not Found"`, like Go's `resp.Status`.
pub fn status_text(code: ureq::http::StatusCode) -> String {
    format!("{} {}", code.as_u16(), code.canonical_reason().unwrap_or(""))
}

/// Downloads Cloudflare's current list from `url` ([`API_URL`]).
pub fn fetch(ctx: &Ctx, url: &str) -> anyhow::Result<Vec<Prefix>> {
    let ctx = ctx.with_timeout(Duration::from_secs(30));
    let resp = crate::http::get_with(&ctx, url, &[("Accept", "application/json")])
        .map_err(|e| anyhow!("download Cloudflare's address list: {e:#}"))?;
    if resp.status() != 200 {
        bail!("download Cloudflare's address list: {}", status_text(resp.status()));
    }
    let body = crate::http::read_limited(resp, 1 << 20)?;
    let body: ApiBody = serde_json::from_slice(&body).context("parse Cloudflare's address list")?;
    if !body.success || body.result.ipv4_cidrs.is_empty() {
        bail!("cloudflare's API returned no IPv4 ranges");
    }
    let mut all = body.result.ipv4_cidrs;
    all.extend(body.result.ipv6_cidrs);
    parse(&all.join("\n"))
}

const MANAGED: &str = "# Managed by vttctl (CLOUDFLARE_ONLY): rewritten by `vttctl start` and `vttctl cloudflare`.\n";

/// Included in nginx's http context: sets `$vttctl_source_ok` to 1 for
/// connections nginx should serve, judged by the address that connected.
pub fn nginx_http(enabled: bool, ranges: &[Prefix]) -> Vec<u8> {
    let mut b = format!("{MANAGED}geo $realip_remote_addr $vttctl_source_ok {{\n");
    if !enabled {
        b.push_str("    default 1;\n}\n");
        return b.into_bytes();
    }
    b.push_str("    default 0;\n");
    for p in LOCAL {
        let _ = writeln!(b, "    {p} 1;");
    }
    for p in ranges {
        let _ = writeln!(b, "    {p} 1;");
    }
    b.push_str("}\n");
    b.into_bytes()
}

/// Included in the nginx server block. With CLOUDFLARE_ONLY it refuses
/// other sources and takes the client address from CF-Connecting-IP, but
/// only on connections from Cloudflare.
pub fn nginx_server(enabled: bool, ranges: &[Prefix]) -> Vec<u8> {
    let mut b = MANAGED.to_string();
    if !enabled {
        return b.into_bytes();
    }
    for p in ranges {
        let _ = writeln!(b, "set_real_ip_from {p};");
    }
    b.push_str("real_ip_header CF-Connecting-IP;\n");
    b.push_str(
        "if ($vttctl_source_ok = 0) {\n    return 403 \"This server only accepts connections through Cloudflare.\\n\";\n}\n",
    );
    b.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::testserver::serve;

    #[test]
    fn parses() {
        let got = parse("# comment\n173.245.48.1/20, 2400:cb00::/32\n\n173.245.48.0/20 # dup\n").unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].to_string(), "173.245.48.0/20");
        assert_eq!(got[1].to_string(), "2400:cb00::/32");
        for bad in
            ["", "# only", "1.2.3.4", "0.0.0.0/0", "10.0.0.0/7", "::/0", "2400::/15", "1.2.3.0/24;rm", "1.2.3.0/24\"\n"]
        {
            assert!(parse(bad).is_err(), "accepted {bad:?}");
        }
        let many: Vec<String> = (0..=MAX_RANGES).map(|i| format!("10.{}.{}.0/24", i / 256, i % 256)).collect();
        assert!(parse(&many.join("\n")).is_err());
    }

    #[test]
    fn default_is_valid() {
        let l = builtin();
        assert_eq!(l.ranges.len(), DEFAULT.len());
        assert_eq!(parse(&DEFAULT.join("\n")).unwrap().len(), DEFAULT.len());
        for p in LOCAL {
            assert!(Prefix::parse(p).is_some(), "{p}");
        }
    }

    #[test]
    fn load_save() {
        let dir = crate::testutil::tempdir("cloudflare");
        let path = dir.join("ips.txt");
        assert_eq!(load(&path).unwrap().source, "built-in");
        let r = parse("1.2.3.0/24").unwrap();
        let now: jiff::Timestamp = "2026-12-21T10:00:00Z".parse().unwrap();
        std::fs::write(&path, format(&r, "cloudflare", now)).unwrap();
        let l = load(&path).unwrap();
        assert_eq!((l.source.as_str(), l.updated, l.ranges.len()), ("cloudflare", Some(now), 1));
        std::fs::write(&path, "1.2.3.0/24\n4.5.6.0/24\n").unwrap();
        let l = load(&path).unwrap();
        assert_eq!((l.source.as_str(), l.ranges.len()), ("custom", 2));
        std::fs::write(&path, "garbage\n").unwrap();
        assert!(load(&path).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn fetches() {
        let ctx = Ctx::background();
        let good = serve(|_| {
            (
                200,
                br#"{"result":{"ipv4_cidrs":["173.245.48.0/20"],"ipv6_cidrs":["2400:cb00::/32"]},"success":true}"#
                    .to_vec(),
            )
        });
        assert_eq!(fetch(&ctx, &good).unwrap().len(), 2);
        let bad = serve(|_| (200, br#"{"result":{"ipv4_cidrs":["0.0.0.0/0"]},"success":true}"#.to_vec()));
        assert!(fetch(&ctx, &bad).is_err());
        let gone = serve(|_| (404, Vec::new()));
        assert_eq!(
            format!("{:#}", fetch(&ctx, &gone).unwrap_err()),
            "download Cloudflare's address list: 404 Not Found"
        );
    }

    #[test]
    fn nginx() {
        let r = parse("173.245.48.0/20").unwrap();
        let s = String::from_utf8(nginx_http(false, &r)).unwrap();
        assert!(s.contains("default 1;") && !s.contains("173.245"));
        let s = String::from_utf8(nginx_server(false, &r)).unwrap();
        assert!(!s.contains("return") && !s.contains("real_ip"));
        let h = String::from_utf8(nginx_http(true, &r)).unwrap();
        for want in [
            "geo $realip_remote_addr $vttctl_source_ok",
            "default 0;",
            "173.245.48.0/20 1;",
            "127.0.0.0/8 1;",
            "10.0.0.0/8 1;",
        ] {
            assert!(h.contains(want), "{want}");
        }
        let s = String::from_utf8(nginx_server(true, &r)).unwrap();
        for want in [
            "set_real_ip_from 173.245.48.0/20;",
            "real_ip_header CF-Connecting-IP;",
            "if ($vttctl_source_ok = 0)",
            "return 403",
        ] {
            assert!(s.contains(want), "{want}");
        }
    }
}
