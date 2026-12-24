use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use md5::Digest;
use serde_json::Value;

use super::*;
use crate::httpd::testing::{TestServer, start};

/// id, action, title, args
type Started = (String, String, String, Vec<String>);

#[derive(Default)]
struct FakeJobs {
    started: Mutex<Vec<Started>>,
    jobs: Mutex<Vec<JobInfo>>,
    logs: Mutex<HashMap<String, String>>,
}

impl JobRunner for Arc<FakeJobs> {
    fn start(&self, _: &Ctx, id: &str, action: &str, title: &str, args: &[String]) -> anyhow::Result<()> {
        self.started.lock().unwrap().push((id.into(), action.into(), title.into(), args.to_vec()));
        self.jobs.lock().unwrap().push(JobInfo {
            id: id.into(),
            action: action.into(),
            title: title.into(),
            state: "running".into(),
            exit_code: -1,
            created: docker::ZERO_TIME.into(),
            status: String::new(),
        });
        Ok(())
    }
    fn list(&self, _: &Ctx) -> anyhow::Result<Vec<JobInfo>> {
        Ok(self.jobs.lock().unwrap().clone())
    }
    fn logs(&self, _: &Ctx, id: &str) -> anyhow::Result<String> {
        Ok(self.logs.lock().unwrap().get(id).cloned().unwrap_or_default())
    }
    fn prune(&self, _: &Ctx) -> anyhow::Result<()> {
        Ok(())
    }
}

impl FakeJobs {
    fn finish_all(&self) {
        for j in self.jobs.lock().unwrap().iter_mut() {
            j.state = "done".into();
        }
    }
    fn last(&self) -> (String, String, String, Vec<String>) {
        self.started.lock().unwrap().last().cloned().unwrap()
    }
    fn count(&self) -> usize {
        self.started.lock().unwrap().len()
    }
}

struct Fixture {
    srv: Arc<Server>,
    ts: TestServer,
    jobs: Arc<FakeJobs>,
    root: PathBuf,
}

fn fixture_with(name: &str, tweak: impl FnOnce(&mut Server, &std::path::Path)) -> Fixture {
    let root = crate::testutil::tempdir(name);
    let jobs = Arc::new(FakeJobs::default());
    let mut s =
        Server::new(root.join("FoundryVTT"), root.join("uploads"), root.join("secrets"), Box::new(Arc::clone(&jobs)));
    s.version = "test".into();
    s.max_chunk = 1024;
    s.free = Some(Box::new(|_| Ok(1 << 40)));
    s.refresh = Some(Box::new(|| Ok(())));
    s.now = Box::new(|| "2026-12-20T15:00:00Z".parse().unwrap());
    s.overview = Some(Box::new(|_| Ok(json!({"ok": true}))));
    s.logf = Box::new(|_| {});
    std::fs::create_dir_all(&s.dir).unwrap();
    tweak(&mut s, &root);
    let srv = Arc::new(s);
    let ts = start(srv.handler());
    Fixture { srv, ts, jobs, root }
}

fn fixture(name: &str) -> Fixture {
    fixture_with(name, |_, _| {})
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder().http_status_as_error(false).build().new_agent()
}

