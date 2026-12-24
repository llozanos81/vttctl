//! Backups and restores (port of `internal/cli/data.go` and
//! `internal/cli/restore.go`).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};

use super::admin::{password_cmd, set_password};
use super::app::{App, GROUP_DATA};
use super::cmd::{Args, Command, Flag, Matches};
use crate::backup::{self, Manifest, World};
use crate::config;
use crate::ctx::Ctx;
use crate::docker;
use crate::foundry::{self, Compat};
use crate::logx::Logger;
use crate::prompt;

/// The flags shared by the restore commands.
#[derive(Default, Clone)]
pub struct RestoreFlags {
    /// --to.
    pub to: String,
    /// --merge.
    pub merge: bool,
    /// --force.
    pub force: bool,
    /// --backup-first.
    pub backup_first: bool,
}

impl RestoreFlags {
    fn from(m: &Matches) -> Self {
        RestoreFlags {
            to: m.str("to"),
            merge: m.bool("merge"),
            force: m.bool("force"),
            backup_first: m.bool("backup-first"),
        }
    }
}

fn restore_flags(c: Command<App>, prod: bool) -> Command<App> {
    let mut c = c;
    if prod {
        c = c
            .flag(Flag::string(
                "to",
                "",
                "FoundryVTT version to run after the restore (default: DEFAULT_VER); it becomes the default",
            ))
            .flag(Flag::bool("backup-first", "back up the current data before replacing it"));
    }
    c.flag(Flag::bool("merge", "extract over the current files instead of replacing the user data"))
        .flag(Flag::bool("force", "restore even if the target version cannot read the backup's data"))
}

const RESTORE_HELP: &str = "The backup's FoundryVTT version and the version of each world are read
from the archive (or its .json sidecar). The target version (DEFAULT_VER,
or --to) must be the same or newer: FoundryVTT never downgrades data. Each
FoundryVTT release only migrates data from the last two generations, so
older backups must be upgraded in steps. Worlds migrate the first time
they are launched in the new version.

The current user data is replaced: it is moved aside, the archive is
extracted, and on any error the previous data is put back. Use --merge to
extract over the existing files instead, and --backup-first to keep a copy
of the current data. Symbolic links and device files in the archive are
skipped.";

/// "unknown" for an empty version.
pub fn or_unknown(v: &str) -> &str {
    if v.is_empty() { "unknown" } else { v }
}

/// Log one line per world.
pub fn log_worlds(log: &Logger, worlds: &[World]) {
    for w in worlds {
        log.info(format!(
            "  world {:<24} FoundryVTT {:<8} {} {}",
            w.id,
            or_unknown(&w.core_version),
            w.system,
            w.system_version
        ));
    }
}

/// Versions that are extracted or have an image, sorted, without
/// duplicates.
pub fn installed_versions(extracted: &[String], images: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for v in extracted.iter().chain(images) {
        if !out.contains(v) {
            out.push(v.clone());
        }
    }
    foundry::sort(&mut out);
    out
}

/// Answers which installed versions can run a backup. It reads the version
/// table once, then serves any number of backups (the dashboard lists
/// them all every few seconds).
pub struct RestoreChecker {
    compat: std::result::Result<BTreeMap<i64, Compat>, String>,
    installed: Vec<String>,
}

impl RestoreChecker {
    /// A checker for the extracted versions and image tags.
    pub fn new(foundry_json: &Path, extracted: &[String], images: &[String]) -> Self {
        RestoreChecker {
            compat: foundry::load_compat(foundry_json).map_err(|e| e.to_string()),
            installed: installed_versions(extracted, images),
        }
    }

    /// The installed versions that can run the backup's data, and the
    /// reasons the others cannot.
    pub fn targets(&self, m: &Manifest) -> (Vec<String>, Vec<String>) {
        let compat = match &self.compat {
            Ok(c) => c,
            Err(e) => return (Vec::new(), vec![e.clone()]),
        };
        let (mut ok, mut bad) = (Vec::new(), Vec::new());
        for v in &self.installed {
            match foundry::check_restore(compat, &m.newest(), &m.oldest(), v) {
                Ok(()) => ok.push(v.clone()),
                Err(e) => bad.push(format!("{v}: {e}")),
            }
        }
        (ok, bad)
    }
}

