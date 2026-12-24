//! The /admin web interface. nginx proxies /admin/ to it after its own
//! login (the `auth` service); it is never published on a host port.
//!
//! Every action runs the vttctl binary itself in a detached job container
//! (see [`docker::Jobs`]) with arguments built from a fixed catalog, so the
//! web interface behaves exactly like the CLI and long jobs survive restarts
//! of nginx and of the agent. Backup uploads are handled in-process: they are
//! chunked and resumable because archives can be tens of GiB.

pub mod actions;
mod logs;
mod terminal;
mod upload;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::fs::{DirBuilder, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, Once};
use std::time::Duration;

use anyhow::Context;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub use actions::{Action, Param, Params, catalog, find};
pub use logs::{ContainerLogger, LogSource};
pub use terminal::{DockerTerminals, TermConn, TerminalBackend};

use crate::backup;
use crate::ctx::Ctx;
use crate::docker::{self, JobInfo};
use crate::httpd::{self, Request, Response};

/// The largest upload chunk accepted. nginx's client_max_body_size for
/// /admin/ must be at least this.
pub const DEFAULT_MAX_CHUNK: u64 = 128 << 20;

/// Must be sent with every request that changes state. Browsers cannot
/// add it to cross-site form posts, so a logged-in user's cached
/// credentials cannot be abused by another site.
pub const CSRF_HEADER: &str = "X-Requested-With";

/// Starts and inspects job containers ([`docker::Jobs`]).
pub trait JobRunner: Send + Sync {
    /// Start job `id`.
    fn start(&self, ctx: &Ctx, id: &str, action: &str, title: &str, args: &[String]) -> anyhow::Result<()>;
    /// Every job.
    fn list(&self, ctx: &Ctx) -> anyhow::Result<Vec<JobInfo>>;
    /// A job's output.
    fn logs(&self, ctx: &Ctx, id: &str) -> anyhow::Result<String>;
    /// Remove old finished jobs.
    fn prune(&self, ctx: &Ctx) -> anyhow::Result<()>;
}

/// [`JobRunner`] backed by Docker.
pub struct DockerJobs {
    /// The Docker client.
    pub client: Arc<docker::Client>,
}

impl DockerJobs {
    fn jobs(&self) -> docker::Jobs<'_> {
        docker::Jobs { c: &self.client, keep: 0 }
    }
}

impl JobRunner for DockerJobs {
    fn start(&self, ctx: &Ctx, id: &str, action: &str, title: &str, args: &[String]) -> anyhow::Result<()> {
        self.jobs().start(ctx, id, action, title, args)
    }
    fn list(&self, ctx: &Ctx) -> anyhow::Result<Vec<JobInfo>> {
        self.jobs().list(ctx)
    }
    fn logs(&self, ctx: &Ctx, id: &str) -> anyhow::Result<String> {
        self.jobs().logs(ctx, id)
    }
    fn prune(&self, ctx: &Ctx) -> anyhow::Result<()> {
        self.jobs().prune(ctx)
    }
}

type RouteFn<'a> = Box<dyn FnOnce(&mut Request<'_>) -> Response + 'a>;
type OverviewFn = Box<dyn Fn(&Ctx) -> anyhow::Result<Value> + Send + Sync>;
type RefreshFn = Box<dyn Fn() -> anyhow::Result<()> + Send + Sync>;
type FreeFn = Box<dyn Fn(&Path) -> anyhow::Result<u64> + Send + Sync>;

