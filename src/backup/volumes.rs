//! What a user-data volume holds (worlds, systems, modules), differences
//! between volumes, and copies between them (dev ⇄ prod).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use anyhow::{anyhow, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};

use super::manifest::{World, volume_worlds};
use crate::ctx::Ctx;
use crate::docker::Client;

/// An installed FoundryVTT system or module.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Package {
    /// Directory ID.
    pub id: String,
    /// Title.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// Version.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version: String,
}

/// The worlds, systems and modules in a user-data volume.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contents {
    /// Worlds.
    pub worlds: Vec<World>,
    /// Systems.
    pub systems: Vec<Package>,
    /// Modules.
    pub modules: Vec<Package>,
}

#[derive(Deserialize)]
struct PackageJson {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    version: serde_json::Value,
}

fn value_text(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::Null => String::new(),
        serde_json::Value::String(s) => s.trim().to_string(),
        other => other.to_string().trim().to_string(),
    }
}

fn volume_packages(ctx: &Ctx, d: &Client, volume: &str, dir: &str, manifest: &str) -> anyhow::Result<Vec<Package>> {
    let mut out = Vec::new();
    let root = format!("/source/Data/{dir}");
    let r = d.run_busybox(
        ctx,
        &[format!("{volume}:/source:ro")],
        None,
        Some(&mut out),
        &[
            "find",
            &root,
            "-mindepth",
            "2",
            "-maxdepth",
            "2",
            "-name",
            manifest,
            "-type",
            "f",
            "-exec",
            "cat",
            "{}",
            "+",
        ],
    );
    if r.is_err() && out.is_empty() {
        return Ok(Vec::new()); // the directory does not exist yet
    }
    let mut pkgs = Vec::new();
    for p in serde_json::Deserializer::from_slice(&out).into_iter::<PackageJson>() {
        let p = p.map_err(|e| anyhow!("parse {manifest} in volume {volume}: {e}"))?;
        let id = if p.id.is_empty() { p.name } else { p.id };
        pkgs.push(Package { id, title: p.title, version: value_text(&p.version) });
    }
    pkgs.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(pkgs)
}

/// The worlds, systems and modules of a volume.
pub fn volume_contents(ctx: &Ctx, d: &Client, volume: &str) -> anyhow::Result<Contents> {
    let mut worlds = volume_worlds(ctx, d, volume)?;
    worlds.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(Contents {
        worlds,
        systems: volume_packages(ctx, d, volume, "systems", "system.json")?,
        modules: volume_packages(ctx, d, volume, "modules", "module.json")?,
    })
}

/// One difference between two volumes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    /// world, system or module.
    pub kind: String,
    /// Its ID.
    pub id: String,
    /// Version in the source ("" when missing there).
    pub from: String,
    /// Version in the target ("" when missing there).
    pub to: String,
}

/// What copying from `src` over `dst` would change: items only in one of
/// them, or with different versions.
pub fn diff(src: &Contents, dst: &Contents) -> Vec<Change> {
    let mut out = Vec::new();
    let mut cmp = |kind: &str, a: BTreeMap<String, String>, b: BTreeMap<String, String>| {
        let ids: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
        for id in ids {
            let (va, vb) = (a.get(id), b.get(id));
            if va.is_some() && va == vb {
                continue;
            }
            let show = |v: Option<&String>| match v {
                Some(v) if v.is_empty() => "?".to_string(),
                Some(v) => v.clone(),
                None => String::new(),
            };
            out.push(Change { kind: kind.into(), id: id.clone(), from: show(va), to: show(vb) });
        }
    };
    let worlds = |ws: &[World]| {
        ws.iter()
            .map(|w| {
                let mut v = w.core_version.clone();
                if !w.system_version.is_empty() {
                    v += &format!(" ({} {})", w.system, w.system_version);
                }
                (w.id.clone(), v)
            })
            .collect()
    };
    let pkgs = |ps: &[Package]| ps.iter().map(|p| (p.id.clone(), p.version.clone())).collect();
    cmp("world", worlds(&src.worlds), worlds(&dst.worlds));
    cmp("system", pkgs(&src.systems), pkgs(&dst.systems));
    cmp("module", pkgs(&src.modules), pkgs(&dst.modules));
    out
}

