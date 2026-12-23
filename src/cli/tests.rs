//! Command tests with a fake Docker (port of `internal/cli/cli_test.go`,
//! `features_test.go`, `lock_test.go` and `traefik_choose_test.go`).

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::App;
use super::cmd::{self, Parsed};
use super::traefik::TraefikOpts;
use crate::backup::htpasswd::sha512_crypt;
use crate::backup::tar;
use crate::ctx::Ctx;
use crate::docker;
use crate::execx::{Call, Capture, Cmd, Fake, Input, Out, Response, Runner};
use crate::prompt;
use crate::traefik::{Entrypoint, Instance};

struct H {
    app: App,
    fake: Arc<Fake>,
    home: PathBuf,
    out: Capture,
    err: Capture,
}

fn harness(name: &str) -> H {
    let fake = Arc::new(Fake::new());
    let dir = crate::testutil::tempdir(&format!("cli-{name}"));
    let home = dir.join(".vttctl");
    let mut app = App::test("1.0.0-test", fake.clone());
    let (out, err) = (Capture::new(), Capture::new());
    app.stdout = Out::new(out.clone());
    app.stderr = Out::new(err.clone());
    app.now = Arc::new(|| "2026-01-02T03:04:05Z".parse().unwrap());
    // Never reach FoundryVTT, GitHub, Cloudflare or public DNS.
    app.status_url = "http://127.0.0.1:1/api/status".into();
    app.release_api = "http://127.0.0.1:1/latest".into();
    app.release_base = "http://127.0.0.1:1/dl".into();
    app.cloudflare_url = "http://127.0.0.1:1/ips".into();
    app.doh_url = "http://127.0.0.1:1/dns".into();
    app.lookup_host = |_, _| anyhow::bail!("no such host");
    app.port_answers = |_| false;
    H { app, fake, home, out, err }
}

impl H {
    fn run(&mut self, args: &[&str]) -> anyhow::Result<()> {
        let mut argv = vec!["--home".to_string(), self.home.display().to_string()];
        argv.extend(args.iter().map(|s| s.to_string()));
        self.app.args = argv;
        let r = super::execute(&mut self.app, &Ctx::background());
        self.app.close();
        r
    }

    fn ok(&mut self, args: &[&str]) {
        if let Err(e) = self.run(args) {
            panic!("{args:?}: {e:#}\n{}", self.err.text());
        }
    }

    fn fails(&mut self, args: &[&str], want: &str) {
        match self.run(args) {
            Ok(()) => panic!("{args:?} succeeded; want an error with {want:?}"),
            Err(e) => assert!(format!("{e:#}").contains(want), "{args:?}: {e:#}"),
        }
    }

    fn write_env(&self, content: &str) {
        fs::create_dir_all(&self.home).unwrap();
        fs::write(self.home.join(".env"), content).unwrap();
    }

    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.home.join(rel)).unwrap_or_default()
    }

    fn must_find(&self, prefix: &str) -> Call {
        self.fake
            .find(prefix)
            .unwrap_or_else(|| panic!("{prefix:?} not run; ran:\n{}", self.fake.commands().join("\n")))
    }

    fn compose(&self) -> String {
        format!("docker compose -p foundryvtt_prod -f {}", self.home.join("docker/docker-compose.yml").display())
    }

    /// The production compose prefix once `start` wrote the Traefik override.
    fn prod_compose(&self) -> String {
        format!("{} -f {}", self.compose(), self.home.join("docker/docker-compose.traefik.yml").display())
    }

    fn docker_ok(&self) {
        self.fake.on("docker version", Response::out("29.4.2\n"));
        self.fake.on("docker compose version", Response::out("5.1.3\n"));
    }
}

fn env_value(c: &Call, key: &str) -> String {
    c.env.iter().find_map(|kv| kv.strip_prefix(&format!("{key}="))).unwrap_or_default().to_string()
}

fn tar_bytes(entries: &[(&str, &str)]) -> Vec<u8> {
    let mut w = tar::Writer::new(Vec::new());
    for (name, body) in entries {
        w.write_header(&tar::Header {
            name: name.to_string(),
            mode: 0o644,
            size: body.len() as u64,
            typeflag: tar::TYPE_REG,
            ..tar::Header::default()
        })
        .unwrap();
        std::io::Write::write_all(&mut w, body.as_bytes()).unwrap();
        w.flush_entry().unwrap();
    }
    w.finish().unwrap()
}

/// A generated password saved to a private file matches the login, is
/// private, and never appears in the log.
fn assert_password_file(file: &Path, htpasswd: &Path, log: &str) {
    let m = fs::metadata(file).unwrap_or_else(|e| panic!("password file: {e}\n{log}"));
    assert_eq!(m.permissions().mode() & 0o777, 0o600);
    let pw = fs::read_to_string(file).unwrap().trim().to_string();
    assert!(pw.len() == 20 && !log.contains(&pw), "password {pw:?} missing or logged:\n{log}");
    let line = fs::read_to_string(htpasswd).unwrap();
    let (user, hash) = line.trim().split_once(':').unwrap();
    let salt = hash.split('$').nth(2).unwrap();
    assert_eq!(user, "admin");
    assert_eq!(sha512_crypt(&pw, salt), hash);
    assert_eq!(fs::metadata(htpasswd).unwrap().permissions().mode() & 0o777, 0o600);
}

#[test]
fn validate_fresh_host() {
    let mut h = harness("validate");
    h.fake.on("docker volume inspect", Response::fail("no such volume"));
    h.fake.on("docker network inspect", Response::fail("no such network"));
    h.docker_ok();
    h.ok(&["validate"]);
    for f in [
        ".env",
        "docker/docker-compose.yml",
        "docker/nginx/auth/backups.htpasswd",
        "FoundryVTT/docker-entrypoint.sh",
        "backups/FoundryVTT/native",
        "backups/FoundryVTT/index.html",
        "downloads",
    ] {
        assert!(h.home.join(f).exists(), "{f}");
    }
    h.must_find("docker volume create foundryvtt_UserData");
    h.must_find("docker network create frontend");
    // Not a terminal: the first passwords go to private files, not the log.
    let log = h.err.text();
    assert_password_file(
        &h.home.join("secrets/backups-password.txt"),
        &h.home.join("docker/nginx/auth/backups.htpasswd"),
        &log,
    );
    assert_password_file(
        &h.home.join("secrets/admin-password.txt"),
        &h.home.join("docker/nginx/auth/admin.htpasswd"),
        &log,
    );

    let mut h2 = harness("validate-noadmin");
    h2.write_env("WEB_ADMIN=false\n");
    h2.docker_ok();
    h2.ok(&["validate"]);
    assert!(!h2.home.join("docker/nginx/auth/admin.htpasswd").exists(), "admin login created with WEB_ADMIN=false");
}

#[test]
fn validate_reports_missing_docker() {
    let mut h = harness("nodocker");
    h.fake.missing("docker");
    assert!(h.run(&["validate"]).is_err());
    assert!(h.err.text().contains("docs.docker.com"), "{}", h.err.text());
}

#[test]
fn commands_require_env() {
    let mut h = harness("needenv");
    h.fails(&["start"], "vttctl validate");
    assert!(h.fake.calls().is_empty(), "{:?}", h.fake.commands());
}

