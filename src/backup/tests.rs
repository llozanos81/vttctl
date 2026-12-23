use std::sync::Arc;

use super::tar::{Header, TYPE_CHAR, TYPE_DIR, TYPE_LINK, TYPE_REG, TYPE_SYMLINK, Writer};
use super::*;
use crate::config::{Config, Paths};
use crate::docker::BUSYBOX_IMAGE;
use crate::execx::{Fake, Out, Response};
use crate::testutil::tempdir;

fn make_tar(names: &[&str]) -> Vec<u8> {
    let mut w = Writer::new(Vec::new());
    for n in names {
        let (t, mode) = if n.ends_with('/') { (TYPE_DIR, 0o755) } else { (TYPE_REG, 0o644) };
        w.write_header(&Header { name: n.to_string(), mode, typeflag: t, ..Default::default() }).unwrap();
    }
    w.finish().unwrap()
}

fn tar_of(entries: &[Header], body: &[u8]) -> Vec<u8> {
    let mut w = Writer::new(Vec::new());
    for h in entries {
        let mut h = h.clone();
        if h.typeflag == TYPE_REG {
            h.size = body.len() as u64;
        }
        w.write_header(&h).unwrap();
        if h.typeflag == TYPE_REG {
            w.write_all(body).unwrap();
        }
    }
    w.finish().unwrap()
}

fn names(data: &[u8]) -> Vec<Header> {
    let mut r = tar::Reader::new(data);
    let mut out = Vec::new();
    while let Some((h, _)) = r.next_entry().unwrap() {
        out.push(h);
    }
    out
}

fn fake_client(f: &Arc<Fake>) -> Client {
    Client {
        runner: f.clone(),
        paths: Paths::new("/h"),
        cfg: Config::default(),
        stdin: None,
        stdout: Out::sink(),
        stderr: Out::sink(),
        stdio: false,
        cloudflare: Vec::new(),
        socket: "/var/run/docker.sock".into(),
        socket_gid: 0,
        uid: 1000,
        gid: 1000,
    }
}

