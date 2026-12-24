//! Host facts (distribution, CPU, memory, network) from `/etc` and
//! `/proc`, without external tools such as `lsb_release` or `ip`.

use std::net::{IpAddr, UdpSocket};
use std::time::Duration;

use crate::ctx::Ctx;

/// Support level: tested release.
pub const SUPPORTED: &str = "supported";
/// Support level: too old, or an unsupported architecture.
pub const UNSUPPORTED: &str = "unsupported";
/// Support level: unknown distribution or a newer, untested release.
pub const NOT_TESTED: &str = "not tested";

/// Tested releases per `/etc/os-release` ID (VERSION_ID, or its major
/// version for the IDs in [`MAJOR_ONLY`]).
const SUPPORTED_RELEASES: &[(&str, &[&str])] = &[
    ("ubuntu", &["20.04", "22.04", "24.04", "26.04"]),
    ("debian", &["10", "11", "12", "13"]),
    ("centos", &["7"]),
    ("rocky", &["8", "9", "10"]),
    ("almalinux", &["8", "9", "10"]),
    ("rhel", &["8", "9", "10"]),
    ("ol", &["8", "9"]),
    ("amzn", &["2023"]),
    ("fedora", &["41", "42", "43"]),
    ("opensuse-leap", &["15", "16"]),
    ("alpine", &["3.21", "3.22", "3.23"]),
];

const MAJOR_ONLY: &[&str] = &["centos", "rocky", "almalinux", "rhel", "ol", "opensuse-leap"];

/// Rolling distributions have no release to compare: any is supported.
const ROLLING: &[&str] = &["arch", "opensuse-tumbleweed"];

/// The distribution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Os {
    /// e.g. "ubuntu".
    pub id: String,
    /// e.g. "Ubuntu".
    pub name: String,
    /// e.g. "24.04".
    pub version_id: String,
    /// e.g. "Ubuntu 24.04 LTS".
    pub pretty_name: String,
}

/// The host summary printed by `vttctl status`.
#[derive(Debug, Clone, Default)]
pub struct Info {
    /// Distribution.
    pub os: Os,
    /// uname-style architecture.
    pub arch: String,
    /// One of the support levels.
    pub support: String,
    /// Logical CPUs.
    pub cpus: usize,
    /// Total memory, "15.5 GiB" or "N/A".
    pub ram: String,
    /// Interface of the default route.
    pub iface: String,
    /// IPv4 address used for the default route.
    pub local_ip: String,
    /// Public address, or "N/A".
    pub public_ip: String,
}

/// `/etc/os-release`, or the host's copy mounted into an admin job
/// container (`VTTCTL_HOST_OS_RELEASE`).
pub fn os_release_path() -> String {
    match std::env::var("VTTCTL_HOST_OS_RELEASE") {
        Ok(p) if !p.is_empty() => p,
        _ => "/etc/os-release".to_string(),
    }
}

/// Parses `/etc/os-release` content.
pub fn parse_os_release(text: &str) -> Os {
    let mut o = Os::default();
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim_matches(['"', '\'']).to_string();
        match k {
            "ID" => o.id = v.to_lowercase(),
            "NAME" => o.name = v,
            "VERSION_ID" => o.version_id = v,
            "PRETTY_NAME" => o.pretty_name = v,
            _ => {}
        }
    }
    o
}

/// The machine architecture in uname form.
pub fn arch() -> &'static str {
    std::env::consts::ARCH
}

/// Rates a distribution release on an architecture. Releases older than
/// the oldest supported one are unsupported; newer, untested releases and
/// other distributions are "not tested".
pub fn support_level(o: &Os, arch: &str) -> &'static str {
    if arch != "x86_64" && arch != "aarch64" {
        return UNSUPPORTED;
    }
    if ROLLING.contains(&o.id.as_str()) {
        return SUPPORTED;
    }
    let Some((_, versions)) = SUPPORTED_RELEASES.iter().find(|(id, _)| *id == o.id) else {
        return NOT_TESTED;
    };
    let mut v = o.version_id.as_str();
    if MAJOR_ONLY.contains(&o.id.as_str()) {
        v = v.split('.').next().unwrap_or("");
    }
    let alpine;
    if o.id == "alpine" {
        // 3.22.1 -> 3.22
        let parts: Vec<&str> = v.split('.').collect();
        if parts.len() > 2 {
            alpine = format!("{}.{}", parts[0], parts[1]);
            v = &alpine;
        }
    }
    if versions.contains(&v) {
        return SUPPORTED;
    }
    if compare_dotted(v, versions[0]).is_lt() {
        return UNSUPPORTED;
    }
    NOT_TESTED
}

fn compare_dotted(a: &str, b: &str) -> std::cmp::Ordering {
    let (a, b): (Vec<&str>, Vec<&str>) = (a.split('.').collect(), b.split('.').collect());
    for i in 0..a.len().max(b.len()) {
        let x: i64 = a.get(i).and_then(|s| s.parse().ok()).unwrap_or(0);
        let y: i64 = b.get(i).and_then(|s| s.parse().ok()).unwrap_or(0);
        if x != y {
            return x.cmp(&y);
        }
    }
    std::cmp::Ordering::Equal
}

/// MemTotal from `/proc/meminfo` content, as "15.5 GiB".
pub fn mem_total(text: &str) -> String {
    for line in text.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() >= 2 && f[0] == "MemTotal:" {
            return match f[1].parse::<f64>() {
                Ok(kb) => format!("{:.1} GiB", kb / 1024.0 / 1024.0),
                Err(_) => "N/A".into(),
            };
        }
    }
    "N/A".into()
}

