//! /admin features: web terminal, troubleshoot, Cloudflare-only, the dev
//! workflow, host services, self-update and the files under the home.

use std::io::BufRead;
use std::net::ToSocketAddrs;
use std::process::Command;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::exec;
use crate::harness::{self, Body, Env, glob};
use crate::http;
use crate::suite::WORLD_SCRIPT;
use crate::t;

/// A terminal's server-sent events, decoded into a buffer by a thread.
struct TerminalStream {
    out: Arc<Mutex<Vec<u8>>>,
    done: mpsc::Receiver<()>,
    socket: std::net::TcpStream,
}

impl Drop for TerminalStream {
    fn drop(&mut self) {
        let _ = self.socket.shutdown(std::net::Shutdown::Both);
    }
}

impl TerminalStream {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.out.lock().unwrap_or_else(|e| e.into_inner())).into_owned()
    }

    fn wait_for(&self, want: &str, d: Duration) {
        let deadline = Instant::now() + d;
        while Instant::now() < deadline {
            if self.text().contains(want) {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        t::fatal(format!("terminal output lacks {want:?}:\n{}", self.text()));
    }
}

/// Status of the step `id` of a troubleshoot report.
fn step(rep: &Value, id: &str) -> String {
    rep["steps"]
        .as_array()
        .and_then(|s| s.iter().find(|s| s["id"] == id))
        .and_then(|s| s["status"].as_str())
        .unwrap_or("")
        .to_string()
}

impl Env {
    fn open_terminal_stream(&self, id: &str) -> TerminalStream {
        // The stream stays open while the test reads it; the read timeout
        // only stops a hung server from blocking the run.
        let path = format!("/admin/api/terminals/{id}/stream");
        let mut req = http::Request::new("GET", "http", format!("127.0.0.1:{}", self.prod_port), &path);
        req.auth = Some(("admin", &self.admin_pw));
        let o = http::open(&req).unwrap_or_else(|e| t::fatal(format!("stream: {e}")));
        if o.code != 200 || !o.header("Content-Type").starts_with("text/event-stream") {
            t::fatal(format!("stream: {} {}", o.code, o.header("Content-Type")));
        }
        let socket = o.socket.try_clone().unwrap_or_else(|e| t::fatal(format!("stream: {e}")));
        let out = Arc::new(Mutex::new(Vec::new()));
        let (tx, done) = mpsc::channel();
        let buf = Arc::clone(&out);
        let mut body = o.body;
        std::thread::spawn(move || {
            let mut event = String::new();
            let mut line = String::new();
            loop {
                line.clear();
                match body.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let l = line.trim_end_matches(['\r', '\n']);
                if let Some(ev) = l.strip_prefix("event: ") {
                    event = ev.to_string();
                } else if let Some(data) = l.strip_prefix("data: ") {
                    if event.is_empty()
                        && let Some(b) = vttctl::encoding::base64_decode(data)
                    {
                        buf.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(&b);
                    }
                } else if l.is_empty() {
                    event.clear();
                }
            }
            let _ = tx.send(());
        });
        TerminalStream { out, done, socket }
    }

    /// Opens a web terminal, runs a command in FoundryVTT's container
    /// through it and closes it.
    pub fn admin_terminal(&self) {
        let r = self.admin("POST", "/jobs", Body::Json(json!({"action": "term-attach", "params": {}})));
        if r.code != 400 {
            t::error(format!("terminal action started as a job: {} {}", r.code, r.text()));
        }
        let r = self.admin("POST", "/terminals", Body::Json(json!({"action": "info"})));
        if r.code != 400 {
            t::error(format!("non-terminal action opened a terminal: {}", r.code));
        }
        // Without the CSRF header nothing starts.
        let r = self.request(
            "POST",
            "/admin/api/terminals",
            Some(("admin", &self.admin_pw)),
            Some(br#"{"action":"term-attach"}"#.to_vec()),
            &[],
        );
        if r.code != 403 {
            t::error(format!("terminal without the CSRF header: {}", r.code));
        }
        let r = self.admin("POST", "/terminals", Body::Json(json!({"action": "term-attach"})));
        if r.code != 201 {
            t::fatal(format!("open terminal: {} {}", r.code, r.text()));
        }
        let id = r.json["terminal"]["id"]
            .as_str()
            .unwrap_or_else(|| t::fatal(format!("no terminal id: {}", r.text())))
            .to_string();
        let s = self.open_terminal_stream(&id);
        let r = self.admin("POST", &format!("/terminals/{id}/resize"), Body::Json(json!({"cols": 120, "rows": 40})));
        if r.code != 204 && r.code != 200 {
            t::error(format!("resize: {} {}", r.code, r.text()));
        }
        // The shell may print its prompt late; send until the answer appears.
        let deadline = Instant::now() + Duration::from_secs(90);
        while !s.text().contains("vtt42") && Instant::now() < deadline {
            let r = self.admin(
                "POST",
                &format!("/terminals/{id}/input"),
                Body::Raw(b"echo vtt$((40+2)) $(stty size)\r".to_vec()),
            );
            if r.code != 204 && r.code != 200 {
                t::fatal(format!("input: {} {}", r.code, r.text()));
            }
            std::thread::sleep(Duration::from_secs(3));
        }
        s.wait_for("vtt42", Duration::from_secs(1));
        if !s.text().contains("vtt42 40 120") {
            t::error(format!("terminal size not applied:\n{}", s.text()));
        }
        let l = self.admin("GET", "/terminals", Body::None);
        if !l.contains(&id) {
            t::error(format!("terminal not listed: {}", l.text()));
        }
        let r = self.admin("DELETE", &format!("/terminals/{id}"), Body::None);
        if r.code != 204 && r.code != 200 {
            t::error(format!("close: {} {}", r.code, r.text()));
        }
        if s.done.recv_timeout(Duration::from_secs(30)).is_err() {
            t::error("the stream did not end after closing the terminal");
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let left = self.must_docker(&["ps", "-aq", "--filter", "label=io.vttctl.terminal"]).trim().to_string();
            if left.is_empty() {
                break;
            }
            if Instant::now() > deadline {
                t::error(format!("terminal container left behind: {left}"));
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    /// Checks a broken name (the DNS step must say so) and a working one,
    /// through /admin with a screenshot.
    pub fn admin_troubleshoot(&self) {
        self.ok(&["config", "set", "HOSTNAME=vtt", "DOMAIN=does-not-exist.invalid"]);
        let r = self.vttctl("", &["troubleshoot", "--json"]);
        if r.ok() {
            t::error(format!("troubleshoot passed with an unresolvable name:\n{}", r.out));
        }
        let json = match (r.out.find('{'), r.out.rfind('}')) {
            (Some(a), Some(b)) if a < b => &r.out[a..=b],
            _ => "",
        };
        let bad: Value =
            serde_json::from_str(json).unwrap_or_else(|e| t::fatal(format!("troubleshoot --json: {e}\n{}", r.out)));
        if bad["ok"] == true
            || step(&bad, "dns") != "fail"
            || step(&bad, "containers") != "ok"
            || step(&bad, "nginx") != "ok"
        {
            t::error(format!("broken DNS report:\n{}", r.out));
        }

        // A public name that resolves to the loopback address, where the
        // job (host network inside the daemon) reaches nginx. *.localhost
        // names are reported as local-only on purpose.
        if let Err(e) = "vtt.localtest.me:80".to_socket_addrs() {
            t::skip(format!("vtt.localtest.me does not resolve here: {e}"));
        }
        self.ok(&["config", "set", "HOSTNAME=vtt", "DOMAIN=localtest.me"]);
        let (_, state, log) = self.job_id("troubleshoot", &[("screenshot", "true")], "");
        if state != "done" {
            t::error(format!("troubleshoot job: {state}\n{log}"));
        }
        let r = self.admin("GET", "/troubleshoot", Body::None);
        if r.json["ok"] != true {
            t::fatal(format!("report: {}\n{}", r.code, r.text()));
        }
        for id in ["containers", "foundry", "nginx", "dns", "tcp", "http", "screenshot"] {
            let st = step(&r.json, id);
            if st != "ok" && (st != "warn" || id == "screenshot") {
                t::error(format!("step {id}: {st:?}\n{}", r.text()));
            }
        }
        let shot = self.get("/admin/api/troubleshoot/screenshot", Some(("admin", &self.admin_pw)));
        if shot.code != 200 || !shot.body.starts_with(b"\x89PNG") || shot.body.len() < 2000 {
            t::error(format!("screenshot: {}, {} bytes", shot.code, shot.body.len()));
        }
    }

    /// Switches to Cloudflare-only and back.
    pub fn cloudflare_mode(&self, version: &str) {
        self.ok(&["--yes", "traefik", "setup", "--mode", "cloudflare", "--port", &self.prod_port.to_string()]);
        self.wait_running(version);
        let cfg = self.ok(&["config"]);
        for want in ["CLOUDFLARE_ONLY=true", "SSL_ENABLED=true", "PUBLIC_PROD_PORT=443", "TRAEFIK=off"] {
            if !cfg.contains(want) {
                t::error(format!(".env lacks {want}:\n{cfg}"));
            }
        }
        let web = self.container("web");
        let conf = self.must_docker(&["exec", &web, "nginx", "-T"]);
        for want in ["real_ip_header CF-Connecting-IP", "set_real_ip_from 173.245.48.0/20", "$vttctl_source_ok"] {
            if !conf.contains(want) {
                t::error(format!("nginx config lacks {want:?}"));
            }
        }
        // This test reaches nginx from a private address, which is always
        // allowed.
        let r = self.get("/api/status", None);
        if r.code != 200 {
            t::error(format!("local source refused: {} {}", r.code, r.text()));
        }
        self.ok(&["cloudflare", "set", "203.0.113.0/24", "2001:db8::/32"]);
        // The nginx config changed: web was recreated.
        let web = self.container("web");
        let conf = self.must_docker(&["exec", &web, "cat", "/etc/nginx/vttctl/sources-server.conf"]);
        if !conf.contains("203.0.113.0/24") || conf.contains("173.245.48.0/20") {
            t::error(format!("cloudflare set not applied:\n{conf}"));
        }
        let out = self.ok(&["cloudflare"]);
        if !out.contains("203.0.113.0/24") {
            t::error(format!("cloudflare status:\n{out}"));
        }
        self.ok(&["cloudflare", "reset"]);
        let r = self.admin("GET", "/overview", Body::None);
        if !r.contains(r#""enabled":true"#) || !r.contains("173.245.48.0/20") {
            t::error(format!("overview cloudflare:\n{}", r.text()));
        }

        self.ok(&["--yes", "traefik", "setup", "--mode", "off"]);
        self.ok(&["config", "set", &format!("PUBLIC_PROD_PORT={}", self.prod_port), "SSL_ENABLED=false"]);
        self.ok(&["restart"]);
        self.wait_running(version);
        let cfg = self.ok(&["config"]);
        if !cfg.contains("CLOUDFLARE_ONLY=false") {
            t::error(format!("mode off left CLOUDFLARE_ONLY on:\n{cfg}"));
        }
    }

    /// Imports production into dev, changes a world there and promotes it
    /// back.
    pub fn dev_workflow(&self, version: &str) {
        self.ok(&["config", "set", "DEV_ENABLED=true"]);
        // Earlier steps replace production's data; start from a known world.
        let sum = self.app_exec(WORLD_SCRIPT, &[version]).trim().to_string();
        self.must_job("dev-import", &[], "dev-import");
        self.must_job("dev-start", &[], "");
        let mut dev_app = String::new();
        let deadline = Instant::now() + Duration::from_secs(4 * 60);
        while Instant::now() < deadline {
            dev_app = self
                .must_docker(&[
                    "ps",
                    "-q",
                    "--filter",
                    "label=com.docker.compose.project=foundryvtt_dev",
                    "--filter",
                    "label=com.docker.compose.service=app",
                ])
                .trim()
                .to_string();
            let mut req = http::Request::new("GET", "http", format!("127.0.0.1:{}", self.dev_port), "/api/status");
            req.timeout = Duration::from_secs(10);
            if http::send(&req).code == 200 && !dev_app.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_secs(3));
        }
        if dev_app.is_empty() {
            t::fatal("dev did not start");
        }
        let got = self.must_docker(&["exec", &dev_app, "md5sum", "/home/foundry/userdata/Data/worlds/e2e/blob.bin"]);
        if !got.trim().starts_with(&sum) {
            t::error(format!("dev import: {got:?}"));
        }
        self.must_docker(&[
            "exec",
            &dev_app,
            "sh",
            "-c",
            "echo changed-in-dev > /home/foundry/userdata/Data/worlds/e2e/dev.txt",
        ]);
        // diff compares IDs and versions: after an import they match.
        let out = self.must_job("dev-diff", &[], "");
        if !out.contains("same worlds") {
            t::error(format!("dev diff after import:\n{out}"));
        }
        self.must_job("dev-promote", &[("worlds", "e2e")], "dev-promote");
        self.wait_running(version);
        let got = self.app_exec("cat /home/foundry/userdata/Data/worlds/e2e/dev.txt", &[]).trim().to_string();
        if got != "changed-in-dev" {
            t::error(format!("promoted world: {got:?}"));
        }
        let b = glob(&self.home.join("backups").join("FoundryVTT"), "", ".before-promote.tar");
        if b.len() != 1 {
            t::error(format!("before-promote backups: {b:?}"));
        }
        self.must_job("dev-stop", &[], "");
        self.ok(&["config", "set", "DEV_ENABLED=false"]);
    }

    /// Upgrades vttctl and /admin with `self-update`.
    pub fn self_update_from_mirror(&self) {
        let mirror = self.work.join("mirror-self-update");
        let asset = harness::asset_name();
        harness::build_vttctl(&mirror.join(&asset), "v9.9.9");
        let b = std::fs::read(mirror.join(&asset)).unwrap_or_else(|e| t::fatal(e.to_string()));
        harness::write_checksums(&mirror, &asset, &b);
        let srv = http::serve_dir(&mirror);
        // A corrupted mirror is refused.
        let bad = self.work.join("mirror-bad");
        let _ = std::fs::create_dir_all(&bad);
        let _ = std::fs::write(bad.join(&asset), "not vttctl");
        let _ = std::fs::copy(mirror.join("checksums.txt"), bad.join("checksums.txt"));
        let bad_srv = http::serve_dir(&bad);
        let run = |url: &str, args: &[&str]| {
            let mut cmd = Command::new(&self.bin);
            cmd.arg("--home").arg(&self.home).args(["self-update", "--verify", "skip"]).args(args);
            self.environ(&mut cmd);
            cmd.env("VTTCTL_DOWNLOAD_URL", url);
            exec::combined(exec::SCRIPT_TIMEOUT, true, &mut cmd, None)
        };
        let r = run(&bad_srv.url, &["--force"]);
        if r.ok() || !r.out.to_lowercase().contains("checksum") {
            t::error(format!("corrupted download accepted: {:?}\n{}", r.err, r.out));
        }
        let r = run(&srv.url, &["--force"]);
        if let Some(err) = r.err {
            t::fatal(format!("self-update: {err}\n{}", r.out));
        }
        let v = std::fs::read_to_string(self.home.join("bin").join("vttctl.version")).unwrap_or_default();
        if v.trim() != "v9.9.9" {
            t::error(format!("bin/vttctl.version: {v:?}"));
        }
        let v = self.wait_agent_version("v9.9.9");
        if v != "v9.9.9" {
            t::error(format!("/admin runs vttctl {v:?} after self-update"));
        }
    }

    /// Service management fails cleanly where the host has neither systemd
    /// nor OpenRC (the Docker-in-Docker container).
    pub fn host_services(&self) {
        let r = self.vttctl("", &["-y", "service", "install"]);
        if r.ok() {
            t::error(format!("service install succeeded inside Docker-in-Docker:\n{}", r.out));
        }
        if !r.out.contains("neither systemd nor OpenRC") {
            t::error(format!("service install error:\n{}", r.out));
        }
        let out = self.vttctl("", &["system"]).out;
        if !out.to_lowercase().contains("uptime") {
            t::error(format!("system:\n{out}"));
        }
        let left = self.must_docker(&["ps", "-aq", "--filter", "label=io.vttctl.host"]).trim().to_string();
        if !left.is_empty() {
            t::error(format!("host helper containers left: {left}"));
        }
    }

    /// Logs land in the vttctl home: CLI commands, /admin jobs and the
    /// agent; install.sh left nothing behind.
    pub fn files_under_home(&self) {
        let log = std::fs::read_to_string(self.home.join("logs").join("vttctl.log"))
            .unwrap_or_else(|e| t::fatal(format!("no vttctl.log under the home: {e}")));
        for want in ["] [start] * ", "] [troubleshoot] * ", "] [serve] * terminal "] {
            if !log.contains(want) {
                t::error(format!("vttctl.log lacks {want:?}"));
            }
        }
        let left = glob(&self.home.join("downloads"), ".vttctl-install.", "");
        if !left.is_empty() {
            t::error(format!("install.sh left {left:?}"));
        }
    }
}