impl App {
    /// Archive the production volume. `suffix` is added to the file name
    /// before the extension (e.g. ".before-restore").
    pub fn backup(&self, ctx: &Ctx, stop: bool, suffix: &str) -> Result<backup::File> {
        if !self.docker.volume_exists(ctx, docker::VOLUME) {
            bail!("volume {} does not exist: nothing to back up", docker::VOLUME);
        }
        self.check_backup_space(ctx)?;
        let st = self.fetch_status(ctx);
        let mut version = st.version_str().to_string();
        if version.is_empty() {
            version = self.cfg.default_ver.clone();
        }
        if version.is_empty() {
            bail!("cannot tell the FoundryVTT version: start FoundryVTT or set DEFAULT_VER");
        }
        if let Ok(v) = foundry::normalize(&version) {
            version = v;
        }
        if st.active && !stop {
            self.log.warn(format!(
                "World {:?} is active; changes made during the backup may be missed. Use --stop for a consistent snapshot.",
                st.world_str()
            ));
        }
        let mut stopped = false;
        if stop && self.docker.container(ctx, docker::PROD_PROJECT, docker::APP_SERVICE).is_ok_and(|id| !id.is_empty())
        {
            self.log.info("Stopping FoundryVTT for the backup ...");
            self.docker.compose(ctx, false, &["stop", docker::APP_SERVICE])?;
            stopped = true;
        }
        let r = self.backup_volume(ctx, &version, suffix);
        if stopped {
            // Start again even if the backup was interrupted.
            match self.docker.compose(&ctx.without_cancel(), false, &["start", docker::APP_SERVICE]) {
                Err(e) => self.log.error(format!("Could not start FoundryVTT again: {e:#}")),
                Ok(()) => self.log.info("FoundryVTT is starting again."),
            }
        }
        r
    }

    fn backup_volume(&self, ctx: &Ctx, version: &str, suffix: &str) -> Result<backup::File> {
        let worlds = backup::manifest::volume_worlds(ctx, &self.docker, docker::VOLUME).unwrap_or_else(|e| {
            self.log.warn(format!("Could not read the worlds' versions: {e:#}"));
            Vec::new()
        });
        let begin = self.now();
        let name = self.backup_name(version, begin, suffix);
        self.log.info(format!("Backing up FoundryVTT {version} to {name} ..."));
        let m = Manifest {
            foundry_version: version.to_string(),
            created: Some(begin),
            vttctl: self.version.clone(),
            worlds: worlds.clone(),
            ..Manifest::default()
        };
        let f = backup::create(ctx, &self.docker, &self.paths.backups(), docker::VOLUME, &name, m)?;
        log_worlds(&self.log, &worlds);
        self.refresh_backups(version).context("backup saved, but the listing was not updated")?;
        let took = self.now().duration_since(begin).as_secs_f64().round();
        self.log.ok(format!(
            "Backup {} ({}, md5 {}) created in {}.",
            f.name,
            backup::human_size(f.size),
            f.md5,
            crate::auth::go_duration(Duration::from_secs(took.max(0.0) as u64))
        ));
        self.log.info(format!("Download it from {}/backups/", self.cfg.public_url()));
        Ok(f)
    }

    /// Refuse a backup that would fill the disk, before FoundryVTT is
    /// stopped for it. If the volume cannot be measured, only warn: a
    /// backup is better than none.
    fn check_backup_space(&self, ctx: &Ctx) -> Result<()> {
        let size = match backup::volume_size(ctx, &self.docker, docker::VOLUME) {
            Ok(s) => s,
            Err(e) => {
                self.log.warn(format!("Could not check the free disk space: {e:#}"));
                return Ok(());
            }
        };
        fs::create_dir_all(self.paths.backups())?;
        match crate::agent::free_bytes(&self.paths.backups()) {
            Ok(free) => backup::check_space(size, free),
            Err(e) => {
                self.log.warn(format!("Could not check the free disk space: {e:#}"));
                Ok(())
            }
        }
    }

