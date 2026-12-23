//! Backup integration tests: they need a Docker daemon (`make integration`)
//! and only use throwaway volumes named vttctl-it-*, never the real
//! foundryvtt_UserData volume.

use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use vttctl::backup::{self, Manifest, RestoreOptions, tar};
use vttctl::config::{Config, Paths};
use vttctl::ctx::Ctx;
use vttctl::docker::{BUSYBOX_IMAGE, Client};
use vttctl::execx::{Os, Out};

/// A volume removed when dropped.
struct Scratch(String);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = Command::new("docker").args(["volume", "rm", "-f", &self.0]).output();
    }
}

fn scratch(tag: &str) -> Option<Scratch> {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let name = format!("vttctl-it-{tag}-{}-{nanos}", std::process::id());
    let ok = Command::new("docker").args(["volume", "create", &name]).output().is_ok_and(|o| o.status.success());
    if !ok {
        eprintln!("docker unavailable: skipped");
        return None;
    }
    Some(Scratch(name))
}

/// Runs each argv in a busybox container with the volume at /v and returns
/// the joined output.
fn in_volume(volume: &str, cmds: &[&[&str]]) -> String {
    let mut out = String::new();
    for argv in cmds {
        let o = Command::new("docker")
            .args(["run", "--rm", "-v", &format!("{volume}:/v"), BUSYBOX_IMAGE])
            .args(*argv)
            .output()
            .unwrap();
        assert!(o.status.success(), "{argv:?}: {}", String::from_utf8_lossy(&o.stderr));
        out.push_str(&String::from_utf8_lossy(&o.stdout));
    }
    out.trim().to_string()
}

fn put(volume: &str, path: &str, content: &str) {
    let mut child = Command::new("docker")
        .args(["run", "--rm", "-i", "-v", &format!("{volume}:/v"), BUSYBOX_IMAGE, "tee", path])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(content.as_bytes()).unwrap();
    assert!(child.wait().unwrap().success());
}

fn client() -> Client {
    let mut c = Client::new(Arc::new(Os), Paths::new("/nonexistent"), Config::default());
    c.stdout = Out::stderr();
    c.stdin = None;
    c
}

fn tempdir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("vttctl-it-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn tar_bytes(entries: &[(&str, u8, u32, &str)]) -> Vec<u8> {
    let mut w = tar::Writer::new(Vec::new());
    for (name, t, mode, body) in entries {
        let h = tar::Header {
            name: name.to_string(),
            typeflag: *t,
            mode: *mode,
            size: body.len() as u64,
            ..Default::default()
        };
        w.write_header(&h).unwrap();
        w.write_all(body.as_bytes()).unwrap();
    }
    w.finish().unwrap()
}