impl Fixture {
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.ts.url)
    }

    /// A request with the CSRF header; returns the status and the JSON body.
    fn do_req(&self, method: &str, path: &str, body: &[u8]) -> (u16, Value) {
        self.raw(method, path, body, &[(CSRF_HEADER, "vttctl")])
    }

    fn raw(&self, method: &str, path: &str, body: &[u8], headers: &[(&str, &str)]) -> (u16, Value) {
        let req = ureq::http::Request::builder().method(method).uri(self.url(path));
        let req = headers.iter().fold(req, |r, (k, v)| r.header(*k, *v));
        let resp = agent().run(req.body(body.to_vec()).unwrap()).unwrap();
        let code = resp.status().as_u16();
        let text = resp.into_body().read_to_string().unwrap_or_default();
        (code, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    fn get(&self, path: &str) -> ureq::http::Response<ureq::Body> {
        agent().get(self.url(path)).call().unwrap()
    }
}

fn user_data_tar(size: usize) -> Vec<u8> {
    let mut w = backup::tar::Writer::new(Vec::new());
    for (name, dir) in [("source/", true), ("source/Data/", true)] {
        assert!(dir);
        let h = backup::tar::Header {
            name: name.into(),
            typeflag: backup::tar::TYPE_DIR,
            mode: 0o755,
            ..Default::default()
        };
        w.write_header(&h).unwrap();
    }
    let h = backup::tar::Header {
        name: "source/Data/blob".into(),
        typeflag: backup::tar::TYPE_REG,
        mode: 0o644,
        size: size as u64,
        ..Default::default()
    };
    w.write_header(&h).unwrap();
    w.write_all(&vec![b'x'; size]).unwrap();
    w.finish().unwrap()
}

#[test]
fn chunked_upload_resumes_and_verifies() {
    let f = fixture("agent-upload");
    let data = user_data_tar(5000);
    let total = data.len();
    let name = "my_world.tar";
    let put = |off: usize, end: usize| {
        f.do_req("PUT", &format!("/admin/api/uploads/{name}?offset={off}&total={total}"), &data[off..end])
    };
    let (code, out) = put(0, 1024);
    assert!(code == 200 && out["size"] == 1024, "first chunk: {code} {out}");
    // A retried or out-of-order chunk is rejected with the current size.
    let (code, out) = put(0, 1024);
    assert!(code == 409 && out["size"] == 1024, "stale chunk: {code} {out}");
    // The browser asks where to resume.
    let (code, out) = f.do_req("GET", &format!("/admin/api/uploads/{name}"), b"");
    assert!(code == 200 && out["size"] == 1024, "status: {code} {out}");
    // Completing early fails.
    let complete = format!("/admin/api/uploads/{name}/complete?total={total}");
    assert_eq!(f.do_req("POST", &complete, b"").0, 409);
    let mut off = 1024;
    while off < total {
        let (code, out) = put(off, (off + 1024).min(total));
        assert_eq!(code, 200, "chunk at {off}: {out}");
        off += 1024;
    }
    let (code, out) = f.do_req("POST", &complete, b"");
    assert_eq!(code, 200, "complete: {out}");
    let sum = crate::encoding::hex(&md5::Md5::digest(&data));
    assert_eq!(out["md5"], sum);
    assert_eq!(std::fs::read(f.srv.dir.join(name)).unwrap(), data);
    assert_eq!(std::fs::read_to_string(f.srv.dir.join(format!("{name}.md5"))).unwrap(), format!("{sum}  {name}\n"));
    assert_eq!(std::fs::read_dir(&f.srv.uploads).unwrap().count(), 0, "uploads dir not cleaned");
    // The same name cannot be uploaded again.
    assert_eq!(put(0, 10).0, 409);
}

#[test]
fn upload_resumes_after_an_agent_restart() {
    let f = fixture("agent-upload-restart");
    let data = user_data_tar(3000);
    let total = data.len();
    f.do_req("PUT", &format!("/admin/api/uploads/r.tar?offset=0&total={total}"), &data[..1024]);
    lock(&f.srv.upload).clear(); // as if the agent restarted
    let mut off = 1024;
    while off < total {
        let end = (off + 1024).min(total);
        let (code, out) =
            f.do_req("PUT", &format!("/admin/api/uploads/r.tar?offset={off}&total={total}"), &data[off..end]);
        assert_eq!(code, 200, "{out}");
        off = end;
    }
    let (code, out) = f.do_req("POST", &format!("/admin/api/uploads/r.tar/complete?total={total}"), b"");
    assert_eq!(code, 200, "{out}");
    assert_eq!(out["md5"], crate::encoding::hex(&md5::Md5::digest(&data)));
}

#[test]
fn upload_rejects_bad_input() {
    let f = fixture("agent-upload-bad");
    for name in ["..tar", "a.zip", ".hidden.tar", "a%2Fb.tar", "x.tar.partial"] {
        let (code, _) = f.do_req("PUT", &format!("/admin/api/uploads/{name}?offset=0&total=10"), b"x");
        assert!(code == 400 || code == 404, "name {name:?} accepted: {code}");
    }
    // Chunk larger than the limit.
    assert_eq!(f.do_req("PUT", "/admin/api/uploads/a.tar?offset=0&total=5000", &[0; 2000]).0, 413);
    // More data than announced is not kept.
    assert_eq!(f.do_req("PUT", "/admin/api/uploads/b.tar?offset=0&total=10", &[0; 20]).0, 400);
    assert_eq!(file_size_of(&f.srv.partial_path("b.tar")), 0, "overlong chunk left bytes");
    // A file that is not a FoundryVTT archive is discarded on completion.
    let junk = b"definitely not a tar archive, just text";
    let (code, _) = f.do_req("PUT", &format!("/admin/api/uploads/junk.tar?offset=0&total={}", junk.len()), junk);
    assert_eq!(code, 200);
    let (code, _) = f.do_req("POST", &format!("/admin/api/uploads/junk.tar/complete?total={}", junk.len()), b"");
    assert_eq!(code, 422);
    assert!(!f.srv.partial_path("junk.tar").exists() && !f.srv.dir.join("junk.tar").exists(), "junk upload kept");

    // Not enough disk space.
    let f = fixture_with("agent-upload-full", |s, _| s.free = Some(Box::new(|_| Ok(100))));
    let (code, out) = f.do_req("PUT", "/admin/api/uploads/c.tar?offset=0&total=1000", &[0; 10]);
    assert_eq!(code, 507, "{out}");
}

fn file_size_of(p: &std::path::Path) -> u64 {
    std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}

#[test]
fn upload_abort() {
    let f = fixture("agent-abort");
    f.do_req("PUT", "/admin/api/uploads/a.tar?offset=0&total=100", b"12345");
    assert_eq!(f.do_req("DELETE", "/admin/api/uploads/a.tar", b"").0, 200);
    assert!(!f.srv.partial_path("a.tar").exists() && !f.srv.state_path("a.tar").exists());
}

#[test]
fn state_changes_need_the_csrf_header() {
    let f = fixture("agent-csrf");
    for m in ["PUT", "POST", "DELETE"] {
        assert_eq!(f.raw(m, "/admin/api/uploads/a.tar?offset=0&total=1", b"x", &[]).0, 403, "{m} without header");
    }
    let (code, _) =
        f.raw("POST", "/admin/api/jobs", b"{}", &[(CSRF_HEADER, "vttctl"), ("Sec-Fetch-Site", "cross-site")]);
    assert_eq!(code, 403, "cross-site request");
    assert_eq!(f.get("/admin/api/actions").status(), 200);
}

fn start_job(f: &Fixture, action: &str, params: Value, confirm: &str) -> (u16, Value) {
    let body = json!({"action": action, "params": params, "confirm": confirm});
    f.do_req("POST", "/admin/api/jobs", body.to_string().as_bytes())
}

#[test]
fn jobs_build_cli_arguments() {
    let f = fixture("agent-args");
    let b = "foundry_userdata_13.351-20261220.tar";
    std::fs::write(f.srv.dir.join(b), user_data_tar(10)).unwrap();
    let cases: Vec<(&str, Value, &str, Vec<&str>)> = vec![
        ("info", Value::Null, "", vec!["info"]),
        ("logs", json!({"tail": "50"}), "", vec!["logs", "--tail", "50"]),
        ("build", json!({"version": "13.351", "force": "true"}), "", vec!["build", "13.351", "--force"]),
        ("upgrade", json!({"version": "13.351"}), "", vec!["upgrade", "13.351"]),
        ("backup", json!({"stop": "true"}), "", vec!["backup", "--stop"]),
        ("restore", json!({"file": b}), b, vec!["restore", b]),
        (
            "restore",
            json!({"file": b, "to": "13.351", "backup_first": "true"}),
            b,
            vec!["restore", b, "--to=13.351", "--backup-first"],
        ),
        ("cleanup", json!({"version": "11.315"}), "11.315", vec!["cleanup", "11.315"]),
        ("clean-all", Value::Null, "clean-all", vec!["clean", "--all"]),
        (
            "config-set",
            json!({"HOSTNAME": "vtt", "DOMAIN": "example.com"}),
            "",
            vec!["config", "set", "DOMAIN=example.com", "HOSTNAME=vtt"],
        ),
        ("restore", json!({"file": b, "merge": "true", "force": "true"}), b, vec!["restore", b, "--merge", "--force"]),
        ("upgrade", json!({"version": "14.360", "force": "true"}), "", vec!["upgrade", "14.360", "--force"]),
        ("backup-inspect", json!({"file": b}), "", vec!["backup", "inspect", b]),
        ("traefik", Value::Null, "", vec!["traefik"]),
        (
            "traefik-setup",
            json!({"mode": "managed", "hostname": "vtt", "domain": "example.com", "email": "gm@example.com", "no_restart": "true"}),
            "traefik-setup",
            vec![
                "traefik",
                "setup",
                "--mode=managed",
                "--hostname=vtt",
                "--domain=example.com",
                "--email=gm@example.com",
                "--no-restart",
            ],
        ),
        (
            "traefik-setup",
            json!({"mode": "external", "network": "proxy", "entrypoint": "websecure", "certresolver": "none", "https": "true"}),
            "traefik-setup",
            vec![
                "traefik",
                "setup",
                "--mode=external",
                "--network=proxy",
                "--entrypoint=websecure",
                "--certresolver=none",
                "--https",
            ],
        ),
        (
            "dev-import",
            json!({"worlds": "a, b", "pause": "true"}),
            "dev-import",
            vec!["dev", "import", "--world=a", "--world=b", "--pause"],
        ),
        ("troubleshoot", json!({"screenshot": "true"}), "", vec!["troubleshoot", "--screenshot"]),
        ("dev-version", Value::Null, "", vec!["dev", "version", "--reset"]),
    ];
    for (action, params, confirm, want) in cases {
        f.jobs.finish_all();
        let (code, out) = start_job(&f, action, params, confirm);
        assert_eq!(code, 202, "{action}: {out}");
        let (id, _, _, args) = f.jobs.last();
        assert_eq!(args, want, "{action}");
        assert!(JOB_ID_RE.is_match(&id), "{action}: job id {id}");
        assert!(id.starts_with("20261220-150000-"), "{id}");
    }
}

#[test]
fn job_validation() {
    let f = fixture("agent-validate");
    std::fs::write(f.srv.dir.join("ok.tar"), user_data_tar(10)).unwrap();
    for (action, params, confirm) in [
        ("rm-rf", Value::Null, ""),
        ("build", json!({"version": "13.351; rm -rf /"}), ""),
        ("build", json!({"version": "13.351", "extra": "--privileged"}), ""),
        ("build", Value::Null, ""),
        ("restore", json!({"file": "missing.tar"}), "missing.tar"),
        ("restore", json!({"file": "ok.tar", "to": "13.351; rm -rf /"}), "ok.tar"),
        ("restore", json!({"file": "../etc/passwd.tar"}), "../etc/passwd.tar"),
        ("clean-all", Value::Null, "yes"),
        ("cleanup", json!({"version": "11.315"}), ""),
        ("download", json!({"url": "http://insecure"}), ""),
        ("config-set", json!({"NOPE": "1"}), ""),
        ("config-set", json!({"NGINX_PROD_PORT": "abc"}), ""),
        ("config-set", json!({"DOMAIN": "a\nDEFAULT_VER=1.0"}), ""),
        ("term-attach", Value::Null, ""),
    ] {
        let (code, out) = start_job(&f, action, params.clone(), confirm);
        assert_eq!(code, 400, "{action} {params} accepted: {out}");
    }
    assert_eq!(f.jobs.count(), 0, "invalid requests started jobs");
}

#[test]
fn one_mutating_job_at_a_time() {
    let f = fixture("agent-one");
    assert_eq!(start_job(&f, "build", json!({"version": "13.351"}), "").0, 202);
    assert_eq!(start_job(&f, "start", Value::Null, "").0, 409);
    assert_eq!(start_job(&f, "info", Value::Null, "").0, 202, "read-only job while busy");
    f.jobs.finish_all();
    assert_eq!(start_job(&f, "start", Value::Null, "").0, 202);
}

#[test]
fn download_url_goes_to_a_secret_file() {
    let f = fixture("agent-url");
    let url = "https://r2.foundryvtt.com/releases/13.351/FoundryVTT-Node-13.351.zip?verify=SECRET";
    let (code, out) = start_job(&f, "download", json!({"url": url}), "");
    assert_eq!(code, 202, "{out}");
    let (_, _, title, args) = f.jobs.last();
    assert!(!format!("{args:?}{title}").contains("SECRET"), "token leaked");
    assert_eq!(args.len(), 3);
    assert_eq!(args[1], "--url-file");
    assert_eq!(std::fs::read_to_string(&args[2]).unwrap().trim(), url);
    assert_eq!(std::fs::metadata(&args[2]).unwrap().permissions().mode() & 0o777, 0o600);
}

#[test]
fn generated_password_is_shown_once() {
    let f = fixture("agent-secret");
    let (code, out) = start_job(&f, "backup-password", Value::Null, "");
    assert_eq!(code, 202, "{out}");
    let (id, _, _, args) = f.jobs.last();
    let file = f.srv.secrets.join(format!("{id}.password"));
    assert_eq!(args, ["backup", "password", "--generate", "--output-file", &file.display().to_string()]);
    assert_eq!(std::fs::metadata(&f.srv.secrets).unwrap().permissions().mode() & 0o777, 0o700);
    // The job (here: the test) writes the file; the page reads it once.
    std::fs::write(&file, "s3cret-pass\n").unwrap();
    let path = format!("/admin/api/jobs/{id}/secret");
    assert_eq!(f.raw("POST", &path, b"", &[]).0, 403);
    let (code, out) = f.do_req("POST", &path, b"");
    assert!(code == 200 && out["password"] == "s3cret-pass", "{code} {out}");
    assert_eq!(f.do_req("POST", &path, b"").0, 404);
    let (code, _) = f.do_req("POST", "/admin/api/jobs/..%2Fx/secret", b"");
    assert!(code == 400 || code == 404, "bad id: {code}");
}

#[test]
fn job_detail_and_listing() {
    let f = fixture("agent-detail");
    let (_, out) = start_job(&f, "info", Value::Null, "");
    let id = out["job"]["id"].as_str().unwrap().to_string();
    assert_eq!(out["job"]["created"], "2026-12-20T15:00:00Z");
    f.jobs.logs.lock().unwrap().insert(id.clone(), "[INFO] * running".into());
    let (code, detail) = f.do_req("GET", &format!("/admin/api/jobs/{id}"), b"");
    assert!(code == 200 && detail["log"] == "[INFO] * running", "{code} {detail}");
    assert_ne!(f.do_req("GET", "/admin/api/jobs/../../etc", b"").0, 200);
    assert_eq!(f.do_req("GET", "/admin/api/jobs/20990101-000000-abcdef", b"").0, 404);
    let (code, list) = f.do_req("GET", "/admin/api/jobs", b"");
    assert!(code == 200 && list["jobs"].as_array().unwrap().len() == 1, "{list}");
}

#[test]
fn page_and_catalog() {
    let f = fixture("agent-page");
    let resp = f.get("/admin/");
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers().get("X-Frame-Options").unwrap(), "DENY");
    assert_eq!(resp.headers().get("Cache-Control").unwrap(), "no-store");
    assert!(resp.into_body().read_to_string().unwrap().contains("VTTctl admin"));
    let (_, out) = f.do_req("GET", "/admin/api/actions", b"");
    let ids: Vec<&str> = out["actions"].as_array().unwrap().iter().map(|a| a["id"].as_str().unwrap()).collect();
    for want in [
        "start",
        "stop",
        "restart",
        "reload",
        "download",
        "build",
        "upgrade",
        "default",
        "cleanup",
        "backup",
        "restore",
        "backup-delete",
        "config-set",
        "logs",
        "info",
        "status",
        "restoredev",
        "dev-import",
        "dev-promote",
        "troubleshoot",
        "self-update",
        "system-reboot",
        "service-install",
        "cloudflare-set",
        "term-attach",
    ] {
        assert!(ids.contains(&want), "catalog misses {want}");
    }
    assert_eq!(out["maxChunk"], 1024);
    let first = &out["actions"][0];
    assert_eq!(first["readOnly"], true);
    assert!(first.get("argv").is_none() && first.get("devOnly").is_none());
    let (code, o) = f.do_req("GET", "/admin/api/overview", b"");
    assert!(code == 200 && o["ok"] == true);
    assert_eq!(f.do_req("GET", "/admin/nope", b"").0, 404);
    assert_eq!(f.do_req("DELETE", "/admin/api/actions", b"").0, 405);
}