/// The admin API.
pub struct Server {
    /// The published backups directory.
    pub dir: PathBuf,
    /// A private directory on the same file system for partial uploads.
    pub uploads: PathBuf,
    /// A private directory for download URLs and passwords handed to jobs.
    pub secrets: PathBuf,
    /// Whether the dev instance's actions are offered.
    pub dev_enabled: bool,
    /// vttctl's version.
    pub version: String,
    /// Runs the jobs.
    pub jobs: Box<dyn JobRunner>,
    /// Runs the catalog's interactive commands; `None` disables the
    /// terminal.
    pub terminals: Option<Box<dyn TerminalBackend>>,
    /// `~/.vttctl/logs` (vttctl.log and jobs/).
    pub log_dir: Option<PathBuf>,
    /// Reads the Compose containers' output.
    pub container_logs: Option<Box<dyn ContainerLogger>>,
    /// The directory with `vttctl troubleshoot`'s report and screenshot.
    pub reports: Option<PathBuf>,
    /// The dashboard data.
    pub overview: Option<OverviewFn>,
    /// Rewrites the /backups index.html and metadata.json.
    pub refresh: Option<RefreshFn>,
    /// The bytes available in a directory; `None` uses statvfs.
    pub free: Option<FreeFn>,
    /// The largest upload chunk.
    pub max_chunk: u64,
    /// The clock.
    pub now: Box<dyn Fn() -> jiff::Timestamp + Send + Sync>,
    /// Log lines (never passwords or URLs).
    pub logf: Box<dyn Fn(&str) + Send + Sync>,

    upload: Mutex<HashMap<String, upload::State>>,
    start: Mutex<()>,
    terms: Mutex<HashMap<String, Arc<terminal::Session>>>,
    reaper: Once,
}

