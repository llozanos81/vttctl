//! FoundryVTT releases (port of `internal/foundry`): version strings, the
//! version compatibility table (`foundryvtt.json`), and the files in
//! `downloads/` and `FoundryVTT/`. Zip inspection and safe extraction are
//! still to be ported.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;

static VERSION_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d+\.\d+$").unwrap());
static VERSION_DIR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d+\.\d+(\.\d+)?$").unwrap());
// Backup file names: foundry_userdata_<version>-<YYYYMMDD>.tar[.gz|.bz2]
static BACKUP_VERSION_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+\.\d{3}").unwrap());
static BACKUP_DATE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"-(2\d{7})\.").unwrap());
static ZIP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^FoundryVTT-(?:Node-|Linux-)?(\d+\.\d+)\.zip$").unwrap());

/// A FoundryVTT error, with a message for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

fn invalid(v: &str) -> Error {
    Error(format!("invalid FoundryVTT version {v:?}"))
}

/// Whether `v` looks like "13.346".
pub fn valid_version(v: &str) -> bool {
    VERSION_RE.is_match(v)
}

/// Reduce a package.json version such as "13.346.0" to the
/// "<generation>.<build>" form used for directories, image tags and
/// `DEFAULT_VER`.
pub fn normalize(v: &str) -> Result<String, Error> {
    let parts: Vec<&str> = v.trim().split('.').collect();
    if parts.len() < 2 || parts.len() > 3 || !VERSION_DIR_RE.is_match(v) {
        return Err(invalid(v));
    }
    Ok(format!("{}.{}", parts[0], parts[1]))
}

/// The generation number of "13.346".
pub fn major(v: &str) -> Result<i64, Error> {
    v.split('.')
        .next()
        .unwrap_or("")
        .parse()
        .map_err(|_| invalid(v))
}

/// Compare dotted numeric versions; parts that are not numbers count as 0.
pub fn compare(a: &str, b: &str) -> std::cmp::Ordering {
    let num = |s: Option<&str>| s.and_then(|p| p.parse::<i64>().ok()).unwrap_or(0);
    let (mut x, mut y) = (a.split('.'), b.split('.'));
    loop {
        match (x.next(), y.next()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (p, q) => match num(p).cmp(&num(q)) {
                std::cmp::Ordering::Equal => continue,
                o => return o,
            },
        }
    }
}

/// Order versions ascending.
pub fn sort(vs: &mut [String]) {
    vs.sort_by(|a, b| compare(a, b));
}

/// The version and YYYYMMDD date in a backup file name; missing parts are
/// empty.
pub fn parse_backup_name(name: &str) -> (String, String) {
    let version = BACKUP_VERSION_RE
        .find(name)
        .map(|m| m.as_str().to_string())
        .unwrap_or_default();
    let date = BACKUP_DATE_RE
        .captures(name)
        .map(|c| c[1].to_string())
        .unwrap_or_default();
    (version, date)
}

/// One row of foundryvtt.json.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compat {
    /// The FoundryVTT generation.
    pub major: i64,
    /// Node.js version line, e.g. "22.x.x".
    pub nodejs: String,
    /// Alpine base image version.
    pub alpine: String,
    /// The oldest generation whose world data this major migrates
    /// directly. FoundryVTT keeps compatibility code for about two
    /// generations, so it defaults to `major - 2`.
    pub migrates_from: i64,
}

#[derive(Deserialize)]
struct CompatDoc {
    foundryvtt: Vec<CompatRow>,
}

#[derive(Deserialize)]
struct CompatRow {
    version: String,
    #[serde(default)]
    nodejs: String,
    #[serde(default)]
    alpine: String,
    #[serde(rename = "migratesFrom")]
    migrates_from: Option<i64>,
}

/// Read foundryvtt.json, indexed by major version.
pub fn load_compat(path: &Path) -> Result<BTreeMap<i64, Compat>, Error> {
    let at = |e: &dyn std::fmt::Display| Error(format!("{}: {e}", path.display()));
    let data = fs::read(path).map_err(|e| at(&e))?;
    let doc: CompatDoc = serde_json::from_slice(&data).map_err(|e| at(&e))?;
    let mut out = BTreeMap::new();
    for row in doc.foundryvtt {
        let m = major(&row.version).map_err(|e| at(&e))?;
        out.insert(
            m,
            Compat {
                major: m,
                nodejs: row.nodejs,
                alpine: row.alpine,
                migrates_from: row.migrates_from.unwrap_or(m - 2),
            },
        );
    }
    if out.is_empty() {
        return Err(at(&"no versions listed"));
    }
    Ok(out)
}

