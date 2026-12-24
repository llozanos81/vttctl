//! FoundryVTT release zips: inspection and safe extraction. Zip input is
//! untrusted: absolute paths, `..` components and symlinks that point
//! outside the target abort the extraction, and each file is capped.

use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::{OpenOptionsExt, symlink};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, anyhow, bail};

use super::parse_package_json;

/// A validated FoundryVTT release zip.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Release {
    /// "<generation>.<build>".
    pub version: String,
    /// The Linux desktop build (resources/app layout).
    pub electron: bool,
}

const S_IFMT: u32 = 0o170000;
const S_IFLNK: u32 = 0o120000;
const S_IFDIR: u32 = 0o040000;

/// One extracted file is at most 2 GiB (releases are a few hundred MiB in
/// total), to stop decompression bombs.
pub const MAX_ENTRY_SIZE: u64 = 2 << 30;

fn open(path: &Path) -> anyhow::Result<zip::ZipArchive<fs::File>> {
    let f = fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    zip::ZipArchive::new(f).map_err(anyhow::Error::from)
}

/// Checks that `zip_path` is a FoundryVTT Linux or Node.js release and
/// returns its version.
pub fn inspect_zip(zip_path: &Path) -> anyhow::Result<Release> {
    let base = zip_path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let mut zr = open(zip_path).map_err(|e| anyhow!("{base} is not a zip file: {e:#}"))?;
    let mut pkg: Option<usize> = None;
    let mut r = Release::default();
    let mut looks_like_foundry = false;
    for i in 0..zr.len() {
        let f = zr.by_index_raw(i)?;
        let raw = f.name()?.into_owned();
        let name = raw.strip_prefix("./").unwrap_or(&raw);
        let lower = name.to_lowercase();
        if lower.ends_with(".exe") || name.contains(".app/Contents/") {
            bail!("this is the Windows or macOS build; download the Linux or Node.js build");
        }
        if name == "package.json" || (name == "resources/app/package.json" && pkg.is_none()) {
            pkg = Some(i);
        }
        if name.starts_with("resources/app/") || name == "foundryvtt" || name == "libEGL.so" {
            r.electron = true;
            looks_like_foundry = true;
        }
        if ["client/", "common/", "public/", "templates/"].iter().any(|d| name.starts_with(d)) || name == "license.html"
        {
            looks_like_foundry = true;
        }
    }
    let Some(pkg) = pkg else { bail!("package.json not found: not a FoundryVTT release") };
    if !looks_like_foundry {
        bail!("missing FoundryVTT directories: not a FoundryVTT release");
    }
    let mut data = Vec::new();
    zr.by_index(pkg)?.take(1 << 20).read_to_end(&mut data)?;
    r.version = parse_package_json(&data)?;
    Ok(r)
}

/// The file name a downloaded release is stored under.
pub fn zip_name(r: &Release, url: &str) -> String {
    if r.electron {
        format!("FoundryVTT-{}.zip", r.version)
    } else if url.contains("FoundryVTT-Linux-") {
        format!("FoundryVTT-Linux-{}.zip", r.version)
    } else {
        format!("FoundryVTT-Node-{}.zip", r.version)
    }
}

/// The error for archive paths that would land outside the target.
pub const ESCAPE: &str = "path escapes the target directory";

/// Joins a slash-separated archive path to `root`, rejecting absolute
/// paths and any `..` component.
pub fn safe_join(root: &Path, name: &str) -> anyhow::Result<PathBuf> {
    let name = name.replace('\\', "/");
    if name.starts_with('/') || name.split('/').any(|p| p == "..") {
        bail!(ESCAPE);
    }
    let rel = Path::new(&name);
    if rel.components().any(|c| !matches!(c, Component::Normal(_) | Component::CurDir)) {
        bail!(ESCAPE);
    }
    Ok(root.join(rel))
}

