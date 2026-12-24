//! Creates, lists, restores and deletes FoundryVTT user-data backups, and
//! maintains metadata.json and the index.html listing.

pub mod htpasswd;
pub mod manifest;
pub mod restore;
pub mod tar;
pub mod volumes;

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;

use anyhow::{Context, anyhow, bail};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};

pub use htpasswd::{
    CRYPT_ALPHABET, MAX_PASSWORD, MIN_PASSWORD, check_password, htpasswd_line, random_string, sha512_crypt,
};
pub use manifest::{
    MANIFEST_NAME, Manifest, World, inspect, read_manifest, read_sidecar_manifest, sidecar_path, volume_worlds,
    write_sidecar,
};
pub use restore::{PREVIOUS_DIR, RestoreOptions, SanitizeStats, restore, sanitize};
pub use volumes::{Change, Contents, CopyOptions, Package, WORLD_ID_RE, copy_volume, diff, volume_contents};

use crate::config::write_file_atomic;
use crate::ctx::Ctx;
use crate::docker::Client;
use crate::foundry;
use crate::tmpl::{Escape, Template, Value, data};

/// Suffixes accepted as backup archives.
pub const SUFFIXES: &[&str] = &[".tar", ".tar.gz", ".tgz", ".tar.bz2"];

/// One backup archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    /// File name.
    pub name: String,
    /// Full path.
    pub path: PathBuf,
    /// FoundryVTT version (from the manifest or the name).
    pub version: String,
    /// YYYYMMDD, may be empty.
    pub date: String,
    /// Bytes.
    pub size: u64,
    /// Modification time.
    pub mod_time: SystemTime,
    /// From the .md5 sidecar, may be empty.
    pub md5: String,
    /// `None` for archives without a vttctl manifest that were never
    /// inspected.
    pub manifest: Option<Manifest>,
}

/// Whether `name` has a backup archive suffix.
pub fn is_archive(name: &str) -> bool {
    SUFFIXES.iter().any(|s| name.ends_with(s))
}

/// The file name of a backup taken on `day` (YYYYMMDD).
pub fn name(version: &str, day: jiff::civil::Date) -> String {
    format!("foundry_userdata_{version}-{}.tar", day.strftime("%Y%m%d"))
}

pub(crate) fn base(p: &Path) -> String {
    p.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// What an archive without a sidecar holds, by path, size and modification
/// time, so listing does not decompress every archive each time.
type ManifestCache = HashMap<PathBuf, (u64, SystemTime, Option<Manifest>)>;

static MANIFEST_CACHE: LazyLock<Mutex<ManifestCache>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn archive_manifest(path: &Path, size: u64, mtime: SystemTime) -> Option<Manifest> {
    let mut cache = MANIFEST_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((s, m, man)) = cache.get(path)
        && *s == size
        && *m == mtime
    {
        return man.clone();
    }
    // A read error is retried next time.
    let m = read_manifest(path).ok()?;
    cache.insert(path.to_path_buf(), (size, mtime, m.clone()));
    m
}

fn read_md5_sidecar(path: &Path) -> String {
    fs::read_to_string(path).map(|s| s.split_whitespace().next().unwrap_or("").to_string()).unwrap_or_default()
}

fn with_suffix(p: &Path, suffix: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// The archives in `dir`, sorted by name.
pub fn list(dir: &Path) -> anyhow::Result<Vec<File>> {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("open {}", dir.display())),
    };
    let mut out = Vec::new();
    for e in entries {
        let e = e?;
        let n = e.file_name().to_string_lossy().into_owned();
        let info = e.metadata()?;
        if info.is_dir() || !is_archive(&n) {
            continue;
        }
        let path = e.path();
        let (version, date) = foundry::parse_backup_name(&n);
        let mod_time = info.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        let mut f = File {
            name: n,
            md5: read_md5_sidecar(&with_suffix(&path, ".md5")),
            manifest: read_sidecar_manifest(&path).or_else(|| archive_manifest(&path, info.len(), mod_time)),
            path,
            version,
            date,
            size: info.len(),
            mod_time,
        };
        if let Some(m) = &f.manifest
            && !m.foundry_version.is_empty()
        {
            f.version = m.foundry_version.clone();
        }
        out.push(f);
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// The most recently modified archive.
pub fn latest(files: &[File]) -> Option<&File> {
    files.iter().reduce(|a, b| if b.mod_time > a.mod_time { b } else { a })
}

struct HashWriter<W> {
    w: W,
    h: Md5,
}

impl<W: Write> Write for HashWriter<W> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let n = self.w.write(b)?;
        self.h.update(&b[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.w.flush()
    }
}

/// Removes the `.partial` file unless disarmed.
struct PartialGuard(Option<PathBuf>);

impl Drop for PartialGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = fs::remove_file(p);
        }
    }
}

