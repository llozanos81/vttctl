//! Downloading, extracting, building and deleting FoundryVTT releases
//! (port of `internal/cli/release.go`).

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use anyhow::{Context as _, Result, anyhow, bail};

use super::app::{App, Cleanup, GROUP_RELEASE, or_none, temp_path};
use super::cmd::{Args, Command, Flag, Matches};
use crate::build;
use crate::config;
use crate::ctx::Ctx;
use crate::docker;
use crate::foundry;
use crate::home;

/// The URL from the argument or, with --url-file, from a file that is
/// removed once read.
pub fn download_url(args: &[String], url_file: &str) -> Result<String> {
    match (args.len(), url_file.is_empty()) {
        (1, false) => bail!("pass the URL as an argument or with --url-file, not both"),
        (1, true) => Ok(args[0].clone()),
        (_, false) => {
            let r = fs::read_to_string(url_file);
            let _ = fs::remove_file(url_file);
            Ok(r.context("read --url-file")?.trim().to_string())
        }
        _ => bail!("missing the timed URL"),
    }
}

/// Logs download progress in tenths, and stops when the context ends.
struct Progress<'a, R> {
    r: R,
    total: u64,
    done: u64,
    next: u64,
    log: &'a dyn Fn(String),
    enabled: bool,
    ctx: &'a Ctx,
}

impl<R: Read> Read for Progress<'_, R> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.ctx.check().map_err(io::Error::other)?;
        let n = self.r.read(b)?;
        self.done += n as u64;
        if self.enabled && self.total > 0 && self.done * 10 >= self.next * self.total && self.next <= 10 {
            (self.log)(format!(
                "  {:3}% ({:.0} of {:.0} MiB)",
                self.next * 10,
                self.done as f64 / 1_048_576.0,
                self.total as f64 / 1_048_576.0
            ));
            self.next += 1;
        }
        Ok(n)
    }
}