static NAME_RE: LazyLock<Regex> = LazyLock::new(|| actions_re(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,199}$"));
static JOB_ID_RE: LazyLock<Regex> = LazyLock::new(|| actions_re(r"^[0-9]{8}-[0-9]{6}-[0-9a-f]{6}$"));

fn actions_re(s: &str) -> Regex {
    Regex::new(s).unwrap_or_else(|e| unreachable!("{e}"))
}

/// Whether `name` is acceptable as a backup file name.
pub fn valid_name(name: &str) -> anyhow::Result<()> {
    if !NAME_RE.is_match(name) || name.contains("..") || name.contains('/') || !backup::is_archive(name) {
        anyhow::bail!(
            "invalid file name {name:?}: use letters, digits, '.', '_' or '-' and end in .tar, .tar.gz, .tgz or .tar.bz2"
        );
    }
    Ok(())
}

/// The space available to unprivileged users in `dir`.
pub fn free_bytes(dir: &Path) -> anyhow::Result<u64> {
    let st = rustix::fs::statvfs(dir).with_context(|| format!("statfs {}", dir.display()))?;
    Ok(st.f_bavail.saturating_mul(st.f_frsize))
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A JSON response like Go's json.Encoder: the value and a new line.
fn write_json(code: u16, v: &impl Serialize) -> Response {
    let mut s = serde_json::to_string(v).unwrap_or_else(|e| format!("{{\"error\":{:?}}}", e.to_string()));
    s.push('\n');
    Response::json(code, s)
}

fn write_error(code: u16, err: impl std::fmt::Display) -> Response {
    write_json(code, &json!({"error": err.to_string()}))
}

#[derive(Deserialize, Default)]
struct JobRequest {
    #[serde(default)]
    action: String,
    #[serde(default)]
    params: Option<Params>,
    #[serde(default)]
    confirm: String,
}

fn decode<T: for<'de> Deserialize<'de>>(req: &mut Request<'_>, limit: u64) -> Result<T, Response> {
    let body = req.read_body(limit).map_err(|e| write_error(400, format!("invalid request: {e}")))?;
    serde_json::from_slice(&body).map_err(|e| write_error(400, format!("invalid request: {e}")))
}

const PAGE_CSP: &str = "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

/// Third-party files served from /admin/vendor/ (xterm.js for the
/// terminal, the fonts; see web/vendor/README.md for versions and
/// checksums). Nothing is loaded from other sites.
pub const VENDOR_TYPES: &[(&str, &str)] = &[
    ("xterm.js", "text/javascript; charset=utf-8"),
    ("addon-fit.js", "text/javascript; charset=utf-8"),
    ("xterm.css", "text/css; charset=utf-8"),
    ("signika-latin-400-normal.woff2", "font/woff2"),
    ("signika-latin-600-normal.woff2", "font/woff2"),
    ("amiri-latin-400-normal.woff2", "font/woff2"),
    ("amiri-latin-700-normal.woff2", "font/woff2"),
    ("cinzel-latin-700-normal.woff2", "font/woff2"),
    ("fa-solid-900.woff2", "font/woff2"),
];

impl Server {
    /// A server with the defaults: no terminals, logs, reports, overview or
    /// refresh, statvfs for free space, the system clock, logs to stderr.
    pub fn new(dir: PathBuf, uploads: PathBuf, secrets: PathBuf, jobs: Box<dyn JobRunner>) -> Self {
        Server {
            dir,
            uploads,
            secrets,
            dev_enabled: false,
            version: String::new(),
            jobs,
            terminals: None,
            log_dir: None,
            container_logs: None,
            reports: None,
            overview: None,
            refresh: None,
            free: None,
            max_chunk: DEFAULT_MAX_CHUNK,
            now: Box::new(jiff::Timestamp::now),
            logf: Box::new(|m| eprintln!("{} {m}", jiff::Zoned::now().strftime("%Y/%m/%d %H:%M:%S"))),
            upload: Mutex::new(HashMap::new()),
            start: Mutex::new(()),
            terms: Mutex::new(HashMap::new()),
            reaper: Once::new(),
        }
    }

    /// The HTTP handler for /admin/.
    pub fn handler(self: &Arc<Self>) -> httpd::Handler {
        let s = Arc::clone(self);
        Arc::new(move |req: &mut Request<'_>| guard(req, |req| s.route(req)))
    }

    fn route(self: &Arc<Self>, req: &mut Request<'_>) -> Response {
        let path = req.path.clone();
        let seg: Vec<&str> = path.split('/').collect();
        let m = req.method.as_str();
        let get = m == "GET" || m == "HEAD";
        // ["", "admin", ...]
        let route: Option<(bool, RouteFn<'_>)> = match &seg[..] {
            ["", "admin", ""] => Some((get, Box::new(|_| self.page()))),
            ["", "admin", "vendor", name] => Some((get, Box::new(move |_| vendor(name)))),
            ["", "admin", "api", "troubleshoot"] => Some((get, Box::new(|_| self.troubleshoot_report()))),
            ["", "admin", "api", "troubleshoot", "screenshot"] => {
                Some((get, Box::new(|_| self.troubleshoot_screenshot())))
            }
            ["", "admin", "api", "terminals"] if get => Some((true, Box::new(|_| self.list_terminals()))),
            ["", "admin", "api", "terminals"] => Some((m == "POST", Box::new(|r| self.start_terminal(r)))),
            ["", "admin", "api", "terminals", id, "stream"] => {
                Some((get, Box::new(move |r| self.stream_terminal(r, id))))
            }
            ["", "admin", "api", "terminals", id, "input"] => {
                Some((m == "POST", Box::new(move |r| self.input_terminal(r, id))))
            }
            ["", "admin", "api", "terminals", id, "resize"] => {
                Some((m == "POST", Box::new(move |r| self.resize_terminal(r, id))))
            }
            ["", "admin", "api", "terminals", id] => Some((m == "DELETE", Box::new(move |_| self.close_terminal(id)))),
            ["", "admin", "api", "logs"] => Some((get, Box::new(|r| self.list_logs(r)))),
            ["", "admin", "api", "log"] => Some((get, Box::new(|r| self.read_log(r)))),
            ["", "admin", "api", "overview"] => Some((get, Box::new(|r| self.overview_handler(r)))),
            ["", "admin", "api", "actions"] => Some((get, Box::new(|_| self.actions()))),
            ["", "admin", "api", "jobs"] if get => Some((true, Box::new(|r| self.list_jobs(r)))),
            ["", "admin", "api", "jobs"] => Some((m == "POST", Box::new(|r| self.start_job(r)))),
            ["", "admin", "api", "jobs", id] => Some((get, Box::new(move |r| self.job_detail(r, id)))),
            ["", "admin", "api", "jobs", id, "secret"] => Some((m == "POST", Box::new(move |_| self.job_secret(id)))),
            ["", "admin", "api", "preview"] => Some((m == "POST", Box::new(|r| self.preview(r)))),
            ["", "admin", "api", "uploads", name] => match m {
                "GET" | "HEAD" => Some((true, Box::new(move |_| self.upload_status(name)))),
                "PUT" => Some((true, Box::new(move |r| self.upload_chunk(r, name)))),
                "DELETE" => Some((true, Box::new(move |_| self.upload_abort(name)))),
                _ => Some((false, Box::new(|_| Response::status(405)))),
            },
            ["", "admin", "api", "uploads", name, "complete"] => {
                Some((m == "POST", Box::new(move |r| self.upload_complete(r, name))))
            }
            _ => None,
        };
        match route {
            None => httpd::error(404, "404 page not found"),
            Some((false, _)) => httpd::error(405, "Method Not Allowed"),
            Some((true, f)) => f(req),
        }
    }

    fn now(&self) -> jiff::Timestamp {
        (self.now)()
    }

    fn free(&self, dir: &Path) -> anyhow::Result<u64> {
        match &self.free {
            Some(f) => f(dir),
            None => free_bytes(dir),
        }
    }

    fn page(&self) -> Response {
        Response::status(200)
            .header("Content-Type", "text/html; charset=utf-8")
            .header("Content-Security-Policy", PAGE_CSP)
            .bytes(crate::assets::web("admin.html").unwrap_or_default().to_vec())
    }

    fn overview_handler(&self, req: &mut Request<'_>) -> Response {
        let Some(f) = &self.overview else { return write_json(200, &json!({})) };
        match f(&req.ctx) {
            Ok(v) => write_json(200, &v),
            Err(e) => write_error(500, format!("{e:#}")),
        }
    }

    fn actions(&self) -> Response {
        write_json(
            200,
            &json!({"actions": catalog(self.dev_enabled), "maxChunk": self.max_chunk, "version": self.version}),
        )
    }

    fn list_jobs(&self, req: &mut Request<'_>) -> Response {
        match self.jobs.list(&req.ctx) {
            Ok(jobs) => write_json(200, &json!({"jobs": jobs})),
            Err(e) => write_error(500, format!("{e:#}")),
        }
    }

    fn job_detail(&self, req: &mut Request<'_>, id: &str) -> Response {
        if !JOB_ID_RE.is_match(id) {
            return write_error(400, "invalid job id");
        }
        let jobs = match self.jobs.list(&req.ctx) {
            Ok(j) => j,
            Err(e) => return write_error(500, format!("{e:#}")),
        };
        match jobs.into_iter().find(|j| j.id == id) {
            None => write_error(404, "job not found"),
            Some(j) => {
                let log = match self.jobs.logs(&req.ctx, id) {
                    Ok(l) => l,
                    Err(e) => format!("\n({e:#})"),
                };
                write_json(200, &json!({"job": j, "log": log}))
            }
        }
    }

    fn new_id(&self) -> anyhow::Result<String> {
        let b = backup::htpasswd::random_bytes(3)?;
        let t = self.now().to_zoned(jiff::tz::TimeZone::UTC);
        Ok(format!("{}-{}", t.strftime("%Y%m%d-%H%M%S"), crate::encoding::hex(&b)))
    }

    /// Validate a job request and return the vttctl command it would run,
    /// without starting it or writing any file. Secrets are placeholders.
    fn preview(&self, req: &mut Request<'_>) -> Response {
        let jr: JobRequest = match decode(req, 64 << 10) {
            Ok(j) => j,
            Err(r) => return r,
        };
        let Some(act) = find(&jr.action, self.dev_enabled) else {
            return write_error(400, format!("unknown action {:?}", jr.action));
        };
        let mut p = jr.params.unwrap_or_default();
        let args = match act.command_line(&mut p, &self.dir) {
            Ok(a) => a,
            Err(e) => return write_error(400, format!("{e:#}")),
        };
        write_json(
            200,
            &json!({
                "command": format!("vttctl -y {}", args.join(" ")),
                "title": act.title_for(&p),
                "confirm": act.confirm_word(&p),
                "warning": act.warning,
                "danger": act.danger,
            }),
        )
    }

    fn start_job(&self, req: &mut Request<'_>) -> Response {
        let jr: JobRequest = match decode(req, 64 << 10) {
            Ok(j) => j,
            Err(r) => return r,
        };
        let Some(act) = find(&jr.action, self.dev_enabled) else {
            return write_error(400, format!("unknown action {:?}", jr.action));
        };
        let mut p = jr.params.unwrap_or_default();
        if act.terminal {
            return write_error(400, format!("{} needs a terminal: open it in the Terminal tab", act.id));
        }
        if let Err(e) = act.check(&mut p, &self.dir) {
            return write_error(400, format!("{e:#}"));
        }
        let want = act.confirm_word(&p);
        if !want.is_empty() && jr.confirm.trim() != want {
            return write_error(400, format!("type {want:?} to confirm"));
        }

        let _guard = lock(&self.start);
        let ctx = &req.ctx;
        if !act.read_only {
            let jobs = match self.jobs.list(ctx) {
                Ok(j) => j,
                Err(e) => return write_error(500, format!("{e:#}")),
            };
            if let Some(j) =
                jobs.iter().find(|j| j.state == "running" && find(&j.action, true).is_none_or(|o| !o.read_only))
            {
                return write_json(
                    409,
                    &json!({"error": format!("wait for the running job to finish: {}", j.title), "job": j}),
                );
            }
        }
        let id = match self.new_id() {
            Ok(id) => id,
            Err(e) => return write_error(500, format!("{e:#}")),
        };
        let password_file = self.password_file(&id).display().to_string();
        let args = match act.args(&p, &mut |kind, value| self.write_secret(&id, kind, value), &password_file) {
            Ok(a) => a,
            Err(e) => return write_error(400, format!("{e:#}")),
        };
        if act.secret
            && let Err(e) = self.prepare_secrets()
        {
            return write_error(500, format!("{e:#}"));
        }
        let title = act.title_for(&p);
        if let Err(e) = self.jobs.start(ctx, &id, act.id, &title, &args) {
            return write_error(500, format!("{e:#}"));
        }
        let _ = self.jobs.prune(ctx);
        let job = JobInfo {
            id,
            action: act.id.into(),
            title,
            state: "running".into(),
            exit_code: 0,
            created: crate::status::rfc3339(self.now()),
            status: String::new(),
        };
        write_json(202, &json!({"job": job}))
    }

    /// Where a Secret job writes its password.
    fn password_file(&self, id: &str) -> PathBuf {
        self.secrets.join(format!("{id}.password"))
    }

    /// Return a finished Secret job's password once and delete it. It is a
    /// POST (with the CSRF header) so that it cannot be triggered by a
    /// cross-site page or prefetched.
    fn job_secret(&self, id: &str) -> Response {
        if !JOB_ID_RE.is_match(id) {
            return write_error(400, "invalid job id");
        }
        let p = self.password_file(id);
        let Ok(data) = std::fs::read_to_string(&p) else {
            return write_error(
                404,
                "no password for this job: it was already shown, expired after an hour, or the job failed",
            );
        };
        if let Err(e) = std::fs::remove_file(&p) {
            return write_error(500, format!("delete the password file: {e}"));
        }
        write_json(200, &json!({"password": data.trim()}))
    }

    /// Store a download URL or a new password for a job in a private file
    /// that vttctl deletes after reading (--url-file, --password-file), so
    /// it never appears in argv, logs or job metadata.
    fn write_secret(&self, id: &str, kind: &str, value: &str) -> anyhow::Result<String> {
        self.prepare_secrets()?;
        let p = self.secrets.join(format!("{id}.{kind}"));
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&p)
            .with_context(|| format!("create {}", p.display()))?;
        f.write_all(format!("{value}\n").as_bytes())?;
        Ok(p.display().to_string())
    }

    /// Create the private secrets directory and remove job files (URLs,
    /// passwords) older than an hour.
    fn prepare_secrets(&self) -> anyhow::Result<()> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.secrets)
            .with_context(|| format!("create {}", self.secrets.display()))?;
        let now = std::time::SystemTime::from(self.now());
        for e in std::fs::read_dir(&self.secrets)?.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if !n.ends_with(".url") && !n.ends_with(".password") && !n.ends_with(".newpassword") {
                continue;
            }
            if let Ok(m) = e.metadata().and_then(|m| m.modified())
                && now.duration_since(m).is_ok_and(|d| d > Duration::from_secs(3600))
            {
                let _ = std::fs::remove_file(e.path());
            }
        }
        Ok(())
    }

    /// The last `vttctl troubleshoot` report.
    fn troubleshoot_report(&self) -> Response {
        let Some(dir) = &self.reports else { return write_error(404, "no troubleshooting report yet") };
        match std::fs::read(dir.join(crate::troubleshoot::REPORT_FILE)) {
            Ok(b) => Response::json(200, String::from_utf8_lossy(&b).into_owned()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => write_error(404, "no troubleshooting report yet"),
            Err(e) => write_error(500, e),
        }
    }

    /// The last report's screenshot.
    fn troubleshoot_screenshot(&self) -> Response {
        match self.reports.as_ref().and_then(|d| std::fs::read(d.join(crate::troubleshoot::SCREENSHOT_FILE)).ok()) {
            Some(b) => Response::status(200).header("Content-Type", "image/png").bytes(b),
            None => write_error(404, "no screenshot"),
        }
    }
}