#[test]
fn start() {
    let mut h = harness("start");
    h.write_env(
        "DEFAULT_VER=13.346\nHOSTNAME=vtt\nDOMAIN=example.com\nPUBLIC_PROD_PORT=443\nSSL_ENABLED=true\nFOUNDRY_UID=3100\n",
    );
    h.ok(&["start"]);
    let c = h.must_find(&format!("{} up -d --remove-orphans", h.prod_compose()));
    let vars = crate::encoding::base64_decode(&env_value(&c, "VARS")).unwrap();
    assert_eq!(String::from_utf8(vars).unwrap(), "FQDN=vtt.example.com\nPROXY_PORT=443\nUPNP=false\nPROXY_SSL=true\n");
    assert_eq!(env_value(&c, "TAG"), "13.346");
    assert_eq!(env_value(&c, "FOUNDRY_UID"), "3100");
    assert!(h.fake.find("docker compose -p foundryvtt_dev").is_none(), "dev started without DEV_ENABLED");
    assert!(h.err.text().contains("https://vtt.example.com"), "{}", h.err.text());

    let mut h = harness("start-noimage");
    h.write_env("DEFAULT_VER=13.346\n");
    h.fake.on("docker image inspect", Response::fail("no such image"));
    h.fails(&["start"], "vttctl build 13.346");
}

#[test]
fn start_manages_web_agent() {
    let mut h = harness("agent");
    let bin_dir = crate::testutil::tempdir("cli-agent-bin");
    fs::write(bin_dir.join("vttctl-bin"), "binary-v1").unwrap();
    fn exe() -> std::io::Result<PathBuf> {
        Ok(std::env::temp_dir().join(format!("vttctl-rs-cli-agent-bin-{}", std::process::id())).join("vttctl-bin"))
    }
    h.app.executable = Some(exe);
    h.write_env("DEFAULT_VER=13.346\n");
    h.ok(&["start"]);
    assert_eq!(h.read("bin/vttctl"), "binary-v1");
    let up = h.must_find("docker compose -p foundryvtt_prod");
    let env = up.env.join("\n");
    for kv in ["COMPOSE_PROFILES=agent", &format!("VTTCTL_HOME={}", h.home.display()), "DOCKER_SOCKET="] {
        assert!(env.contains(kv), "compose env misses {kv}");
    }
    let sum = |b: &[u8]| {
        use sha2::Digest;
        crate::encoding::hex(&sha2::Sha256::digest(b))
    };
    assert_eq!(env_value(&up, "VTTCTL_BINARY_SHA256"), sum(b"binary-v1"));
    assert_eq!(env_value(&up, "NGINX_CONFIG_SHA256").len(), 64);
    assert!(!h.fake.commands().iter().any(|c| c.contains(" restart ")));
    fs::write(bin_dir.join("vttctl-bin"), "binary-v2").unwrap();
    h.fake.clear();
    h.ok(&["start"]);
    assert_eq!(env_value(&h.must_find("docker compose -p foundryvtt_prod"), "VTTCTL_BINARY_SHA256"), sum(b"binary-v2"));

    // Disabled: no profile, and a leftover agent is removed.
    let mut h2 = harness("agent-off");
    h2.app.executable = Some(exe);
    h2.write_env("DEFAULT_VER=13.346\nWEB_ADMIN=false\n");
    h2.fake.on(
        "docker ps --filter label=com.docker.compose.project=foundryvtt_prod --filter label=com.docker.compose.service=agent",
        Response::out("agent123\n"),
    );
    h2.ok(&["start"]);
    assert!(h2.home.join("bin/vttctl").exists(), "vttctl not installed for the auth service");
    assert_eq!(env_value(&h2.must_find("docker compose -p foundryvtt_prod"), "COMPOSE_PROFILES"), "");
    h2.must_find("docker rm -f agent123");
}

#[test]
fn build_renders_and_sets_default() {
    let mut h = harness("build");
    h.write_env("TIMEZONE=America/Mexico_City\n");
    fs::create_dir_all(h.home.join("FoundryVTT/13.346")).unwrap();
    fs::create_dir_all(h.home.join("FoundryVTT/8.100")).unwrap(); // unsupported major: ignored
    h.fake.on("docker image inspect", Response::fail("no such image"));
    h.ok(&["build", "13.346"]);
    let ctx = h.home.join("FoundryVTT");
    h.must_find(&format!(
        "docker build --build-arg BUILD_VER=13.346 --build-arg FOUNDRY_GID=3000 --build-arg FOUNDRY_UID=3000 --build-arg TIMEZONE=America/Mexico_City -f {} -t foundryvtt:13.346 {}",
        ctx.join("Dockerfile").display(),
        ctx.display()
    ));
    assert!(h.read("FoundryVTT/Dockerfile").contains("FROM alpine:3.22"));
    assert!(h.read("FoundryVTT/.dockerignore").contains("!13.346"));
    let env = h.read(".env");
    assert!(env.contains("DEFAULT_VER=13.346") && env.contains("TIMEZONE=America/Mexico_City"), "{env}");
    assert!(h.run(&["build", "8.100"]).is_err(), "unsupported version built");

    let mut h = harness("build-notty");
    h.write_env("");
    fs::create_dir_all(h.home.join("FoundryVTT/13.346")).unwrap();
    let _ = h.run(&["validate"]); // writes foundryvtt.json
    h.fails(&["build"], "as an argument");
}

