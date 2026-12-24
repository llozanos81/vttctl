//! TestEndToEnd: the install and every group that runs after it.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde_json::json;

use crate::exec;
use crate::harness::{self, Body, Env, base, glob, rand_hex};
use crate::http;
use crate::release::{self, Release};
use crate::t;

/// Creates a world with a random blob in the app container and prints the
/// blob's MD5.
pub const WORLD_SCRIPT: &str = r#"set -e
d=/home/foundry/userdata/Data/worlds/e2e
mkdir -p "$d"
head -c 2000000 /dev/urandom > "$d/blob.bin"
echo "{\"id\":\"e2e\",\"coreVersion\":\"$1\"}" > "$d/world.json"
md5sum "$d/blob.bin" | cut -d' ' -f1"#;

/// Prints the MD5 of the world's blob.
pub const WORLD_SUM: &str = "md5sum /home/foundry/userdata/Data/worlds/e2e/blob.bin | cut -d' ' -f1";

/// Writes a tar with `files`, adding their parent directories first.
pub fn write_tar(path: &Path, files: &[(&str, &str)]) {
    let mut entries: Vec<(String, Option<&str>)> = Vec::new();
    let mut dirs = std::collections::BTreeSet::new();
    for (name, body) in files {
        let parts: Vec<&str> = name.split('/').collect();
        for i in 1..parts.len() {
            let d = format!("{}/", parts[..i].join("/"));
            if d != "./" && dirs.insert(d.clone()) {
                entries.push((d, None));
            }
        }
        entries.push((name.to_string(), Some(body)));
    }
    write_entries(path, &entries);
}

/// Writes regular files in the given order, without directories.
fn write_tar_ordered(path: &Path, files: &[(&str, &str)]) {
    let entries: Vec<(String, Option<&str>)> = files.iter().map(|(n, b)| (n.to_string(), Some(*b))).collect();
    write_entries(path, &entries);
}

fn write_entries(path: &Path, entries: &[(String, Option<&str>)]) {
    use vttctl::backup::tar;
    let write = || -> std::io::Result<()> {
        let mut w = tar::Writer::new(std::io::BufWriter::new(std::fs::File::create(path)?));
        for (name, body) in entries {
            let (typeflag, mode, size) = match body {
                None => (tar::TYPE_DIR, 0o755, 0),
                Some(b) => (tar::TYPE_REG, 0o644, b.len() as u64),
            };
            w.write_header(&tar::Header { name: name.clone(), mode, size, typeflag, ..tar::Header::default() })?;
            if let Some(b) = body {
                std::io::Write::write_all(&mut w, b.as_bytes())?;
            }
        }
        w.finish()?;
        Ok(())
    };
    if let Err(e) = write() {
        t::fatal(format!("{}: {e}", path.display()));
    }
}

/// Does what FoundryVTT does when a world is launched in a new version: it
/// records that version in world.json.
fn launch_world(e: &Env, version: &str) {
    e.app_exec(
        r#"echo "{\"id\":\"e2e\",\"coreVersion\":\"$1\"}" > /home/foundry/userdata/Data/worlds/e2e/world.json"#,
        &[version],
    );
}

fn md5_hex(data: &[u8]) -> String {
    use md5::Digest;
    vttctl::encoding::hex(&md5::Md5::digest(data))
}