fn vendor(name: &str) -> Response {
    let Some((_, ct)) = VENDOR_TYPES.iter().find(|(n, _)| *n == name) else {
        return httpd::error(404, "404 page not found");
    };
    let Some(data) = crate::assets::web(&format!("vendor/{name}")) else {
        return httpd::error(404, "404 page not found");
    };
    // Embedded in this binary: they change only with vttctl itself, so the
    // browser keeps them for a day instead of fetching them every time.
    Response::status(200)
        .header("Content-Type", *ct)
        .header("Cache-Control", "private, max-age=86400")
        .bytes(data.to_vec())
}

/// Security headers on every answer, and the CSRF check on every request
/// that changes state.
fn guard(req: &mut Request<'_>, next: impl FnOnce(&mut Request<'_>) -> Response) -> Response {
    let mut resp = if req.method != "GET"
        && req.method != "HEAD"
        && (req.header_or_empty(CSRF_HEADER) != "vttctl" || req.header_or_empty("Sec-Fetch-Site") == "cross-site")
    {
        write_error(403, format!("missing {CSRF_HEADER} header"))
    } else {
        next(req)
    };
    if resp.get_header("Cache-Control").is_none() {
        resp.headers.push(("Cache-Control".into(), "no-store".into()));
    }
    for (k, v) in [("X-Content-Type-Options", "nosniff"), ("X-Frame-Options", "DENY")] {
        resp.headers.retain(|(h, _)| !h.eq_ignore_ascii_case(k));
        resp.headers.push((k.into(), v.into()));
    }
    resp
}

/// Turns an error into the `{"error": ...}` answer.
fn err500(e: anyhow::Error) -> Response {
    write_error(500, format!("{e:#}"))
}