#[test]
fn status_json_and_info() {
    let mut h = harness("status");
    h.write_env("");
    let url = crate::http::testserver::serve(|_| {
        (200, br#"{"active":false,"version":"13.346","world":null,"system":null}"#.to_vec())
    });
    h.app.status_url = format!("{url}/api/status");
    h.ok(&["status", "--json=true"]);
    assert_eq!(
        h.out.text(),
        "{\"running\":\"ok\",\"http\":200,\"active\":false,\"version\":\"13.346\",\"world\":null,\"system\":null,\"systemVersion\":null,\"timestamp\":\"2026-01-02T03:04:05Z\"}\n"
    );
    h.ok(&["info"]);
    assert!(h.err.text().contains("no world is active"), "{}", h.err.text());
}

#[test]
fn backup_then_restore() {
    let mut h = harness("backup");
    h.write_env("DEFAULT_VER=13.346\n");
    let _ = h.run(&["validate"]); // writes foundryvtt.json
    let ro = format!("docker run --rm -v foundryvtt_UserData:/source:ro {}", docker::BUSYBOX_IMAGE);
    h.fake.on(&format!("{ro} find"), Response::out(r#"{"id":"w","coreVersion":"12.343"}"#));
    h.fake.on(&ro, Response::out(tar_bytes(&[("source/Data/worlds/x.db", "")])));
    h.ok(&["backup"]);
    let dir = h.home.join("backups/FoundryVTT");
    for f in [
        "foundry_userdata_13.346-20260102.tar",
        "foundry_userdata_13.346-20260102.tar.md5",
        "metadata.json",
        "index.html",
    ] {
        assert!(dir.join(f).exists(), "{f}");
    }

    // Restore with --yes picks the latest backup and stops/starts the app.
    h.fake.on(
        "docker ps --filter label=com.docker.compose.project=foundryvtt_prod --filter label=com.docker.compose.service=app",
        Response::out("abc123\n"),
    );
    let before = h.fake.calls().len();
    h.ok(&["restore", "-y"]);
    let got: Vec<String> = h.fake.commands()[before..]
        .iter()
        .filter(|c| {
            c.contains(" stop app")
                || c.contains(" start app")
                || c.contains("tar -xf")
                || c.contains("chown")
                || c.contains(" mv ")
        })
        .cloned()
        .collect();
    assert!(
        got.len() == 4
            && got[0].ends_with("stop app")
            && got[1].contains("tar -xf - -C /source")
            && got[2].contains("chown -R 3000:3000 /source")
            && got[3].ends_with("start app"),
        "restore sequence:\n{}",
        got.join("\n")
    );
    assert!(h.err.text().contains("world w "), "{}", h.err.text());

    let name = "foundry_userdata_13.346-20260102.tar";
    h.ok(&["backup", "inspect", name]);
    let out = h.out.text();
    assert!(
        out.contains("FoundryVTT:   13.346") && out.contains("w                        FoundryVTT 12.343"),
        "{out}"
    );
    h.fails(&["restore", "-y", name, "--to", "12.343"], "cannot downgrade");

    // A second backup the same day never replaces the first.
    h.ok(&["backup"]);
    assert!(dir.join("foundry_userdata_13.346-20260102.030405.tar").exists());
}

#[test]
fn restore_refuses_too_old_worlds() {
    let mut h = harness("oldworlds");
    h.write_env("DEFAULT_VER=14.371\n");
    let _ = h.run(&["validate"]);
    let dir = h.home.join("backups/FoundryVTT");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("old.tar"),
        tar_bytes(&[("Data/worlds/old/world.json", r#"{"name":"old","coreVersion":"9.280"}"#)]),
    )
    .unwrap();
    let e = h.run(&["restore", "-y", "old.tar"]).unwrap_err().to_string();
    assert!(e.contains("only migrates data from v12") && e.contains("--force"), "{e}");
    assert!(dir.join("old.tar.json").exists(), "scan not cached");
    assert!(!h.fake.commands().iter().any(|c| c.contains("tar -xf")), "extracted although refused");
}

#[test]
fn backup_stop_restarts_even_on_failure() {
    let mut h = harness("stopfail");
    h.write_env("DEFAULT_VER=13.346\n");
    h.fake.on("docker ps", Response::out("abc123\n"));
    h.fake.on("docker run", Response::fail("disk full"));
    assert!(h.run(&["backup", "--stop"]).is_err());
    h.must_find(&format!("{} start app", h.compose()));
}

#[test]
fn destructive_commands_need_confirmation() {
    let mut h = harness("destructive");
    h.write_env("");
    let e = h.run(&["clean", "--all"]).unwrap_err();
    assert!(prompt::is_not_interactive(&e), "{e:#}");
    assert!(h.fake.calls().is_empty(), "ran without confirmation: {:?}", h.fake.commands());
    h.ok(&["clean", "--all", "--yes"]);
    h.must_find("docker volume rm foundryvtt_UserData");
}

#[test]
fn backup_cleanup_by_name() {
    let mut h = harness("cleanup");
    h.write_env("");
    let dir = h.home.join("backups/FoundryVTT");
    fs::create_dir_all(&dir).unwrap();
    for n in ["foundry_userdata_13.346-20260101.tar", "foundry_userdata_13.346-20260102.tar"] {
        fs::write(dir.join(n), "x").unwrap();
    }
    h.ok(&["backup", "--cleanup", "foundry_userdata_13.346-20260101.tar", "-y"]);
    assert!(!dir.join("foundry_userdata_13.346-20260101.tar").exists());
    assert!(dir.join("foundry_userdata_13.346-20260102.tar").exists());
    assert!(h.run(&["backup", "--cleanup", "nope.tar", "-y"]).is_err());
    h.fails(&["backup", "x.tar"], "only accepted with --cleanup");
}

#[test]
fn download_checks_the_url() {
    let mut h = harness("download");
    h.write_env("");
    h.fails(&["download", "http://foundryvtt.com/x"], "https://");
    h.fails(&["download"], "missing the timed URL");
    let url_file = h.home.join("job.url");
    fs::write(&url_file, "https://foundryvtt.com/x?verify=SECRET\n").unwrap();
    h.fails(&["download", "--url-file", url_file.to_str().unwrap(), "https://x"], "not both");
    // A refused download never shows the token, and leaves no partial file.
    let url = crate::http::testserver::serve(|_| (403, Vec::new()));
    let e = h.run(&["download", &format!("{url}/releases/download?verify=EXPIRED").replace("http://", "https://")]);
    let msg = format!("{:#}", e.unwrap_err());
    assert!(!msg.contains("EXPIRED"), "{msg}");
    let partial = fs::read_dir(h.home.join("downloads"))
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().ends_with(".partial"));
    assert!(!partial, "leftover .partial");
}

#[test]
fn default_and_upgrade_checks() {
    let mut h = harness("default");
    h.write_env("# keep me\nDEFAULT_VER=12.331\n");
    fs::create_dir_all(h.home.join("FoundryVTT/13.346")).unwrap();
    h.ok(&["default", "13.346"]);
    assert_eq!(h.read(".env"), "# keep me\nDEFAULT_VER=13.346\n");
    h.fails(&["upgrade", "13.300"], "not newer");
    h.fails(&["upgrade", "14.1"], "not downloaded");
}

#[test]
fn upgrade_refuses_too_old_worlds() {
    let mut h = harness("upgrade-old");
    h.write_env("DEFAULT_VER=11.315\n");
    let _ = h.run(&["validate"]);
    h.fake.on("docker volume inspect", Response::default());
    h.fake.on(
        &format!("docker run --rm -v foundryvtt_UserData:/source:ro {} find", docker::BUSYBOX_IMAGE),
        Response::out(r#"{"name":"old","coreVersion":"9.280"}"#),
    );
    let e = h.run(&["upgrade", "13.351"]).unwrap_err().to_string();
    assert!(e.contains("cannot upgrade to 13.351") && e.contains("only migrates data from v11"), "{e}");
    h.fails(&["upgrade", "13.351", "--force"], "not downloaded");
}

#[test]
fn passwords() {
    let mut h = harness("passwords");
    h.ok(&["backup", "password", "--generate", "--user", "gm"]);
    assert!(h.read("docker/nginx/auth/backups.htpasswd").starts_with("gm:$6$"));

    let path = h.home.join("docker/nginx/auth/admin.htpasswd");
    let before = h.out.text().len();
    h.ok(&["admin", "password", "--reset"]);
    let first = fs::read_to_string(&path).unwrap();
    // The generated password is printed alone on stdout, never in the log.
    let pw = h.out.text()[before..].trim().to_string();
    let hash = first.trim().strip_prefix("admin:").unwrap();
    let salt = hash.split('$').nth(2).unwrap();
    assert!(pw.len() == 20 && !h.err.text().contains(&pw) && sha512_crypt(&pw, salt) == hash);
    // --output-file writes a new private file and prints nothing.
    let out_file = h.home.join("pw");
    let before = h.out.text().len();
    h.ok(&["admin", "password", "--reset", "--output-file", out_file.to_str().unwrap()]);
    assert_eq!(fs::read_to_string(&out_file).unwrap().trim().len(), 20);
    assert_eq!(h.out.text().len(), before);
    assert!(h.run(&["admin", "password", "--reset", "--output-file", out_file.to_str().unwrap()]).is_err());
    assert!(h.run(&["admin", "password", "--stdin", "--output-file", "x"]).is_err());
    h.app.stdin = Input::new(std::io::Cursor::new(b"correct horse battery\n".to_vec()));
    h.ok(&["admin", "password", "--stdin", "--user", "gm"]);
    let second = fs::read_to_string(&path).unwrap();
    assert!(second.starts_with("gm:$6$") && second != first);
    h.app.stdin = Input::new(std::io::Cursor::new(b"short\n".to_vec()));
    assert!(h.run(&["admin", "password", "--stdin"]).is_err(), "short password accepted");
    h.fails(&["admin", "password", "--stdin", "--generate"], "none of the others can be");
    h.app.stdin = Input::new(std::io::empty());
    assert!(h.run(&["admin", "password"]).is_err(), "interactive prompt without a TTY");
}

#[test]
fn docs_and_migrate() {
    let mut h = harness("docs");
    h.ok(&["docs"]);
    let docs = h.out.text();
    for want in ["## vttctl backup password", "## vttctl migrate", "--stop"] {
        assert!(docs.contains(want), "docs lack {want}");
    }
    let committed = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/docs/commands.md")).unwrap();
    assert!(committed == docs, "docs/commands.md is stale: run `make docs`");

    let mut h = harness("migrate");
    let old = crate::testutil::tempdir("cli-migrate-old");
    fs::write(old.join(".env"), "DEFAULT_VER=11.315\n").unwrap();
    fs::create_dir_all(old.join("FoundryVTT/11.315")).unwrap();
    h.ok(&["migrate", "--from", old.to_str().unwrap(), "-y"]);
    assert!(h.home.join("FoundryVTT/11.315").exists());
    assert!(h.home.join("docker/docker-compose.yml").exists());
}

#[test]
fn terminal_commands_refuse_without_tty() {
    for c in ["attach", "monitor"] {
        let mut h = harness(&format!("tty-{c}"));
        h.write_env("");
        h.fails(&[c], "needs a terminal");
        assert!(h.fake.commands().is_empty());
    }
}

#[test]
fn config_show_and_set() {
    let mut h = harness("config");
    h.write_env("# my comment\nHOSTNAME=vtt\nDEFAULT_VER=13.346\n");
    h.ok(&["config", "set", "domain=example.com", "PUBLIC_PROD_PORT=443", "SSL_ENABLED=true"]);
    let env = h.read(".env");
    for want in ["# my comment", "HOSTNAME=vtt", "DOMAIN=example.com", "PUBLIC_PROD_PORT=443", "SSL_ENABLED=true"] {
        assert!(env.contains(want), "{want}:\n{env}");
    }
    for bad in [&["NGINX_PROD_PORT=99999"][..], &["NOPE=1"], &["HOSTNAME"], &["DOMAIN=ok", "FOUNDRY_UID=1"]] {
        let mut args = vec!["config", "set"];
        args.extend(bad);
        assert!(h.run(&args).is_err(), "{bad:?} accepted");
    }
    assert_eq!(h.read(".env"), env);
    h.ok(&["config"]);
    for want in ["DOMAIN=example.com\n", "WEB_ADMIN=true\n", "DEFAULT_VER=13.346\n"] {
        assert!(h.out.text().contains(want), "{want}");
    }
    h.ok(&["logs", "--tail", "50"]);
    h.must_find(&format!("{} logs --tail 50", h.compose()));
}

#[test]
fn refresh_applies_upgrade_without_touching_foundry() {
    let mut h = harness("refresh");
    h.write_env("DEFAULT_VER=13.346\n");
    let ps = "docker ps --filter label=com.docker.compose.project=foundryvtt_prod --filter label=com.docker.compose.service=";
    h.fake.on(&format!("{ps}web"), Response::out("web1\n"));
    h.fake.on(&format!("{ps}app"), Response::out("app1\n"));
    h.fake.on(&format!("{} config --hash app", h.prod_compose()), Response::out("app newhash\n"));
    h.fake.on("docker inspect --format", Response::out("oldhash\n"));
    h.ok(&["refresh"]);
    assert!(h.home.join("docker/nginx/foundry.conf").exists());
    let up = format!("{} up -d --no-deps web auth ddb agent", h.prod_compose());
    h.must_find(&up);
    for c in h.fake.commands() {
        assert!(
            !(c.contains(" up ") && c != up
                || c.contains(" stop")
                || c.contains(" restart")
                || c.contains(" exec ")
                || c.contains(" rm ")),
            "refresh touched FoundryVTT: {c}"
        );
    }
    assert!(h.err.text().contains("run `vttctl restart` when no one is playing"), "{}", h.err.text());

    let mut h = harness("refresh-none");
    h.ok(&["refresh"]);
    assert!(h.fake.calls().is_empty());
    assert!(!h.home.exists(), "refresh created the home without an install");
    h.write_env("DEFAULT_VER=13.346\n");
    h.ok(&["refresh"]);
    assert!(!h.fake.commands().iter().any(|c| c.contains(" up ")));
    assert!(h.err.text().contains("next `vttctl start`"));
}

#[test]
fn traefik_setup_managed() {
    let mut h = harness("traefik-managed");
    h.write_env("DEFAULT_VER=13.346\n# keep me\n");
    let args = [
        "traefik",
        "setup",
        "--mode",
        "managed",
        "--hostname",
        "vtt",
        "--domain",
        "example.com",
        "--email",
        "gm@example.com",
    ];
    h.fails(&args, "--yes");
    let mut yes = vec!["--yes"];
    yes.extend(args);
    h.ok(&yes);
    let env = h.read(".env");
    for want in [
        "# keep me",
        "TRAEFIK=managed",
        "SSL_ENABLED=true",
        "PUBLIC_PROD_PORT=443",
        "DOMAIN=example.com",
        "ACME_EMAIL=gm@example.com",
    ] {
        assert!(env.contains(want), "{want}:\n{env}");
    }
    assert!(h.err.text().contains("does not resolve yet"));
    assert!(!h.fake.commands().iter().any(|c| c.starts_with("docker compose")));

    h.fake.clear();
    h.ok(&["start"]);
    let up = h.must_find(&format!("{} up -d --remove-orphans", h.prod_compose()));
    assert_eq!(env_value(&up, "COMPOSE_PROFILES"), "agent,traefik");
    assert_eq!(env_value(&up, "NGINX_PROD_PUBLISH"), "127.0.0.1:30000");
    assert!(h.read("docker/docker-compose.traefik.yml").contains("acme.email=gm@example.com"));
    assert!(h.read("traefik/dynamic/vttctl.yml").contains("Host(`vtt.example.com`)"));
    assert_eq!(fs::metadata(h.home.join("traefik/acme")).unwrap().permissions().mode() & 0o777, 0o700);

    h.ok(&["--yes", "traefik", "setup", "--mode", "off"]);
    let env = h.read(".env");
    for want in ["TRAEFIK=off", "SSL_ENABLED=false", "PUBLIC_PROD_PORT=30000"] {
        assert!(env.contains(want), "{want}:\n{env}");
    }

    let mut h = harness("traefik-taken");
    h.write_env("DEFAULT_VER=13.346\n");
    h.fake.on("docker ps --filter publish=80", Response::out("other-proxy\n"));
    h.fails(
        &["--yes", "traefik", "setup", "--mode", "managed", "--hostname", "vtt", "--domain", "example.com"],
        "port 80 is used by the container other-proxy",
    );
    let mut h = harness("traefik-listen");
    h.write_env("DEFAULT_VER=13.346\n");
    h.app.port_answers = |_| true;
    h.fails(
        &["--yes", "traefik", "setup", "--mode", "managed", "--hostname", "vtt", "--domain", "example.com"],
        "listens on port 80",
    );
    let mut h = harness("traefik-local");
    h.write_env("DEFAULT_VER=13.346\n");
    h.fails(&["--yes", "traefik", "setup", "--mode", "managed"], "not a public DNS name");
}

#[test]
fn traefik_setup_external_detected() {
    let mut h = harness("traefik-external");
    h.write_env("DEFAULT_VER=13.346\nHOSTNAME=vtt\nDOMAIN=example.com\nTRUSTED_PROXIES=10.0.0.1\n");
    h.fake.on("docker ps --format", Response::out("abc\ttraefik:v3.0.2\tsrc\n"));
    h.fake.on(
        "docker inspect abc",
        Response::out(
            r#"[{"Id":"abc","Name":"/proxy-1","Args":["--providers.docker=true","--entrypoints.web.address=:80","--entrypoints.websecure.address=:443","--certificatesresolvers.le.acme.tlschallenge=true"],"Config":{"Image":"traefik:v3.0.2"},"NetworkSettings":{"Networks":{"proxy":{}}}}]"#,
        ),
    );
    h.fake.on("docker network inspect --format", Response::out("172.30.0.0/16 \n"));
    h.ok(&["--yes", "traefik", "setup", "--mode", "external"]);
    let env = h.read(".env");
    for want in [
        "TRAEFIK=external",
        "TRAEFIK_NETWORK=proxy",
        "TRAEFIK_ENTRYPOINT=websecure",
        "TRAEFIK_CERTRESOLVER=le",
        "SSL_ENABLED=true",
        "PUBLIC_PROD_PORT=443",
        "TRUSTED_PROXIES=10.0.0.1,172.30.0.0/16",
    ] {
        assert!(env.contains(want), "{want}:\n{env}");
    }
    h.fake.clear();
    h.ok(&["start"]);
    h.must_find("docker network inspect proxy");
    let o = h.read("docker/docker-compose.traefik.yml");
    assert!(o.contains("tls.certresolver=le") && o.contains("name: proxy"), "{o}");
    let before = h.out.text().len();
    h.ok(&["traefik"]);
    let s = h.out.text()[before..].to_string();
    assert!(s.contains("external") && s.contains("proxy-1") && s.contains("https://vtt.example.com"), "{s}");
}

#[test]
fn cloudflare_mode() {
    let mut h = harness("cloudflare");
    h.write_env("DEFAULT_VER=13.346\n");
    h.ok(&[
        "--yes",
        "traefik",
        "setup",
        "--mode",
        "cloudflare",
        "--hostname",
        "vtt",
        "--domain",
        "example.com",
        "--port",
        "80",
    ]);
    let env = h.read(".env");
    for want in ["CLOUDFLARE_ONLY=true", "SSL_ENABLED=true", "PUBLIC_PROD_PORT=443", "NGINX_PROD_PORT=80"] {
        assert!(env.contains(want), "{want}:\n{env}");
    }
    h.ok(&["start"]);
    assert!(h.read("docker/nginx/vttctl/sources-http.conf").contains("173.245.48.0/20"));
    h.ok(&["cloudflare", "set", "198.51.100.0/24"]);
    assert!(h.read("cloudflare/ips.txt").contains("198.51.100.0/24"));
    let before = h.out.text().len();
    h.ok(&["cloudflare"]);
    let s = h.out.text()[before..].to_string();
    assert!(s.contains("on, checked by nginx") && s.contains("custom") && s.contains("198.51.100.0/24"), "{s}");
    h.ok(&["cloudflare", "reset"]);
    assert!(!h.home.join("cloudflare/ips.txt").exists());
    h.fails(&["--yes", "traefik", "setup", "--mode", "off", "--cloudflare"], "--cloudflare is only for --mode managed");
}

#[test]
fn service_install_and_reboot() {
    let mut h = harness("service");
    h.write_env("DEFAULT_VER=13.346\n");
    h.fake.on(&format!("docker run --rm --privileged --pid=host --network=none --label io.vttctl.host=1 {} nsenter -t 1 -m -u -i -n -p -- test -x /sbin/openrc-run", docker::BUSYBOX_IMAGE), Response::fail("no"));
    h.fails(&["service", "install"], "not a terminal");
    h.ok(&["--yes", "service", "install"]);
    assert!(h.fake.commands().iter().any(|c| c.ends_with("systemctl enable --now vttctl-cloudflare.timer")));
    assert!(h.fake.commands().iter().any(|c| c.ends_with("systemctl enable vttctl.service")));
    assert!(h.home.join("systemd/vttctl.service").exists());

    h.fake.on(
        &format!("docker run --rm --privileged --pid=host --network=none --label io.vttctl.host=1 {} nsenter -t 1 -m -u -i -n -p -- cat /proc/sys/kernel/hostname", docker::BUSYBOX_IMAGE),
        Response::out("vtt-host\n"),
    );
    assert!(h.run(&["system", "reboot"]).is_err(), "rebooted without confirmation");
    assert!(!h.fake.commands().iter().any(|c| c.ends_with("systemctl reboot")));
    h.ok(&["--yes", "system", "reboot"]);
    assert!(h.fake.commands().iter().any(|c| c.ends_with("systemctl reboot")));
}

#[test]
fn dev_import_and_promote() {
    let mut h = harness("dev-old");
    h.write_env("DEFAULT_VER=14.360\nDEV_VER=13.346\n");
    h.fails(&["--yes", "dev", "import"], "older than production");

    let mut h = harness("dev");
    h.write_env("DEFAULT_VER=13.346\nDEV_VER=14.360\n");
    h.fails(&["dev", "import"], "not a terminal");
    h.ok(&["--yes", "dev", "import", "--world", "w1", "--packages"]);
    let bb = docker::BUSYBOX_IMAGE;
    let to = format!("docker run --rm -v foundryvtt_UserData:/from:ro -v foundryvtt_dev_UserData:/to {bb} ");
    h.must_find(&format!("{to}cp -a /from/Data/worlds/w1 /to/Data/worlds/w1"));
    h.must_find(&format!("{to}cp -a /from/Data/modules/. /to/Data/modules/"));
    assert!(h.run(&["--yes", "dev", "import", "--world", "../etc"]).is_err(), "accepted a path as world ID");

    // Promote: production moves to dev's newer version.
    h.fake.clear();
    h.ok(&["--yes", "dev", "promote", "--no-backup"]);
    let back = format!("docker run --rm -v foundryvtt_dev_UserData:/from:ro -v foundryvtt_UserData:/to {bb} ");
    h.must_find(&format!("{back}find /to -mindepth 1 -maxdepth 1 -exec rm -rf {{}} +"));
    h.must_find(&format!("{back}cp -a /from/. /to/"));
    assert!(h.read(".env").contains("DEFAULT_VER=14.360"), "{}", h.read(".env"));
    let up = h.must_find(&format!("{} up -d --remove-orphans", h.prod_compose()));
    assert_eq!((env_value(&up, "TAG").as_str(), env_value(&up, "DEV_TAG").as_str()), ("14.360", "14.360"));
    h.ok(&["dev"]);
    assert!(h.out.text().contains("Development:"));
}

#[test]
fn lock_and_read_only() {
    let mut h = harness("lock");
    h.write_env("DEFAULT_VER=13.346\n");
    let held = crate::lock::acquire(&h.home.join("vttctl.lock"), "vttctl restore x.tar").unwrap();
    h.fails(&["start"], crate::lock::BUSY);
    h.ok(&["config"]);
    h.ok(&["backup", "list"]);
    drop(held);
    h.ok(&["start"]);

    // Every read-only name is a real command.
    let root = super::root("t");
    for name in super::app::READ_ONLY {
        let argv: Vec<String> = name.split(' ').map(String::from).chain(["--help".to_string()]).collect();
        assert!(matches!(cmd::parse(&root, &argv), Ok(Parsed::Print(_))), "{name}");
        let mut c = &root;
        for part in name.split(' ') {
            c = c.subs.iter().find(|s| s.name() == part).unwrap_or_else(|| panic!("{name} is not a command"));
        }
    }
}

#[test]
fn cleanup_refuses_versions_in_use() {
    let mut h = harness("cleanup-inuse");
    h.write_env("DEFAULT_VER=13.346\n");
    fs::create_dir_all(h.home.join("FoundryVTT/13.346")).unwrap();
    fs::create_dir_all(h.home.join("FoundryVTT/12.343")).unwrap();
    h.fails(&["--yes", "cleanup", "13.346"], "DEFAULT_VER");
    h.fake.on("docker ps -aq --filter ancestor=foundryvtt:12.343", Response::out("c1\n"));
    h.fails(&["--yes", "cleanup", "12.343"], "in use by a container");
    assert!(h.home.join("FoundryVTT/12.343").exists());
}

#[test]
fn admin_actions_match_the_cli() {
    let dir = crate::testutil::tempdir("cli-actions");
    let file = "foundry_userdata_13.351-20261220.tar";
    fs::write(dir.join(file), "x").unwrap();
    let full = [
        ("file", file),
        ("version", "13.351"),
        ("to", "13.351"),
        ("tail", "10"),
        ("url", "https://r.example/x.zip"),
        ("mode", "managed"),
        ("hostname", "vtt"),
        ("domain", "example.com"),
        ("email", "a@example.com"),
        ("network", "proxy"),
        ("entrypoint", "websecure"),
        ("certresolver", "le"),
        ("password", "fifteen-chars-ok"),
    ];
    let root = super::root("t");
    for act in crate::agent::catalog(true) {
        let mut p = crate::agent::Params::new();
        for d in &act.params {
            let v = match d.kind {
                crate::agent::actions::KIND_SETTINGS => {
                    p.insert("HOSTNAME".into(), "vtt".into());
                    continue;
                }
                crate::agent::actions::KIND_BOOL => "true",
                crate::agent::actions::KIND_TAG => "v1.4.0",
                crate::agent::actions::KIND_CIDRS => "173.245.48.0/20, 2400:cb00::/32",
                crate::agent::actions::KIND_WORLDS => "world-one, world2",
                crate::agent::actions::KIND_PORT => "8080",
                _ => full.iter().find(|(k, _)| *k == d.name).map_or("", |(_, v)| v),
            };
            p.insert(d.name.to_string(), v.to_string());
        }
        let args = act.command_line(&mut p, &dir).unwrap_or_else(|e| panic!("{}: {e:#}", act.id));
        match cmd::parse(&root, &args) {
            Ok(Parsed::Run(path, _)) => assert!(!path.is_empty(), "{}: {args:?} is not a command", act.id),
            Ok(Parsed::Print(_)) => panic!("{}: {args:?} prints help", act.id),
            Err(e) => panic!("{}: {args:?}: {e:#}", act.id),
        }
    }
}

#[test]
fn commands_log_under_home() {
    let mut h = harness("logfile");
    h.app.log_file = None;
    h.write_env("DEFAULT_VER=13.346\n");
    h.ok(&["start"]);
    let log = h.read("logs/vttctl.log");
    assert!(log.contains("[start] * Starting FoundryVTT 13.346"), "{log}");
}

#[test]
fn self_update_check_and_delegation() {
    let mut h = harness("selfupdate");
    let url = crate::http::testserver::serve(|_| (200, br#"{"tag_name":"v1.2.0"}"#.to_vec()));
    h.app.release_api = format!("{url}/latest");
    h.app.version = "v1.1.0".into();
    h.ok(&["self-update", "--check"]);
    assert!(h.out.text().contains("Latest:    v1.2.0") && h.out.text().contains("A newer vttctl is available"));
    h.fails(&["self-update", "--version", "nope"], "must look like v1.4.0");
}

const HOST: &str = "docker run --rm --privileged --pid=host --network=none --label io.vttctl.host=1";

fn host_prefix() -> String {
    format!("{HOST} {} nsenter -t 1 -m -u -i -n -p -- ", docker::BUSYBOX_IMAGE)
}

#[test]
fn service_units_for_systemd_and_openrc() {
    let host = host_prefix();
    let mut h = harness("service-systemd");
    h.write_env("DEFAULT_VER=13.346\n");
    h.fake.on(&format!("{host}test -x /sbin/openrc-run"), Response::fail("exit 1"));
    h.ok(&["--yes", "service", "install", "--auto-update"]);
    let home = h.home.display().to_string();
    h.must_find(&format!("{host}install -D -m 0644 {home}/systemd/vttctl.service /etc/systemd/system/vttctl.service"));
    h.must_find(&format!("{host}systemctl daemon-reload"));
    h.must_find(&format!("{host}systemctl enable --now vttctl-cloudflare.timer vttctl-update.timer"));
    h.must_find(&format!("{host}systemctl enable vttctl.service"));
    let unit = h.read("systemd/vttctl.service");
    for want in
        [&format!("ExecStart={home}/bin/vttctl --home {home} --yes start"), "Requires=docker.service", "ExecStop="]
    {
        assert!(unit.contains(want), "{want}:\n{unit}");
    }

    // OpenRC (Alpine): an init script run through su as this user.
    let mut h = harness("service-openrc");
    h.write_env("DEFAULT_VER=13.346\n");
    h.fake.on(&format!("{host}test -d /run/systemd/system"), Response::fail("exit 1"));
    let uid = rustix::process::getuid().as_raw();
    h.fake.on(&format!("{host}cat /etc/passwd"), Response::out(format!("gm:x:{uid}:1000::/home/gm:/bin/sh\n")));
    h.ok(&["--yes", "service", "install"]);
    h.must_find(&format!("{host}install -D -m 0755 {}/systemd/vttctl /etc/init.d/vttctl", h.home.display()));
    h.must_find(&format!("{host}rc-update add vttctl default"));
    let script = h.read("systemd/vttctl");
    assert!(
        script.starts_with("#!/sbin/openrc-run") && script.contains("need docker") && script.contains(" gm\n"),
        "{script}"
    );
}

#[test]
fn cloudflare_needs_its_own_proxy() {
    let mut h = harness("cf-proxy");
    h.write_env("DEFAULT_VER=13.346\nCLOUDFLARE_ONLY=true\n");
    h.fails(&["start"], "CLOUDFLARE_ONLY needs TRAEFIK=off or managed");
}

/// A release mirror: /latest, /dl (good) and /bad (corrupt binary). The
/// binary is a script that answers `version` and echoes anything else.
fn release_server(version: &str) -> String {
    use sha2::Digest;
    let asset = crate::selfupdate::asset(crate::selfupdate::arch());
    let bin = format!(
        "#!/bin/sh\nif [ \"$1\" = version ]; then echo \"vttctl {version} (linux)\"; else echo \"ran $*\"; fi\n"
    );
    let sums = format!("{}  {asset}\n", crate::encoding::hex(&sha2::Sha256::digest(bin.as_bytes())));
    let latest = format!(r#"{{"tag_name":"{version}"}}"#);
    crate::http::testserver::serve(move |p| match p {
        "/latest" => (200, latest.clone().into_bytes()),
        "/dl/checksums.txt" | "/bad/checksums.txt" => (200, sums.clone().into_bytes()),
        p if p == format!("/dl/{asset}") => (200, bin.clone().into_bytes()),
        p if p == format!("/bad/{asset}") => (200, format!("{bin}#").into_bytes()),
        _ => (404, Vec::new()),
    })
}

/// The file `name` in the test directory `cli-<dir>` (see `tempdir`), for
/// `App::executable`, which cannot capture a path.
fn test_exe(dir: &str) -> PathBuf {
    std::env::temp_dir().join(format!("vttctl-rs-cli-{dir}-{}", std::process::id())).join("vttctl")
}

#[test]
fn self_update_installs_and_replaces_the_running_copy() {
    let mut h = harness("su");
    h.write_env("DEFAULT_VER=13.346\n");
    h.app.version = "v1.0.0".into();
    h.app.runner = Arc::new(crate::execx::Os);
    let srv = release_server("v1.2.0");
    h.app.release_api = format!("{srv}/latest");
    h.app.release_base = format!("{srv}/bad");
    h.fails(&["self-update", "--verify", "skip"], "checksum mismatch");
    let bin = h.home.join("bin/vttctl");
    assert!(!bin.exists(), "corrupt binary left in place");

    crate::testutil::tempdir("cli-su-self");
    let me = test_exe("su-self");
    fs::write(&me, "old").unwrap();
    h.app.executable = Some(|| Ok(test_exe("su-self")));
    h.app.release_base = format!("{srv}/dl");
    h.ok(&["self-update", "--verify", "skip"]);
    assert_eq!(h.read("bin/vttctl.version"), "v1.2.0\n");
    assert!(fs::read_to_string(&me).unwrap().contains("vttctl v1.2.0"), "running copy not updated");
    let ran = format!("ran --home {} refresh", h.home.display());
    assert!(h.out.text().contains(&ran), "refresh not run with the new binary:\n{}", h.out.text());

    // An older vttctl never replaces the newer home binary.
    fs::write(&me, "older").unwrap();
    h.app.version = "v1.1.0".into();
    h.app.install_agent_binary().unwrap();
    assert!(fs::read_to_string(&bin).unwrap().contains("v1.2.0"), "downgraded the home binary");
}

/// Runs commands for real and records whether the installation lock was
/// free when `refresh` started.
struct LockProbe {
    path: PathBuf,
    free: std::sync::Mutex<Vec<bool>>,
}

impl Runner for LockProbe {
    fn run(&self, ctx: &Ctx, c: Cmd<'_>) -> anyhow::Result<()> {
        if c.args.last().is_some_and(|a| a == "refresh") {
            self.free.lock().unwrap().push(crate::lock::acquire(&self.path, "probe").is_ok());
        }
        crate::execx::Os.run(ctx, c)
    }
    fn output(&self, ctx: &Ctx, c: Cmd<'_>) -> anyhow::Result<Vec<u8>> {
        crate::execx::Os.output(ctx, c)
    }
    fn look_path(&self, name: &str) -> anyhow::Result<PathBuf> {
        crate::execx::Os.look_path(name)
    }
}

#[test]
fn self_update_hands_the_lock_to_refresh() {
    let mut h = harness("su-lock");
    h.write_env("DEFAULT_VER=13.346\n");
    h.app.version = "v1.0.0".into();
    let probe = Arc::new(LockProbe { path: h.home.join("vttctl.lock"), free: Default::default() });
    h.app.runner = probe.clone();
    let srv = release_server("v1.2.0");
    h.app.release_api = format!("{srv}/latest");
    h.app.release_base = format!("{srv}/dl");
    h.ok(&["self-update", "--verify", "skip"]);
    assert_eq!(*probe.free.lock().unwrap(), [true], "refresh ran while self-update held the lock");
}

#[test]
fn delegates_to_a_newer_home_binary() {
    let mut h = harness("delegate");
    h.write_env("DEFAULT_VER=13.346\n");
    h.app.version = "v1.0.0".into();
    h.ok(&["version"]);
    let bin = h.home.join("bin/vttctl");
    fs::create_dir_all(bin.parent().unwrap()).unwrap();
    fs::write(&bin, "#!/bin/sh\necho \"$VTTCTL_NO_DELEGATE $VTTCTL_PATH_BINARY $*\"\n").unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(h.home.join("bin/vttctl.version"), "v1.3.0\n").unwrap();
    crate::testutil::tempdir("cli-delegate-self");
    let me = test_exe("delegate-self");
    fs::write(&me, "x").unwrap();
    h.app.executable = Some(|| Ok(test_exe("delegate-self")));
    let me = fs::canonicalize(&me).unwrap();
    assert_eq!(h.app.delegate_to(), Some((bin.clone(), me.clone())));
    // The newer binary gets the same arguments, and this copy's path.
    h.app.args = vec!["--home".into(), "/h".into(), "info".into()];
    let out = h.app.delegate_command(&bin, &me).output().unwrap();
    assert_eq!(String::from_utf8(out.stdout).unwrap(), format!("1 {} --home /h info\n", me.display()));
    // Not with the same version, nor when the home binary cannot run.
    h.app.version = "v1.3.0".into();
    assert_eq!(h.app.delegate_to(), None);
    h.app.version = "v1.0.0".into();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(h.app.delegate_to(), None);
}

#[test]
fn troubleshoot_writes_the_report() {
    let mut h = harness("troubleshoot");
    h.write_env("DEFAULT_VER=13.346\nHOSTNAME=vtt\nDOMAIN=example.com\n");
    let status = r#"{"active":true,"version":"13.346","world":"w1"}"#;
    let srv = crate::http::testserver::serve(move |_| (200, status.into()));
    h.app.status_url = format!("{srv}/api/status");
    let label = "label=com.docker.compose.project=foundryvtt_prod";
    h.fake.on(
        &format!("docker ps -a --filter {label} --format"),
        Response::out("a1|app|running|Up 2 hours\nw1|web|running|Up 2 hours\nu1|auth|running|Up 2 hours\n"),
    );
    h.fake.on("docker exec", Response::out(status));
    h.fake.on(
        &format!("docker ps --filter {label} --filter label=com.docker.compose.service=web"),
        Response::out("w1\n"),
    );
    h.app.screenshot = Some(Arc::new(|_, _, path| Ok(fs::write(path, "png")?)));
    h.ok(&["version"]); // loads paths and config
    let addr = srv.trim_start_matches("http://").to_string();
    let rep = h
        .app
        .troubleshoot_with(&Ctx::background(), true, |env| {
            // vtt.example.com is the test server.
            let (a, base) = (addr.clone(), srv.clone());
            env.lookup_host = Box::new(|_, _| Ok(vec!["127.0.0.1".into()]));
            env.dial = Box::new(move |ctx, _| crate::troubleshoot::dial(ctx, &a));
            env.http = Box::new(move |ctx, _| crate::troubleshoot::http_get(ctx, &base));
        })
        .unwrap();
    let out = crate::troubleshoot::format_report(&rep, &h.app.troubleshoot_dir());
    for want in [
        "[OK  ] Containers",
        "[OK  ] FoundryVTT inside Docker",
        "[OK  ] HTTP answer at http://vtt.example.com:30000",
        "Players can reach FoundryVTT",
    ] {
        assert!(out.contains(want), "missing {want:?} in\n{out}");
    }
    let json = h.read("troubleshoot/report.json");
    assert!(json.contains(r#""screenshot": "screenshot.png""#) && json.contains(r#""ok": true"#), "{json}");
    // The command itself fails when a layer is broken (no such host here).
    h.app.lookup_host = |_, _| anyhow::bail!("no such host");
    h.write_env("DEFAULT_VER=13.346\nHOSTNAME=vtt\nDOMAIN=does-not-exist.invalid\n");
    assert!(h.run(&["troubleshoot", "--json"]).is_err());
}

fn overview_docker_calls(h: &mut H) -> Vec<String> {
    h.ok(&["version"]); // loads paths and config
    h.fake.clear();
    h.app.overview().get(&Ctx::background()).unwrap();
    h.fake.commands().into_iter().filter(|c| c.starts_with("docker ")).collect()
}

#[test]
fn overview_docker_calls_do_not_grow_with_backups() {
    let mut counts = Vec::new();
    for n in [1, 12] {
        let mut h = harness(&format!("overview-{n}"));
        h.write_env("DEFAULT_VER=13.351\n");
        let dir = h.home.join("backups/FoundryVTT");
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(h.home.join("FoundryVTT")).unwrap();
        let compat = crate::assets::home("FoundryVTT/foundryvtt.json").unwrap();
        fs::write(h.home.join("FoundryVTT/foundryvtt.json"), compat).unwrap();
        for i in 1..=n {
            fs::write(dir.join(format!("foundry_userdata_13.351-202612{i:02}.tar")), "x").unwrap();
        }
        let calls = overview_docker_calls(&mut h);
        assert_eq!(calls.iter().filter(|c| c.starts_with("docker image ls")).count(), 1, "{calls:?}");
        counts.push(calls.len());
    }
    assert!(counts[0] == counts[1] && counts[0] <= 8, "docker calls with 1 and 12 backups: {counts:?}");
}

/// A Fake whose commands take a while.
struct Slow(Arc<Fake>, std::time::Duration);

impl Runner for Slow {
    fn run(&self, ctx: &Ctx, c: Cmd<'_>) -> anyhow::Result<()> {
        std::thread::sleep(self.1);
        self.0.run(ctx, c)
    }
    fn output(&self, ctx: &Ctx, c: Cmd<'_>) -> anyhow::Result<Vec<u8>> {
        std::thread::sleep(self.1);
        self.0.output(ctx, c)
    }
    fn look_path(&self, name: &str) -> anyhow::Result<PathBuf> {
        self.0.look_path(name)
    }
}

#[test]
fn overview_queries_run_concurrently() {
    let mut h = harness("overview-slow");
    h.write_env("DEFAULT_VER=13.351\n");
    let d = std::time::Duration::from_millis(300);
    h.app.runner = Arc::new(Slow(h.fake.clone(), d));
    h.ok(&["version"]);
    h.fake.clear();
    let start = std::time::Instant::now();
    h.app.overview().get(&Ctx::background()).unwrap();
    let took = start.elapsed();
    let n = h.fake.commands().iter().filter(|c| c.starts_with("docker ")).count() as u32;
    assert!(n >= 4 && took < d * (n - 1), "{n} docker commands took {took:?} (sequential: {:?})", d * n);
}

#[test]
fn backup_refused_without_disk_space() {
    let mut h = harness("nospace");
    h.write_env("DEFAULT_VER=13.346\n");
    let _ = h.run(&["validate"]);
    let ro = format!("docker run --rm -v foundryvtt_UserData:/source:ro {}", docker::BUSYBOX_IMAGE);
    h.fake.on(&format!("{ro} du"), Response::out("9999999999999\t/source\n"));
    h.fake.on(&ro, Response::out(tar_bytes(&[("source/Data/worlds/x.db", "")])));
    h.fails(&["backup", "--stop"], "not enough disk space");
    assert!(!h.fake.commands().iter().any(|c| c.contains(" stop app")), "stopped for a backup that cannot fit");
    let left: Vec<_> = fs::read_dir(h.home.join("backups/FoundryVTT"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".tar"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn download_extracts_and_hides_the_token() {
    let mut zw = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, body) in [
        ("package.json", r#"{"name":"foundryvtt","version":"13.346.0","release":{"generation":13,"build":346}}"#),
        ("main.js", "//"),
        ("license.html", "<html></html>"),
    ] {
        zw.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
        std::io::Write::write_all(&mut zw, body.as_bytes()).unwrap();
    }
    let data = zw.finish().unwrap().into_inner();
    let srv = crate::http::testserver::serve(move |p| {
        if p.ends_with("verify=SECRET-TOKEN") { (200, data.clone()) } else { (403, Vec::new()) }
    });
    let mut h = harness("download-ok");
    h.write_env("");
    let _ = h.run(&["validate"]); // directories and foundryvtt.json
    let ctx = Ctx::background();
    let v = h.app.fetch_release(&ctx, &format!("{srv}/releases/download?verify=SECRET-TOKEN"));
    assert_eq!(v.unwrap(), "13.346");
    for f in
        ["downloads/FoundryVTT-Node-13.346.zip", "FoundryVTT/13.346/package.json", "FoundryVTT/13.346/topdirsize.sh"]
    {
        assert!(h.home.join(f).exists(), "{f}");
    }
    let e = h.app.fetch_release(&ctx, &format!("{srv}/releases/download?verify=EXPIRED")).unwrap_err();
    let msg = format!("{e:#}");
    assert!(msg.contains("expire") && !msg.contains("EXPIRED"), "{msg}");
    assert!(!h.err.text().contains("SECRET-TOKEN"), "token logged:\n{}", h.err.text());
    let partial = fs::read_dir(h.home.join("downloads"))
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().ends_with(".partial"));
    assert!(!partial, "leftover .partial");
}

/// An App whose prompts read `answers`.
fn answering(answers: &str) -> App {
    let mut a = App::test("t", Arc::new(Fake::new()));
    let input = std::io::Cursor::new(answers.as_bytes().to_vec());
    a.prompt = prompt::Prompter::new(input, std::io::sink(), false);
    a.prompt.interactive = !answers.is_empty();
    a
}

fn names(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// Checks a choice: `want` is the answer, or the error when it starts
/// with "--".
fn check_choice(name: &str, got: anyhow::Result<String>, want: &str) {
    match got {
        Ok(g) => assert_eq!(g, want, "{name}"),
        Err(e) => assert!(want.starts_with("--") && e.to_string().contains(want), "{name}: {e:#}"),
    }
}

#[test]
fn choose_network() {
    let two = Instance { name: "proxy".into(), networks: names(&["a", "b"]), ..Instance::default() };
    let one = Instance { networks: names(&["web"]), ..Instance::default() };
    let none = Instance::default();
    for (name, answers, flag, inst, want) in [
        ("flag wins", "", "x", Some(&two), "x"),
        ("no traefik keeps current", "", "", None, "cur"),
        ("no networks keeps current", "", "", Some(&none), "cur"),
        ("only network", "", "", Some(&one), "web"),
        ("asks", "2\n", "", Some(&two), "b"),
        ("non-interactive needs the flag", "", "", Some(&two), "--network"),
    ] {
        let o = TraefikOpts { network: flag.into(), ..TraefikOpts::default() };
        check_choice(name, answering(answers).choose_network(inst, &o, "cur", !answers.is_empty()), want);
    }
}

#[test]
fn choose_entrypoint() {
    let ep = |n: &str, a: &str| Entrypoint { name: n.into(), address: a.into() };
    let inst = Instance { entrypoints: vec![ep("web", ":80"), ep("websecure", ":443")], ..Instance::default() };
    for (name, answers, flag, inst, want) in [
        ("flag gets address", "", "web", Some(&inst), ep("web", ":80")),
        ("unknown flag", "", "other", Some(&inst), ep("other", "")),
        ("prefers HTTPS", "", "", Some(&inst), ep("websecure", ":443")),
        ("asks among several", "1\n", "", Some(&inst), ep("web", ":80")),
        ("asks a name", "edge\n", "", None, ep("edge", "")),
        ("keeps current", "", "", None, ep("cur", "")),
    ] {
        let o = TraefikOpts { entrypoint: flag.into(), ..TraefikOpts::default() };
        let got = answering(answers).choose_entrypoint(inst, &o, "cur", !answers.is_empty()).unwrap();
        assert_eq!(got, want, "{name}");
    }
}

#[test]
fn choose_resolver() {
    let one = Instance { resolvers: names(&["le"]), ..Instance::default() };
    let two = Instance { name: "proxy".into(), resolvers: names(&["le", "zerossl"]), ..Instance::default() };
    for (name, answers, flag, inst, want) in [
        ("none", "", "none", Some(&one), ""),
        ("flag", "", "x", Some(&two), "x"),
        ("only resolver", "", "", Some(&one), "le"),
        ("asks", "2\n", "", Some(&two), "zerossl"),
        ("asks, picks none", "3\n", "", Some(&two), ""),
        ("non-interactive needs the flag", "", "", Some(&two), "--certresolver"),
        ("no traefik", "", "", None, ""),
    ] {
        let o = TraefikOpts { resolver: flag.into(), ..TraefikOpts::default() };
        check_choice(name, answering(answers).choose_resolver(inst, &o, !answers.is_empty()), want);
    }
}