#[test]
fn chosen_password_never_in_argv() {
    let f = fixture("agent-pw");
    let pw = "correct horse battery staple";
    for (action, cmd) in [("admin-password", "admin"), ("backup-password-set", "backup")] {
        f.jobs.finish_all();
        let (code, out) = start_job(&f, action, json!({"password": pw}), "");
        assert_eq!(code, 202, "{action}: {out}");
        let (id, _, title, args) = f.jobs.last();
        let file = f.srv.secrets.join(format!("{id}.newpassword"));
        assert_eq!(args, [cmd, "password", "--password-file", &file.display().to_string()]);
        assert!(!format!("{args:?}{title}").contains("horse"));
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), format!("{pw}\n"));
    }
    for bad in ["short".to_string(), "x".repeat(129), "fifteen chars!!\nx".into()] {
        f.jobs.finish_all();
        assert_eq!(start_job(&f, "admin-password", json!({"password": bad}), "").0, 400, "accepted {bad:?}");
    }
}

#[test]
fn preview() {
    let f = fixture("agent-preview");
    let body =
        json!({"action": "download", "params": {"url": "https://r.example/FoundryVTT-13.351.zip?verify=secret-token"}});
    let (code, out) = f.do_req("POST", "/admin/api/preview", body.to_string().as_bytes());
    assert!(code == 200 && out["command"] == "vttctl -y download --url-file <private url file>", "{code} {out}");
    assert!(!out.to_string().contains("secret-token"));
    assert!(std::fs::read_dir(&f.srv.secrets).is_err() && f.jobs.count() == 0);
    let (code, out) = f.do_req("POST", "/admin/api/preview", json!({"action": "clean-all"}).to_string().as_bytes());
    assert!(code == 200 && out["confirm"] == "clean-all" && out["danger"] == true && out["warning"] != "", "{out}");
    let body = json!({"action": "traefik-setup", "params": {"mode": "managed", "hostname": "vtt --mode=off"}});
    assert_eq!(f.do_req("POST", "/admin/api/preview", body.to_string().as_bytes()).0, 400);
    let body = json!({"action": "traefik-setup", "params": {"mode": "everything"}});
    assert_eq!(f.do_req("POST", "/admin/api/preview", body.to_string().as_bytes()).0, 400);
    assert_eq!(f.raw("POST", "/admin/api/preview", b"{}", &[]).0, 403);
}