/// TestEndToEnd.
pub fn run() {
    let mut e = harness::setup();
    let rels = release::releases(&e.work);
    if rels.is_empty() {
        t::fatal("no releases to test");
    }
    for r in &rels {
        t::log(format!("release {} ({})", r.version, if r.real { "real" } else { "fake" }));
    }
    e.admin_pw = format!("admin-{}", rand_hex(8));
    e.backups_pw = format!("backups-{}", rand_hex(8));

    // The install is the base of every group, so it always runs, even with
    // E2E_RUN=TestEndToEnd/<group>. Without the upgrades group it installs
    // the newest release directly.
    let first = if t::selected("upgrades") { rels[0].clone() } else { rels[rels.len() - 1].clone() };
    let world_md5 = install(&e, &first);
    if t::failed() {
        return;
    }
    let mut ok = t::run("upgrades", || upgrades(&e, &rels, &first, &world_md5));
    if !ok {
        return;
    }
    let current = rels[rels.len() - 1].clone();
    let v = current.version.as_str();
    ok &= t::run("cli-operations", || cli_operations(&e, v, &world_md5));
    ok &= t::run("admin-web", || admin_web(&e, v, &world_md5));
    ok &= t::run("login-security", || login_security(&mut e, v));
    ok &= t::run("vttctl-upgrade", || vttctl_upgrade(&e, v));
    ok &= t::run("admin-features", || {
        t::run("terminal", || e.admin_terminal());
        t::run("troubleshoot", || e.admin_troubleshoot());
        t::run("cloudflare", || e.cloudflare_mode(v));
        t::run("dev", || e.dev_workflow(v));
        t::run("host-services", || e.host_services());
        t::run("self-update", || e.self_update_from_mirror());
        t::run("files-under-home", || e.files_under_home());
    });
    ok &= t::run("traefik", || {
        if std::env::var("VTTCTL_E2E_DOCKER_HOST").is_ok_and(|v| !v.is_empty()) {
            t::skip("needs ports 80 and 443 of a Docker-in-Docker daemon");
        }
        e.traefik_group(v);
    });
    let _ = ok;
    t::run("teardown", || {
        e.ok(&["-y", "clean", "--all"]);
        let out = e.must_docker(&["volume", "ls", "-q"]);
        if out.contains("foundryvtt_UserData") {
            t::error(format!("clean --all left the volume:\n{out}"));
        }
    });
}

fn install(e: &Env, first: &Release) -> String {
    t::log(format!("install: FoundryVTT {}", first.version));
    let out = e.ok(&["-y", "validate"]);
    for want in ["Backups page login created", "Admin interface login created", "Validation complete"] {
        if !out.contains(want) {
            t::error(format!("validate output misses {want:?}:\n{out}"));
        }
    }
    e.ok(&[
        "config",
        "set",
        &format!("NGINX_PROD_PORT={}", e.prod_port),
        &format!("PUBLIC_PROD_PORT={}", e.prod_port),
        &format!("NGINX_DEV_PORT={}", e.dev_port),
        "TIMEZONE=America/Mexico_City",
    ]);
    for (pw, cmd) in [(&e.admin_pw, "admin"), (&e.backups_pw, "backup")] {
        let r = e.vttctl(&format!("{pw}\n"), &[cmd, "password", "--stdin"]);
        if let Some(err) = r.err {
            t::fatal(format!("{cmd} password: {err}\n{}", r.out));
        }
    }
    e.stage(first);
    e.ok(&["build", &first.version]);
    e.must_docker(&["builder", "prune", "-af"]);
    if !e.ok(&["config"]).contains(&format!("DEFAULT_VER={}", first.version)) {
        t::error("first build did not set DEFAULT_VER");
    }
    e.ok(&["start"]);
    e.wait_running(&first.version);
    let world_md5 = e.app_exec(WORLD_SCRIPT, &[&first.version]).trim().to_string();
    let tz = e.app_exec("date +%Z", &[]).trim().to_string();
    if tz != "CST" && tz != "CDT" {
        t::error(format!("TIMEZONE not applied in the image: {tz:?}"));
    }
    let uid = e.app_exec("id -u", &[]).trim().to_string();
    if uid != "3000" {
        t::error(format!("app runs as uid {uid}"));
    }
    world_md5
}

