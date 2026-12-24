//! Every file and directory vttctl manages, under the vttctl home
//! (`~/.vttctl` by default).

use std::path::{Component, Path, PathBuf};

/// The vttctl home directory inside the user's home.
pub const DIR_NAME: &str = ".vttctl";

/// Lexically clean an absolute path: drop `.`, resolve `..`.
fn clean(p: &Path) -> PathBuf {
    let mut out = PathBuf::from("/");
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(n) => out.push(n),
            _ => {}
        }
    }
    out
}

fn absolute(p: &str) -> anyhow::Result<PathBuf> {
    Ok(clean(&std::path::absolute(p)?))
}

/// Pick the home directory: the `--home` flag, then `$VTTCTL_HOME`, then
/// `~/.vttctl`.
pub fn resolve_home(flag: &str) -> anyhow::Result<PathBuf> {
    resolve_home_with(flag, |k| std::env::var(k).ok())
}

/// [`resolve_home`] with the environment given by `getenv`.
pub fn resolve_home_with(flag: &str, getenv: impl Fn(&str) -> Option<String>) -> anyhow::Result<PathBuf> {
    if !flag.is_empty() {
        return absolute(flag);
    }
    if let Some(env) = getenv("VTTCTL_HOME").filter(|v| !v.is_empty()) {
        return absolute(&env);
    }
    match getenv("HOME").filter(|v| !v.is_empty()) {
        Some(h) => Ok(PathBuf::from(h).join(DIR_NAME)),
        None => {
            anyhow::bail!("cannot determine the user home directory; set VTTCTL_HOME or use --home")
        }
    }
}

/// Locates every file and directory vttctl manages. All of them live
/// under `home`:
///
/// ```text
/// .env                     configuration
/// downloads/               FoundryVTT release zips
/// FoundryVTT/<version>/    extracted releases (Docker build context)
/// FoundryVTT/*.sh, *.json  managed build assets
/// backups/FoundryVTT/      backups, metadata.json, index.html
/// docker/                  managed Compose files and nginx config
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Paths {
    /// The vttctl home.
    pub home: PathBuf,
}

macro_rules! path {
    ($(#[$doc:meta])* $name:ident => $($part:literal)/+) => {
        $(#[$doc])*
        pub fn $name(&self) -> PathBuf {
            let mut p = self.home.clone();
            $(p.push($part);)+
            p
        }
    };
}

impl Paths {
    /// Paths under `home`.
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Paths { home: home.into() }
    }

    path!(/// The `.env` file.
        env => ".env");
    path!(/// Release zips.
        downloads => "downloads");
    path!(/// The Docker build context holding extracted releases.
        foundry => "FoundryVTT");
    path!(/// Maps FoundryVTT major versions to Node.js and Alpine.
        foundry_json => "FoundryVTT" / "foundryvtt.json");
    path!(/// The rendered Dockerfile.
        dockerfile => "FoundryVTT" / "Dockerfile");
    path!(/// Limits the build context to one version.
        docker_ignore => "FoundryVTT" / ".dockerignore");
    path!(/// Backup archives, metadata.json and index.html.
        backups => "backups" / "FoundryVTT");
    path!(/// Mounted as FoundryVTT's own Backups directory.
        native_backups => "backups" / "FoundryVTT" / "native");
    path!(/// The production Compose file.
        compose_prod => "docker" / "docker-compose.yml");
    path!(/// The development Compose file.
        compose_dev => "docker" / "docker-compose-dev.yml");
    path!(/// Partial web uploads: next to the backups (same file system, so
        /// finished uploads are renamed) but not published by nginx.
        uploads => "backups" / "uploads");
    path!(/// The copy of vttctl that the Compose agent service runs.
        agent_binary => "bin" / "vttctl");
    path!(/// Records the version of the agent binary, so an older vttctl
        /// never replaces a newer one installed by `vttctl self-update`.
        agent_binary_version => "bin" / "vttctl.version");
    path!(/// Generated nginx includes, mounted at /etc/nginx/vttctl.
        nginx_includes => "docker" / "nginx" / "vttctl");
    path!(/// The generated geo block of allowed source addresses
        /// (CLOUDFLARE_ONLY), included in nginx's http context.
        nginx_sources_http => "docker" / "nginx" / "vttctl" / "sources-http.conf");
    path!(/// The generated source check and real-IP setup, included in the
        /// nginx server block.
        nginx_sources_server => "docker" / "nginx" / "vttctl" / "sources-server.conf");
    path!(/// The saved list of Cloudflare's proxy addresses.
        cloudflare_ips => "cloudflare" / "ips.txt");
    path!(/// vttctl's own log (vttctl.log) and finished /admin jobs' logs.
        logs => "logs");
    path!(/// Taken by every vttctl command that changes the installation.
        lock_file => "vttctl.lock");
    path!(/// The log every vttctl command appends to.
        log_file => "logs" / "vttctl.log");
    path!(/// The output of finished /admin jobs.
        job_logs => "logs" / "jobs");
    path!(/// Generated systemd units (`vttctl service install`).
        systemd => "systemd");
    path!(/// Protects the /admin web interface.
        admin_htpasswd => "docker" / "nginx" / "auth" / "admin.htpasswd");
    path!(/// Short-lived files handed to admin jobs (download URLs).
        secrets => "secrets");
    path!(/// Protects the /backups page.
        htpasswd => "docker" / "nginx" / "auth" / "backups.htpasswd");
    path!(/// The Compose override generated from the TRAEFIK keys.
        compose_traefik => "docker" / "docker-compose.traefik.yml");
    path!(/// The managed Traefik's directory of route files.
        traefik_dynamic => "traefik" / "dynamic");
    path!(/// The managed Traefik's acme.json (certificates and the Let's
        /// Encrypt account key).
        traefik_acme => "traefik" / "acme");

    /// The extracted release for `version`.
    pub fn version_dir(&self, version: &str) -> PathBuf {
        self.foundry().join(version)
    }

    /// The managed nginx files mounted into the web containers.
    pub fn nginx_config(&self) -> Vec<PathBuf> {
        let nginx = self.home.join("docker").join("nginx");
        vec![
            nginx.join("foundry.conf"),
            nginx.join("critical_fail.html"),
            self.nginx_sources_http(),
            self.nginx_sources_server(),
        ]
    }

    /// The directories vttctl creates.
    pub fn dirs(&self) -> Vec<PathBuf> {
        vec![
            self.home.clone(),
            self.downloads(),
            self.foundry(),
            self.backups(),
            self.native_backups(),
            self.uploads(),
            self.home.join("bin"),
            self.home.join("docker").join("nginx").join("auth"),
            self.nginx_includes(),
            self.logs(),
        ]
    }
}