/// The host of an https URL, or `None`.
fn https_host(raw: &str) -> Option<String> {
    let rest = raw.strip_prefix("https://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or("");
    if host_port.is_empty() {
        return None;
    }
    Some(host_port.to_string())
}

impl App {
    /// Fetch a release, store it in downloads/ and extract it.
    pub fn download(&mut self, ctx: &Ctx, raw: &str) -> Result<String> {
        let Some(host) = https_host(raw) else {
            bail!("the download URL must be an https:// timed URL from foundryvtt.com");
        };
        let hostname = host.split(':').next().unwrap_or("");
        if hostname != "foundryvtt.com" && !hostname.ends_with(".foundryvtt.com") {
            self.log.warn(format!("{hostname} is not a foundryvtt.com host; continuing anyway."));
        }
        home::ensure_dirs(&self.paths)?;
        home::sync_assets(&self.paths)?;
        // The URL contains a personal token: log only the host.
        self.log.info(format!("Downloading FoundryVTT from {host} ..."));
        self.fetch_release(ctx, raw)
    }

    /// The download itself, once the URL is accepted.
    pub(super) fn fetch_release(&mut self, ctx: &Ctx, raw: &str) -> Result<String> {
        let tmp = temp_path(&self.paths.downloads(), ".download-", ".partial");
        let _cleanup = Cleanup(tmp.clone());
        let redact = |e: anyhow::Error| anyhow!("download failed: {}", format!("{e:#}").replace(raw, "<timed-url>"));
        let resp = crate::http::get(ctx, raw).map_err(redact)?;
        let code = resp.status().as_u16();
        if code != 200 {
            bail!("download failed: HTTP {code} (timed URLs expire after a few minutes; copy a new one)");
        }
        let total = resp
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let log = Arc::clone(&self.log);
        let logf = move |s: String| log.info(s);
        let mut src = Progress {
            r: resp.into_body().into_reader(),
            total,
            done: 0,
            next: 0,
            log: &logf,
            enabled: self.prompt.interactive,
            ctx,
        };
        let mut f = fs::File::create(&tmp)?;
        let n = io::copy(&mut src, &mut f)
            .and_then(|n| f.flush().map(|_| n))
            .map_err(|e| anyhow!("download failed: {}", e.to_string().replace(raw, "<timed-url>")))?;
        drop(f);
        ctx.check()?;
        self.log.info(format!("Downloaded {:.1} MiB.", n as f64 / 1024.0 / 1024.0));

        let rel = foundry::inspect_zip(&tmp)?;
        self.check_supported(&rel.version)?;
        let final_path = self.paths.downloads().join(foundry::zip_name(&rel, raw));
        fs::rename(&tmp, &final_path)?;
        self.log.ok(format!(
            "Saved FoundryVTT {} as {}.",
            rel.version,
            final_path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default()
        ));
        self.extract(&rel.version)?;
        Ok(rel.version)
    }

    /// Fail unless foundryvtt.json knows the version's major.
    pub fn check_supported(&self, version: &str) -> Result<()> {
        let compat = foundry::load_compat(&self.paths.foundry_json())?;
        let major = foundry::major(version)?;
        if !compat.contains_key(&major) {
            let mut majors: Vec<String> = compat.keys().map(|m| m.to_string()).collect();
            foundry::sort(&mut majors);
            bail!("FoundryVTT {major} is not supported (supported: {})", majors.join(", "));
        }
        Ok(())
    }

    /// Unpack downloads/<zip> into FoundryVTT/<version>, replacing a
    /// previous extraction only after the new one is validated.
    pub fn extract(&self, version: &str) -> Result<()> {
        let zip = foundry::find_zip(&self.paths.downloads(), version)?;
        home::ensure_dirs(&self.paths)?;
        self.log.info(format!("Extracting FoundryVTT {version} ..."));
        let tmp = temp_path(&self.paths.foundry(), &format!(".extract-{version}-"), "");
        fs::create_dir(&tmp)?;
        let _cleanup = Cleanup(tmp.clone());
        foundry::extract(&zip, &tmp)?;
        let got = foundry::validate_app(&tmp)?;
        if got != version {
            bail!(
                "{} contains FoundryVTT {got}, not {version}",
                zip.file_name().map(|n| n.to_string_lossy()).unwrap_or_default()
            );
        }
        // Electron builds keep package.json under resources/app.
        if !tmp.join("package.json").exists()
            && let Ok(data) = fs::read(tmp.join("resources").join("app").join("package.json"))
        {
            fs::write(tmp.join("package.json"), data)?;
        }
        let bin = tmp.join("foundryvtt");
        if bin.exists() {
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o755))?;
        }
        // Diagnostics helper shipped inside the image.
        if let Some(data) = crate::assets::home("FoundryVTT/topdirsize.sh") {
            let p = tmp.join("topdirsize.sh");
            fs::write(&p, data)?;
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755))?;
        }
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
        let dest = self.paths.version_dir(version);
        match fs::remove_dir_all(&dest) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        fs::rename(&tmp, &dest)?;
        self.log.ok(format!("Extracted FoundryVTT {version}. Next: `vttctl build {version}`."));
        Ok(())
    }

    fn buildable_versions(&self) -> Result<Vec<String>> {
        let compat = foundry::load_compat(&self.paths.foundry_json())?;
        let all = foundry::extracted_versions(&self.paths.foundry())?;
        Ok(all.into_iter().filter(|v| foundry::major(v).is_ok_and(|m| compat.contains_key(&m))).collect())
    }

    /// Render the Dockerfile and build `foundryvtt:<version>`.
    pub fn build(&mut self, ctx: &Ctx, version: &str, force: bool) -> Result<()> {
        home::sync_assets(&self.paths)?;
        let tag = docker::image(version);
        if !force && self.docker.image_exists(ctx, &tag) {
            self.log.ok(format!("Image {tag} already exists; use --force to rebuild."));
            return Ok(());
        }
        let compat = foundry::load_compat(&self.paths.foundry_json())?;
        let major = foundry::major(version)?;
        let Some(c) = compat.get(&major) else {
            bail!("FoundryVTT {major} is not in {}", self.paths.foundry_json().display());
        };
        let now = self.now().to_zoned(self.tz.clone());
        let df = build::render_dockerfile(&build::Data {
            major,
            full_version: version.to_string(),
            node_js: c.nodejs.clone(),
            alpine: c.alpine.clone(),
            date: now.strftime("%Y-%m-%d").to_string(),
            time: now.strftime("%H:%M:%S").to_string(),
        })?;
        config::write_file_atomic(&self.paths.dockerfile(), df.as_bytes(), 0o644)?;
        let ignore = build::docker_ignore(version, is_electron(&self.paths.foundry(), version));
        config::write_file_atomic(&self.paths.docker_ignore(), ignore.as_bytes(), 0o644)?;
        self.log.info(format!("Building {tag} (Node.js {}, Alpine {}) ...", c.nodejs, c.alpine));
        let args = BTreeMap::from([
            ("BUILD_VER".to_string(), version.to_string()),
            ("TIMEZONE".to_string(), self.cfg.timezone.clone()),
            ("FOUNDRY_UID".to_string(), self.cfg.foundry_uid.to_string()),
            ("FOUNDRY_GID".to_string(), self.cfg.foundry_gid.to_string()),
        ]);
        self.docker.build(ctx, &self.paths.dockerfile(), &self.paths.foundry(), &tag, &args)?;
        self.log.ok(format!("Built {tag}."));
        if self.cfg.default_ver.is_empty() {
            config::set_key(&self.paths.env(), "DEFAULT_VER", version)?;
            self.log.info(format!("DEFAULT_VER set to {version}. Next: `vttctl start`."));
            return self.reload_config();
        }
        Ok(())
    }

    /// The union of downloaded, extracted and built versions.
    pub fn known_versions(&self, ctx: &Ctx) -> Result<Vec<String>> {
        let mut out: Vec<String> = Vec::new();
        let mut add = |vs: Vec<String>| {
            for v in vs {
                if !out.contains(&v) && foundry::valid_version(&v) {
                    out.push(v);
                }
            }
        };
        add(foundry::downloaded_versions(&self.paths.downloads())?);
        add(foundry::extracted_versions(&self.paths.foundry())?);
        if let Ok(imgs) = self.docker.image_versions(ctx) {
            add(imgs);
        }
        foundry::sort(&mut out);
        Ok(out)
    }

    /// Refuse, before anything is deleted, versions that a container uses
    /// and, for a single deletion, DEFAULT_VER (`start` would fail; /admin
    /// always confirms with --yes, so a warning is not enough).
    fn check_removable(&self, ctx: &Ctx, versions: &[String], single: bool) -> Result<()> {
        for v in versions {
            if single && *v == self.cfg.default_ver {
                bail!(
                    "FoundryVTT {v} is DEFAULT_VER: make another version the default first (vttctl default <version>)"
                );
            }
            if self.docker.image_in_use(ctx, &docker::image(v)) {
                bail!(
                    "FoundryVTT {v} is in use by a container (running or stopped): switch versions, or remove the containers with `vttctl clean`, first"
                );
            }
        }
        Ok(())
    }

    fn remove_version(&self, ctx: &Ctx, v: &str) -> Result<()> {
        for n in foundry::zip_names(v) {
            match fs::remove_file(self.paths.downloads().join(&n)) {
                Ok(()) => self.log.info(format!("Deleted downloads/{n}")),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        let dir = self.paths.version_dir(v);
        if dir.exists() {
            fs::remove_dir_all(&dir)?;
            self.log.info(format!("Deleted FoundryVTT/{v}/"));
        }
        let img = docker::image(v);
        if self.docker.image_exists(ctx, &img) {
            self.docker.remove_image(ctx, &img).context("remove image (is it running?)")?;
            self.log.info(format!("Deleted image {img}"));
        }
        Ok(())
    }
}

use std::sync::Arc;

/// Whether the extracted version is the Electron "Linux" build, whose
/// server lives in resources/app.
fn is_electron(foundry_dir: &Path, version: &str) -> bool {
    foundry_dir.join(version).join("resources").join("app").join("main.js").exists()
}

fn download(a: &mut App, ctx: &Ctx, m: &Matches) -> Result<()> {
    let raw = download_url(&m.args, &m.str("url-file"))?;
    a.download(ctx, &raw).map(drop)
}

fn extract(a: &mut App, _: &Ctx, m: &Matches) -> Result<()> {
    let v = m.arg0();
    if !foundry::valid_version(v) {
        bail!("invalid version {v:?}, expected e.g. 13.346");
    }
    a.extract(v)
}

fn build_cmd(a: &mut App, ctx: &Ctx, m: &Matches) -> Result<()> {
    home::sync_assets(&a.paths)?;
    let versions = a.buildable_versions()?;
    let v = a.choose_version(m.arg0(), &versions, "build")?;
    a.build(ctx, &v, m.bool("force"))
}

fn cleanup(a: &mut App, ctx: &Ctx, m: &Matches) -> Result<()> {
    let versions = a.known_versions(ctx)?;
    if m.bool("all") {
        a.confirm_or_cancel(&format!(
            "Stop FoundryVTT and delete every version ({})? Backups and user data are kept.",
            or_none(&versions)
        ))?;
        a.docker.compose(ctx, false, &["down", "--remove-orphans"])?;
        if a.docker.container(ctx, docker::DEV_PROJECT, docker::APP_SERVICE).is_ok_and(|id| !id.is_empty()) {
            a.docker.compose(ctx, true, &["down", "--remove-orphans"])?;
        }
        a.check_removable(ctx, &versions, false)?;
        for v in &versions {
            a.remove_version(ctx, v)?;
        }
        a.log.ok("All versions removed.");
        return Ok(());
    }
    let v = a.choose_version(m.arg0(), &versions, "delete")?;
    a.check_removable(ctx, std::slice::from_ref(&v), true)?;
    a.confirm_or_cancel(&format!("Delete the zip, extracted files and image of FoundryVTT {v}?"))?;
    a.remove_version(ctx, &v)?;
    a.log.ok(format!("FoundryVTT {v} removed."));
    Ok(())
}

/// The commands of this group.
pub fn commands() -> Vec<Command<App>> {
    vec![
        Command::new("download <timed-url>", "Download and extract a FoundryVTT release")
            .group(GROUP_RELEASE)
            .long(
                "Download a FoundryVTT release from a timed URL, validate it and extract it.

On foundryvtt.com open \"Purchased Licenses\", choose the Linux or Node.js
build and copy the timed URL. Quote it: it contains '&'.",
            )
            .example(
                "  vttctl download \"https://foundryvtt.com/releases/download?build=346&platform=node&response_type=...\"
  vttctl download --url-file /path/to/url.txt   # the file is deleted after reading",
            )
            .args(Args::Max(1))
            .env()
            .flag(Flag::string(
                "url-file",
                "",
                "read the timed URL from this file and delete it (keeps the token out of process lists)",
            ))
            .run(download),
        Command::new("extract <version>", "Extract a downloaded release (download does this automatically)")
            .group(GROUP_RELEASE)
            .args(Args::Exact(1))
            .env()
            .run(extract),
        Command::new("build [version]", "Build the Docker image foundryvtt:<version>")
            .group(GROUP_RELEASE)
            .long(
                "Render the Dockerfile for an extracted version and build the image
foundryvtt:<version>. Existing images are kept unless --force is given.",
            )
            .args(Args::Max(1))
            .env()
            .flag(Flag::bool("force", "rebuild even if the image exists"))
            .run(build_cmd),
        Command::new("cleanup [version]", "Delete a version's zip, extracted files and image (--all: every version)")
            .group(GROUP_RELEASE)
            .long(
                "Delete the downloaded zip, the extracted directory and the Docker image of
one FoundryVTT version. With --all, stop the containers and delete every
version. User data (the Docker volume) and backups are never touched.",
            )
            .args(Args::Max(1))
            .env()
            .flag(Flag::bool("all", "remove every version"))
            .run(cleanup),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts() {
        assert_eq!(https_host("https://r.foundryvtt.com/x?y=1").as_deref(), Some("r.foundryvtt.com"));
        assert_eq!(https_host("https://u:p@h:8443/x").as_deref(), Some("h:8443"));
        assert_eq!(https_host("http://foundryvtt.com/x"), None);
        assert_eq!(https_host("https:///x"), None);
    }
}