fn upgrades(e: &Env, rels: &[Release], first: &Release, world_md5: &str) {
    // Worlds only migrate when launched: jumping more than two generations
    // past them is refused.
    for r in &rels[1..] {
        if r.major >= first.major + 3 {
            let res = e.vttctl("", &["-y", "upgrade", &r.version]);
            if res.ok() || !res.out.contains("only migrates data from") {
                t::error(format!(
                    "upgrade {} -> {} with unlaunched worlds: {:?}\n{}",
                    first.version, r.version, res.err, res.out
                ));
            }
            break;
        }
    }
    let mut prev = first.clone();
    for r in &rels[1..] {
        e.stage(r);
        let out = e.ok(&["-y", "upgrade", &r.version]);
        // Real releases are large: drop the build cache after each build.
        e.must_docker(&["builder", "prune", "-af"]);
        if !out.contains(&r.version) {
            t::error(format!("upgrade {} output:\n{out}", r.version));
        }
        e.wait_running(&r.version);
        launch_world(e, &r.version);
        let got = e.app_exec(WORLD_SUM, &[]).trim().to_string();
        if got != world_md5 {
            t::fatal(format!(
                "world data changed by the upgrade {} -> {}: {got} != {world_md5}",
                prev.version, r.version
            ));
        }
        if e.app_exec("ls /home/foundry/vtt", &[]).contains("chrome-sandbox") {
            t::error(format!("{}: image ships the Electron desktop runtime", r.version));
        }
        if r.major >= 11 {
            let patched = e.app_exec("cat /home/foundry/vtt/resources/app/templates/setup/setup-menu.hbs /home/foundry/vtt/resources/app/templates/setup/update-notes.hbs /home/foundry/vtt/templates/setup/setup-menu.hbs /home/foundry/vtt/templates/setup/update-notes.hbs 2>/dev/null || true", &[]);
            if patched.contains(r#"data-action="update""#) {
                t::error(format!("v{}: update button not disabled:\n{patched}", r.major));
            }
        }
        // Going back is refused; the old version can then be deleted.
        let down = e.vttctl("", &["-y", "upgrade", &prev.version]);
        if down.ok() {
            t::error(format!("downgrade accepted:\n{}", down.out));
        }
        e.ok(&["-y", "cleanup", &prev.version]);
        if e.must_docker(&["image", "ls", "--format", "{{.Tag}}", "foundryvtt"]).contains(&prev.version) {
            t::error(format!("cleanup left image foundryvtt:{}", prev.version));
        }
        prev = r.clone();
    }
}

