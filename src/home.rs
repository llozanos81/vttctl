//! Prepares the vttctl home directory (~/.vttctl): creates the directory
//! layout, keeps the managed assets in sync with the binary, and migrates
//! installations made by the old vttctl.sh.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};

use crate::config::{Paths, write_file_atomic};

/// Creates the directory layout.
pub fn ensure_dirs(p: &Paths) -> anyhow::Result<()> {
    for d in p.dirs() {
        fs::create_dir_all(&d).with_context(|| format!("mkdir {}", d.display()))?;
    }
    Ok(())
}

/// Writes the embedded managed files (Compose files, nginx config,
/// entrypoint, foundryvtt.json) into the home directory, replacing files
/// whose content or mode differs. Returns the paths it wrote.
pub fn sync_assets(p: &Paths) -> anyhow::Result<Vec<PathBuf>> {
    let mut written = Vec::new();
    for (name, data) in crate::assets::HOME {
        let target = p.home.join(name);
        let mode = if name.ends_with(".sh") { 0o755 } else { 0o644 };
        if let Ok(cur) = fs::read(&target)
            && cur == *data
            && fs::metadata(&target).is_ok_and(|m| m.permissions().mode() & 0o777 == mode)
        {
            continue;
        }
        write_file_atomic(&target, data, mode)?;
        written.push(target);
    }
    Ok(written)
}

/// Moves the runtime data of an old vttctl.sh checkout into the home.
pub struct Migration<'a> {
    /// The old checkout.
    pub from: PathBuf,
    /// The new home.
    pub to: Paths,
    /// Receives one line per moved item.
    pub log: Option<&'a dyn Fn(&str)>,
}

impl Migration<'_> {
    fn items(&self) -> anyhow::Result<Vec<PathBuf>> {
        let mut items =
            vec![PathBuf::from(".env"), PathBuf::from("downloads"), Path::new("backups").join("FoundryVTT")];
        match fs::read_dir(self.from.join("FoundryVTT")) {
            Ok(entries) => {
                let mut names: Vec<String> = entries
                    .flatten()
                    .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| n.starts_with(|c: char| c.is_ascii_digit()))
                    .collect();
                names.sort();
                items.extend(names.into_iter().map(|n| Path::new("FoundryVTT").join(n)));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).context("read FoundryVTT"),
        }
        Ok(items)
    }

    /// Moves every item that exists in `from` and is absent in `to`.
    /// Existing targets are never overwritten. Symlinks (e.g. downloads
    /// pointing to another disk) are recreated as absolute links to the
    /// same place.
    pub fn run(&self) -> anyhow::Result<()> {
        fs::metadata(&self.from).with_context(|| format!("source {}", self.from.display()))?;
        let from = std::path::absolute(&self.from).unwrap_or_else(|_| self.from.clone());
        if from == self.to.home {
            bail!("source and destination are the same directory");
        }
        for it in self.items()? {
            let (src, dst) = (from.join(&it), self.to.home.join(&it));
            let info = match fs::symlink_metadata(&src) {
                Ok(i) => i,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e).with_context(|| format!("lstat {}", src.display())),
            };
            merge_into(&src, &dst, &info).with_context(|| format!("move {}", it.display()))?;
            if let Some(log) = self.log {
                log(&format!("moved {} -> {}", src.display(), dst.display()));
            }
        }
        Ok(())
    }
}

fn mkparent(p: &Path) -> anyhow::Result<()> {
    if let Some(d) = p.parent() {
        fs::create_dir_all(d).with_context(|| format!("mkdir {}", d.display()))?;
    }
    Ok(())
}

/// Moves `src` to `dst`. When `dst` is an existing directory the entries of
/// `src` are moved into it one by one, skipping existing names.
fn merge_into(src: &Path, dst: &Path, info: &fs::Metadata) -> anyhow::Result<()> {
    if info.file_type().is_symlink() {
        let target = fs::canonicalize(src).with_context(|| format!("resolve {}", src.display()))?;
        if fs::symlink_metadata(dst).is_ok() {
            if fs::metadata(dst).is_ok_and(|m| m.is_dir()) {
                if fs::read_dir(dst)?.next().is_some() {
                    bail!(
                        "{} is a link to {} but {} already has files; move them manually",
                        src.display(),
                        target.display(),
                        dst.display()
                    );
                }
                fs::remove_dir(dst)?;
            } else {
                bail!("{} already exists", dst.display());
            }
        }
        mkparent(dst)?;
        symlink(&target, dst)?;
        fs::remove_file(src)?;
        return Ok(());
    }
    let dinfo = match fs::metadata(dst) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            mkparent(dst)?;
            return move_path(src, dst);
        }
        Err(e) => return Err(e.into()),
    };
    if !info.is_dir() || !dinfo.is_dir() {
        bail!("{} already exists", dst.display());
    }
    for e in fs::read_dir(src)? {
        let e = e?;
        let (s, d) = (e.path(), dst.join(e.file_name()));
        if fs::symlink_metadata(&d).is_ok() {
            continue; // never overwrite
        }
        let ei = fs::symlink_metadata(&s)?;
        merge_into(&s, &d, &ei)?;
    }
    Ok(())
}