#[test]
fn detects_strip() {
    let dir = tempdir("backup-strip");
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(&make_tar(&["Data/", "Data/worlds/a.db", "Config/options.json"])).unwrap();
    let gz = gz.finish().unwrap();
    let cases: [(&str, Vec<u8>, Option<usize>); 7] = [
        ("vttctl.tar", make_tar(&["source/", "source/Data/", "source/Data/x"]), Some(1)),
        ("plain.tar.gz", gz, Some(0)),
        ("nested.tar", make_tar(&["home/foundry/userdata/Config/options.json"]), Some(3)),
        ("dotslash.tar", make_tar(&["./", "./Data/", "./Data/x"]), Some(0)),
        ("other.tar", make_tar(&["photos/cat.jpg"]), None),
        ("traversal.tar", make_tar(&["../Data/x"]), None),
        ("file-named.tar", make_tar(&["notes/Data"]), None),
    ];
    for (name, data, want) in cases {
        let p = dir.join(name);
        fs::write(&p, data).unwrap();
        assert_eq!(detect_strip(&p).ok(), want, "{name}");
    }
    fs::write(dir.join("x.zip"), "").unwrap();
    assert!(detect_strip(&dir.join("x.zip")).is_err());
    fs::write(dir.join("bad.tar.gz"), "not gzip").unwrap();
    assert!(detect_strip(&dir.join("bad.tar.gz")).is_err());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn create_is_atomic_and_hashed() {
    let dir = tempdir("backup-create");
    let payload = make_tar(&["source/", "source/Data/x"]);
    let f = Arc::new(Fake::new());
    f.on(&format!("docker run --rm -v vol:/source:ro {BUSYBOX_IMAGE} tar -cf - -C / source"), Response::out(payload));
    let m = Manifest {
        foundry_version: "13.346".into(),
        worlds: vec![World { id: "w1".into(), core_version: "12.343".into(), ..Default::default() }],
        ..Default::default()
    };
    let ctx = Ctx::background();
    let got = create(&ctx, &fake_client(&f), &dir, "vol", "foundry_userdata_13.346-20260102.tar", m).unwrap();
    let data = fs::read(&got.path).unwrap();
    assert_eq!(got.md5, crate::encoding::hex(&Md5::digest(&data)));
    assert_eq!((got.version.as_str(), got.date.as_str()), ("13.346", "20260102"));
    let entries: Vec<String> = names(&data).into_iter().map(|h| h.name).collect();
    assert_eq!(entries.join(","), format!("{MANIFEST_NAME},source/,source/Data/x"));
    let rm = read_manifest(&got.path).unwrap().unwrap();
    assert_eq!(
        (rm.foundry_version.as_str(), rm.worlds[0].core_version.as_str(), rm.source.as_str()),
        ("13.346", "12.343", "archive")
    );
    assert!(sidecar_path(&got.path).exists());
    assert_eq!(detect_strip(&got.path).unwrap(), 1);
    let side = fs::read_to_string(with_suffix(&got.path, ".md5")).unwrap();
    assert_eq!(side, format!("{}  foundry_userdata_13.346-20260102.tar\n", got.md5));
    // A failed backup leaves no archive and no .partial behind.
    let failing = Arc::new(Fake::new());
    failing.on("docker run", Response { stdout: b"half".to_vec(), err: Some("killed".into()) });
    assert!(
        create(&ctx, &fake_client(&failing), &dir, "vol", "foundry_userdata_13.346-20260103.tar", Manifest::default())
            .is_err()
    );
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn restore_replaces_with_rollback() {
    let dir = tempdir("backup-restore");
    let p = dir.join("b.tar");
    fs::write(&p, make_tar(&["source/Data/x"])).unwrap();
    let pre = format!("docker run --rm -v vol:/source {BUSYBOX_IMAGE} ");
    let f = Arc::new(Fake::new());
    f.on(&format!("{pre}ls -A /source"), Response::out("Config\nData\n"));
    let ctx = Ctx::background();
    restore(&ctx, &fake_client(&f), &p, "vol", 3000, 3001, &RestoreOptions::default()).unwrap();
    let want = [
        format!("{pre}ls -A /source"),
        format!("{pre}mkdir /source/{PREVIOUS_DIR}"),
        format!("{pre}mv -- /source/Config /source/Data /source/{PREVIOUS_DIR}/"),
        format!("docker run --rm -i -v vol:/source {BUSYBOX_IMAGE} tar -xf - -C /source"),
        format!("{pre}rm -rf /source/{PREVIOUS_DIR}"),
        format!("{pre}chown -R 3000:3001 /source"),
        format!("{pre}chmod -R u+rwX /source"),
    ];
    assert_eq!(f.commands(), want);
    // The stream reaching tar is stripped and has no manifest.
    assert_eq!(names(&f.calls()[3].stdin)[0].name, "Data/x");
    // A failing extraction puts the previous data back.
    let f = Arc::new(Fake::new());
    f.on(&format!("{pre}ls -A /source/{PREVIOUS_DIR}"), Response::out("Config\nData\n"))
        .on(&format!("{pre}ls -A /source"), Response::out(format!("Data\n{PREVIOUS_DIR}\n")))
        .on("docker run --rm -i", Response::fail("no space left"));
    let err = restore(&ctx, &fake_client(&f), &p, "vol", 3000, 3001, &RestoreOptions::default()).unwrap_err();
    assert!(format!("{err:#}").contains("no space left"), "{err:#}");
    let cmds = f.commands().join("\n");
    for w in [
        format!("{pre}rm -rf -- /source/Data"),
        format!("{pre}mv -- /source/{PREVIOUS_DIR}/Config /source/{PREVIOUS_DIR}/Data /source/"),
        format!("{pre}rmdir /source/{PREVIOUS_DIR}"),
    ] {
        assert!(cmds.contains(&w), "missing {w:?} in\n{cmds}");
    }
    assert!(!cmds.contains("chown"));
    // --merge extracts over the existing files.
    let f = Arc::new(Fake::new());
    restore(&ctx, &fake_client(&f), &p, "vol", 1, 2, &RestoreOptions { merge: true, log: None }).unwrap();
    let got = f.commands();
    assert!(got.len() == 3 && got[0].contains("tar -xf") && got[2].contains("chmod -R u+rwX"), "{got:?}");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn sanitizes() {
    let h = |name: &str, t: u8, link: &str, mode: u32| Header {
        name: name.into(),
        typeflag: t,
        linkname: link.into(),
        mode,
        ..Default::default()
    };
    let good = tar_of(
        &[
            h(MANIFEST_NAME, TYPE_REG, "", 0o644),
            h("source/", TYPE_DIR, "", 0o755),
            h("source/Data/a", TYPE_REG, "", 0o4755),
            h("source/Data/l", TYPE_SYMLINK, "../Config/license.json", 0o777),
            h("source/Data/h", TYPE_LINK, "source/Data/a", 0o644),
            h("source/dev", TYPE_CHAR, "", 0o644),
        ],
        b"ok",
    );
    let mut out = Vec::new();
    let st = sanitize(good.as_slice(), &mut out, 1).unwrap();
    assert_eq!(st, SanitizeStats { entries: 2, symlinks: 1, special: 1 });
    let got = names(&out);
    assert_eq!((got[0].name.as_str(), got[0].mode), ("Data/a", 0o755));
    assert_eq!((got[1].name.as_str(), got[1].linkname.as_str()), ("Data/h", "Data/a"));
    for (name, hs) in [
        ("dotdot", vec![h("source/Data/../../etc/passwd", TYPE_REG, "", 0o644)]),
        ("link out", vec![h("source/Data/h", TYPE_LINK, "/etc/shadow", 0)]),
        ("link absent", vec![h("source/Data/h", TYPE_LINK, "source/Data/missing", 0)]),
        ("empty", vec![h("source/", TYPE_DIR, "", 0)]),
    ] {
        assert!(sanitize(tar_of(&hs, b"ok").as_slice(), &mut std::io::sink(), 1).is_err(), "{name}: accepted");
    }
}

#[test]
fn inspect_scans_archives_without_manifest() {
    let mut w = Writer::new(Vec::new());
    for (name, body) in [
        ("backup/Data/worlds/old/world.json", r#"{"name":"old","title":"Old","coreVersion":"9.280","system":"dnd5e"}"#),
        (
            "backup/Data/worlds/new/world.json",
            r#"{"id":"new","coreVersion":"13.351","system":"pf2e","systemVersion":"7.0"}"#,
        ),
        ("backup/Config/options.json", "{}"),
    ] {
        w.write_header(&Header {
            name: name.into(),
            typeflag: TYPE_REG,
            mode: 0o644,
            size: body.len() as u64,
            ..Default::default()
        })
        .unwrap();
        w.write_all(body.as_bytes()).unwrap();
    }
    let dir = tempdir("backup-inspect");
    let p = dir.join("foundry_userdata_13.351-20260101.tar");
    fs::write(&p, w.finish().unwrap()).unwrap();
    let m = inspect(&p).unwrap();
    assert_eq!((m.source.as_str(), m.foundry_version.as_str(), m.worlds.len()), ("scan", "13.351", 2));
    assert_eq!((m.oldest(), m.newest()), ("9.280".to_string(), "13.351".to_string()));
    assert!(read_manifest(&p).unwrap().is_none());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn reads_volume_worlds() {
    let f = Arc::new(Fake::new());
    f.on("docker run", Response::out("{\"id\":\"a\",\"coreVersion\":\"12.343.0\",\"system\":\"dnd5e\"}\n{\"name\":\"b\",\"coreVersion\":\"bogus\"}"));
    let ctx = Ctx::background();
    let ws = volume_worlds(&ctx, &fake_client(&f), "vol").unwrap();
    assert_eq!(ws.len(), 2);
    assert_eq!((ws[0].core_version.as_str(), ws[1].id.as_str(), ws[1].core_version.as_str()), ("12.343", "b", ""));
    assert_eq!(
        f.commands()[0],
        format!(
            "docker run --rm -v vol:/source:ro {BUSYBOX_IMAGE} find /source/Data/worlds -mindepth 2 -maxdepth 2 -name world.json -type f -exec cat {{}} +"
        )
    );
    let empty = Arc::new(Fake::new());
    empty.on("docker run", Response::fail("no such dir"));
    assert!(volume_worlds(&ctx, &fake_client(&empty), "vol").unwrap().is_empty());
}

#[test]
fn list_metadata_and_index() {
    let dir = tempdir("backup-list");
    fs::write(dir.join("foundry_userdata_13.346-20260102.tar"), vec![0u8; 3 * 1024 * 1024]).unwrap();
    fs::write(dir.join("foundry_userdata_13.346-20260102.tar.md5"), "abc  x\n").unwrap();
    fs::write(dir.join("foundry_userdata_12.331-20251201.tar.gz"), "x").unwrap();
    fs::write(dir.join("<script>.tar"), "x").unwrap();
    fs::write(dir.join("x.tar.partial"), "x").unwrap();
    fs::write(dir.join("index.html"), "old").unwrap();
    assert_eq!(list(&dir).unwrap().len(), 3);
    refresh(&dir, "https://vtt.example.com", 13, "1.0.0").unwrap();
    let meta: BTreeMap<String, Entry> = serde_json::from_slice(&fs::read(dir.join("metadata.json")).unwrap()).unwrap();
    let e = &meta["20260102"];
    assert_eq!(e.version, "13.346");
    assert_eq!(e.size, "4 MB");
    assert_eq!(e.filename, "https://vtt.example.com/backups/foundry_userdata_13.346-20260102.tar");
    let html = fs::read_to_string(dir.join("index.html")).unwrap();
    for want in ["theme-dark", "VTTctl Version 1.0.0", "2026-01-02", "<code>abc</code>", "&lt;script&gt;.tar", "300000"]
    {
        assert!(html.contains(want), "index.html lacks {want:?}");
    }
    assert!(!html.contains("<script>.tar"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn index_layouts() {
    for (major, want) in [(9, r#"class="vtt setup""#), (11, r#"class="watermark""#), (13, r#"id="software-version""#)] {
        let s = render_index(&Page { major, refresh_millis: 1000, ..Default::default() }).unwrap();
        assert!(s.contains(want) && s.contains("No backups yet."), "v{major}:\n{s}");
    }
}

#[test]
fn latest_and_helpers() {
    let now = SystemTime::now();
    let mk = |n: &str, t: SystemTime| File {
        name: n.into(),
        path: PathBuf::new(),
        version: String::new(),
        date: String::new(),
        size: 0,
        mod_time: t,
        md5: String::new(),
        manifest: None,
    };
    let hour = std::time::Duration::from_secs(3600);
    let files = [mk("a", now - hour), mk("b", now), mk("c", now - 2 * hour)];
    assert_eq!(latest(&files).unwrap().name, "b");
    assert!(latest(&[]).is_none());
    assert_eq!((human_size(512), human_size(1536), human_size(3 << 30)), ("512B".into(), "1.5K".into(), "3.0G".into()));
    assert_eq!(name("13.346", jiff::civil::date(2026, 1, 2)), "foundry_userdata_13.346-20260102.tar");
    assert_eq!(format_date("20260102"), "2026-01-02");
    assert_eq!(format_date("bad"), "bad");
}

#[test]
fn space() {
    let f = Arc::new(Fake::new());
    f.on("docker run --rm -v vol:/source:ro", Response::out("2048\t/source\n"));
    assert_eq!(volume_size(&Ctx::background(), &fake_client(&f), "vol").unwrap(), 2048 * 1024);
    assert!(f.commands()[0].ends_with("du -sk /source"));
    const GIB: u64 = 1 << 30;
    assert!(check_space(10 * GIB, 11 * GIB + 1).is_ok());
    let err = check_space(10 * GIB, 10 * GIB + GIB / 2).unwrap_err().to_string();
    assert!(err.contains(&human_size(10 * GIB)) && err.contains("free"), "{err}");
}

/// The dashboard lists backups every 10 seconds: an archive without a
/// manifest is opened once, not on every listing, until it changes.
#[test]
fn list_reads_each_archive_once() {
    let dir = tempdir("backup-cache");
    let path = dir.join("foundry_userdata_13.351-20260101.tar");
    fs::write(&path, "not a vttctl archive").unwrap();
    let reads = || manifest::MANIFEST_READS.lock().unwrap().get(&path).copied().unwrap_or(0);
    for _ in 0..3 {
        list(&dir).unwrap();
    }
    assert_eq!(reads(), 1, "archive read {} times in 3 listings", reads());
    fs::write(&path, "replaced by a bigger archive").unwrap();
    list(&dir).unwrap();
    assert_eq!(reads(), 2, "changed archive not read again");
    fs::remove_dir_all(dir).unwrap();
}