    /// foundry_userdata_<version>-<YYYYMMDD><suffix>.tar or, when that
    /// exists, with the time added (-<YYYYMMDD>.<HHMMSS><suffix>.tar): a
    /// backup never replaces another, which may be the last good copy.
    fn backup_name(&self, version: &str, at: jiff::Timestamp, suffix: &str) -> String {
        let local = at.to_zoned(self.tz.clone());
        let full = backup::name(version, local.date());
        let base = full.strip_suffix(".tar").unwrap_or(&full);
        let name = format!("{base}{suffix}.tar");
        if self.backup_exists(&name) {
            return format!("{base}.{}{suffix}.tar", local.strftime("%H%M%S"));
        }
        name
    }

    /// Whether `name` exists in any compression.
    fn backup_exists(&self, name: &str) -> bool {
        ["", ".gz", ".bz2"].iter().any(|ext| self.paths.backups().join(format!("{name}{ext}")).exists())
    }

    fn cleanup_backups(&mut self, names: &[String]) -> Result<()> {
        let mut files = backup::list(&self.paths.backups())?;
        if files.is_empty() {
            self.log.info(format!("No backups in {}.", self.paths.backups().display()));
            return Ok(());
        }
        files.sort_by_key(|f| f.mod_time);
        let mut picked = Vec::new();
        if !names.is_empty() {
            for n in names {
                let base = Path::new(n).file_name().map(|b| b.to_string_lossy().into_owned()).unwrap_or_default();
                let f = files
                    .iter()
                    .find(|f| f.name == base)
                    .ok_or_else(|| anyhow!("backup {n:?} not found in {}", self.paths.backups().display()))?;
                picked.push(f.clone());
            }
        } else {
            let items: Vec<String> = files
                .iter()
                .map(|f| {
                    let day = jiff::Timestamp::try_from(f.mod_time)
                        .map(|t| t.to_zoned(self.tz.clone()).strftime("%Y-%m-%d").to_string())
                        .unwrap_or_default();
                    format!("{}  ({}, {day})", f.name, backup::human_size(f.size))
                })
                .collect();
            for i in self.prompt.choose_many("Select backups to delete (oldest first):", &items)? {
                picked.push(files[i].clone());
            }
        }
        for f in &picked {
            self.confirm_or_cancel(&format!("Delete backup {}?", f.name))?;
            backup::delete(f)?;
            self.log.info(format!("Deleted {}.", f.name));
        }
        self.refresh_backups("")?;
        self.log.ok("Backup listing updated.");
        Ok(())
    }

    /// Resolve an argument or let the user pick a backup.
    fn pick_backup(&mut self, arg: &str) -> Result<std::path::PathBuf> {
        if !arg.is_empty() {
            return self.resolve_backup(arg);
        }
        let files = backup::list(&self.paths.backups())?;
        let Some(latest) = backup::latest(&files) else {
            bail!("no backups in {}", self.paths.backups().display());
        };
        if !self.prompt.interactive {
            if self.yes {
                return Ok(latest.path.clone());
            }
            return Err(prompt::Error::NotInteractive.into());
        }
        let names: Vec<String> = files.iter().map(|f| f.name.clone()).collect();
        let latest_name = latest.name.clone();
        let i = self.prompt.choose("Select the backup to restore (latest is marked):", &names, &latest_name)?;
        Ok(files[i].path.clone())
    }

    /// The extracted versions and image tags.
    pub fn installed(&self, ctx: &Ctx) -> (Vec<String>, Vec<String>) {
        (
            foundry::extracted_versions(&self.paths.foundry()).unwrap_or_default(),
            self.docker.image_versions(ctx).unwrap_or_default(),
        )
    }