fn cli_operations(e: &Env, current: &str, world_md5: &str) {
    for cmd in [&["info"][..], &["status"], &["web"], &["reload"], &["logs", "--tail", "20"], &["backup", "list"]] {
        e.ok(cmd);
    }
    e.wait_running(current);
    let out = e.ok(&["-y", "backup", "--stop"]);
    if !out.contains("created") {
        t::error(format!("backup output:\n{out}"));
    }
    e.wait_running(current);
    let backups = e.home.join("backups").join("FoundryVTT");
    let files = glob(&backups, &format!("foundry_userdata_{current}-"), ".tar");
    if files.len() != 1 {
        t::fatal(format!("backups: {files:?}"));
    }
    let name = base(&files[0]);
    let mut md5sum = Command::new("md5sum");
    md5sum.args(["-c", &format!("{name}.md5")]).current_dir(&backups);
    let r = exec::combined(Duration::from_secs(60), true, &mut md5sum, None);
    if let Some(err) = r.err {
        t::error(format!("md5 sidecar: {err} {}", r.out));
    }
    // The backup records the FoundryVTT and world versions.
    let out = e.ok(&["backup", "inspect", &name]);
    if !out.contains(&format!("FoundryVTT:   {current}"))
        || !out.contains("e2e")
        || !out.contains(&format!("Restore into: {current}"))
    {
        t::error(format!("backup inspect:\n{out}"));
    }
    let exists = |world: &str| {
        e.app_exec(&format!("test -f /home/foundry/userdata/Data/worlds/{world}/world.json && echo yes || true"), &[])
            .trim()
            == "yes"
    };
    // Foreign archive with ./ prefix restored through restore-tar: it
    // replaces the user data.
    let foreign = e.work.join("foreign.tar");
    write_tar(&foreign, &[("./Data/worlds/foreign/world.json", r#"{"id":"foreign"}"#)]);
    e.ok(&["-y", "restore-tar", &foreign.display().to_string()]);
    e.wait_running(current);
    let owner =
        e.app_exec("stat -c %u:%g /home/foundry/userdata/Data/worlds/foreign/world.json", &[]).trim().to_string();
    if owner != "3000:3000" {
        t::error(format!("restored owner {owner}"));
    }
    if exists("e2e") {
        t::error("restore kept the previous worlds");
    }
    // --merge keeps the current files.
    let second = e.work.join("second.tar");
    write_tar(&second, &[("Data/worlds/second/world.json", r#"{"id":"second"}"#)]);
    e.ok(&["-y", "restore-tar", "--merge", &second.display().to_string()]);
    e.wait_running(current);
    if !exists("foreign") || !exists("second") {
        t::error("--merge lost data");
    }
    // Data from a newer FoundryVTT is refused before anything changes.
    let newer = e.work.join("newer.tar");
    write_tar(&newer, &[("Data/worlds/newer/world.json", r#"{"id":"newer","coreVersion":"99.1"}"#)]);
    let r = e.vttctl("", &["-y", "restore-tar", &newer.display().to_string()]);
    if r.ok() || !r.out.contains("cannot downgrade") {
        t::error(format!("newer data accepted: {:?}\n{}", r.err, r.out));
    }
    // An unsafe entry halfway through rolls the volume back.
    let bad = e.work.join("bad.tar");
    write_tar_ordered(&bad, &[("Data/worlds/bad/world.json", r#"{"id":"bad"}"#), ("Data/../../escape", "x")]);
    let r = e.vttctl("", &["-y", "restore-tar", &bad.display().to_string()]);
    if r.ok() || !r.out.contains("unsafe path") {
        t::error(format!("unsafe archive: {:?}\n{}", r.err, r.out));
    }
    e.wait_running(current);
    if exists("bad") || !exists("foreign") || !exists("second") {
        t::error("failed restore was not rolled back");
    }
    // Restoring the vttctl backup brings the original world back.
    e.ok(&["-y", "restore", &name]);
    e.wait_running(current);
    let got = e.app_exec(WORLD_SUM, &[]).trim().to_string();
    if got != world_md5 || exists("foreign") {
        t::error(format!("restore of {name}: world {got:?}, foreign present {}", exists("foreign")));
    }
    // /backups needs its own login.
    let r = e.get("/backups/", None);
    if r.code != 401 {
        t::error(format!("/backups without login: {}", r.code));
    }
    let r = e.get(&format!("/backups/{name}"), Some(("admin", &e.backups_pw)));
    if r.code != 200 {
        t::error(format!("backup download: {}", r.code));
    }
}

fn admin_web(e: &Env, current: &str, world_md5: &str) {
    let r = e.get("/admin/", Some(("admin", &e.backups_pw)));
    if r.code != 401 {
        t::error(format!("/admin with the backups password: {}", r.code));
    }
    let page = e.get("/admin/", Some(("admin", &e.admin_pw)));
    if page.code != 200 || !page.contains("VTTctl admin") {
        t::fatal(format!("/admin: {}", page.code));
    }
    let r = e.admin("GET", "/overview", Body::None);
    if r.code != 200 || r.json["defaultVersion"] != current {
        t::error(format!("overview: {} {}", r.code, r.text()));
    }
    let log = e.must_job("info", &[], "");
    if !log.contains("is running") {
        t::error(format!("info job log:\n{log}"));
    }
    // The job container must report the Docker host's OS (here the
    // Docker-in-Docker container), read from the mounted os-release.
    let daemon_os = e.must_docker(&["info", "--format", "{{.OperatingSystem}}"]).trim().to_string();
    let log = e.must_job("status", &[], "");
    if !log.contains(daemon_os.split_whitespace().next().unwrap_or("?")) {
        t::error(format!("status job OS does not match the daemon host ({daemon_os}):\n{log}"));
    }

    // Resumable upload of a backup, then restore it from the web.
    let name = format!("foundry_userdata_{current}-20200101.tar");
    let archive = e.work.join(&name);
    let blob = "vttctl".repeat(600000);
    write_tar(
        &archive,
        &[
            ("source/Data/worlds/uploaded/world.json", r#"{"id":"uploaded"}"#),
            ("source/Data/worlds/uploaded/blob.bin", &blob),
        ],
    );
    let data = std::fs::read(&archive).unwrap_or_else(|err| t::fatal(err.to_string()));
    const CHUNK: usize = 1 << 20;
    let put = |off: usize| {
        let end = (off + CHUNK).min(data.len());
        e.admin(
            "PUT",
            &format!("/uploads/{name}?offset={off}&total={}", data.len()),
            Body::Raw(data[off..end].to_vec()),
        )
    };
    let r = put(0);
    if r.code != 200 {
        t::fatal(format!("first chunk: {} {}", r.code, r.text()));
    }
    let r = put(0);
    if r.code != 409 {
        // retried chunk
        t::error(format!("duplicate chunk: {}", r.code));
    }
    let st = e.admin("GET", &format!("/uploads/{name}"), Body::None);
    let mut off = st.json["size"].as_u64().unwrap_or(0) as usize;
    while off < data.len() {
        let r = put(off);
        if r.code != 200 {
            t::fatal(format!("chunk at {off}: {} {}", r.code, r.text()));
        }
        off += CHUNK;
    }
    let done = e.admin("POST", &format!("/uploads/{name}/complete?total={}", data.len()), Body::Raw(Vec::new()));
    if done.code != 200 || done.json["md5"] != md5_hex(&data) {
        t::fatal(format!("complete: {} {}", done.code, done.text()));
    }
    let index = e.get("/backups/", Some(("admin", &e.backups_pw)));
    let meta = e.get("/backups/metadata.json", Some(("admin", &e.backups_pw)));
    if !index.contains(&name) || !meta.contains("20200101") {
        t::error(format!("upload not listed on /backups:\n{}\n{}", index.text(), meta.text()));
    }
    let r =
        e.admin("POST", "/jobs", Body::Json(json!({"action": "restore", "params": {"file": name}, "confirm": "nope"})));
    if r.code != 400 {
        t::error(format!("restore without the right confirmation: {}", r.code));
    }
    e.must_job("restore", &[("file", &name), ("backup_first", "true")], &name);
    e.wait_running(current);
    let got = e.app_exec("cat /home/foundry/userdata/Data/worlds/uploaded/world.json", &[]).trim().to_string();
    if got != r#"{"id":"uploaded"}"# {
        t::error(format!("restored world: {got:?}"));
    }
    // backup_first kept the previous data; restoring it brings the original
    // world back.
    let backups = e.home.join("backups").join("FoundryVTT");
    let before = glob(&backups, "", ".before-restore.tar");
    if before.len() != 1 {
        t::fatal(format!("before-restore backups: {before:?}"));
    }
    let ov = e.admin("GET", "/overview", Body::None);
    if !ov.contains(&format!(r#""targets":["{current}"]"#)) {
        t::error(format!("overview lacks restore targets:\n{}", ov.text()));
    }
    let b = base(&before[0]);
    e.must_job("restore", &[("file", &b)], &b);
    e.wait_running(current);
    let got = e.app_exec(WORLD_SUM, &[]).trim().to_string();
    if got != world_md5 {
        t::error(format!("restoring the before-restore backup: {got:?}"));
    }

    // Settings, backup and delete from the web.
    e.must_job("config-set", &[("DOMAIN", "example.test")], "");
    if !e.ok(&["config"]).contains("DOMAIN=example.test") {
        t::error("config-set job did not update .env");
    }
    e.must_job("backup", &[], "");
    e.must_job("backup-delete", &[("file", &name)], &name);
    if backups.join(&name).exists() {
        t::error("backup-delete left the file");
    }

    // Restart from the web: nginx and the agent restart under the job.
    e.must_job("restart", &[], "");
    e.wait_running(current);
    let r = e.admin("GET", "/overview", Body::None);
    if r.code != 200 {
        t::error(format!("admin after restart: {}", r.code));
    }
    if std::env::var("VTTCTL_E2E_PLAYWRIGHT").is_ok_and(|v| !v.is_empty()) {
        browser(e);
    }
}

/// Drives the real /admin page in Chromium with Playwright (optional:
/// needs node and VTTCTL_E2E_PLAYWRIGHT).
fn browser(e: &Env) {
    let script = harness::repo_root().join("tests/e2e/testdata/admin_page.js");
    let mut cmd = Command::new("node");
    cmd.arg(script)
        .env("PLAYWRIGHT_DIR", std::env::var("VTTCTL_E2E_PLAYWRIGHT").unwrap_or_default())
        .env("SCREENS", std::env::var("VTTCTL_E2E_SCREENS").unwrap_or_default())
        .env("ADMIN_URL", e.url("/admin/"))
        .env("ADMIN_PW", &e.admin_pw)
        .env("BACKUPS_PW", &e.backups_pw)
        .env("WORK", &e.work);
    let r = exec::combined(exec::BROWSER_TIMEOUT, true, &mut cmd, None);
    t::log(format!("browser:\n{}", r.out));
    if let Some(err) = r.err {
        t::error(format!("browser test of the admin page failed: {err}"));
    }
}

fn login_security(e: &mut Env, current: &str) {
    // Security headers, and no version banners.
    let r = e.get("/backups/", Some(("admin", &e.backups_pw)));
    if r.code != 200
        || r.header("X-Frame-Options") != "DENY"
        || !r.header("Content-Security-Policy").contains("frame-ancestors 'none'")
        || r.header("X-Content-Type-Options") != "nosniff"
        || r.header("Server") != "nginx"
    {
        t::error(format!("/backups headers: {} {}", r.code, r.headers()));
    }
    let r = e.get("/", None);
    if !r.header("X-Powered-By").is_empty() || r.header("Server") != "nginx" {
        t::error(format!("/ headers: {}", r.headers()));
    }

    // A password generated from /admin is never in the job log and can be
    // read once.
    let (id, state, log) = e.job_id("backup-password", &[], "");
    if state != "done" {
        t::fatal(format!("backup-password: {state}\n{log}"));
    }
    let sec = e.admin("POST", &format!("/jobs/{id}/secret"), Body::None);
    let pw = sec.json["password"].as_str().unwrap_or("").to_string();
    if sec.code != 200 || pw.len() != 20 || log.contains(&pw) {
        t::fatal(format!("secret: {} {}\n{log}", sec.code, sec.text()));
    }
    let again = e.admin("POST", &format!("/jobs/{id}/secret"), Body::None);
    if again.code != 404 {
        t::error(format!("password shown twice: {}", again.code));
    }
    let r = e.get("/backups/", Some(("admin", &pw)));
    if r.code != 200 {
        t::error(format!("new /backups password: {}", r.code));
    }
    e.backups_pw = pw;

    // 5 failed logins lock the address out, even for the right password and
    // on the other login.
    for i in 1..=4 {
        let r = e.get("/admin/", Some(("admin", &format!("wrong-{i}"))));
        if r.code != 401 {
            t::fatal(format!("failed login {i}: {}", r.code));
        }
    }
    let r = e.get("/admin/", Some(("admin", "wrong-5")));
    if r.code != 429 || r.header("Retry-After") != "60" {
        t::fatal(format!("5th failed login: {} Retry-After={:?} {}", r.code, r.header("Retry-After"), r.text()));
    }
    let r = e.get("/admin/", Some(("admin", &e.admin_pw)));
    if r.code != 429 {
        t::error(format!("locked out, right password: {}", r.code));
    }
    let r = e.get("/backups/", Some(("admin", &e.backups_pw)));
    if r.code != 429 {
        t::error(format!("locked out, /backups: {}", r.code));
    }
    let auth = e.container("auth");
    let logs = e.docker(&["logs", &auth]).out;
    if !logs.contains("locked out for 1m0s") {
        t::error(format!("auth service did not log the lockout:\n{logs}"));
    }
    // The auth service is read-only and has no Docker socket.
    let out = e.must_docker(&[
        "inspect",
        "--format",
        "{{.HostConfig.ReadonlyRootfs}} {{len .HostConfig.CapDrop}} {{range .Mounts}}{{.Destination}} {{end}}",
        &auth,
    ]);
    if !out.starts_with("true 1") || out.contains("docker.sock") {
        t::error(format!("auth container: {out}"));
    }
    // A restart clears lockouts.
    e.ok(&["restart"]);
    e.wait_running(current);
    let r = e.get("/admin/", Some(("admin", &e.admin_pw)));
    if r.code != 200 {
        t::error(format!("after restart: {}", r.code));
    }
}

fn vttctl_upgrade(e: &Env, current: &str) {
    // The README way: run install.sh again. It replaces the binary and
    // applies it to the running install. nginx, the login service and the
    // /admin agent must run the new version; FoundryVTT must not restart.
    let ids = || {
        let mut m = std::collections::BTreeMap::new();
        for svc in ["app", "web", "auth", "agent"] {
            let id = e.service_id(svc, true);
            if id.is_empty() {
                t::fatal(format!("{svc} is not running"));
            }
            m.insert(svc, id);
        }
        m
    };
    let before = ids();
    let v = e.agent_version();
    if v != "e2e" {
        t::fatal(format!("agent version before: {v:?}"));
    }

    let mirror = e.work.join("mirror");
    let asset = harness::asset_name();
    harness::build_vttctl(&mirror.join(&asset), "e2e-upgraded");
    let b = std::fs::read(mirror.join(&asset)).unwrap_or_else(|err| t::fatal(err.to_string()));
    harness::write_checksums(&mirror, &asset, &b);
    let srv = http::serve_dir(&mirror);

    let mut cmd = Command::new("sh");
    cmd.arg(harness::repo_root().join("install.sh"));
    e.environ(&mut cmd);
    cmd.env("VTTCTL_DOWNLOAD_URL", &srv.url)
        .env("PREFIX", e.bin.parent().unwrap_or(Path::new("/")))
        .env("VTTCTL_HOME", &e.home)
        .env("VTTCTL_VERIFY", "skip");
    let r = exec::combined(exec::SCRIPT_TIMEOUT, true, &mut cmd, None);
    if let Some(err) = r.err {
        t::fatal(format!("install.sh: {err}\n{}", r.out));
    }
    let applying = format!("Applying the upgrade to {}", e.home.display());
    for want in ["Upgraded: vttctl e2e (", "-> vttctl e2e-upgraded (", &applying] {
        if !r.out.contains(want) {
            t::error(format!("install.sh output misses {want:?}:\n{}", r.out));
        }
    }

    let after = ids();
    if after["app"] != before["app"] {
        t::error("upgrading vttctl restarted FoundryVTT");
    }
    if after["web"] != before["web"] {
        t::error("nginx was recreated although its config did not change");
    }
    for svc in ["auth", "agent"] {
        if after[svc] == before[svc] {
            t::error(format!("{svc} still runs the old vttctl"));
        }
    }
    e.wait_running(current);
    let v = e.wait_agent_version("e2e-upgraded");
    if v != "e2e-upgraded" {
        t::error(format!("/admin runs vttctl {v:?}, want e2e-upgraded"));
    }
    let r = e.get("/backups/", Some(("admin", &e.backups_pw)));
    if r.code != 200 {
        t::error(format!("/backups after the upgrade: {}", r.code));
    }
    // Running it again changes nothing.
    e.ok(&["refresh"]);
    let again = ids();
    if again["auth"] != after["auth"] || again["agent"] != after["agent"] || again["app"] != after["app"] {
        t::error("a second refresh recreated containers");
    }
}
