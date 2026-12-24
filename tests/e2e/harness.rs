//! The test environment: the vttctl binary under test, a work directory
//! and a throwaway Docker-in-Docker daemon.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::exec::{self, Run};
use crate::http::{self, Resp};
use crate::{PID_LABEL, WORK_DIRS, WORK_LABEL, t};

/// The repository root.
pub fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// `N` different free TCP ports on 127.0.0.1. All stay bound until the last
/// one is chosen: asking one by one can return the same port twice.
pub fn free_ports<const N: usize>() -> [u16; N] {
    let listeners = [(); N]
        .map(|()| std::net::TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| t::fatal(format!("free port: {e}"))));
    listeners.each_ref().map(|l| match l.local_addr() {
        Ok(a) => a.port(),
        Err(e) => t::fatal(format!("free port: {e}")),
    })
}

/// `n` random bytes as hex.
pub fn rand_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    if let Err(e) = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)) {
        t::fatal(format!("random: {e}"));
    }
    vttctl::encoding::hex(&b)
}

/// The Rust target of this machine's static binaries.
pub fn musl_target() -> &'static str {
    if cfg!(target_arch = "aarch64") { "aarch64-unknown-linux-musl" } else { "x86_64-unknown-linux-musl" }
}

/// The release asset name for this machine.
pub fn asset_name() -> String {
    format!("vttctl_linux_{}", if cfg!(target_arch = "aarch64") { "arm64" } else { "amd64" })
}

/// Builds the static release binary with `version` into `out`. cargo does
/// not hold its lock while tests run, so this shares the usual target
/// directory (and its compiled dependencies).
pub fn build_vttctl(out: &Path, version: &str) {
    let root = repo_root();
    let target_dir = std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| root.join("target"), PathBuf::from);
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut cmd = Command::new(cargo);
    cmd.args(["build", "--locked", "--release", "--target", musl_target()])
        .current_dir(&root)
        .env("VTTCTL_VERSION", version);
    let r = exec::combined(exec::BUILD_TIMEOUT, true, &mut cmd, None);
    if let Some(e) = r.err {
        t::fatal(format!("build vttctl {version}: {e}\n{}", r.out));
    }
    if let Some(d) = out.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let built = target_dir.join(musl_target()).join("release").join("vttctl");
    // Copy to a new file: the old one may be running.
    let tmp = out.with_extension("partial");
    if let Err(e) = std::fs::copy(&built, &tmp).and_then(|_| std::fs::rename(&tmp, out)) {
        t::fatal(format!("copy {}: {e}", built.display()));
    }
}

/// Writes `checksums.txt` for `asset` in `dir`.
pub fn write_checksums(dir: &Path, asset: &str, data: &[u8]) {
    use sha2::Digest;
    let sum = vttctl::encoding::hex(&sha2::Sha256::digest(data));
    if let Err(e) = std::fs::write(dir.join("checksums.txt"), format!("{sum}  {asset}\n")) {
        t::fatal(format!("checksums.txt: {e}"));
    }
}

/// Runs a command against the host's own Docker (only to manage the
/// Docker-in-Docker container).
fn host(args: &[&str]) -> String {
    let r = exec::combined(exec::DOCKER_TIMEOUT, true, Command::new("docker").args(args), None);
    if let Some(e) = r.err {
        t::fatal(format!("docker {}: {e}\n{}", args.join(" "), r.out));
    }
    r.out.trim().to_string()
}

/// The last line of `s`.
pub fn last_line(s: &str) -> &str {
    s.trim().lines().last().unwrap_or("")
}

/// A request body for the /admin API.
pub enum Body {
    /// No body.
    None,
    /// Raw bytes.
    Raw(Vec<u8>),
    /// JSON.
    Json(Value),
}

