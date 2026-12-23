use super::*;

fn tempdir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("vttctl-rs-foundry-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn versions() {
    assert_eq!(normalize("13.346.0").unwrap(), "13.346");
    for bad in ["13", "x.1", "1.2.3.4", ""] {
        assert!(normalize(bad).is_err(), "normalize({bad:?}) accepted");
    }
    let mut vs = strings(&["13.346", "9.280", "11.315", "13.33"]);
    sort(&mut vs);
    assert_eq!(vs, strings(&["9.280", "11.315", "13.33", "13.346"]));
    assert_eq!(
        parse_backup_name("foundry_userdata_13.346-20260102.tar.gz"),
        ("13.346".into(), "20260102".into())
    );
    assert_eq!(
        parse_backup_name("random.tar"),
        (String::new(), String::new())
    );
    assert!(valid_version("13.346") && !valid_version("13.346.0"));
}

#[test]
fn compat_and_listing() {
    let dir = tempdir("listing");
    fs::write(
        dir.join("foundryvtt.json"),
        r#"{"foundryvtt":[{"version":"12.xxx","nodejs":"20.x.x","alpine":"3.20"},{"version":"13.xxx","nodejs":"22.x.x","alpine":"3.22"}]}"#,
    )
    .unwrap();
    let c = load_compat(&dir.join("foundryvtt.json")).unwrap();
    assert_eq!(c[&12].alpine, "3.20");
    assert_eq!(c[&13].nodejs, "22.x.x");
    for d in ["13.346", "9.280", "templates", "12.331.1"] {
        fs::create_dir(dir.join(d)).unwrap();
    }
    assert_eq!(
        extracted_versions(&dir).unwrap(),
        strings(&["9.280", "12.331.1", "13.346"])
    );
    for n in [
        "FoundryVTT-13.346.zip",
        "FoundryVTT-Node-12.331.zip",
        "other.zip",
    ] {
        fs::write(dir.join(n), b"").unwrap();
    }
    assert_eq!(
        downloaded_versions(&dir).unwrap(),
        strings(&["12.331", "13.346"])
    );
    assert!(
        find_zip(&dir, "12.331")
            .unwrap()
            .ends_with("FoundryVTT-Node-12.331.zip")
    );
    let err = find_zip(&dir, "11.315").unwrap_err().to_string();
    assert!(
        err.contains("FoundryVTT-Linux-11.315.zip") && err.contains("vttctl download"),
        "{err}"
    );
    assert!(extracted_versions(&dir.join("missing")).unwrap().is_empty());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn shipped_compat_table() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets/home/FoundryVTT/foundryvtt.json");
    let c = load_compat(&path).unwrap();
    for m in [9, 10, 11, 12, 13] {
        assert!(c.contains_key(&m), "major {m} missing from foundryvtt.json");
    }
}

#[test]
fn parse_package_json_uses_release_block() {
    for (body, want) in [
        (
            r#"{"name":"foundryvtt","version":"9.0.0","release":{"generation":9,"build":280}}"#,
            "9.280",
        ),
        (
            r#"{"name":"foundryvtt","version":"14.371.0","release":{"generation":14,"build":371}}"#,
            "14.371",
        ),
        (r#"{"name":"foundryvtt","version":"13.346.0"}"#, "13.346"),
    ] {
        assert_eq!(parse_package_json(body.as_bytes()).unwrap(), want, "{body}");
    }
    assert!(parse_package_json(br#"{"name":"other","version":"1.2.0"}"#).is_err());
    assert!(parse_package_json(br#"{"name":"foundryvtt"}"#).is_err());
}

#[test]
fn check_restore_rules() {
    let compat: BTreeMap<i64, Compat> = [(11, 9), (12, 10), (13, 11), (14, 12)]
        .into_iter()
        .map(|(m, from)| {
            (
                m,
                Compat {
                    major: m,
                    nodejs: String::new(),
                    alpine: String::new(),
                    migrates_from: from,
                },
            )
        })
        .collect();
    for (newest, oldest, target, ok) in [
        ("12.343", "12.343", "12.343", true),  // same version
        ("12.343", "11.315", "13.351", true),  // newer, within two generations
        ("12.343", "12.331", "14.371", true),  // v14 migrates v12
        ("13.351", "13.351", "12.343", false), // never downgrade
        ("13.351", "13.351", "13.345", false), // not even within a generation
        ("11.315", "9.280", "12.343", false),  // v9 worlds are too old for v12
        ("11.315", "9.280", "11.315", true),   // ... but v11 migrates them
        ("", "", "13.351", true),              // unknown: no check
        ("12.343", "12.343", "15.100", false), // unsupported major
    ] {
        let got = check_restore(&compat, newest, oldest, target);
        assert_eq!(
            got.is_ok(),
            ok,
            "check_restore({newest}, {oldest} -> {target}) = {got:?}"
        );
    }
}

#[test]
fn load_compat_migrates_from() {
    let dir = tempdir("migrates");
    let p = dir.join("f.json");
    fs::write(
        &p,
        r#"{"foundryvtt":[{"version":"13.xxx","nodejs":"22.x.x","alpine":"3.22"},{"version":"14.xxx","nodejs":"24.x.x","alpine":"3.24","migratesFrom":11}]}"#,
    )
    .unwrap();
    let c = load_compat(&p).unwrap();
    assert_eq!((c[&13].migrates_from, c[&14].migrates_from), (11, 11));
    fs::remove_dir_all(dir).unwrap();
}
