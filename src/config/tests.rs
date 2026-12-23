use super::*;
use std::path::PathBuf;

fn tempdir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("vttctl-rs-config-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn write(name: &str, content: &str) -> PathBuf {
    let p = tempdir(name).join(".env");
    fs::write(&p, content).unwrap();
    p
}

fn load_ok(p: &Path) -> Config {
    let (c, r) = load(p);
    r.unwrap();
    c
}

#[test]
fn load_tolerates_comments_quotes_and_export() {
    // Comment lines made the old `export $(cat .env | xargs)` abort.
    let p = write(
        "comments",
        "# Remove all comments for .env\nNGINX_PROD_PORT=8043   # inline comment\nexport DOMAIN=\"example.com\"\nHOSTNAME='vtt'\nSSL_ENABLED=TRUE\nUNKNOWN_KEY=ignored\n",
    );
    let c = load_ok(&p);
    assert_eq!(
        (c.nginx_prod_port, c.domain.as_str(), c.hostname.as_str(), c.ssl_enabled),
        (8043, "example.com", "vtt", true)
    );
    assert_eq!((c.fqdn().as_str(), c.web_proto()), ("vtt.example.com", "https"));
    assert_eq!((c.foundry_uid, c.public_prod_port), (3000, 30000), "defaults not applied");
}

#[test]
fn fqdn_never_uses_machine_hostname() {
    // An empty HOSTNAME keeps the default, never the process environment.
    let mut c = load_ok(&write("fqdn", "HOSTNAME=\nDOMAIN=example.com\n"));
    assert_eq!(c.fqdn(), "vtt.example.com");
    c.hostname.clear();
    assert_eq!(c.fqdn(), "example.com");
}

#[test]
fn load_errors() {
    let missing = tempdir("missing").join(".env");
    let (c, r) = load(&missing);
    let err = r.unwrap_err();
    assert!(is_not_found(&err), "{err:#}");
    assert_eq!(c, Config::default());
    for (i, bad) in [
        "NGINX_PROD_PORT=abc\n",
        "NGINX_PROD_PORT=70000\n",
        "FOUNDRY_UID=0\n",
        "DEFAULT_VER=13\n",
        "SSL_ENABLED=maybe\n",
        "HOSTNAME=bad_name\n",
    ]
    .iter()
    .enumerate()
    {
        let p = write(&format!("bad{i}"), bad);
        let err = load(&p).1.expect_err(bad);
        assert!(format!("{err:#}").starts_with(&p.display().to_string()), "{err:#}");
    }
}

#[test]
fn save_load_round_trip() {
    let p = tempdir("save").join("sub").join(".env");
    let c = Config {
        default_ver: "13.346".into(),
        dev_enabled: true,
        timezone: "America/Mexico_City".into(),
        ..Config::default()
    };
    save(&p, &c, "generated\nby test").unwrap();
    assert_eq!(load_ok(&p), c);
    let data = fs::read_to_string(&p).unwrap();
    assert!(data.starts_with("# generated\n# by test\nNGINX_PROD_PORT=30000\n"), "{data}");
    assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o644);
    let leftovers: Vec<_> = fs::read_dir(p.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(leftovers.len(), 1, "temporary files left: {leftovers:?}");
}

#[test]
fn set_key_keeps_other_lines() {
    let p = write("setkey", "# my notes\nDEFAULT_VER=11.315\nDOMAIN=x.org\n");
    fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
    set_key(&p, "DEFAULT_VER", "13.346").unwrap();
    set_key(&p, "TIMEZONE", "UTC").unwrap();
    assert_eq!(fs::read_to_string(&p).unwrap(), "# my notes\nDEFAULT_VER=13.346\nDOMAIN=x.org\nTIMEZONE=UTC\n");
    assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600, "mode kept");
}

#[test]
fn public_url() {
    let mut c = Config { hostname: "vtt".into(), domain: "example.com".into(), ..Config::default() };
    for (port, ssl, want) in [
        (80, false, "http://vtt.example.com"),
        (443, true, "https://vtt.example.com"),
        (30000, false, "http://vtt.example.com:30000"),
        (80, true, "https://vtt.example.com:80"),
    ] {
        c.public_prod_port = port;
        c.ssl_enabled = ssl;
        assert_eq!(c.public_url(), want);
    }
}