/// Streams the user-data volume into `dir/<name>` through a busybox
/// container. The archive is written to `<name>.partial` and renamed only
/// on success, so an interrupted backup never looks complete. The manifest
/// is the archive's first entry and is also cached in `<name>.json`; an MD5
/// sidecar (md5sum format) is written next to it.
pub fn create(ctx: &Ctx, d: &Client, dir: &Path, volume: &str, name: &str, mut m: Manifest) -> anyhow::Result<File> {
    fs::create_dir_all(dir).with_context(|| format!("mkdir {}", dir.display()))?;
    let fin = dir.join(name);
    let partial = with_suffix(&fin, ".partial");
    let mut guard = PartialGuard(Some(partial.clone()));
    let out = fs::File::create(&partial).with_context(|| format!("create {}", partial.display()))?;
    let mut buf = BufWriter::with_capacity(1 << 20, HashWriter { w: out, h: Md5::new() });
    m.format = 1;
    m.source.clear();
    manifest::write_manifest_entry(&mut buf, &m)?;
    d.run_busybox(
        ctx,
        &[format!("{volume}:/source:ro")],
        None,
        Some(&mut buf),
        &["tar", "-cf", "-", "-C", "/", "source"],
    )
    .map_err(|e| anyhow!("archive volume {volume}: {e:#}"))?;
    let hw = buf.into_inner().map_err(|e| anyhow!("write {}: {}", partial.display(), e.error()))?;
    hw.w.sync_all()?;
    let sum = crate::encoding::hex(&hw.h.finalize());
    drop(hw.w);
    fs::rename(&partial, &fin)?;
    guard.0 = None;
    write_file_atomic(&with_suffix(&fin, ".md5"), format!("{sum}  {name}\n").as_bytes(), 0o644)?;
    m.source = "archive".into();
    write_sidecar(&fin, &m)?;
    let info = fs::metadata(&fin)?;
    let (version, date) = foundry::parse_backup_name(name);
    Ok(File {
        name: name.into(),
        path: fin,
        version,
        date,
        size: info.len(),
        mod_time: info.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        md5: sum,
        manifest: Some(m),
    })
}

/// Removes an archive and its sidecars.
pub fn delete(f: &File) -> anyhow::Result<()> {
    fs::remove_file(&f.path).with_context(|| format!("remove {}", f.path.display()))?;
    for side in [with_suffix(&f.path, ".md5"), sidecar_path(&f.path)] {
        match fs::remove_file(&side) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

/// busybox's tar decompression flag for an archive name.
pub fn tar_flag(path: &Path) -> anyhow::Result<&'static str> {
    let n = base(path);
    if n.ends_with(".tar.gz") || n.ends_with(".tgz") {
        Ok("z")
    } else if n.ends_with(".tar.bz2") {
        Ok("j")
    } else if n.ends_with(".tar") {
        Ok("")
    } else {
        bail!("{n}: unsupported format (use .tar, .tar.gz, .tgz or .tar.bz2)")
    }
}

/// The uncompressed tar stream of an archive.
pub fn open(path: &Path) -> anyhow::Result<Box<dyn Read + Send>> {
    let flag = tar_flag(path)?;
    let f = fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    Ok(match flag {
        "z" => {
            // Check the gzip magic now, like Go's gzip.NewReader.
            let mut r = std::io::BufReader::new(f);
            let head = std::io::BufRead::fill_buf(&mut r)?;
            if head.len() < 2 || head[0] != 0x1f || head[1] != 0x8b {
                bail!("{}: gzip: invalid header", base(path));
            }
            Box::new(flate2::read::MultiGzDecoder::new(r))
        }
        "j" => Box::new(bzip2::read::MultiBzDecoder::new(std::io::BufReader::new(f))),
        _ => Box::new(f),
    })
}

const USER_DATA_DIRS: &[&str] = &["Data", "Config", "Logs"];

/// How many leading path components to strip so the archive's
/// Data/Config/Logs directories land at the volume root. Works for vttctl
/// backups (source/Data/...) and plain user-data archives.
pub fn detect_strip(path: &Path) -> anyhow::Result<usize> {
    let rc = open(path)?;
    let mut tr = tar::Reader::new(rc);
    for _ in 0..100_000 {
        let Some((h, _)) = tr.next_entry().map_err(|e| anyhow!("{}: {e:#}", base(path)))? else { break };
        if h.name.trim_matches('/') == MANIFEST_NAME {
            continue;
        }
        if h.name.split('/').any(|p| p == "..") {
            bail!("{}: unsafe path {:?}", base(path), h.name);
        }
        // "" and "." do not count, so "./Data/x" needs no stripping.
        let parts: Vec<&str> = h.name.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
        for (i, p) in parts.iter().enumerate() {
            if USER_DATA_DIRS.contains(p) && (i < parts.len() - 1 || h.typeflag == tar::TYPE_DIR) {
                return Ok(i);
            }
        }
    }
    bail!("{}: no Data, Config or Logs directory found; not a FoundryVTT user-data archive", base(path))
}

/// One metadata.json value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// FoundryVTT version.
    pub version: String,
    /// Public URL.
    pub filename: String,
    /// "<n> MB".
    pub size: String,
}