/// Lexical `path.Join(path.Dir(name), link)` for symlink checks.
fn link_path(name: &str, link: &str) -> String {
    let dir = name.trim_end_matches('/').rsplit_once('/').map_or("", |(d, _)| d);
    let mut parts: Vec<&str> = Vec::new();
    for p in dir.split('/').chain(link.split('/')) {
        match p {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return "..".into();
                }
            }
            _ => parts.push(p),
        }
    }
    parts.join("/")
}

/// Unpacks `zip_path` into `dest`. Entries that would land outside `dest`
/// (zip slip) abort the extraction.
pub fn extract(zip_path: &Path, dest: &Path) -> anyhow::Result<()> {
    let mut zr = open(zip_path)?;
    fs::create_dir_all(dest).with_context(|| format!("mkdir {}", dest.display()))?;
    for i in 0..zr.len() {
        let mut f = zr.by_index(i)?;
        let name = f.name()?.into_owned();
        extract_file(&mut f, &name, dest).with_context(|| format!("extract {name}"))?;
    }
    Ok(())
}

fn mkparent(p: &Path) -> io::Result<()> {
    match p.parent() {
        Some(d) => fs::create_dir_all(d),
        None => Ok(()),
    }
}

fn extract_file(f: &mut zip::read::ZipFile<'_, fs::File>, name: &str, dest: &Path) -> anyhow::Result<()> {
    let target = safe_join(dest, name)?;
    let mode = f.unix_mode().unwrap_or(0);
    let kind = mode & S_IFMT;
    if name.ends_with('/') || kind == S_IFDIR {
        fs::create_dir_all(&target)?;
        return Ok(());
    }
    if kind == S_IFLNK {
        let mut link = String::new();
        f.take(4096).read_to_string(&mut link)?;
        if link.starts_with('/') {
            bail!(ESCAPE);
        }
        let joined = link_path(name, &link);
        if joined == ".." {
            bail!(ESCAPE);
        }
        safe_join(dest, &joined)?;
        mkparent(&target)?;
        symlink(&link, &target)?;
        return Ok(());
    }
    if kind != 0 && kind != 0o100000 {
        return Ok(()); // devices, pipes: ignored
    }
    mkparent(&target)?;
    let perm = (mode & 0o777) | 0o644;
    let mut out = fs::OpenOptions::new().create(true).write(true).truncate(true).mode(perm).open(&target)?;
    let n = io::copy(&mut f.take(MAX_ENTRY_SIZE + 1), &mut out)?;
    if n > MAX_ENTRY_SIZE {
        bail!("file larger than 2 GiB");
    }
    Ok(())
}

/// Checks an extracted release directory and returns its version.
pub fn validate_app(dir: &Path) -> anyhow::Result<String> {
    let data = ["package.json", "resources/app/package.json"]
        .iter()
        .find_map(|p| fs::read(dir.join(p)).ok())
        .ok_or_else(|| anyhow!("package.json not found: not a FoundryVTT release"))?;
    let version = parse_package_json(&data)?;
    for p in ["client", "common", "public", "resources", "templates", "foundryvtt", "license.html"] {
        if dir.join(p).exists() {
            return Ok(version);
        }
    }
    bail!("missing FoundryVTT directories: not a FoundryVTT release")
}

#[cfg(test)]
pub(crate) mod testzip {
    //! Writes test zips.
    use std::io::Write;
    use std::path::{Path, PathBuf};

    /// A zip entry: name, body, unix mode (0 = 0644 file, S_IFLNK|… = link).
    pub struct Entry<'a>(pub &'a str, pub &'a str, pub u32);

    /// Writes `entries` to `dir/release.zip`.
    pub fn make(dir: &Path, entries: &[Entry]) -> PathBuf {
        let p = dir.join("release.zip");
        let mut zw = zip::ZipWriter::new(std::fs::File::create(&p).unwrap());
        for Entry(name, body, mode) in entries {
            let mode = if *mode == 0 { 0o644 } else { *mode };
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .unix_permissions(mode & 0o777);
            if mode & super::S_IFMT == super::S_IFLNK {
                zw.add_symlink(*name, *body, opts).unwrap();
            } else if name.ends_with('/') {
                zw.add_directory(*name, opts).unwrap();
            } else {
                zw.start_file(*name, opts).unwrap();
                zw.write_all(body.as_bytes()).unwrap();
            }
        }
        zw.finish().unwrap();
        p
    }
}