    /// An archive's manifest, scanning archives without one and caching the
    /// result next to archives in the backups directory.
    pub fn inspect_backup(&self, path: &Path, log: &Logger) -> Result<Manifest> {
        if let Some(m) = backup::manifest::read_manifest(path)? {
            return Ok(m);
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if !backup::manifest::sidecar_path(path).exists() {
            log.info(format!("{name} has no vttctl manifest; reading it to find its worlds ..."));
        }
        let m = backup::manifest::inspect(path)?;
        if path.parent() == Some(self.paths.backups().as_path())
            && let Err(e) = backup::manifest::write_sidecar(path, &m)
        {
            log.warn(format!("Could not cache the manifest: {e:#}"));
        }
        Ok(m)
    }

    fn restore_into(&mut self, ctx: &Ctx, archive: &Path, dev: bool, f: &RestoreFlags) -> Result<()> {
        let volume = if dev { docker::DEV_VOLUME } else { docker::VOLUME };
        let how = if f.merge {
            "Files with the same names are overwritten; other files are kept."
        } else {
            "The current user data is replaced (it is put back if the restore fails)."
        };
        self.confirm_or_cancel(&format!("Restore {} into volume {volume}? {how}", base_name(archive)))?;
        let log = std::sync::Arc::clone(&self.log);
        self.restore_archive(ctx, archive, dev, f, &log)
    }

    /// Restore without asking; the caller confirmed.
    pub fn restore_archive(
        &mut self,
        ctx: &Ctx,
        archive: &Path,
        dev: bool,
        f: &RestoreFlags,
        log: &Logger,
    ) -> Result<()> {
        let (volume, project) =
            if dev { (docker::DEV_VOLUME, docker::DEV_PROJECT) } else { (docker::VOLUME, docker::PROD_PROJECT) };
        backup::detect_strip(archive)?;
        let m = self.inspect_backup(archive, log)?;
        let name = base_name(archive);
        log.info(format!("{name}: FoundryVTT {}, {} world(s).", or_unknown(&m.foundry_version), m.worlds.len()));
        log_worlds(log, &m.worlds);
        let current = self.cfg.default_ver.clone();
        let mut target = current.clone();
        if !f.to.is_empty() {
            if !foundry::valid_version(&f.to) {
                bail!("invalid version {:?}, expected e.g. 13.351", f.to);
            }
            target = f.to.clone();
        }
        if target.is_empty() {
            bail!("DEFAULT_VER is not set: pass --to <version>");
        }
        let compat = foundry::load_compat(&self.paths.foundry_json())?;
        if let Err(e) = foundry::check_restore(&compat, &m.newest(), &m.oldest(), &target) {
            if !f.force {
                bail!("cannot restore into FoundryVTT {target}: {e} (--force restores anyway)");
            }
            log.warn(format!("Restoring anyway (--force): {e}"));
        }
        if m.newest().is_empty() {
            log.warn(format!("The backup's FoundryVTT version is unknown; make sure {target} can read it."));
        }
        if target != current {
            self.prepare_version(ctx, &target)?;
        }
        if f.backup_first && self.docker.volume_exists(ctx, docker::VOLUME) {
            log.info("Backing up the current data first ...");
            self.backup(ctx, false, ".before-restore").context("backup before restore")?;
        }
        self.docker.ensure_volume(ctx, volume)?;
        let mut id = self.docker.container(ctx, project, docker::APP_SERVICE).unwrap_or_default();
        if !id.is_empty() {
            log.info("Stopping FoundryVTT during the restore ...");
            self.docker.compose(ctx, dev, &["stop", docker::APP_SERVICE])?;
        }
        log.info(format!("Restoring {name} ..."));
        let logf = |s: &str| log.info(s);
        let opts = backup::restore::RestoreOptions { merge: f.merge, log: Some(&logf) };
        let mut r = backup::restore::restore(
            ctx,
            &self.docker,
            archive,
            volume,
            self.cfg.foundry_uid,
            self.cfg.foundry_gid,
            &opts,
        );
        if r.is_ok() && target != current {
            r = config::set_key(&self.paths.env(), "DEFAULT_VER", &target).and_then(|_| self.reload_config());
            if r.is_ok() {
                log.info(format!("Default version set to {target}; starting it ..."));
                self.start(&ctx.without_cancel())?;
                id.clear();
            }
        }
        if !id.is_empty() {
            match self.docker.compose(&ctx.without_cancel(), dev, &["start", docker::APP_SERVICE]) {
                Err(e) => log.error(format!("Could not start FoundryVTT again: {e:#}")),
                Ok(()) => log.info("FoundryVTT is starting again."),
            }
        }
        r?;
        log.ok(format!("Restored {name} into {volume} (FoundryVTT {target})."));
        let n = m.newest();
        if !n.is_empty() && foundry::compare(&target, &n).is_gt() {
            log.info(format!(
                "FoundryVTT {target} migrates each world from {n} the first time it is launched: launch every world once, then take a new backup."
            ));
        }
        Ok(())
    }

    /// Make sure the image for `version` exists: extract the downloaded zip
    /// and build the image when needed.
    pub fn prepare_version(&mut self, ctx: &Ctx, version: &str) -> Result<()> {
        if self.docker.image_exists(ctx, &docker::image(version)) {
            return Ok(());
        }
        if !self.paths.version_dir(version).exists() {
            if foundry::find_zip(&self.paths.downloads(), version).is_err() {
                bail!("FoundryVTT {version} is not downloaded; run `vttctl download <url>` first");
            }
            self.extract(version)?;
        }
        self.build(ctx, version, false)
    }

    /// Refuse an upgrade the current worlds cannot survive.
    pub fn check_upgrade(&self, ctx: &Ctx, target: &str) -> Result<()> {
        if !self.docker.volume_exists(ctx, docker::VOLUME) {
            return Ok(());
        }
        let worlds = match backup::manifest::volume_worlds(ctx, &self.docker, docker::VOLUME) {
            Ok(w) => w,
            Err(e) => {
                self.log.warn(format!("Could not read the worlds' versions: {e:#}"));
                return Ok(());
            }
        };
        if worlds.is_empty() {
            return Ok(());
        }
        let compat = foundry::load_compat(&self.paths.foundry_json())?;
        let m = Manifest { worlds, ..Manifest::default() };
        foundry::check_restore(&compat, &m.newest(), &m.oldest(), target)?;
        Ok(())
    }
}

/// The file name of a path.
pub fn base_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn backup_cmd(a: &mut App, ctx: &Ctx, m: &Matches) -> Result<()> {
    if m.bool("cleanup") {
        return a.cleanup_backups(&m.args);
    }
    if !m.args.is_empty() {
        bail!("file names are only accepted with --cleanup");
    }
    a.backup(ctx, m.bool("stop"), "").map(drop)
}

fn backup_list(a: &mut App, _: &Ctx, _: &Matches) -> Result<()> {
    let files = backup::list(&a.paths.backups())?;
    if files.is_empty() {
        a.log.info(format!("No backups in {}", a.paths.backups().display()));
        return Ok(());
    }
    let mut s = String::new();
    for f in files {
        s.push_str(&format!(
            "{:<48} {:<8} {:<10} {:>8} {}\n",
            f.name,
            f.version,
            backup::format_date(&f.date),
            backup::human_size(f.size),
            f.md5
        ));
    }
    a.out(s);
    Ok(())
}

fn backup_password(a: &mut App, _: &Ctx, m: &Matches) -> Result<()> {
    let l = a.backups_login();
    set_password(a, l, m)
}

fn backup_inspect(a: &mut App, ctx: &Ctx, m: &Matches) -> Result<()> {
    let path = match a.resolve_backup(m.arg0()) {
        Ok(p) => p,
        Err(_) => std::path::absolute(m.arg0())?,
    };
    let log = std::sync::Arc::clone(&a.log);
    let man = a.inspect_backup(&path, &log)?;
    let mut s = format!("Backup:       {}\n", base_name(&path));
    s.push_str(&format!("FoundryVTT:   {}\n", or_unknown(&man.foundry_version)));
    if let Some(c) = man.created {
        s.push_str(&format!("Created:      {}\n", crate::status::rfc3339(c)));
    }
    for w in &man.worlds {
        s.push_str(&format!(
            "World:        {:<24} FoundryVTT {:<8} {} {}\n",
            w.id,
            or_unknown(&w.core_version),
            w.system,
            w.system_version
        ));
    }
    let (extracted, images) = a.installed(ctx);
    let (ok, bad) = RestoreChecker::new(&a.paths.foundry_json(), &extracted, &images).targets(&man);
    s.push_str(&format!("Restore into: {}\n", ok.join(", ")));
    if ok.is_empty() {
        s.push_str("Restore into: none of the installed versions\n");
    }
    for b in bad {
        s.push_str(&format!("  not {b}\n"));
    }
    a.out(s);
    Ok(())
}

fn restore(a: &mut App, ctx: &Ctx, m: &Matches) -> Result<()> {
    let path = a.pick_backup(m.arg0())?;
    a.restore_into(ctx, &path, false, &RestoreFlags::from(m))
}

fn restore_tar(a: &mut App, ctx: &Ctx, m: &Matches) -> Result<()> {
    let path = std::path::absolute(m.arg0())?;
    fs::metadata(&path).with_context(|| format!("stat {}", path.display()))?;
    a.restore_into(ctx, &path, false, &RestoreFlags::from(m))
}

fn restore_dev(a: &mut App, ctx: &Ctx, m: &Matches) -> Result<()> {
    let path = if m.arg0().is_empty() {
        let files = backup::list(&a.paths.backups())?;
        match backup::latest(&files) {
            Some(l) => l.path.clone(),
            None => bail!("no backups in {}", a.paths.backups().display()),
        }
    } else {
        a.resolve_backup(m.arg0())?
    };
    a.restore_into(ctx, &path, true, &RestoreFlags::from(m))
}

/// The commands of this group.
pub fn commands() -> Vec<Command<App>> {
    vec![
        Command::new("backup", "Back up the user data volume (--cleanup to delete old backups)")
            .group(GROUP_DATA)
            .long(
                "Archive the FoundryVTT user data volume into
~/.vttctl/backups/FoundryVTT/foundry_userdata_<version>-<YYYYMMDD>.tar and
update the /backups page.

The archive is written to a .partial file and renamed when complete, so an
interrupted backup is never mistaken for a good one; tmux or screen are no
longer required. Use --stop for a fully consistent snapshot: FoundryVTT is
stopped during the backup and started again afterwards.

With --cleanup, delete backups instead: pass file names, or pick them from
a list.",
            )
            .example(
                "  vttctl backup
  vttctl backup --stop
  vttctl backup --cleanup
  vttctl backup --cleanup foundry_userdata_13.346-20260101.tar -y",
            )
            .args(Args::Any)
            .env()
            .flag(Flag::bool("cleanup", "delete backups instead of creating one"))
            .flag(Flag::bool("stop", "stop FoundryVTT during the backup for a consistent snapshot"))
            .run(backup_cmd)
            .subs([
                password_cmd("Set or reset the login for the /backups page", backup_password),
                Command::new("list", "List backups").run(backup_list),
                Command::new(
                    "inspect <backup>",
                    "Show a backup's FoundryVTT version, its worlds and the versions it can be restored into",
                )
                .args(Args::Exact(1))
                .run(backup_inspect),
            ]),
        restore_flags(
            Command::new("restore [backup]", "Restore a backup into the user data volume")
                .group(GROUP_DATA)
                .long(format!(
                    "Restore a backup from ~/.vttctl/backups/FoundryVTT into the user data
volume. Without an argument, pick one from a list (with --yes: the latest).
FoundryVTT is stopped during the restore and started again afterwards.

{RESTORE_HELP}"
                ))
                .example(
                    "  vttctl restore foundry_userdata_12.343-20260101.tar
  vttctl restore foundry_userdata_12.343-20260101.tar --to 13.351 --backup-first",
                )
                .args(Args::Max(1))
                .env()
                .run(restore),
            true,
        ),
        restore_flags(
            Command::new(
                "restore-tar <file>",
                "Restore any FoundryVTT user-data archive (.tar, .tar.gz, .tgz, .tar.bz2)",
            )
            .group(GROUP_DATA)
            .long(format!(
                "Restore an archive made outside vttctl. The archive must contain the
FoundryVTT user-data directories (Data, Config, Logs) at any depth; leading
directories are stripped automatically. Archives without a vttctl manifest
are read completely first to find the worlds' versions.

{RESTORE_HELP}"
            ))
            .args(Args::Exact(1))
            .env()
            .run(restore_tar),
            true,
        ),
        restore_flags(
            Command::new("restoredev [backup]", "Restore a backup (default: the latest) into the development instance")
                .group(GROUP_DATA)
                .long(format!(
                    "Restore a backup into the development instance, which also runs DEFAULT_VER.\n\n{RESTORE_HELP}"
                ))
                .args(Args::Max(1))
                .env()
                .run(restore_dev),
            false,
        ),
    ]
}
