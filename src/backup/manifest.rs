//! The manifest that describes a backup: which FoundryVTT wrote the data
//! and which worlds it holds, so restore can pick a version that reads it.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, anyhow};
use regex::Regex;
use serde::{Deserialize, Serialize};

use super::tar;
use crate::config::write_file_atomic;
use crate::ctx::Ctx;
use crate::docker::Client;
use crate::foundry;

/// The first entry of every archive vttctl creates. Restores never extract
/// it.
pub const MANIFEST_NAME: &str = "vttctl-backup.json";

/// Bounds manifest and world.json reads from untrusted archives.
pub const MAX_JSON: u64 = 1 << 20;

/// One FoundryVTT world found in the user data.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct World {
    /// Directory name.
    pub id: String,
    /// Title.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// Last FoundryVTT version that migrated it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub core_version: String,
    /// Game system.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub system: String,
    /// Game system version.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub system_version: String,
}

/// What a backup contains and which FoundryVTT wrote it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    /// Format version (1).
    #[serde(default)]
    pub format: i64,
    /// The FoundryVTT version that ran on the data ("" when unknown).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub foundry_version: String,
    /// When the backup was taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Option<jiff::Timestamp>,
    /// The vttctl version that wrote it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub vttctl: String,
    /// Worlds in the data.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub worlds: Vec<World>,
    /// "archive" (vttctl manifest), "scan" (read from world.json files) or
    /// "volume".
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
}

fn null_as_empty<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<World>, D::Error> {
    Ok(Option::<Vec<World>>::deserialize(d)?.unwrap_or_default())
}

impl Manifest {
    /// The newest FoundryVTT version that wrote the data: the oldest
    /// version it can be restored into.
    pub fn newest(&self) -> String {
        let mut v = self.foundry_version.clone();
        for w in &self.worlds {
            if !w.core_version.is_empty() && (v.is_empty() || foundry::compare(&w.core_version, &v).is_gt()) {
                v = w.core_version.clone();
            }
        }
        v
    }

    /// The oldest world version: whether a FoundryVTT version can still
    /// migrate the data.
    pub fn oldest(&self) -> String {
        let mut v = String::new();
        for w in &self.worlds {
            if !w.core_version.is_empty() && (v.is_empty() || foundry::compare(&w.core_version, &v).is_lt()) {
                v = w.core_version.clone();
            }
        }
        if v.is_empty() { self.foundry_version.clone() } else { v }
    }
}

/// world.json from v9 ("name") to v14 ("id").
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorldJson {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    core_version: String,
    #[serde(default)]
    system: String,
    #[serde(default)]
    system_version: String,
}

impl WorldJson {
    pub(crate) fn world(self, fallback_id: &str) -> World {
        let id = [self.id, self.name].into_iter().find(|s| !s.is_empty()).unwrap_or_else(|| fallback_id.to_string());
        World {
            id,
            title: self.title,
            core_version: foundry::normalize(&self.core_version).unwrap_or_default(),
            system: self.system,
            system_version: self.system_version,
        }
    }
}

/// Every Data/worlds/*/world.json in a user-data volume (empty when there
/// are none).
pub fn volume_worlds(ctx: &Ctx, d: &Client, volume: &str) -> anyhow::Result<Vec<World>> {
    let mut out = Vec::new();
    let r = d.run_busybox(
        ctx,
        &[format!("{volume}:/source:ro")],
        None,
        Some(&mut out),
        &[
            "find",
            "/source/Data/worlds",
            "-mindepth",
            "2",
            "-maxdepth",
            "2",
            "-name",
            "world.json",
            "-type",
            "f",
            "-exec",
            "cat",
            "{}",
            "+",
        ],
    );
    if r.is_err() && out.is_empty() {
        return Ok(Vec::new()); // find fails when Data/worlds does not exist yet
    }
    let mut worlds = Vec::new();
    for (i, w) in serde_json::Deserializer::from_slice(&out).into_iter::<WorldJson>().enumerate() {
        let w = w.map_err(|e| anyhow!("parse world.json in volume {volume}: {e}"))?;
        worlds.push(w.world(&format!("world-{}", i + 1)));
    }
    Ok(worlds)
}

/// Writes `m` as the first tar entry, without the end-of-archive marker, so
/// busybox's tar stream can follow it.
pub fn write_manifest_entry(w: &mut impl Write, m: &Manifest) -> anyhow::Result<()> {
    let data = crate::encoding::go_json_pretty(m)?;
    let mtime = m.created.unwrap_or_else(jiff::Timestamp::now).as_second();
    let mut tw = tar::Writer::new(w);
    let h = tar::Header {
        name: MANIFEST_NAME.into(),
        mode: 0o644,
        size: data.len() as u64,
        mtime,
        typeflag: tar::TYPE_REG,
        ..Default::default()
    };
    tw.write_header(&h)?;
    tw.write_all(data.as_bytes())?;
    tw.flush_entry()?;
    Ok(())
}