/// Backup dates mapped to entries, as published in metadata.json.
pub fn metadata(files: &[File], base_url: &str) -> BTreeMap<String, Entry> {
    files
        .iter()
        .filter(|f| !f.date.is_empty()) // uploaded archives with other names have no date key
        .map(|f| {
            (
                f.date.clone(),
                Entry {
                    version: f.version.clone(),
                    filename: format!("{base_url}/backups/{}", f.name),
                    size: format!("{:.0} MB", f.size as f64 / 1024.0 / 1024.0 + 0.5),
                },
            )
        })
        .collect()
}

/// One line of the HTML listing.
#[derive(Debug, Clone, Default)]
pub struct Row {
    /// File name.
    pub file: String,
    /// Version.
    pub version: String,
    /// YYYY-MM-DD.
    pub date: String,
    /// Human size.
    pub size: String,
    /// MD5.
    pub md5: String,
}

/// Feeds backup_index.html.tmpl.
#[derive(Debug, Clone, Default)]
pub struct Page {
    /// FoundryVTT major version (selects the layout).
    pub major: i64,
    /// Auto-refresh interval.
    pub refresh_millis: i64,
    /// vttctl version shown in the footer.
    pub vttctl_version: String,
    /// The backups.
    pub rows: Vec<Row>,
}

/// The HTML listing.
pub fn render_index(p: &Page) -> anyhow::Result<String> {
    let t = Template::parse(crate::assets::template("backup_index.html.tmpl")?, "{{", "}}", Escape::Html)?;
    let rows: Vec<crate::tmpl::Data> = p
        .rows
        .iter()
        .map(|r| {
            data([
                ("File", r.file.as_str().into()),
                ("Version", r.version.as_str().into()),
                ("Date", r.date.as_str().into()),
                ("Size", r.size.as_str().into()),
                ("MD5", r.md5.as_str().into()),
            ])
        })
        .collect();
    t.render(&data([
        ("Major", Value::Int(p.major)),
        ("RefreshMillis", Value::Int(p.refresh_millis)),
        ("VttctlVersion", p.vttctl_version.as_str().into()),
        ("Rows", rows.into()),
    ]))
}

/// Bytes like `du -h`.
pub fn human_size(n: u64) -> String {
    const UNIT: u64 = 1024;
    if n < UNIT {
        return format!("{n}B");
    }
    let (mut div, mut exp) = (UNIT, 0);
    let mut m = n / UNIT;
    while m >= UNIT {
        div *= UNIT;
        exp += 1;
        m /= UNIT;
    }
    format!("{:.1}{}", n as f64 / div as f64, ['K', 'M', 'G', 'T', 'P', 'E'][exp])
}

/// YYYYMMDD as YYYY-MM-DD (unchanged if invalid).
pub fn format_date(d: &str) -> String {
    match jiff::civil::Date::strptime("%Y%m%d", d) {
        Ok(t) if d.len() == 8 => t.strftime("%Y-%m-%d").to_string(),
        _ => d.to_string(),
    }
}

/// Rewrites metadata.json and index.html in `dir`.
pub fn refresh(dir: &Path, base_url: &str, major: i64, vttctl_version: &str) -> anyhow::Result<()> {
    let files = list(dir)?;
    let meta = crate::encoding::go_json_pretty(&metadata(&files, base_url))? + "\n";
    write_file_atomic(&dir.join("metadata.json"), meta.as_bytes(), 0o644)?;
    let page = Page {
        major,
        refresh_millis: 300_000,
        vttctl_version: vttctl_version.into(),
        rows: files
            .iter()
            .map(|f| Row {
                file: f.name.clone(),
                version: f.version.clone(),
                date: format_date(&f.date),
                size: human_size(f.size),
                md5: f.md5.clone(),
            })
            .collect(),
    };
    write_file_atomic(&dir.join("index.html"), render_index(&page)?.as_bytes(), 0o644)
}

/// Free space a backup must leave on the disk, so Docker, FoundryVTT and
/// the host keep working while it is written.
pub const RESERVE: u64 = 1 << 30;

/// The bytes used by the files in a volume (`du -sk`), about the size of an
/// uncompressed backup.
pub fn volume_size(ctx: &Ctx, d: &Client, volume: &str) -> anyhow::Result<u64> {
    let mut out = Vec::new();
    d.run_busybox(ctx, &[format!("{volume}:/source:ro")], None, Some(&mut out), &["du", "-sk", "/source"])
        .map_err(|e| anyhow!("measure volume {volume}: {e:#}"))?;
    let text = String::from_utf8_lossy(&out);
    let kib: u64 = text
        .split_whitespace()
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| anyhow!("measure volume {volume}: unexpected du output {text:?}"))?;
    Ok(kib * 1024)
}

/// Refuses a backup of `size` bytes when `free` cannot hold it and still
/// keep [`RESERVE`]: a full disk can stop Docker and FoundryVTT.
pub fn check_space(size: u64, free: u64) -> anyhow::Result<()> {
    if size.saturating_add(RESERVE) > free {
        bail!(
            "not enough disk space for the backup: the data takes {} and {} is free ({} must stay free); delete old backups or versions first",
            human_size(size),
            human_size(free.min(1 << 62)),
            human_size(RESERVE)
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests;
