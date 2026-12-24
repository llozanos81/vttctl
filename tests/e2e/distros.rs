//! TestDistros: the real install.sh and `vttctl status` on every supported
//! distribution, in containers of a throwaway Docker-in-Docker daemon. It
//! needs no FoundryVTT release.

use crate::harness::{self, Env};
use crate::t;

/// The distributions vttctl claims to support, oldest and newest of each
/// family. VTTCTL_E2E_DISTROS overrides the list (comma-separated image
/// references).
const DISTRO_IMAGES: &[&str] = &[
    "ubuntu:20.04",
    "ubuntu:26.04",
    "debian:13",
    "centos:7",
    "rockylinux/rockylinux:10",
    "almalinux:9",
    "oraclelinux:9",
    "amazonlinux:2023",
    "fedora:43",
    "opensuse/leap:16.0",
    "opensuse/tumbleweed",
    "archlinux:latest",
    "alpine:3.23",
];

/// Installs vttctl with install.sh from the mirror and prints `vttctl
/// status`. Debian and Ubuntu images get curl from apt (as a real host
/// has); others without curl/wget or sha256sum borrow busybox's. (Test code
/// in a throwaway container, not vttctl.)
const DISTRO_SCRIPT: &str = r#"set -e
if ! command -v curl >/dev/null 2>&1 && ! command -v wget >/dev/null 2>&1; then
  if command -v apt-get >/dev/null 2>&1; then
    apt-get update -qq >/dev/null && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq curl >/dev/null
  else
    ln -s /tools/busybox /usr/local/bin/wget
  fi
fi
command -v sha256sum >/dev/null 2>&1 || ln -s /tools/busybox /usr/local/bin/sha256sum
VTTCTL_DOWNLOAD_URL=http://vttctl-mirror:8080 VTTCTL_VERIFY=skip PREFIX=/usr/local/bin sh /tools/install.sh
mkdir -p "$HOME/.vttctl"
cp /tools/dotenv.example "$HOME/.vttctl/.env"
vttctl status
"#;

/// The musl build of busybox is static: it runs on any glibc.
const STATIC_BUSYBOX: &str = "busybox:1.37.0-musl";

/// TestDistros.
pub fn run() {
    let images: Vec<String> = match std::env::var("VTTCTL_E2E_DISTROS") {
        Ok(v) if !v.is_empty() => v.split(',').map(String::from).collect(),
        _ => DISTRO_IMAGES.iter().map(|s| s.to_string()).collect(),
    };
    let e = harness::setup();
    let tools = e.work.join("tools");
    let mirror = e.work.join("mirror");
    for d in [&tools, &mirror] {
        if let Err(err) = std::fs::create_dir_all(d) {
            t::fatal(format!("{}: {err}", d.display()));
        }
    }
    let asset = harness::asset_name();
    let b = std::fs::read(&e.bin).unwrap_or_else(|err| t::fatal(err.to_string()));
    if let Err(err) = std::fs::write(mirror.join(&asset), &b) {
        t::fatal(err.to_string());
    }
    harness::write_checksums(&mirror, &asset, &b);
    for f in ["install.sh", "dotenv.example"] {
        if let Err(err) = std::fs::copy(harness::repo_root().join(f), tools.join(f)) {
            t::fatal(format!("{f}: {err}"));
        }
    }

    // A static busybox for images without curl/wget, and a mirror server.
    e.must_docker(&["network", "create", "vttctl-distros"]);
    e.must_docker(&["pull", "-q", vttctl::docker::BUSYBOX_IMAGE]);
    e.must_docker(&["pull", "-q", STATIC_BUSYBOX]);
    let cid = e.must_docker(&["create", STATIC_BUSYBOX]).trim().to_string();
    e.must_docker(&["cp", &format!("{cid}:/bin/busybox"), &tools.join("busybox").display().to_string()]);
    e.must_docker(&["rm", &cid]);
    let www = format!("{}:/www:ro", mirror.display());
    e.must_docker(&[
        "run",
        "-d",
        "--name",
        "vttctl-mirror",
        "--network",
        "vttctl-distros",
        "-v",
        &www,
        vttctl::docker::BUSYBOX_IMAGE,
        "httpd",
        "-f",
        "-p",
        "8080",
        "-h",
        "/www",
    ]);

    for image in &images {
        let name = image.replace('/', "_").replace(':', "-");
        t::run(&name, || distro(&e, image, &tools));
    }
}

fn distro(e: &Env, image: &str, tools: &std::path::Path) {
    if image.starts_with("archlinux") && !cfg!(target_arch = "x86_64") {
        t::skip("Arch Linux publishes amd64 images only");
    }
    let r = e.docker(&["pull", "-q", image]);
    if let Some(err) = r.err {
        if r.out.contains("not found") || r.out.contains("manifest unknown") {
            t::skip(format!("image {image} is not published: {}", r.out.trim()));
        }
        t::fatal(format!("pull {image}: {err}\n{}", r.out));
    }
    struct Rmi<'a>(&'a Env, &'a str);
    impl Drop for Rmi<'_> {
        fn drop(&mut self) {
            let _ = self.0.docker(&["rmi", "-f", self.1]);
        }
    }
    let _rmi = Rmi(e, image);
    let mount = format!("{}:/tools:ro", tools.display());
    let r = e.docker(&[
        "run",
        "--rm",
        "--network",
        "vttctl-distros",
        "-e",
        "HOME=/root",
        "-v",
        &mount,
        "--entrypoint",
        "sh",
        image,
        "-c",
        DISTRO_SCRIPT,
    ]);
    if let Some(err) = r.err {
        t::fatal(format!("install on {image}: {err}\n{}", r.out));
    }
    if !r.out.contains("[supported]") {
        t::error(format!("{image} is not reported as supported:\n{}", r.out));
    }
    for line in r.out.lines().filter(|l| l.starts_with("OS:")) {
        t::log(format!("{image} → {}", line.trim()));
    }
}