#[test]
fn action_check_kinds() {
    let dir = crate::testutil::tempdir("agent-kinds");
    std::fs::write(dir.join("foundry_userdata_13.351-20260101.tar"), "").unwrap();
    use actions::*;
    let cases: &[(&str, &str, &str, &str, &[&'static str])] = &[
        (KIND_VERSION, " 13.351 ", "13.351", "", &[]),
        (KIND_VERSION, "13", "", "must look like 13.351", &[]),
        (KIND_NAME, "my-world_1", "my-world_1", "", &[]),
        (KIND_NAME, "../x", "", "may only contain", &[]),
        (KIND_TAG, "v1.4.0", "v1.4.0", "", &[]),
        (KIND_TAG, "latest", "", "must look like v1.4.0", &[]),
        (KIND_EMAIL, "a@b.example", "a@b.example", "", &[]),
        (KIND_EMAIL, "a@b", "", "not an email", &[]),
        (KIND_INT, "100000", "100000", "", &[]),
        (KIND_INT, "0", "", "between 1 and 100000", &[]),
        (KIND_INT, "x", "", "between 1 and 100000", &[]),
        (KIND_PORT, "65535", "65535", "", &[]),
        (KIND_PORT, "65536", "", "between 1 and 65535", &[]),
        (KIND_BOOL, "true", "true", "", &[]),
        (KIND_BOOL, "yes", "", "true or false", &[]),
        (KIND_CHOICE, "b", "b", "", &["a", "b"]),
        (KIND_CHOICE, "c", "", "one of a, b", &["a", "b"]),
        (KIND_URL, "https://example.com/x?y=1", "https://example.com/x?y=1", "", &[]),
        (KIND_URL, "http://example.com/x", "", "https:// timed URL", &[]),
        (KIND_BACKUP, "foundry_userdata_13.351-20260101.tar", "foundry_userdata_13.351-20260101.tar", "", &[]),
        (KIND_BACKUP, "foundry_userdata_13.351-20260102.tar", "", "not found", &[]),
        (KIND_BACKUP, "../etc/passwd", "", "", &[]),
        (KIND_CIDRS, "10.0.0.0/8\n192.0.2.1/32", "10.0.0.0/8 192.0.2.1/32", "", &[]),
        (KIND_CIDRS, "nope", "", "P", &[]),
        (KIND_WORLDS, "a-world, b\nc", "a-world b c", "", &[]),
        (KIND_WORLDS, "a/b", "", "not a world ID", &[]),
        (KIND_PASSWORD, "  spaced pass  ", "  spaced pass  ", "", &[]),
        (KIND_PASSWORD, "short", "", "characters", &[]),
        (KIND_PASSWORD, "line one\nline two", "", "one line", &[]),
    ];
    for &(kind, input, want, err, options) in cases {
        let a = Action {
            id: "x",
            params: vec![Param { name: "p", label: "P", kind, options: options.to_vec(), ..Param::default() }],
            ..Action::default()
        };
        let mut p = Params::from([("p".to_string(), input.to_string())]);
        let res = a.check(&mut p, &dir);
        if want.is_empty() {
            let e = format!("{:#}", res.expect_err(&format!("{kind} {input:?} accepted")));
            assert!(e.contains(err), "{kind} {input:?}: {e}");
        } else {
            assert!(res.is_ok(), "{kind} {input:?}: {res:?}");
            assert_eq!(p["p"], want, "{kind} {input:?}");
        }
    }
}

#[test]
fn action_check_presence() {
    use actions::*;
    let a = Action {
        id: "x",
        params: vec![
            Param { name: "v", label: "Version", kind: KIND_VERSION, required: true, ..Param::default() },
            Param { name: "o", label: "Optional", kind: KIND_PASSWORD, ..Param::default() },
        ],
        ..Action::default()
    };
    let dir = std::path::Path::new("");
    let mut p = Params::from([("v".into(), "13.351".into()), ("zz".into(), "1".into())]);
    assert!(format!("{:#}", a.check(&mut p, dir).unwrap_err()).contains("unexpected parameter \"zz\""));
    let mut p = Params::from([("v".into(), "  ".into())]);
    assert!(format!("{:#}", a.check(&mut p, dir).unwrap_err()).contains("Version is required"));
    let mut p = Params::from([("v".into(), "13.351".into()), ("o".into(), "   ".into())]);
    a.check(&mut p, dir).unwrap();
    assert_eq!(p["o"], "");
}

#[test]
fn vendored_files_match_their_checksums() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web/vendor");
    let readme = std::fs::read_to_string(dir.join("README.md")).unwrap();
    let re = Regex::new(r"(?m)^([0-9a-f]{64})  (\S+)$").unwrap();
    let listed: HashMap<String, String> =
        re.captures_iter(&readme).map(|c| (c[2].to_string(), c[1].to_string())).collect();
    for e in std::fs::read_dir(&dir).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name == "README.md" || name.starts_with("LICENSE.") {
            continue;
        }
        use sha2::Digest;
        let sum = crate::encoding::hex(&sha2::Sha256::digest(std::fs::read(e.path()).unwrap()));
        assert_eq!(listed.get(&name), Some(&sum), "{name}: sha256 {sum}");
        assert!(VENDOR_TYPES.iter().any(|(n, _)| *n == name), "{name} is vendored but not served");
        // The embedded copy is the file on disk.
        assert_eq!(
            crate::assets::web(&format!("vendor/{name}")).map(|b| b.len()),
            Some(e.metadata().unwrap().len() as usize)
        );
    }
}