/// The environment of one test.
pub struct Env {
    /// The binary under test.
    pub bin: PathBuf,
    /// The work directory.
    pub work: PathBuf,
    /// The vttctl home.
    pub home: PathBuf,
    /// DOCKER_HOST of the test daemon.
    pub docker_host: String,
    /// nginx's production port.
    pub prod_port: u16,
    /// nginx's dev port.
    pub dev_port: u16,
    /// Reaches port 80 of the test daemon (Traefik).
    pub http_port: u16,
    /// Reaches port 443 of the test daemon (Traefik).
    pub https_port: u16,
    /// The /admin password.
    pub admin_pw: String,
    /// The /backups password.
    pub backups_pw: String,
    docker_gid: String,
    dind: Option<String>,
    keep: bool,
}

impl Drop for Env {
    fn drop(&mut self) {
        if self.keep {
            t::log(format!("kept daemon {:?} and {}", self.dind, self.work.display()));
            return;
        }
        if let Some(name) = &self.dind {
            let _ = exec::combined(
                exec::DOCKER_TIMEOUT,
                false,
                Command::new("docker").args(["rm", "-f", "-v", name]),
                None,
            );
        }
        let _ = std::fs::remove_dir_all(&self.work);
    }
}

/// Builds the binary and starts a Docker-in-Docker daemon.
pub fn setup() -> Env {
    let work = match std::env::var("VTTCTL_E2E_WORKDIR") {
        Ok(w) if !w.is_empty() => PathBuf::from(w),
        // Not /tmp: docker:dind mounts its own tmpfs there, which would hide
        // the files that bind mounts need.
        _ => PathBuf::from(format!("{WORK_DIRS}{}", rand_hex(5))),
    };
    if let Err(e) = std::fs::create_dir_all(&work) {
        t::fatal(format!("{}: {e}", work.display()));
    }
    let [prod_port, dev_port, http_port, https_port] = free_ports();
    let mut e = Env {
        bin: work.join("vttctl"),
        home: work.join("home"),
        work,
        docker_host: String::new(),
        prod_port,
        dev_port,
        http_port,
        https_port,
        admin_pw: String::new(),
        backups_pw: String::new(),
        docker_gid: String::new(),
        dind: None,
        keep: std::env::var("VTTCTL_E2E_KEEP").as_deref() == Ok("1"),
    };
    build_vttctl(&e.bin, "e2e");

    match std::env::var("VTTCTL_E2E_DOCKER_HOST") {
        Ok(dh) if !dh.is_empty() => e.docker_host = dh,
        _ => {
            let name = format!("vttctl-e2e-dind-{}", rand_hex(3));
            let work = e.work.display().to_string();
            let ports = [
                format!("127.0.0.1:{0}:{0}", e.prod_port),
                format!("127.0.0.1:{0}:{0}", e.dev_port),
                format!("127.0.0.1:{}:80", e.http_port),
                format!("127.0.0.1:{}:443", e.https_port),
            ];
            let pid_label = format!("{PID_LABEL}={}", std::process::id());
            let work_label = format!("{WORK_LABEL}={work}");
            let volume = format!("{work}:{work}");
            let mut args = vec![
                "run",
                "-d",
                "--privileged",
                "--name",
                &name,
                "--label",
                &pid_label,
                "--label",
                &work_label,
                "-e",
                "DOCKER_TLS_CERTDIR=",
                "-v",
                &volume,
                "-p",
                "127.0.0.1::2375",
            ];
            for p in &ports {
                args.extend(["-p", p.as_str()]);
            }
            args.extend(["docker:dind", "--host=tcp://0.0.0.0:2375", "--host=unix:///var/run/docker.sock"]);
            host(&args);
            e.dind = Some(name.clone());
            let addr = host(&["port", &name, "2375/tcp"]);
            e.docker_host = format!("tcp://{}", addr.lines().next().unwrap_or(""));
            e.wait_docker();
            // The agent runs as this user inside the daemon: give it the
            // socket's group there.
            e.docker_gid = host(&["exec", &name, "stat", "-c", "%g", "/var/run/docker.sock"]);
        }
    }
    e
}

