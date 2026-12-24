//! `vttctl self-update` (port of `internal/cli/selfupdate.go`).

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};

use super::app::{App, Cleanup, ENV_NO_DELEGATE, ENV_PATH_BINARY, GROUP_SETUP, temp_path};
use super::cmd::{Command, Flag, Matches};
use crate::config;
use crate::ctx::Ctx;
use crate::execx::Cmd;
use crate::selfupdate;

/// The options of `self-update`.
#[derive(Default)]
struct Opts {
    version: String,
    verify: String,
    check: bool,
    no_refresh: bool,
    force: bool,
}

/// Reads "vttctl v1.2.3 (linux/amd64, ...)".
pub fn version_from_output(s: &str) -> String {
    let f: Vec<&str> = s.split_whitespace().collect();
    if f.len() >= 2 && f[0] == "vttctl" {
        return f[1].to_string();
    }
    s.trim().to_string()
}

/// Whether `v` is a release version (not a development build).
pub fn is_release(v: &str) -> bool {
    selfupdate::parse_version(v).is_some()
}

/// Replace `dst` atomically with a copy of `src`.
fn copy_executable(src: &Path, dst: &Path) -> Result<()> {
    let dir = dst.parent().unwrap_or(Path::new("."));
    let tmp = temp_path(dir, ".vttctl-", ".tmp");
    let _cleanup = Cleanup(tmp.clone());
    fs::copy(src, &tmp)?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
    fs::rename(&tmp, dst)?;
    Ok(())
}

impl App {
    /// GitHub's latest-release API, or the test override.
    pub fn latest_url(&self) -> String {
        if self.release_api.is_empty() { selfupdate::LATEST_API.to_string() } else { self.release_api.clone() }
    }

    fn self_update(&mut self, ctx: &Ctx, o: &Opts) -> Result<()> {
        let mut mirror = std::env::var("VTTCTL_DOWNLOAD_URL").unwrap_or_default();
        if !self.release_base.is_empty() {
            mirror = self.release_base.clone();
        }
        let mut tag = o.version.clone();
        if !tag.is_empty() {
            if selfupdate::parse_version(&tag).is_none() {
                bail!("--version {tag:?} must look like v1.4.0");
            }
            if !tag.starts_with('v') {
                tag = format!("v{tag}");
            }
        }
        if tag.is_empty() && (mirror.is_empty() || o.check) {
            tag = selfupdate::latest(ctx, &self.latest_url(), &self.user_agent())?;
        }
        if o.check {
            let mut s = format!("Installed: {}\nLatest:    {tag}\n", self.version);
            if selfupdate::newer(&tag, &self.version) {
                s.push_str("A newer vttctl is available: run `vttctl self-update`.\n");
            } else if !is_release(&self.version) {
                s.push_str("This is a development build.\n");
            } else {
                s.push_str("vttctl is up to date.\n");
            }
            self.out(s);
            return Ok(());
        }
        if !tag.is_empty() && !o.force && is_release(&self.version) && !selfupdate::newer(&tag, &self.version) {
            self.log.ok(format!("vttctl {} is up to date (latest: {tag}). --force reinstalls it.", self.version));
            return Ok(());
        }

        let bin = self.paths.agent_binary();
        let bin_dir = bin.parent().map(Path::to_path_buf).unwrap_or_default();
        fs::create_dir_all(&bin_dir)?;
        // Download next to the target, so the new binary is renamed into
        // place and never seen half-written.
        let tmp = temp_path(&bin_dir, ".update-", "");
        fs::create_dir(&tmp)?;
        let _cleanup = Cleanup(tmp.clone());
        let base = selfupdate::base_url(&tag, &mirror);
        let asset = selfupdate::asset(selfupdate::arch());
        if tag.is_empty() {
            tag = format!("from {base}");
        }
        self.log.info(format!("Downloading {asset} {tag} ..."));
        let ua = self.user_agent();
        let file = selfupdate::download_release(ctx, &base, &asset, &tmp, &ua)?;
        match selfupdate::verify_signature(ctx, self.runner.as_ref(), &base, &tmp, &o.verify, &ua) {
            Err(e) if selfupdate::is_no_cosign(&e) => {
                self.log.info("Checked the SHA-256 checksum. Install cosign to also verify the release signature.")
            }
            Err(e) => return Err(e),
            Ok(()) if o.verify == selfupdate::VERIFY_SKIP => {
                self.log.warn("Checked the SHA-256 checksum only (--verify skip).")
            }
            Ok(()) => self.log.info("Verified the checksum and the release signature."),
        }
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755))?;
        let out = self
            .runner
            .output(ctx, Cmd::new(&file.display().to_string(), ["version"]))
            .context("the downloaded vttctl does not run on this server")?;
        let new_version = version_from_output(&String::from_utf8_lossy(&out));
        if !o.force && is_release(&self.version) && !selfupdate::newer(&new_version, &self.version) {
            self.log.ok(format!(
                "vttctl {} is up to date (downloaded {new_version}). --force installs it anyway.",
                self.version
            ));
            return Ok(());
        }
        fs::rename(&file, &bin)?;
        config::write_file_atomic(&self.paths.agent_binary_version(), format!("{new_version}\n").as_bytes(), 0o644)?;
        self.log.ok(format!("Installed vttctl {new_version} in {}.", bin.display()));
        self.replace_path_binaries(&bin, &new_version);

        if o.no_refresh {
            self.log.info("Run `vttctl refresh` to apply it to /admin and the login service.");
            return Ok(());
        }
        if self.env_missing() {
            return Ok(());
        }
        self.log.info(format!("Applying vttctl {new_version} (/admin reconnects in a moment) ..."));
        // The new binary is in place: hand the installation lock to the
        // refresh it runs, which takes the lock itself.
        self.close();
        let (mut out, mut err) = (self.stdout.clone(), self.stderr.clone());
        let home = self.paths.home.display().to_string();
        let c = Cmd::new(&bin.display().to_string(), ["--home", home.as_str(), "refresh"])
            .env([format!("{ENV_NO_DELEGATE}=1")])
            .stdout(&mut out)
            .stderr(&mut err);
        self.runner.run(ctx, c)
    }

    /// Copy the new vttctl over the one that was run (and the one on PATH
    /// that delegated to it), when it can write there.
    fn replace_path_binaries(&self, bin: &Path, version: &str) {
        let mut targets: Vec<PathBuf> = Vec::new();
        if let Some(exe) = self.executable
            && let Ok(me) = exe()
        {
            targets.push(me);
        }
        if let Some(p) = std::env::var_os(ENV_PATH_BINARY).filter(|p| !p.is_empty()) {
            targets.push(PathBuf::from(p));
        }
        let mut seen: Vec<PathBuf> = Vec::new();
        for t in targets {
            let Ok(real) = fs::canonicalize(&t) else { continue };
            if seen.contains(&real) || real == bin {
                continue;
            }
            seen.push(real.clone());
            match copy_executable(bin, &real) {
                Ok(()) => self.log.ok(format!("Updated {} to {version}.", real.display())),
                Err(e) => self.log.warn(format!(
                    "Could not update {} ({e:#}): run `sudo install -m 0755 {} {}`, or install.sh. Until then it runs {} for you.",
                    real.display(),
                    bin.display(),
                    real.display(),
                    bin.display()
                )),
            }
        }
    }
}