/// Renames, falling back to copy and delete across file systems.
fn move_path(src: &Path, dst: &Path) -> anyhow::Result<()> {
    if fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    if let Err(e) = copy_tree(src, dst) {
        let _ = fs::remove_dir_all(dst).or_else(|_| fs::remove_file(dst));
        return Err(e);
    }
    if fs::symlink_metadata(src)?.is_dir() {
        fs::remove_dir_all(src)?
    } else {
        fs::remove_file(src)?
    }
    Ok(())
}

/// Copies the user's own old installation (trusted source).
fn copy_tree(src: &Path, dst: &Path) -> anyhow::Result<()> {
    let info = fs::symlink_metadata(src)?;
    let ft = info.file_type();
    if ft.is_dir() {
        fs::create_dir_all(dst)?;
        fs::set_permissions(dst, fs::Permissions::from_mode((info.permissions().mode() & 0o777) | 0o700))?;
        for e in fs::read_dir(src)? {
            let e = e?;
            copy_tree(&e.path(), &dst.join(e.file_name()))?;
        }
    } else if ft.is_symlink() {
        symlink(fs::read_link(src)?, dst)?;
    } else if ft.is_file() {
        let mut input = fs::File::open(src)?;
        let mut out = fs::OpenOptions::new().write(true).create_new(true).open(dst)?;
        std::io::copy(&mut input, &mut out)?;
        out.set_permissions(fs::Permissions::from_mode(info.permissions().mode() & 0o777))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::tempdir;

    #[test]
    fn sync() {
        let p = Paths::new(tempdir("home-sync"));
        ensure_dirs(&p).unwrap();
        let written = sync_assets(&p).unwrap();
        assert!(written.len() >= 6, "{written:?}");
        let m = fs::metadata(p.foundry().join("docker-entrypoint.sh")).unwrap();
        assert_eq!(m.permissions().mode() & 0o777, 0o755);
        for f in [p.compose_prod(), p.compose_dev(), p.foundry_json(), p.home.join("docker/nginx/foundry.conf")] {
            assert!(f.exists(), "{}", f.display());
        }
        assert!(sync_assets(&p).unwrap().is_empty());
        fs::write(p.compose_prod(), "edited").unwrap();
        assert_eq!(sync_assets(&p).unwrap().len(), 1);
        fs::remove_dir_all(&p.home).unwrap();
    }

    #[test]
    fn migration() {
        let root = tempdir("home-migrate");
        let old = root.join("old");
        let mk = |rel: &str, body: &str| {
            let p = old.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, body).unwrap();
        };
        mk(".env", "DEFAULT_VER=11.315\n");
        mk("FoundryVTT/11.315/package.json", "{}");
        mk("FoundryVTT/docker-entrypoint.sh", "old");
        mk("backups/FoundryVTT/foundry_userdata_11.315-20250101.tar", "tar");
        mk("backups/FoundryVTT/index.html", "old index");
        let disk = root.join("disk");
        fs::create_dir_all(&disk).unwrap();
        fs::write(disk.join("FoundryVTT-11.315.zip"), "zip").unwrap();
        symlink(&disk, old.join("downloads")).unwrap();

        let to = Paths::new(root.join("new/.vttctl"));
        ensure_dirs(&to).unwrap();
        fs::write(to.backups().join("index.html"), "new index").unwrap();
        Migration { from: old.clone(), to: to.clone(), log: None }.run().unwrap();
        assert_eq!(fs::read_to_string(to.env()).unwrap(), "DEFAULT_VER=11.315\n");
        assert!(to.version_dir("11.315").join("package.json").exists());
        assert!(to.backups().join("foundry_userdata_11.315-20250101.tar").exists());
        assert_eq!(fs::read_to_string(to.backups().join("index.html")).unwrap(), "new index");
        assert!(!to.foundry().join("docker-entrypoint.sh").exists(), "managed file migrated");
        assert_eq!(fs::read_link(to.downloads()).unwrap(), fs::canonicalize(&disk).unwrap());
        assert!(to.downloads().join("FoundryVTT-11.315.zip").exists());
        assert!(Migration { from: to.home.clone(), to: to.clone(), log: None }.run().is_err());
        fs::remove_dir_all(&root).unwrap();
    }
}