#[test]
fn vendor_and_reports() {
    let f = fixture_with("agent-vendor", |s, root| {
        let r = root.join("reports");
        std::fs::create_dir_all(&r).unwrap();
        s.reports = Some(r);
    });
    for name in [
        "signika-latin-400-normal.woff2",
        "amiri-latin-700-normal.woff2",
        "cinzel-latin-700-normal.woff2",
        "fa-solid-900.woff2",
    ] {
        let r = f.get(&format!("/admin/vendor/{name}"));
        assert_eq!(r.status(), 200);
        assert_eq!(r.headers().get("Content-Type").unwrap(), "font/woff2");
        assert_eq!(r.headers().get("Cache-Control").unwrap(), "private, max-age=86400");
    }
    let r = f.get("/admin/vendor/xterm.js");
    assert!(
        r.status() == 200 && r.headers().get("Content-Type").unwrap().to_str().unwrap().starts_with("text/javascript")
    );
    assert_eq!(f.get("/admin/vendor/..%2fadmin.html").status(), 404);
    assert_eq!(f.do_req("GET", "/admin/api/troubleshoot", b"").0, 404);
    std::fs::write(f.root.join("reports/report.json"), r#"{"ok":true}"#).unwrap();
    let (code, out) = f.do_req("GET", "/admin/api/troubleshoot", b"");
    assert!(code == 200 && out["ok"] == true);
    assert_eq!(f.do_req("GET", "/admin/api/troubleshoot/screenshot", b"").0, 404);
}

fn logs_fixture() -> (Fixture, Arc<Mutex<String>>) {
    struct FakeLogs(Arc<Mutex<String>>);
    impl ContainerLogger for FakeLogs {
        fn containers(&self, _: &Ctx) -> anyhow::Result<Vec<docker::LogContainer>> {
            let c = |p: &str, s: &str, id: &str, st: &str| docker::LogContainer {
                project: p.into(),
                service: s.into(),
                id: id.into(),
                state: st.into(),
                status: String::new(),
            };
            Ok(vec![c("foundryvtt_prod", "app", "abc", "running"), c("foundryvtt_dev", "web", "def", "exited")])
        }
        fn logs(&self, _: &Ctx, id: &str, tail: usize) -> anyhow::Result<String> {
            *self.0.lock().unwrap() = format!("{id}/{tail}");
            Ok("c1\nc2 ERROR boom\nc3\n".into())
        }
    }
    let asked = Arc::new(Mutex::new(String::new()));
    let a2 = Arc::clone(&asked);
    let f = fixture_with("agent-logs", move |s, root| {
        let dir = root.join("logs");
        std::fs::create_dir_all(dir.join("jobs")).unwrap();
        std::fs::write(dir.join("vttctl.log"), "[t] [INFO] [start] * one\n[t] [ERROR] [start] * two\n").unwrap();
        std::fs::write(dir.join("vttctl.log.1"), "old\n").unwrap();
        std::fs::write(dir.join("jobs/20261220-150000-aaaaaa.log"), "# job\nbuilt\n").unwrap();
        std::fs::write(dir.join("jobs/evil.log"), "x").unwrap();
        s.log_dir = Some(dir);
        s.container_logs = Some(Box::new(FakeLogs(a2)));
    });
    (f, asked)
}

#[test]
fn log_sources() {
    let (f, _) = logs_fixture();
    let (code, out) = f.do_req("GET", "/admin/api/logs", b"");
    assert_eq!(code, 200);
    let ids: Vec<&str> = out["sources"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap()).collect();
    assert_eq!(
        ids.join(" "),
        "vttctl vttctl.1 container:foundryvtt_prod:app container:foundryvtt_dev:web job:20261220-150000-aaaaaa"
    );
}

#[test]
fn read_log() {
    let (f, asked) = logs_fixture();
    let (code, out) = f.do_req("GET", "/admin/api/log?source=vttctl&tail=1", b"");
    assert!(code == 200 && out["text"] == "[t] [ERROR] [start] * two\n" && out["truncated"] == true, "{out}");
    let (_, out) = f.do_req("GET", "/admin/api/log?source=vttctl&level=ERROR", b"");
    assert_eq!(out["text"], "[t] [ERROR] [start] * two\n");
    let (code, out) = f.do_req("GET", "/admin/api/log?source=container:foundryvtt_prod:app&tail=50&q=boom", b"");
    assert!(code == 200 && out["text"] == "c2 ERROR boom\n", "{out}");
    assert_eq!(*asked.lock().unwrap(), "abc/50");
    let (_, out) = f.do_req("GET", "/admin/api/log?source=job:20261220-150000-aaaaaa", b"");
    assert!(out["text"].as_str().unwrap().contains("built"));
    for bad in
        ["", "../../etc/passwd", "job:evil", "job:../vttctl", "container:other:app", "vttctl.2", "file:/etc/passwd"]
    {
        let (code, _) = f.do_req("GET", &format!("/admin/api/log?source={bad}"), b"");
        assert!(code == 404 || code == 400, "source {bad:?}: {code}");
    }
    assert_eq!(f.do_req("GET", "/admin/api/log?source=vttctl&tail=abc", b"").0, 400);

    let r = f.get("/admin/api/log?source=vttctl&download=1");
    assert_eq!(r.status(), 200);
    assert!(
        r.headers()
            .get("Content-Disposition")
            .unwrap()
            .to_str()
            .unwrap()
            .contains("attachment; filename=\"vttctl.log\"")
    );
    assert!(r.headers().get("Content-Type").unwrap().to_str().unwrap().starts_with("text/plain"));
    assert_eq!(r.into_body().read_to_string().unwrap(), "[t] [INFO] [start] * one\n[t] [ERROR] [start] * two\n");
}

#[test]
fn tail_lines_and_filters() {
    let dir = crate::testutil::tempdir("agent-tail");
    let path = dir.join("x.log");
    let text: String = (1..=5000).map(|i| format!("line {i:04} {}\n", "x".repeat(40))).collect();
    std::fs::write(&path, text).unwrap();
    let (got, truncated) = logs::tail_lines(&path, 3).unwrap();
    assert!(got.len() == 3 && got[0].starts_with("line 4998") && got[2].starts_with("line 5000") && truncated);
    let (all, truncated) = logs::tail_lines(&path, 10000).unwrap();
    assert!(all.len() == 5000 && !truncated);
    std::fs::write(&path, "a\nb").unwrap();
    assert_eq!(logs::tail_lines(&path, 5).unwrap().0, ["a", "b"]);
    std::fs::write(&path, "").unwrap();
    assert!(logs::tail_lines(&path, 5).unwrap().0.is_empty());

    // A file without new lines is not read whole.
    std::fs::write(&path, format!("{}\nlast\n", "x".repeat(logs::MAX_TAIL_BYTES * 2))).unwrap();
    let (lines, truncated) = logs::tail_lines(&path, 10).unwrap();
    assert!(truncated);
    assert!(lines.iter().map(String::len).sum::<usize>() <= logs::MAX_TAIL_BYTES);
    assert_eq!(lines.last().unwrap(), "last");

    let lines: Vec<String> = [
        "[2026-12-21 10:00:00] [INFO] [backup] * Backup done",
        "[2026-12-21 10:00:01] [ERROR] [restore] * Restore FAILED",
        "[2026-12-21 10:00:02] [WARN] [restore] * slow disk",
        "plain container line with error inside",
    ]
    .map(String::from)
    .to_vec();
    assert_eq!(logs::filter_lines(lines.clone(), "restore", "").len(), 2);
    assert_eq!(logs::filter_lines(lines.clone(), "failed", "").len(), 1);
    let warn = logs::filter_lines(lines.clone(), "", "WARN");
    assert!(warn.len() == 2 && warn[0].contains("ERROR"));
    assert_eq!(logs::filter_lines(lines, "", "ERROR").len(), 1);

    assert_eq!(logs::log_file_name("container:foundryvtt_prod:app"), "container_foundryvtt_prod_app.log");
    assert_eq!(logs::log_file_name("container:p:a\"b\r\nX: y"), "container_p_a_b__X__y.log");
}

#[derive(Default)]
struct FakeTerms {
    created: Mutex<HashMap<String, Vec<String>>>,
    sides: Mutex<HashMap<String, UnixStream>>, // the container's side
    resized: Mutex<String>,
    removed: Mutex<Vec<String>>,
}

impl TerminalBackend for Arc<FakeTerms> {
    fn create(&self, _: &Ctx, id: &str, _: &str, args: &[String]) -> anyhow::Result<()> {
        self.created.lock().unwrap().insert(id.into(), args.to_vec());
        Ok(())
    }
    fn attach(&self, _: &Ctx, id: &str) -> anyhow::Result<TermConn> {
        let (a, b) = UnixStream::pair()?;
        self.sides.lock().unwrap().insert(id.into(), b);
        let (r, w, c) = (a.try_clone()?, a.try_clone()?, a);
        Ok(TermConn {
            reader: Box::new(r),
            writer: Box::new(w),
            close: Box::new(move || {
                let _ = c.shutdown(std::net::Shutdown::Both);
            }),
        })
    }
    fn start(&self, _: &Ctx, id: &str) -> anyhow::Result<()> {
        let c = self.sides.lock().unwrap().remove(id).unwrap();
        // The "container" prints a prompt, then echoes one line.
        std::thread::spawn(move || {
            let mut w = c.try_clone().unwrap();
            let _ = w.write_all(b"hello$ ");
            let mut line = String::new();
            let _ = BufReader::new(c).read_line(&mut line);
            let _ = w.write_all(format!("echo:{line}").as_bytes());
        });
        Ok(())
    }
    fn resize(&self, _: &Ctx, _: &str, cols: u16, rows: u16) -> anyhow::Result<()> {
        *self.resized.lock().unwrap() = format!("{cols}x{rows}");
        Ok(())
    }
    fn remove(&self, _: &Ctx, id: &str) -> anyhow::Result<()> {
        self.removed.lock().unwrap().push(id.into());
        Ok(())
    }
    fn remove_all(&self, _: &Ctx) -> anyhow::Result<()> {
        Ok(())
    }
}

#[test]
fn terminal() {
    let ft = Arc::new(FakeTerms::default());
    let ft2 = Arc::clone(&ft);
    let f = fixture_with("agent-term", move |s, _| s.terminals = Some(Box::new(ft2)));

    assert_eq!(f.do_req("POST", "/admin/api/terminals", br#"{"action":"restart"}"#).0, 400);
    assert_eq!(f.do_req("POST", "/admin/api/jobs", br#"{"action":"term-attach"}"#).0, 400);
    let (code, out) = f.do_req("POST", "/admin/api/terminals", br#"{"action":"term-attach"}"#);
    assert_eq!(code, 201, "{out}");
    let id = out["terminal"]["id"].as_str().unwrap().to_string();
    assert_eq!(ft.created.lock().unwrap()[&id], ["attach"]);

    let resp = f.get(&format!("/admin/api/terminals/{id}/stream"));
    assert_eq!(resp.headers().get("Content-Type").unwrap(), "text/event-stream");
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let mut body = BufReader::new(resp.into_body().into_reader());
    std::thread::spawn(move || {
        let mut line = String::new();
        while body.read_line(&mut line).is_ok_and(|n| n > 0) {
            if let Some(d) = line.trim_end().strip_prefix("data: ") {
                let _ = tx.send(String::from_utf8(crate::encoding::base64_decode(d).unwrap_or_default()).unwrap());
            }
            line.clear();
        }
    });
    let wait_for = |want: &str| {
        let mut got = String::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !got.contains(want) {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match rx.recv_timeout(left) {
                Ok(e) => got += &e,
                Err(_) => panic!("no {want:?} in {got:?}"),
            }
        }
    };
    wait_for("hello$ ");

    let input = format!("/admin/api/terminals/{id}/input");
    assert_eq!(f.raw("POST", &input, b"ls\n", &[]).0, 403);
    assert_eq!(f.do_req("POST", &input, b"ls\n").0, 204);
    wait_for("echo:ls");

    let resize = format!("/admin/api/terminals/{id}/resize");
    assert_eq!(f.do_req("POST", &resize, br#"{"cols":120,"rows":40}"#).0, 204);
    assert_eq!(*ft.resized.lock().unwrap(), "120x40");
    assert_eq!(f.do_req("POST", &resize, br#"{"cols":100000,"rows":40}"#).0, 400);

    // At most two sessions.
    f.do_req("POST", "/admin/api/terminals", br#"{"action":"term-logs"}"#);
    assert_eq!(f.do_req("POST", "/admin/api/terminals", br#"{"action":"term-monitor"}"#).0, 409);
    let (_, list) = f.do_req("GET", "/admin/api/terminals", b"");
    assert_eq!(list["terminals"].as_array().unwrap().len(), 2);
    assert_eq!(f.do_req("DELETE", &format!("/admin/api/terminals/{id}"), b"").0, 204);
    assert!(ft.removed.lock().unwrap().contains(&id));
    assert_eq!(f.do_req("POST", &input, b"x").0, 404);
}

#[test]
fn valid_names() {
    for ok in ["a.tar", "foundry_userdata_13.351-20260101.tar.gz", "x.tgz", "y.tar.bz2"] {
        assert!(valid_name(ok).is_ok(), "{ok}");
    }
    for bad in ["..tar", "a.zip", ".hidden.tar", "a/b.tar", "x.tar.partial", ""] {
        assert!(valid_name(bad).is_err(), "{bad}");
    }
    assert!(free_bytes(std::path::Path::new("/")).unwrap() > 0);
}