#[cfg(test)]
mod tests {
    use super::testzip::{Entry, make};
    use super::*;
    use crate::testutil::tempdir;
    use std::os::unix::fs::PermissionsExt;

    const PKG: &str = r#"{"name":"foundryvtt","version":"13.346.0"}"#;
    const LINK: u32 = S_IFLNK | 0o777;

    #[test]
    fn inspects() {
        let d = tempdir("zip-inspect");
        let node = make(&d, &[Entry("package.json", PKG, 0), Entry("client/x.js", "", 0)]);
        let r = inspect_zip(&node).unwrap();
        assert_eq!((r.version.as_str(), r.electron), ("13.346", false));
        assert_eq!(zip_name(&r, "https://x"), "FoundryVTT-Node-13.346.zip");
        let electron = make(
            &d,
            &[
                Entry("resources/app/package.json", r#"{"name":"FoundryVTT","version":"12.331"}"#, 0),
                Entry("foundryvtt", "", 0o755),
            ],
        );
        let r = inspect_zip(&electron).unwrap();
        assert_eq!((r.version.as_str(), r.electron), ("12.331", true));
        let bad: [&[Entry]; 4] = [
            &[Entry("resources/app/package.json", PKG, 0), Entry("FoundryVTT.exe", "", 0)],
            &[Entry("client/x.js", "", 0)],
            &[Entry("package.json", r#"{"name":"left-pad","version":"1.0.0"}"#, 0), Entry("client/x.js", "", 0)],
            &[Entry("package.json", PKG, 0)],
        ];
        for (i, entries) in bad.iter().enumerate() {
            assert!(inspect_zip(&make(&d, entries)).is_err(), "case {i} accepted");
        }
        fs::write(d.join("junk.zip"), "nope").unwrap();
        assert!(
            format!("{:#}", inspect_zip(&d.join("junk.zip")).unwrap_err()).starts_with("junk.zip is not a zip file")
        );
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn rejects_zip_slip() {
        let d = tempdir("zip-slip");
        for (i, e) in [
            Entry("../evil.txt", "x", 0),
            Entry("a/../../evil.txt", "x", 0),
            Entry("/etc/evil", "x", 0),
            Entry("link", "../../etc/passwd", LINK),
            Entry("link2", "/etc/passwd", LINK),
        ]
        .into_iter()
        .enumerate()
        {
            let z = make(&d, &[e]);
            assert!(extract(&z, &d.join(format!("out{i}"))).is_err(), "case {i} extracted");
        }
        assert!(!d.join("evil.txt").exists());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn extracts_and_validates() {
        let d = tempdir("zip-extract");
        let z = make(
            &d,
            &[
                Entry("package.json", PKG, 0),
                Entry("client/", "", 0),
                Entry("client/x.js", "ok", 0),
                Entry("bin/run", "#!", 0o755),
                Entry("lib/libx.so", "elf", 0),
                Entry("lib/libx.so.1", "libx.so", LINK),
            ],
        );
        let dest = d.join("13.346");
        extract(&z, &dest).unwrap();
        assert_eq!(validate_app(&dest).unwrap(), "13.346");
        assert_ne!(fs::metadata(dest.join("bin/run")).unwrap().permissions().mode() & 0o100, 0);
        assert_eq!(fs::read_link(dest.join("lib/libx.so.1")).unwrap(), Path::new("libx.so"));
        assert_eq!(fs::read_to_string(dest.join("client/x.js")).unwrap(), "ok");
        fs::remove_dir_all(d).unwrap();
    }
}