#[test]
fn resolve_home_order() {
    let env = |vars: &'static [(&'static str, &'static str)]| {
        move |k: &str| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    };
    assert_eq!(
        resolve_home_with("", env(&[("VTTCTL_HOME", ""), ("HOME", "/home/alice")])).unwrap(),
        PathBuf::from("/home/alice/.vttctl")
    );
    assert_eq!(
        resolve_home_with("", env(&[("VTTCTL_HOME", "/srv/vtt"), ("HOME", "/home/alice")])).unwrap(),
        PathBuf::from("/srv/vtt")
    );
    assert_eq!(resolve_home_with("/opt/x", env(&[])).unwrap(), PathBuf::from("/opt/x"));
    assert_eq!(resolve_home_with("/opt/x/../y/./z", env(&[])).unwrap(), PathBuf::from("/opt/y/z"));
    assert!(resolve_home_with("", env(&[])).is_err());
    assert!(resolve_home_with("rel", env(&[])).unwrap().is_absolute());
}

#[test]
fn trusted_proxies() {
    let got: Vec<String> =
        parse_trusted_proxies(" 172.16.0.0/12, 10.0.0.7 ,fd00::/8,").unwrap().iter().map(ToString::to_string).collect();
    assert_eq!(got, ["172.16.0.0/12", "10.0.0.7/32", "fd00::/8"]);
    assert!(parse_trusted_proxies("").unwrap().is_empty());
    let mut c = Config::default();
    c.set("TRUSTED_PROXIES", "traefik").unwrap();
    assert!(c.validate().unwrap_err().to_string().contains("TRUSTED_PROXIES"));
}

#[test]
fn traefik_validation() {
    let mut c = Config::default();
    assert_eq!(
        (c.traefik.as_str(), c.traefik_network.as_str(), c.traefik_entrypoint.as_str()),
        (TRAEFIK_EXTERNAL, "frontend", "web")
    );
    c.traefik = TRAEFIK_MANAGED.into();
    let err = c.validate().unwrap_err().to_string();
    assert!(err.contains("SSL_ENABLED=true and PUBLIC_PROD_PORT=443") && err.contains("public DNS name"), "{err}");
    c.ssl_enabled = true;
    c.public_prod_port = 443;
    c.domain = "example.com".into();
    c.validate().unwrap();
    c.nginx_prod_port = 443;
    assert!(c.validate().is_err(), "NGINX_PROD_PORT 443 accepted with managed Traefik");
    for bad in [
        "TRAEFIK=on",
        "DOMAIN=a`b",
        "TRAEFIK_NETWORK=a/b",
        "TRAEFIK_ENTRYPOINT=a.b",
        "ACME_EMAIL=x",
        "ACME_CA_SERVER=ftp://x",
    ] {
        let mut d = Config::default();
        let (k, v) = bad.split_once('=').unwrap();
        d.set(k, v).unwrap();
        assert!(d.validate().is_err(), "{bad} accepted");
    }
    assert_eq!(Config::default().acme_server(), DEFAULT_ACME_SERVER);
}

#[test]
fn public_names() {
    for (name, want) in [
        ("vtt.example.com", true),
        ("example.org.", true),
        ("localhost", false),
        ("vtt.localhost", false),
        ("vtt", false),
        ("192.0.2.1", false),
        ("vtt.lan", false),
        ("vtt.home.arpa", false),
        ("vtt.test", false),
    ] {
        assert_eq!(public_name(name), want, "{name}");
    }
}

#[test]
fn every_key_has_help() {
    for k in KEYS {
        let h = HELP.get(k).unwrap_or_else(|| panic!("{k}: missing help"));
        assert!(!h.group.is_empty() && !h.help.is_empty() && !h.kind.is_empty(), "{k}: {h:?}");
    }
    assert_eq!(HELP.len(), KEYS.len());
    let json = serde_json::to_string(&HELP["TRAEFIK"]).unwrap();
    assert!(
        json.contains(r#""type":"choice""#) && json.contains(r#""options":["external","managed","off"]"#),
        "{json}"
    );
    assert!(!serde_json::to_string(&HELP["DOMAIN"]).unwrap().contains("options"));
}

#[test]
fn paths_layout() {
    let p = Paths::new("/h");
    assert_eq!(p.env(), PathBuf::from("/h/.env"));
    assert_eq!(p.version_dir("13.346"), PathBuf::from("/h/FoundryVTT/13.346"));
    assert_eq!(p.htpasswd(), PathBuf::from("/h/docker/nginx/auth/backups.htpasswd"));
    assert_eq!(p.lock_file(), PathBuf::from("/h/vttctl.lock"));
    assert_eq!(p.dirs().len(), 10);
}