/// FoundryVTT world IDs (directory names).
pub static WORLD_ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$").expect("valid regex"));

/// What [`copy_volume`] copies.
#[derive(Default)]
pub struct CopyOptions<'a> {
    /// Copy only these worlds (replacing them in the target); empty copies
    /// the whole volume, replacing the target's content.
    pub worlds: Vec<String>,
    /// Also copy every system and module over the target's (with worlds).
    pub packages: bool,
    /// Progress messages.
    pub log: Option<&'a dyn Fn(&str)>,
}

/// Copies user data from one volume to another with busybox. The caller
/// stops the FoundryVTT containers using `dst` first.
pub fn copy_volume(ctx: &Ctx, d: &Client, src: &str, dst: &str, o: &CopyOptions<'_>) -> anyhow::Result<()> {
    let mounts = [format!("{src}:/from:ro"), format!("{dst}:/to")];
    let run = |args: &[&str]| {
        let mut sink = std::io::sink();
        d.run_busybox(ctx, &mounts, None, Some(&mut sink), args)
    };
    let logf = |m: &str| {
        if let Some(l) = o.log {
            l(m);
        }
    };
    if o.worlds.is_empty() {
        logf(&format!("Replacing all user data in {dst} with {src} ..."));
        run(&["find", "/to", "-mindepth", "1", "-maxdepth", "1", "-exec", "rm", "-rf", "{}", "+"])
            .map_err(|e| anyhow!("empty {dst}: {e:#}"))?;
        run(&["cp", "-a", "/from/.", "/to/"]).map_err(|e| anyhow!("copy {src} to {dst}: {e:#}"))?;
        return Ok(());
    }
    for w in &o.worlds {
        if !WORLD_ID_RE.is_match(w) {
            bail!("invalid world ID {w:?}");
        }
        if run(&["test", "-f", &format!("/from/Data/worlds/{w}/world.json")]).is_err() {
            bail!("world {w} is not in {src}");
        }
    }
    run(&["mkdir", "-p", "/to/Data/worlds"])?;
    for w in &o.worlds {
        logf(&format!("Copying world {w} ..."));
        run(&["rm", "-rf", &format!("/to/Data/worlds/{w}")])?;
        run(&["cp", "-a", &format!("/from/Data/worlds/{w}"), &format!("/to/Data/worlds/{w}")])
            .map_err(|e| anyhow!("copy world {w}: {e:#}"))?;
    }
    if o.packages {
        for dir in ["systems", "modules"] {
            if run(&["test", "-d", &format!("/from/Data/{dir}")]).is_err() {
                continue;
            }
            logf(&format!("Copying {dir} ..."));
            run(&["mkdir", "-p", &format!("/to/Data/{dir}")])?;
            run(&["cp", "-a", &format!("/from/Data/{dir}/."), &format!("/to/Data/{dir}/")])
                .map_err(|e| anyhow!("copy {dir}: {e:#}"))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diffs() {
        let w = |id: &str, v: &str| World { id: id.into(), core_version: v.into(), ..Default::default() };
        let p = |id: &str, v: &str| Package { id: id.into(), version: v.into(), ..Default::default() };
        let dev = Contents {
            worlds: vec![w("w1", "14.360"), w("new", "")],
            systems: vec![p("dnd5e", "5.1")],
            modules: vec![p("same", "1")],
        };
        let prod = Contents {
            worlds: vec![w("w1", "13.351"), w("gone", "13.351")],
            systems: vec![p("dnd5e", "4.4")],
            modules: vec![p("same", "1")],
        };
        let got: Vec<(String, String, String, String)> =
            diff(&dev, &prod).into_iter().map(|c| (c.kind, c.id, c.from, c.to)).collect();
        let want = [
            ("world", "gone", "", "13.351"),
            ("world", "new", "?", ""),
            ("world", "w1", "14.360", "13.351"),
            ("system", "dnd5e", "5.1", "4.4"),
        ];
        assert_eq!(got.len(), want.len(), "{got:?}");
        for (g, w) in got.iter().zip(want) {
            assert_eq!((g.0.as_str(), g.1.as_str(), g.2.as_str(), g.3.as_str()), w);
        }
    }
}