impl Env {
    fn wait_docker(&self) {
        let deadline = Instant::now() + Duration::from_secs(90);
        while Instant::now() < deadline {
            if self.docker(&["info"]).ok() {
                return;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        t::fatal("Docker-in-Docker did not start");
    }

    /// Points a command at the test daemon.
    pub fn environ(&self, cmd: &mut Command) {
        cmd.env("DOCKER_HOST", &self.docker_host);
        if !self.docker_gid.is_empty() {
            cmd.env("VTTCTL_DOCKER_GID", &self.docker_gid);
        }
    }

    /// Runs the docker CLI against the test daemon.
    pub fn docker(&self, args: &[&str]) -> Run {
        let mut cmd = Command::new("docker");
        cmd.args(args);
        self.environ(&mut cmd);
        exec::combined(exec::DOCKER_TIMEOUT, true, &mut cmd, None)
    }

    /// docker, failing the test on error.
    pub fn must_docker(&self, args: &[&str]) -> String {
        let r = self.docker(args);
        if let Some(e) = r.err {
            t::fatal(format!("docker {}: {e}\n{}", args.join(" "), r.out));
        }
        r.out
    }

    /// Runs the binary under test with `stdin`.
    pub fn vttctl(&self, stdin: &str, args: &[&str]) -> Run {
        let mut cmd = Command::new(&self.bin);
        cmd.arg("--home").arg(&self.home).args(args);
        self.environ(&mut cmd);
        exec::combined(exec::VTTCTL_TIMEOUT, true, &mut cmd, Some(stdin))
    }

    /// vttctl, failing the test on error.
    pub fn ok(&self, args: &[&str]) -> String {
        let r = self.vttctl("", args);
        if let Some(e) = r.err {
            t::fatal(format!("vttctl {}: {e}\n{}", args.join(" "), r.out));
        }
        r.out
    }

    /// The URL of `path` on the production port.
    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.prod_port)
    }

    /// Waits until FoundryVTT answers /api/status with `version`.
    pub fn wait_running(&self, version: &str) {
        let deadline = Instant::now() + Duration::from_secs(4 * 60);
        let mut last = String::new();
        while Instant::now() < deadline {
            last = self.vttctl("", &["status", "--json"]).out;
            if let Ok(s) = serde_json::from_str::<Value>(last_line(&last))
                && s["http"] == 200
                && s["version"] == version
            {
                return;
            }
            std::thread::sleep(Duration::from_secs(3));
        }
        let logs = self.vttctl("", &["logs", "--tail", "80"]).out;
        t::fatal(format!("FoundryVTT {version} did not come up; last status {last}\n{logs}"));
    }

    /// The ID of a running production service's container.
    pub fn container(&self, service: &str) -> String {
        let id = self.service_id(service, false);
        if id.is_empty() {
            t::fatal(format!("{service} is not running"));
        }
        id
    }

    /// The ID of a production service's container, or "".
    pub fn service_id(&self, service: &str, full: bool) -> String {
        let project = "label=com.docker.compose.project=foundryvtt_prod".to_string();
        let svc = format!("label=com.docker.compose.service={service}");
        let mut args = vec!["ps", "-q"];
        if full {
            args.push("--no-trunc");
        }
        args.extend(["--filter", &project, "--filter", &svc]);
        self.must_docker(&args).trim().to_string()
    }

    /// Runs a shell script in the app container; `args` become $1, $2...
    /// (test code driving a throwaway container, not vttctl).
    pub fn app_exec(&self, script: &str, args: &[&str]) -> String {
        let id = self.service_id("app", false);
        if id.is_empty() {
            t::fatal("app container not running");
        }
        let mut argv = vec!["exec", &id, "sh", "-c", script, "sh"];
        argv.extend(args);
        self.must_docker(&argv)
    }

    /// A request to nginx's production port.
    pub fn request(
        &self,
        method: &str,
        path: &str,
        auth: Option<(&str, &str)>,
        body: Option<Vec<u8>>,
        headers: &[(&str, &str)],
    ) -> Resp {
        let mut req = http::Request::new(method, "http", format!("127.0.0.1:{}", self.prod_port), path);
        req.auth = auth;
        req.body = body;
        req.headers = headers.iter().map(|(k, v)| (*k, v.to_string())).collect();
        http::send(&req)
    }