#[test]
#[ignore = "needs Docker: make integration"]
fn integration_backup_restore_round_trip() {
    let (Some(src), Some(dst)) = (scratch("src"), scratch("dst")) else { return };
    let ctx = Ctx::background();
    in_volume(&src.0, &[&["mkdir", "-p", "/v/Data/worlds/w", "/v/Config"]]);
    put(&src.0, "/v/Data/worlds/w/world.json", r#"{"id":"w","coreVersion":"12.343"}"#);
    put(&src.0, "/v/Config/options.json", "{}");
    in_volume(&dst.0, &[&["mkdir", "-p", "/v/Data/worlds/old", "/v/Logs"]]);
    put(&dst.0, "/v/Data/worlds/old/world.json", "old");

    let c = client();
    let worlds = backup::volume_worlds(&ctx, &c, &src.0).unwrap();
    assert_eq!(worlds.len(), 1);
    assert_eq!(worlds[0].core_version, "12.343");
    let dir = tempdir("roundtrip");
    let m = Manifest { foundry_version: "13.346".into(), worlds, ..Default::default() };
    let f = backup::create(&ctx, &c, &dir, &src.0, "foundry_userdata_13.346-20260102.tar", m).unwrap();
    let rm = backup::read_manifest(&f.path).unwrap().unwrap();
    assert_eq!((rm.oldest(), rm.newest()), ("12.343".to_string(), "13.346".to_string()));
    assert!(f.size > 0 && f.md5.len() == 32);
    assert_eq!(backup::detect_strip(&f.path).unwrap(), 1);
    backup::restore(&ctx, &c, &f.path, &dst.0, 3000, 3001, &RestoreOptions::default()).unwrap();
    // The previous content (Logs, the old world) is replaced.
    let got = in_volume(
        &dst.0,
        &[&["stat", "-c", "%u:%g", "/v/Data/worlds/w/world.json"], &["ls", "-A", "/v"], &["ls", "/v/Data/worlds"]],
    );
    assert_eq!(got, "3000:3001\nConfig\nData\nw");

    // An archive that turns out to be unsafe halfway leaves the volume as
    // it was.
    let bad = dir.join("bad.tar");
    std::fs::write(
        &bad,
        tar_bytes(&[
            ("Data/worlds/bad/world.json", tar::TYPE_REG, 0o644, "ok"),
            ("Data/../../escape", tar::TYPE_REG, 0o644, "ok"),
        ]),
    )
    .unwrap();
    let err = backup::restore(&ctx, &c, &bad, &dst.0, 3000, 3001, &RestoreOptions::default()).unwrap_err();
    assert!(format!("{err:#}").contains("unsafe path"), "{err:#}");
    assert_eq!(in_volume(&dst.0, &[&["ls", "-A", "/v"], &["ls", "/v/Data/worlds"]]), "Config\nData\nw");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
#[ignore = "needs Docker: make integration"]
fn integration_restore_foreign_archives() {
    let ctx = Ctx::background();
    let cases: [(&str, &[&str]); 3] = [
        ("plain.tar.gz", &["Data/", "Data/x.txt", "Config/options.json"]),
        ("dotslash.tar.gz", &["./", "./Data/", "./Data/x.txt"]),
        ("nested.tar.gz", &["home/foundry/userdata/Data/x.txt"]),
    ];
    let dir = tempdir("foreign");
    for (name, entries) in cases {
        let list: Vec<(&str, u8, u32, &str)> = entries
            .iter()
            .map(|e| if e.ends_with('/') { (*e, tar::TYPE_DIR, 0o755, "") } else { (*e, tar::TYPE_REG, 0o644, "ok") })
            .collect();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&tar_bytes(&list)).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, gz.finish().unwrap()).unwrap();
        let Some(dst) = scratch("foreign") else { return };
        backup::restore(&ctx, &client(), &p, &dst.0, 3000, 3000, &RestoreOptions::default()).unwrap();
        assert_eq!(in_volume(&dst.0, &[&["cat", "/v/Data/x.txt"]]), "ok", "{name}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// An archive whose directories lack the execute bit must still leave a
/// volume FoundryVTT (uid 3000) can write to.
#[test]
#[ignore = "needs Docker: make integration"]
fn integration_restore_fixes_modes() {
    let Some(dst) = scratch("modes") else { return };
    let dir = tempdir("modes");
    let p = dir.join("modes.tar");
    std::fs::write(
        &p,
        tar_bytes(&[
            ("Data/", tar::TYPE_DIR, 0o644, ""),
            ("Data/worlds/", tar::TYPE_DIR, 0o600, ""),
            ("Data/worlds/w.txt", tar::TYPE_REG, 0o400, "ok"),
        ]),
    )
    .unwrap();
    backup::restore(&Ctx::background(), &client(), &p, &dst.0, 3000, 3000, &RestoreOptions::default()).unwrap();
    let got = in_volume(&dst.0, &[&["stat", "-c", "%a %n", "/v/Data", "/v/Data/worlds", "/v/Data/worlds/w.txt"]]);
    assert_eq!(got, "744 /v/Data\n700 /v/Data/worlds\n600 /v/Data/worlds/w.txt");
    std::fs::remove_dir_all(dir).unwrap();
}