/// Manifest reads per archive, for the listing cache test.
#[cfg(test)]
pub(crate) static MANIFEST_READS: LazyLock<std::sync::Mutex<std::collections::HashMap<PathBuf, usize>>> =
    LazyLock::new(Default::default);

/// The manifest stored as the archive's first entry; `None` for archives
/// without one (older vttctl, other tools).
pub fn read_manifest(path: &Path) -> anyhow::Result<Option<Manifest>> {
    #[cfg(test)]
    {
        *MANIFEST_READS.lock().unwrap().entry(path.to_path_buf()).or_default() += 1;
    }
    let rc = super::open(path)?;
    let mut tr = tar::Reader::new(rc);
    let Ok(Some((h, e))) = tr.next_entry() else { return Ok(None) };
    if h.name != MANIFEST_NAME {
        return Ok(None);
    }
    let mut data = Vec::new();
    e.take(MAX_JSON).read_to_end(&mut data)?;
    let mut m: Manifest =
        first_json(&data).map_err(|e| anyhow!("{}: invalid {MANIFEST_NAME}: {e}", super::base(path)))?;
    m.source = "archive".into();
    Ok(Some(m))
}

/// Where the manifest of an archive is cached.
pub fn sidecar_path(archive: &Path) -> PathBuf {
    let mut s = archive.as_os_str().to_owned();
    s.push(".json");
    PathBuf::from(s)
}

/// Loads `<archive>.json`.
pub fn read_sidecar_manifest(archive: &Path) -> Option<Manifest> {
    serde_json::from_slice(&std::fs::read(sidecar_path(archive)).ok()?).ok()
}

/// Caches `m` next to the archive.
pub fn write_sidecar(archive: &Path, m: &Manifest) -> anyhow::Result<()> {
    let data = crate::encoding::go_json_pretty(m)? + "\n";
    write_file_atomic(&sidecar_path(archive), data.as_bytes(), 0o644)
}

static WORLD_JSON_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^Data/worlds/([^/]+)/world\.json$").expect("valid regex"));

/// Describes an archive: its manifest when it has one, otherwise the
/// worlds found by reading the whole archive (slow for large files). The
/// version in a vttctl file name is used as the FoundryVTT version.
pub fn inspect(path: &Path) -> anyhow::Result<Manifest> {
    if let Some(m) = read_sidecar_manifest(path) {
        return Ok(m);
    }
    if let Some(m) = read_manifest(path)? {
        return Ok(m);
    }
    let strip = super::detect_strip(path)?;
    let rc = super::open(path)?;
    let mut m = Manifest { format: 1, source: "scan".into(), ..Default::default() };
    m.foundry_version = foundry::parse_backup_name(&super::base(path)).0;
    let mut tr = tar::Reader::new(std::io::BufReader::with_capacity(1 << 20, rc));
    while let Some((h, e)) = tr.next_entry().with_context(|| super::base(path))? {
        let Some(name) = strip_name(&h.name, strip) else { continue };
        if h.typeflag != tar::TYPE_REG && h.typeflag != tar::TYPE_REG_A {
            continue;
        }
        if let Some(c) = WORLD_JSON_RE.captures(&name) {
            let mut data = Vec::new();
            if e.take(MAX_JSON).read_to_end(&mut data).is_ok()
                && let Ok(w) = first_json::<WorldJson>(&data)
            {
                m.worlds.push(w.world(&c[1]));
            }
        }
    }
    Ok(m)
}

/// The first JSON value in `data`, ignoring what follows (like Go's
/// `json.Decoder.Decode`).
fn first_json<T: serde::de::DeserializeOwned>(data: &[u8]) -> serde_json::Result<T> {
    match serde_json::Deserializer::from_slice(data).into_iter::<T>().next() {
        Some(r) => r,
        None => serde_json::from_slice(b"null"),
    }
}

/// Cleans an archive path and removes `strip` leading components; `None`
/// when nothing is left or the path is unsafe.
pub fn strip_name(name: &str, strip: usize) -> Option<String> {
    let mut parts = Vec::new();
    for p in name.split('/') {
        match p {
            "" | "." => continue,
            ".." => return None,
            _ => parts.push(p),
        }
    }
    (parts.len() > strip).then(|| parts[strip..].join("/"))
}