    /// GET `path` with an optional login.
    pub fn get(&self, path: &str, auth: Option<(&str, &str)>) -> Resp {
        self.request("GET", path, auth, None, &[])
    }

    /// Calls the /admin API with the admin login and CSRF header.
    pub fn admin(&self, method: &str, path: &str, body: Body) -> Resp {
        let mut headers = vec![("X-Requested-With", "vttctl")];
        let body = match body {
            Body::None => None,
            Body::Raw(b) => Some(b),
            Body::Json(v) => {
                headers.push(("Content-Type", "application/json"));
                Some(v.to_string().into_bytes())
            }
        };
        self.request(method, &format!("/admin/api{path}"), Some(("admin", &self.admin_pw)), body, &headers)
    }

    /// Starts an admin job and waits for it, tolerating the agent being
    /// away while nginx or the agent restart. Returns (id, state, log).
    pub fn job_id(&self, action: &str, params: &[(&str, &str)], confirm: &str) -> (String, String, String) {
        let params: serde_json::Map<String, Value> = params.iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
        let r =
            self.admin("POST", "/jobs", Body::Json(json!({"action": action, "params": params, "confirm": confirm})));
        if r.code != 202 {
            t::fatal(format!("start {action}: {} {}", r.code, r.text()));
        }
        let Some(id) = r.json["job"]["id"].as_str().map(String::from) else {
            t::fatal(format!("start {action}: no job id in {}", r.text()))
        };
        let start = Instant::now();
        let mut next = start + exec::HEARTBEAT;
        let mut last = String::new();
        while start.elapsed() < exec::VTTCTL_TIMEOUT {
            std::thread::sleep(Duration::from_secs(2));
            let d = self.admin("GET", &format!("/jobs/{id}"), Body::None);
            if d.code != 200 {
                continue; // agent restarting
            }
            last = match &d.json["log"] {
                Value::String(s) => s.clone(),
                Value::Null => "<nil>".into(),
                v => v.to_string(),
            };
            let state = d.json["job"]["state"].as_str().unwrap_or("").to_string();
            if state != "running" {
                return (id, state, last);
            }
            if Instant::now() > next {
                t::log(format!(
                    "job {id} ({action}) still running ({}): {}",
                    t::round(start.elapsed()),
                    last_line(&last)
                ));
                next += exec::HEARTBEAT;
            }
        }
        t::fatal(format!("job {id} ({action}) did not finish in {}; log:\n{last}", t::round(exec::VTTCTL_TIMEOUT)))
    }

    /// job_id without the ID.
    pub fn job(&self, action: &str, params: &[(&str, &str)], confirm: &str) -> (String, String) {
        let (_, state, log) = self.job_id(action, params, confirm);
        (state, log)
    }

    /// A job that must end "done"; returns its log.
    pub fn must_job(&self, action: &str, params: &[(&str, &str)], confirm: &str) -> String {
        let (state, log) = self.job(action, params, confirm);
        if state != "done" {
            t::fatal(format!("job {action}: {state}\n{log}"));
        }
        log
    }

    /// The version the /admin agent reports.
    pub fn agent_version(&self) -> String {
        self.admin("GET", "/actions", Body::None).json["version"].as_str().unwrap_or("").to_string()
    }

    /// Waits up to a minute for the agent to report `want`.
    pub fn wait_agent_version(&self, want: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut v = String::new();
        while Instant::now() < deadline {
            v = self.agent_version();
            if v == want {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        v
    }
}

/// Files matching `<dir>/<prefix>*<suffix>`, sorted.
pub fn glob(dir: &Path, prefix: &str, suffix: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter(|e| {
                    let n = e.file_name().to_string_lossy().into_owned();
                    n.starts_with(prefix) && n.ends_with(suffix) && n.len() >= prefix.len() + suffix.len()
                })
                .map(|e| e.path())
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

/// The file name of `p`.
pub fn base(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}