fn list_dir(dir: &Path) -> io::Result<Vec<(String, bool)>> {
    match fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
        Ok(rd) => rd
            .map(|e| {
                let e = e?;
                Ok((
                    e.file_name().to_string_lossy().into_owned(),
                    e.file_type()?.is_dir(),
                ))
            })
            .collect(),
    }
}

/// The `FoundryVTT/<version>` directories, sorted.
pub fn extracted_versions(foundry_dir: &Path) -> io::Result<Vec<String>> {
    let mut out: Vec<String> = list_dir(foundry_dir)?
        .into_iter()
        .filter(|(n, d)| *d && VERSION_DIR_RE.is_match(n))
        .map(|(n, _)| n)
        .collect();
    sort(&mut out);
    Ok(out)
}

/// The download file names tried for a version, newest naming first.
pub fn zip_names(version: &str) -> [String; 3] {
    [
        format!("FoundryVTT-{version}.zip"),
        format!("FoundryVTT-Node-{version}.zip"),
        format!("FoundryVTT-Linux-{version}.zip"),
    ]
}

/// The downloaded zip for `version`.
pub fn find_zip(downloads: &Path, version: &str) -> Result<PathBuf, Error> {
    let names = zip_names(version);
    names.iter().map(|n| downloads.join(n)).find(|p| p.exists()).ok_or_else(|| {
        Error(format!(
            "no zip for FoundryVTT {version} in {} (tried {}); run `vttctl download <url>` first",
            downloads.display(),
            names.join(", ")
        ))
    })
}

/// The versions that have a zip in `downloads`, sorted.
pub fn downloaded_versions(downloads: &Path) -> io::Result<Vec<String>> {
    let mut out: Vec<String> = list_dir(downloads)?
        .into_iter()
        .filter_map(|(n, _)| ZIP_RE.captures(&n).map(|c| c[1].to_string()))
        .collect();
    sort(&mut out);
    Ok(out)
}

#[derive(Deserialize, Default)]
struct PackageJson {
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    release: ReleaseBlock,
}

#[derive(Deserialize, Default)]
struct ReleaseBlock {
    #[serde(default)]
    generation: i64,
    #[serde(default)]
    build: i64,
}

/// The FoundryVTT version in a release's package.json. The `release`
/// block wins: v9's "version" carries no build number.
pub fn parse_package_json(data: &[u8]) -> Result<String, Error> {
    let p: PackageJson = serde_json::from_slice(data)
        .map_err(|e| Error(format!("package.json is not valid JSON: {e}")))?;
    if !p.name.to_lowercase().contains("foundry") {
        return Err(Error(format!(
            "package.json name {:?} is not FoundryVTT",
            p.name
        )));
    }
    if p.release.generation > 0 && p.release.build > 0 {
        return normalize(&format!("{}.{}", p.release.generation, p.release.build));
    }
    if p.version.is_empty() {
        return Err(Error("package.json has no version".into()));
    }
    normalize(&p.version)
}

/// Whether user data last written by FoundryVTT can run on `target`.
/// `newest` is the newest version that wrote the data (the server or any
/// world); `oldest` is the oldest world. Either may be empty when unknown,
/// and then that check is skipped.
///
/// FoundryVTT migrates data forward when a world is launched but never
/// backward, and only keeps migrations for a few generations.
pub fn check_restore(
    compat: &BTreeMap<i64, Compat>,
    newest: &str,
    oldest: &str,
    target: &str,
) -> Result<(), Error> {
    if !newest.is_empty() && compare(newest, target).is_gt() {
        return Err(Error(format!(
            "the data was written by FoundryVTT {newest}, newer than {target}: FoundryVTT cannot downgrade data; restore into {newest} or newer"
        )));
    }
    let tm = major(target)?;
    let c = compat
        .get(&tm)
        .ok_or_else(|| Error(format!("FoundryVTT {tm} is not supported")))?;
    if oldest.is_empty() {
        return Ok(());
    }
    let om = major(oldest)?;
    if om < c.migrates_from {
        return Err(Error(format!(
            "a world was last migrated by FoundryVTT {oldest}, but {target} only migrates data from v{} or newer: \
             upgrade in steps instead (restore into v{}, launch every world once, back up, and repeat up to v{tm})",
            c.migrates_from,
            (om + 2).min(tm - 1),
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