/// The interface of the IPv4 default route from `/proc/net/route` content.
pub fn default_route_iface(text: &str) -> String {
    for line in text.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() >= 2 && f[1] == "00000000" {
            return f[0].to_string();
        }
    }
    String::new()
}

/// The IPv4 source address of the default route: a connected UDP socket
/// picks it without sending anything.
fn route_ipv4() -> String {
    let Ok(s) = UdpSocket::bind("0.0.0.0:0") else { return String::new() };
    if s.connect("192.0.2.1:9").is_err() {
        return String::new();
    }
    match s.local_addr().map(|a| a.ip()) {
        Ok(ip @ IpAddr::V4(v4)) if !v4.is_unspecified() => ip.to_string(),
        _ => String::new(),
    }
}

/// Asks an echo service for the host's public IP address ("N/A" on any
/// failure), within 3 seconds.
pub fn public_ip(ctx: &Ctx, url: &str) -> String {
    let ctx = ctx.with_timeout(Duration::from_secs(3));
    let Ok(resp) = crate::http::get(&ctx, url) else { return "N/A".into() };
    if resp.status() != 200 {
        return "N/A".into();
    }
    let Ok(body) = crate::http::read_limited(resp, 64) else { return "N/A".into() };
    match String::from_utf8_lossy(&body).trim().parse::<IpAddr>() {
        Ok(ip) => ip.to_string(),
        Err(_) => "N/A".into(),
    }
}

/// Gathers [`Info`] from the running host; an empty `public_ip_url` skips
/// the public address lookup.
pub fn collect(ctx: &Ctx, public_ip_url: &str) -> Info {
    let read = |p: &str| std::fs::read_to_string(p).ok();
    let os = read(&os_release_path()).map(|t| parse_os_release(&t)).unwrap_or_default();
    let arch = arch().to_string();
    let mut info = Info {
        support: support_level(&os, &arch).to_string(),
        os,
        arch,
        cpus: std::thread::available_parallelism().map_or(1, |n| n.get()),
        ram: read("/proc/meminfo").map_or_else(|| "N/A".into(), |t| mem_total(&t)),
        iface: read("/proc/net/route").map(|t| default_route_iface(&t)).unwrap_or_default(),
        local_ip: String::new(),
        public_ip: "N/A".into(),
    };
    if !info.iface.is_empty() {
        info.local_ip = route_ipv4();
    }
    if !public_ip_url.is_empty() {
        info.public_ip = public_ip(ctx, public_ip_url);
    }
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn support_levels() {
        let cases = [
            ("ubuntu", "26.04", "x86_64", SUPPORTED),
            ("ubuntu", "26.04", "aarch64", SUPPORTED),
            ("ubuntu", "24.04", "x86_64", SUPPORTED),
            ("ubuntu", "18.04", "x86_64", UNSUPPORTED),
            ("ubuntu", "28.04", "x86_64", NOT_TESTED),
            ("debian", "12", "x86_64", SUPPORTED),
            ("debian", "9", "x86_64", UNSUPPORTED),
            ("rocky", "9.2", "x86_64", SUPPORTED),
            ("centos", "7", "x86_64", SUPPORTED),
            ("arch", "", "x86_64", SUPPORTED),
            ("debian", "13", "aarch64", SUPPORTED),
            ("almalinux", "10.0", "x86_64", SUPPORTED),
            ("amzn", "2023", "aarch64", SUPPORTED),
            ("amzn", "2", "x86_64", UNSUPPORTED),
            ("fedora", "43", "x86_64", SUPPORTED),
            ("opensuse-leap", "15.6", "x86_64", SUPPORTED),
            ("alpine", "3.22.1", "aarch64", SUPPORTED),
            ("alpine", "3.18.0", "x86_64", UNSUPPORTED),
            ("gentoo", "2.17", "x86_64", NOT_TESTED),
            ("ubuntu", "26.04", "armv7l", UNSUPPORTED),
        ];
        for (id, v, arch, want) in cases {
            let o = Os { id: id.into(), version_id: v.into(), ..Default::default() };
            assert_eq!(support_level(&o, arch), want, "{id} {v} {arch}");
        }
    }

    #[test]
    fn os_release() {
        let o =
            parse_os_release("PRETTY_NAME=\"Ubuntu 26.04 LTS\"\nNAME=\"Ubuntu\"\nVERSION_ID=\"26.04\"\nID=ubuntu\n");
        assert_eq!(o.id, "ubuntu");
        assert_eq!(o.version_id, "26.04");
        assert_eq!(o.name, "Ubuntu");
        assert_eq!(o.pretty_name, "Ubuntu 26.04 LTS");
    }

    #[test]
    fn proc_parsers() {
        assert_eq!(mem_total("MemTotal:       16252928 kB\nMemFree: 1 kB\n"), "15.5 GiB");
        let route = "Iface\tDestination\tGateway\nbr0\t0000A8C0\t00000000\neth0\t00000000\t0100A8C0\n";
        assert_eq!(default_route_iface(route), "eth0");
    }

    #[test]
    fn public_ip_lookup() {
        let ctx = Ctx::background();
        let good = crate::http::testserver::serve(|_| (200, b"203.0.113.7\n".to_vec()));
        assert_eq!(public_ip(&ctx, &good), "203.0.113.7");
        let bad = crate::http::testserver::serve(|_| (200, b"<html>\n".to_vec()));
        assert_eq!(public_ip(&ctx, &bad), "N/A");
    }
}
