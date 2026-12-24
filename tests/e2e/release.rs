//! FoundryVTT releases used by the suite: real zips where given, tiny
//! fakes otherwise.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::harness::Env;
use crate::t;

/// One FoundryVTT version used by the tests.
#[derive(Clone, Debug)]
pub struct Release {
    /// e.g. "13.900".
    pub version: String,
    /// e.g. 13.
    pub major: i64,
    /// Path to the zip.
    pub zip: PathBuf,
    /// A real release rather than a fake.
    pub real: bool,
}

/// A tiny FoundryVTT stand-in: it serves /api/status like the real server
/// and records each start in the user-data volume.
const FAKE_MAIN: &str = r#"const http = require("http"), fs = require("fs"), path = require("path");
const { release } = require("./package.json");
const version = release.generation + "." + release.build;
let dataPath = "/home/foundry/userdata";
for (const a of process.argv) if (a.startsWith("--dataPath=")) dataPath = a.slice(11);
fs.mkdirSync(path.join(dataPath, "Logs"), { recursive: true });
fs.appendFileSync(path.join(dataPath, "Logs", "fake-starts.log"), version + "\n");
http.createServer((req, res) => {
  if (req.url === "/api/status") {
    res.setHeader("Content-Type", "application/json");
    res.end(JSON.stringify({ active: false, version }));
    return;
  }
  if (req.url === "/license") {
    res.setHeader("Content-Type", "text/html");
    res.end("<!DOCTYPE html><title>Foundry Virtual Tabletop</title><h1>License</h1>");
    return;
  }
  res.statusCode = 302; res.setHeader("Location", "/license"); res.end();
}).listen(30000, () => console.log("fake FoundryVTT " + version + " listening on 30000"));
"#;

/// Writes a Node.js-build-shaped zip for `version`: v9-v12 keep the app
/// under resources/app/, v13+ at the root.
fn fake_zip(dir: &Path, version: &str, major: i64) -> PathBuf {
    let path = dir.join(format!("FoundryVTT-Node-{version}.zip"));
    let app = if major >= 13 { "" } else { "resources/app/" };
    // Like the real v9 release, "version" may omit the build number; the
    // release block carries it.
    let pkg_version = if major == 9 { "9.0.0".to_string() } else { format!("{version}.0") };
    let build = version.split_once('.').map_or("0", |(_, b)| b);
    let files = [
        (
            "package.json",
            format!(
                r#"{{"name":"foundryvtt","version":"{pkg_version}","release":{{"generation":{major},"build":{build}}},"main":"main.js"}}"#
            ),
        ),
        ("main.js", FAKE_MAIN.to_string()),
        ("license.html", "<html></html>".into()),
        ("templates/setup/setup-menu.hbs", r#"<button data-action="update" data-tooltip="Update"></button>"#.into()),
        (
            "templates/setup/update-notes.hbs",
            r#"<button type="button" class="bright" data-action="update"></button>"#.into(),
        ),
        ("public/lang/en.json", r#"{"SETUP.UpdateHint":"Update"}"#.into()),
    ];
    let write = || -> anyhow::Result<()> {
        let mut z = zip::ZipWriter::new(std::fs::File::create(&path)?);
        for (name, body) in &files {
            z.start_file(format!("{app}{name}"), zip::write::SimpleFileOptions::default())?;
            z.write_all(body.as_bytes())?;
        }
        z.finish()?;
        Ok(())
    };
    if let Err(e) = write() {
        t::fatal(format!("{}: {e:#}", path.display()));
    }
    path
}

/// The majors in the embedded foundryvtt.json.
pub fn supported_majors(work: &Path) -> Vec<i64> {
    let tmp = work.join("foundryvtt.json");
    let data =
        vttctl::assets::home("FoundryVTT/foundryvtt.json").unwrap_or_else(|| t::fatal("no embedded foundryvtt.json"));
    if let Err(e) = std::fs::write(&tmp, data) {
        t::fatal(format!("{}: {e}", tmp.display()));
    }
    let compat = vttctl::foundry::load_compat(&tmp).unwrap_or_else(|e| t::fatal(format!("foundryvtt.json: {e}")));
    compat.keys().copied().collect()
}

/// For every major to test, the newest real zip in VTTCTL_E2E_ZIPS or else
/// a generated fake.
pub fn releases(work: &Path) -> Vec<Release> {
    let supported = supported_majors(work);
    let mut majors = supported.clone();
    if let Ok(only) = std::env::var("VTTCTL_E2E_MAJORS")
        && !only.is_empty()
    {
        majors = only
            .split(',')
            .map(|s| s.trim().parse::<i64>().unwrap_or_else(|e| t::fatal(format!("VTTCTL_E2E_MAJORS: {e}"))))
            .collect();
        majors.sort();
    }
    let mut real: std::collections::BTreeMap<i64, Release> = Default::default();
    if let Ok(dir) = std::env::var("VTTCTL_E2E_ZIPS")
        && !dir.is_empty()
    {
        let re = regex::Regex::new(r"^FoundryVTT(?:-Node|-Linux)?-(\d+)\.(\d+)\.zip$")
            .unwrap_or_else(|e| t::fatal(e.to_string()));
        let entries = std::fs::read_dir(&dir).unwrap_or_else(|e| t::fatal(format!("VTTCTL_E2E_ZIPS: {e}")));
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(m) = re.captures(&name) else { continue };
            let Ok(major) = m[1].parse::<i64>() else { continue };
            let v = format!("{}.{}", &m[1], &m[2]);
            let newer = real.get(&major).is_none_or(|cur| vttctl::foundry::compare(&v, &cur.version).is_gt());
            if newer {
                real.insert(major, Release { version: v, major, zip: Path::new(&dir).join(&name), real: true });
            }
        }
        real.retain(|m, _| {
            let ok = supported.contains(m);
            if !ok {
                t::log(format!("skipping real zip for v{m}: not in foundryvtt.json (unsupported major)"));
            }
            ok
        });
    }
    let fakes = work.join("fake-releases");
    if let Err(e) = std::fs::create_dir_all(&fakes) {
        t::fatal(format!("{}: {e}", fakes.display()));
    }
    majors
        .into_iter()
        .map(|m| {
            real.get(&m).cloned().unwrap_or_else(|| {
                let v = format!("{m}.900");
                let zip = fake_zip(&fakes, &v, m);
                Release { version: v, major: m, zip, real: false }
            })
        })
        .collect()
}

impl Env {
    /// Links (or copies) a release zip into downloads/ and extracts it
    /// with vttctl. Linking saves disk space with real, large releases.
    pub fn stage(&self, r: &Release) {
        let name = r.zip.file_name().unwrap_or_default();
        let dst = self.home.join("downloads").join(name);
        if std::fs::hard_link(&r.zip, &dst).is_err()
            && let Err(e) = std::fs::copy(&r.zip, &dst)
        {
            t::fatal(format!("copy {}: {e}", r.zip.display()));
        }
        self.ok(&["extract", &r.version]);
    }
}