fn self_update(a: &mut App, ctx: &Ctx, m: &Matches) -> Result<()> {
    let o = Opts {
        version: m.str("version"),
        verify: m.str("verify"),
        check: m.bool("check"),
        no_refresh: m.bool("no-refresh"),
        force: m.bool("force"),
    };
    a.self_update(ctx, &o)
}

/// `vttctl self-update`.
pub fn self_update_cmd() -> Command<App> {
    Command::new("self-update", "Upgrade vttctl itself, the /admin page and the login service")
        .group(GROUP_SETUP)
        .long(
            "Download a vttctl release from GitHub (the latest by default), check its
SHA-256 checksum and, if cosign is installed, its signature, then install it
and apply it like `vttctl refresh`: the /admin agent, the login service
and nginx are recreated with the new version. FoundryVTT keeps running.

It replaces ~/.vttctl/bin/vttctl (used by /admin, the login service and the
vttctl service) and the vttctl you ran, if it can write to it. When /admin
runs the update, the vttctl on the server's PATH is not reachable: it then
runs the newer ~/.vttctl/bin/vttctl for you and says so, until you update
it with `vttctl self-update` or install.sh.

VTTCTL_DOWNLOAD_URL points at a mirror with the release files.",
        )
        .example(
            "  vttctl self-update --check
  vttctl self-update
  vttctl self-update --version v1.4.0",
        )
        .flag(Flag::string("version", "", "release tag to install, e.g. v1.4.0 (default: the latest)"))
        .flag(Flag::string("verify", selfupdate::VERIFY_AUTO, "signature check with cosign: auto, require or skip"))
        .flag(Flag::bool("check", "only report whether a newer release exists"))
        .flag(Flag::bool("no-refresh", "install without recreating the services"))
        .flag(Flag::bool("force", "reinstall the same version, or install an older one"))
        .run(self_update)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(version_from_output("vttctl v1.2.3 (linux/amd64, rustc 1.100.1)\n"), "v1.2.3");
        assert_eq!(version_from_output(" v9 \n"), "v9");
        assert!(is_release("v1.2.3") && !is_release("dev"));
    }
}
