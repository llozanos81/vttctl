//! The state shared by every command (port of `internal/cli/app.go`): the
//! runner, streams, configuration, logger, prompter and Docker client, and
//! the steps many commands share (setup, the installation lock, the files
//! `docker compose up` needs).

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result, anyhow, bail};

use crate::backup;
use crate::cloudflare;
use crate::config::{self, Config, Paths};
use crate::ctx::Ctx;
use crate::docker;
use crate::execx::{self, Input, Out, Runner};
use crate::foundry;
use crate::home;
use crate::lock;
use crate::logx::{LogFile, Logger};
use crate::netip::Prefix;
use crate::prompt::{self, Prompter};
use crate::selfupdate;
use crate::status;
use crate::traefik;

/// Help group of the setup commands.
pub const GROUP_SETUP: &str = "setup";
/// Help group of the release commands.
pub const GROUP_RELEASE: &str = "release";
/// Help group of the commands that run FoundryVTT.
pub const GROUP_RUN: &str = "run";
/// Help group of the backup commands.
pub const GROUP_DATA: &str = "data";
/// Help group of the information commands.
pub const GROUP_INFO: &str = "info";

/// Renders a page for `vttctl troubleshoot --screenshot` (tests replace
/// Chromium).
pub type ScreenshotFn = Arc<dyn Fn(&Ctx, &str, &Path) -> Result<()> + Send + Sync>;

/// The clock.
pub type Clock = Arc<dyn Fn() -> jiff::Timestamp + Send + Sync>;

/// The latest vttctl release, cached by the /admin agent.
#[derive(Default)]
pub struct Latest {
    /// When it was last asked.
    pub at: Option<jiff::Timestamp>,
    /// The tag.
    pub tag: String,
}

/// The dependencies shared by all commands. Tests replace the runner,
/// streams, URLs and clock.
pub struct App {
    /// Runs programs (docker).
    pub runner: Arc<dyn Runner>,
    /// Standard input.
    pub stdin: Input,
    /// Standard output.
    pub stdout: Out,
    /// Standard error (log lines and prompts).
    pub stderr: Out,
    /// Receives a copy of every log line; `None` means
    /// `~/.vttctl/logs/vttctl.log`.
    pub log_file: Option<Out>,
    /// The clock.
    pub now: Clock,
    /// The time zone for dates in file names and messages (UTC in tests).
    pub tz: jiff::tz::TimeZone,
    /// vttctl's version.
    pub version: String,
    /// Color log lines.
    pub color: bool,
    /// Whether standard output is a terminal (generated passwords are shown
    /// there, otherwise saved to a private file).
    pub stdout_tty: bool,
    /// Ask questions on the process's terminal (otherwise on `stdin`, never
    /// interactive unless `interactive` is set).
    pub stdio_prompt: bool,
    /// Make the prompter on `stdin` interactive (tests).
    pub interactive: bool,
    /// Where `status` finds this server's public address.
    pub public_ip_url: String,
    /// Overrides http://localhost:<NGINX_PROD_PORT>/api/status.
    pub status_url: String,
    /// Overrides Cloudflare's address list API (tests).
    pub cloudflare_url: String,
    /// Override GitHub's latest-release API (tests).
    pub release_api: String,
    /// Overrides the release download directory (tests).
    pub release_base: String,
    /// Overrides the DNS-over-HTTPS resolver of `troubleshoot` (tests).
    pub doh_url: String,
    /// Overrides the trusted certificates of `troubleshoot` (tests).
    pub root_certs: Option<Arc<rustls::RootCertStore>>,
    /// Overrides Chromium for `troubleshoot --screenshot` (tests).
    pub screenshot: Option<ScreenshotFn>,
    /// The running binary, copied into the home for the Compose services;
    /// `None` skips the copy (tests).
    pub executable: Option<fn() -> io::Result<PathBuf>>,
    /// Whether this process may replace itself with a newer
    /// `~/.vttctl/bin/vttctl` (off in tests).
    pub exec: bool,
    /// The command-line arguments, without the program name.
    pub args: Vec<String>,
    /// Resolves a host name (tests replace it).
    pub lookup_host: fn(&Ctx, &str) -> Result<Vec<String>>,
    /// Whether a program answers on a local TCP port (tests replace it).
    pub port_answers: fn(u16) -> bool,

    /// --home.
    pub home_flag: String,
    /// --yes.
    pub yes: bool,
    /// --debug.
    pub debug: bool,

    /// The latest release, cached by the /admin agent.
    pub latest: Arc<Mutex<Latest>>,

    /// The home's paths.
    pub paths: Paths,
    /// The configuration (defaults when .env is missing or invalid).
    pub cfg: Config,
    /// Why .env could not be loaded.
    pub cfg_err: Option<anyhow::Error>,
    /// The logger.
    pub log: Arc<Logger>,
    /// Whether setup ran (errors are then logged).
    pub set_up: bool,
    /// Asks questions.
    pub prompt: Prompter,
    /// Runs docker.
    pub docker: Arc<docker::Client>,

    lock: Option<lock::Lock>,
}

/// Whether something accepts TCP connections on 127.0.0.1:`port`.
pub fn port_answers(port: u16) -> bool {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(1)).is_ok()
}

fn current_exe() -> io::Result<PathBuf> {
    std::env::current_exe()
}

impl App {
    /// An App wired to the real system.
    pub fn new(version: &str) -> Self {
        use std::io::IsTerminal;
        let mut a = App::test(version, Arc::new(execx::Os));
        a.stdin = Input::stdin();
        a.stdout = Out::stdout();
        a.stderr = Out::stderr();
        a.log_file = None;
        a.tz = jiff::tz::TimeZone::system();
        a.color = io::stderr().is_terminal();
        a.stdout_tty = io::stdout().is_terminal();
        a.stdio_prompt = true;
        a.public_ip_url = "https://4.ident.me".into();
        a.executable = Some(current_exe);
        a.exec = true;
        a.args = std::env::args().skip(1).collect();
        a
    }

    /// An App for tests: the given runner, empty input, discarded output
    /// and log file, no delegation and no binary copy.
    pub fn test(version: &str, runner: Arc<dyn Runner>) -> Self {
        let paths = Paths::default();
        let cfg = Config::defaults();
        let docker = Arc::new(docker::Client::new(Arc::clone(&runner), paths.clone(), cfg.clone()));
        App {
            runner,
            stdin: Input::new(io::empty()),
            stdout: Out::sink(),
            stderr: Out::sink(),
            log_file: Some(Out::sink()),
            now: Arc::new(jiff::Timestamp::now),
            tz: jiff::tz::TimeZone::UTC,
            version: version.to_string(),
            color: false,
            stdout_tty: false,
            stdio_prompt: false,
            interactive: false,
            public_ip_url: String::new(),
            status_url: String::new(),
            cloudflare_url: String::new(),
            release_api: String::new(),
            release_base: String::new(),
            doh_url: String::new(),
            root_certs: None,
            screenshot: None,
            executable: None,
            exec: false,
            args: Vec::new(),
            lookup_host: crate::troubleshoot::lookup_host,
            port_answers,
            home_flag: String::new(),
            yes: false,
            debug: false,
            latest: Arc::new(Mutex::new(Latest::default())),
            paths,
            cfg,
            cfg_err: None,
            log: Arc::new(Logger::new(io::sink(), false, false)),
            set_up: false,
            prompt: Prompter::new(io::empty(), io::sink(), false),
            docker,
            lock: None,
        }
    }

    /// The current time.
    pub fn now(&self) -> jiff::Timestamp {
        (self.now)()
    }

    /// Resolve the home, load .env and prepare the logger, lock, prompter
    /// and Docker client before a command runs (`path` is the command
    /// without the program name, e.g. "backup list").
    pub fn setup(&mut self, path: &str, needs_env: bool) -> Result<()> {
        let h = config::resolve_home(&self.home_flag)?;
        self.paths = Paths::new(h);
        self.delegate().with_context(|| format!("run {}", self.paths.agent_binary().display()))?;
        let file: Box<dyn Write + Send> = match &self.log_file {
            Some(o) => Box::new(o.clone()),
            None => Box::new(LogFile::new(self.paths.log_file())),
        };
        self.log = Arc::new(Logger::new(self.stderr.clone(), self.color, self.debug).with_file(file, path));
        self.set_up = true;
        self.take_lock(path)?;
        self.prompt = if self.stdio_prompt {
            Prompter::stdio(self.yes)
        } else {
            let mut p = Prompter::new(self.stdin.clone(), self.stderr.clone(), self.yes);
            p.interactive = self.interactive;
            p
        };
        let (cfg, err) = config::load(&self.paths.env());
        self.cfg = cfg;
        self.cfg_err = err.err();
        if needs_env && let Some(e) = &self.cfg_err {
            if config::is_not_found(e) {
                bail!(
                    "{} not found; run `vttctl validate` first (or `vttctl migrate --from <old vttctl dir>`)",
                    self.paths.env().display()
                );
            }
            return Err(anyhow!("{e:#}"));
        }
        self.new_docker();
        Ok(())
    }

    /// Whether .env is missing.
    pub fn env_missing(&self) -> bool {
        self.cfg_err.as_ref().is_some_and(config::is_not_found)
    }

    /// Serialise commands that change the installation (see `lock`). The
    /// holder is described by the command name only: arguments may be
    /// secrets, like a timed download URL.
    fn take_lock(&mut self, name: &str) -> Result<()> {
        self.close();
        let first = name.split(' ').next().unwrap_or("");
        if READ_ONLY.contains(&name) || name.is_empty() || first == "help" {
            return Ok(());
        }
        if fs::metadata(&self.paths.home).is_err() {
            return Ok(()); // nothing installed yet: nothing to protect
        }
        self.lock = Some(lock::acquire(&self.paths.lock_file(), &format!("vttctl {name}"))?);
        Ok(())
    }

    /// Release what the last command held. main calls it before exiting.
    pub fn close(&mut self) {
        self.lock = None;
    }

    /// Rebuild the Docker client for the current configuration.
    pub fn new_docker(&mut self) {
        let runner: Arc<dyn Runner> = if self.debug {
            let log = Arc::clone(&self.log);
            Arc::new(execx::Traced {
                inner: Arc::clone(&self.runner),
                log: Box::new(move |l| log.debug(format!("$ {l}"))),
            })
        } else {
            Arc::clone(&self.runner)
        };
        let mut d = docker::Client::new(runner, self.paths.clone(), self.cfg.clone());
        d.stdin = Some(self.stdin.clone());
        d.stdout = self.stdout.clone();
        d.stderr = self.stderr.clone();
        d.stdio = self.stdio_prompt;
        if self.cfg.cloudflare_only
            && let Ok(l) = cloudflare::load(&self.paths.cloudflare_ips())
        {
            d.cloudflare = l.strings();
        }
        self.docker = Arc::new(d);
    }

    /// Re-read .env after a command changed it.
    pub fn reload_config(&mut self) -> Result<()> {
        let (cfg, err) = config::load(&self.paths.env());
        err?;
        self.cfg = cfg;
        self.cfg_err = None;
        self.new_docker();
        Ok(())
    }

    /// FoundryVTT's status URL.
    pub fn status_url(&self) -> String {
        if !self.status_url.is_empty() {
            return self.status_url.clone();
        }
        format!("http://localhost:{}/api/status", self.cfg.nginx_prod_port)
    }

    /// FoundryVTT's status.
    pub fn fetch_status(&self, ctx: &Ctx) -> status::Status {
        status::fetch(ctx, &self.status_url(), self.now())
    }

    /// Prepare everything `docker compose up` needs: directories, managed
    /// assets, the login files, the external volume and network.
    pub fn ensure_runtime(&mut self, ctx: &Ctx) -> Result<()> {
        home::ensure_dirs(&self.paths)?;
        let written = home::sync_assets(&self.paths).context("write managed files")?;
        for w in written {
            self.log.debug(format!("Updated {}", w.display()));
        }
        self.ensure_login(&self.backups_login())?;
        if self.cfg.web_admin {
            self.ensure_login(&self.admin_login())?;
        }
        self.install_agent_binary().context("install vttctl for the auth and agent services")?;
        let cf = self.cloudflare_list()?;
        self.write_source_rules(&cf.ranges).context("write the nginx source rules")?;
        self.write_traefik_files(&cf.ranges).context("write Traefik configuration")?;
        // Without index.html nginx answers /backups with 403 until the first
        // backup exists.
        if !self.paths.backups().join("index.html").exists() {
            let v = self.cfg.default_ver.clone();
            self.refresh_backups(&v).context("write backups page")?;
        }
        if self
            .docker
            .ensure_volume(ctx, docker::VOLUME)
            .with_context(|| format!("create volume {}", docker::VOLUME))?
        {
            self.log.info(format!("Created Docker volume {}.", docker::VOLUME));
        }
        if self
            .docker
            .ensure_network(ctx, docker::NETWORK)
            .with_context(|| format!("create network {}", docker::NETWORK))?
        {
            self.log.info(format!("Created Docker network {}.", docker::NETWORK));
        }
        // Another Traefik's network belongs to it: never create it.
        let n = &self.cfg.traefik_network;
        if self.cfg.traefik == config::TRAEFIK_EXTERNAL && n != docker::NETWORK && !self.docker.network_exists(ctx, n) {
            bail!("TRAEFIK_NETWORK {n} does not exist: start your Traefik, or run `vttctl traefik setup`");
        }
        Ok(())
    }

    /// The saved Cloudflare address list, or the built-in one.
    pub fn cloudflare_list(&self) -> Result<cloudflare::List> {
        cloudflare::load(&self.paths.cloudflare_ips())
            .map_err(|e| anyhow!("{e:#}: fix it with `vttctl cloudflare set` or `vttctl cloudflare update`"))
    }

    /// Write the nginx includes for CLOUDFLARE_ONLY. With TRAEFIK=managed
    /// the managed Traefik checks the source instead, because nginx only
    /// sees Traefik's address.
    fn write_source_rules(&self, cf: &[Prefix]) -> Result<()> {
        let nginx = self.cfg.cloudflare_only && self.cfg.traefik != config::TRAEFIK_MANAGED;
        fs::create_dir_all(self.paths.nginx_includes())?;
        write_if_changed(&self.paths.nginx_sources_http(), &cloudflare::nginx_http(nginx, cf))?;
        write_if_changed(&self.paths.nginx_sources_server(), &cloudflare::nginx_server(nginx, cf))
    }

    /// Write the Compose override for the TRAEFIK mode and, for the managed
    /// Traefik, its routes and certificate directory.
    fn write_traefik_files(&self, cf: &[Prefix]) -> Result<()> {
        write_if_changed(&self.paths.compose_traefik(), &traefik::override_file(&self.cfg, cf)?)?;
        if self.cfg.traefik != config::TRAEFIK_MANAGED {
            return Ok(());
        }
        fs::create_dir_all(self.paths.traefik_dynamic())?;
        // acme.json holds the Let's Encrypt account key: keep it private.
        let acme = self.paths.traefik_acme();
        fs::create_dir_all(&acme)?;
        fs::set_permissions(&acme, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
        write_if_changed(&self.paths.traefik_dynamic().join("vttctl.yml"), &traefik::dynamic(&self.cfg, cf)?)
    }

    /// The version recorded for `~/.vttctl/bin/vttctl`.
    pub fn home_binary_version(&self) -> String {
        fs::read_to_string(self.paths.agent_binary_version()).map(|s| s.trim().to_string()).unwrap_or_default()
    }

    /// Copy this vttctl into `~/.vttctl/bin` for the Compose auth and agent
    /// services, so they always run the same version as the CLI.
    pub fn install_agent_binary(&self) -> Result<()> {
        let Some(exe) = self.executable else { return Ok(()) };
        let me = fs::canonicalize(exe()?)?;
        let dst = self.paths.agent_binary();
        if me == dst {
            return Ok(());
        }
        // Never replace a newer release installed by `self-update` (from
        // /admin, which cannot update this copy).
        let have = self.home_binary_version();
        if selfupdate::newer(&have, &self.version) {
            self.log.warn(format!(
                "{} is vttctl {have}, newer than this vttctl {}: keeping it. Update this copy with `vttctl self-update`.",
                dst.display(),
                self.version
            ));
            return Ok(());
        }
        if is_dynamic_elf(&me).unwrap_or(false) {
            self.log.warn(
                "This vttctl is dynamically linked, but the login service and the /admin agent run it in minimal containers. \
                 Install a release binary or rebuild it static (make build), or /admin and /backups will not work.",
            );
            return Ok(());
        }
        let want = fs::read(&me)?;
        if fs::read(&dst).is_ok_and(|have| have == want) {
            return Ok(());
        }
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        self.log.debug(format!("Installing {} for the backups agent", dst.display()));
        config::write_file_atomic(&dst, &want, 0o755)?;
        config::write_file_atomic(&self.paths.agent_binary_version(), format!("{}\n", self.version).as_bytes(), 0o644)
    }

    /// The major version used to style the backups page.
    pub fn page_major(&self, version: &str) -> i64 {
        for v in [version, self.cfg.default_ver.as_str()] {
            if !v.is_empty()
                && let Ok(m) = foundry::major(v)
            {
                return m;
            }
        }
        13
    }

    /// Rewrite the /backups index.html and metadata.json.
    pub fn refresh_backups(&self, version: &str) -> Result<()> {
        backup::refresh(&self.paths.backups(), &self.cfg.public_url(), self.page_major(version), &self.version)
    }

    /// Find a backup by path or by name in the backups directory.
    pub fn resolve_backup(&self, arg: &str) -> Result<PathBuf> {
        if fs::metadata(arg).is_ok() {
            return Ok(std::path::absolute(arg)?);
        }
        let base = Path::new(arg).file_name().map(PathBuf::from).unwrap_or_default();
        let p = self.paths.backups().join(base);
        if fs::metadata(&p).is_err() {
            bail!("backup {arg:?} not found (looked in {})", self.paths.backups().display());
        }
        Ok(p)
    }

    /// Pick a version from `candidates`: the argument, an interactive menu,
    /// or DEFAULT_VER with --yes.
    pub fn choose_version(&mut self, arg: &str, candidates: &[String], what: &str) -> Result<String> {
        if !arg.is_empty() {
            if let Some(v) = candidates.iter().find(|v| *v == arg) {
                return Ok(v.clone());
            }
            bail!("version {arg} is not available (available: {})", or_none(candidates));
        }
        if candidates.is_empty() {
            bail!("no versions available to {what}");
        }
        if !self.prompt.interactive {
            if self.yes && !self.cfg.default_ver.is_empty() {
                let d = self.cfg.default_ver.clone();
                return self.choose_version(&d, candidates, what);
            }
            bail!("pass the version to {what} as an argument (available: {})", or_none(candidates));
        }
        let d = self.cfg.default_ver.clone();
        let i = self.prompt.choose(&format!("Select the FoundryVTT version to {what}:"), candidates, &d)?;
        Ok(candidates[i].clone())
    }

    /// Ask to confirm; no is [`prompt::Error::Cancelled`].
    pub fn confirm_or_cancel(&mut self, question: &str) -> Result<()> {
        if self.prompt.confirm(question)? { Ok(()) } else { Err(prompt::Error::Cancelled.into()) }
    }

    /// Write a line to standard output.
    pub fn out(&self, s: impl AsRef<str>) {
        let mut o = self.stdout.clone();
        let _ = o.write_all(s.as_ref().as_bytes());
    }

    /// Write a line to standard error.
    pub fn err(&self, s: impl AsRef<str>) {
        let mut o = self.stderr.clone();
        let _ = o.write_all(s.as_ref().as_bytes());
    }

    /// The User-Agent of vttctl's own requests.
    pub fn user_agent(&self) -> String {
        format!("vttctl/{}", self.version)
    }

    /// Run `~/.vttctl/bin/vttctl` instead of this binary when that one is
    /// a newer release (installed by `self-update` from /admin), so that an
    /// old copy on PATH never rewrites the managed files with older ones.
    fn delegate(&self) -> Result<()> {
        if !self.exec || std::env::var_os(ENV_NO_DELEGATE).is_some_and(|v| !v.is_empty()) {
            return Ok(());
        }
        let Some((bin, me)) = self.delegate_to() else { return Ok(()) };
        self.err(format!(
            "Note: {} is vttctl {}, older than {} ({}): running that one. Update this copy with `vttctl self-update`.\n",
            me.display(),
            self.version,
            bin.display(),
            self.home_binary_version()
        ));
        use std::os::unix::process::CommandExt;
        Err(self.delegate_command(&bin, &me).exec().into())
    }

    /// The newer binary to run instead of this one, and this one's path.
    pub(super) fn delegate_to(&self) -> Option<(PathBuf, PathBuf)> {
        let exe = self.executable?;
        let home = self.home_binary_version();
        if !selfupdate::newer(&home, &self.version) {
            return None;
        }
        let me = exe().and_then(fs::canonicalize).ok()?;
        let bin = self.paths.agent_binary();
        if me == bin {
            return None;
        }
        use std::os::unix::fs::PermissionsExt;
        let runs = fs::metadata(&bin).is_ok_and(|m| m.permissions().mode() & 0o111 != 0);
        runs.then_some((bin, me))
    }

    /// This command line with `bin`, which then does not delegate again.
    pub(super) fn delegate_command(&self, bin: &Path, me: &Path) -> std::process::Command {
        let mut c = std::process::Command::new(bin);
        c.args(&self.args).env(ENV_NO_DELEGATE, "1").env(ENV_PATH_BINARY, me);
        c
    }
}

/// Set when vttctl runs a newer `~/.vttctl/bin/vttctl` in its place, so
/// that one does not delegate again.
pub const ENV_NO_DELEGATE: &str = "VTTCTL_NO_DELEGATE";
/// The vttctl on PATH that delegated, so `self-update` can replace it.
pub const ENV_PATH_BINARY: &str = "VTTCTL_PATH_BINARY";

/// The commands that only read, so they run while another command changes
/// the installation. Every other command takes the lock: a new command is
/// serialised unless it is added here.
pub const READ_ONLY: &[&str] = &[
    "admin",
    "attach",
    "backup inspect",
    "backup list",
    "cloudflare",
    "config",
    "dev",
    "dev diff",
    "diag",
    "docs",
    "info",
    "logs",
    "monitor",
    "serve",
    "serve-auth",
    "service",
    "status",
    "system",
    "traefik",
    "troubleshoot",
    "version",
    "web",
];

/// Write `data` atomically (mode 0644) unless the file already has it.
pub fn write_if_changed(path: &Path, data: &[u8]) -> Result<()> {
    if fs::read(path).is_ok_and(|cur| cur == data) {
        return Ok(());
    }
    config::write_file_atomic(path, data, 0o644)
}

/// Whether an ELF executable needs a dynamic loader (has a PT_INTERP
/// program header).
pub fn is_dynamic_elf(path: &Path) -> Result<bool> {
    let b = fs::read(path)?;
    if b.len() < 0x34 || &b[..4] != b"\x7fELF" {
        bail!("{} is not an ELF file", path.display());
    }
    let wide = b[4] == 2;
    let le = b[5] == 1;
    let num = |off: usize, n: usize| -> Option<u64> {
        let s = b.get(off..off + n)?;
        let mut v = 0u64;
        for i in 0..n {
            let byte = if le { s[n - 1 - i] } else { s[i] };
            v = (v << 8) | u64::from(byte);
        }
        Some(v)
    };
    let (phoff, phentsize, phnum) =
        if wide { (num(0x20, 8), num(0x36, 2), num(0x38, 2)) } else { (num(0x1c, 4), num(0x2a, 2), num(0x2c, 2)) };
    let (Some(phoff), Some(size), Some(count)) = (phoff, phentsize, phnum) else {
        bail!("{}: truncated ELF header", path.display())
    };
    for i in 0..count {
        let off = usize::try_from(phoff + i * size).unwrap_or(usize::MAX);
        if num(off, 4) == Some(3) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// "a, b" or "none".
pub fn or_none(vs: &[String]) -> String {
    if vs.is_empty() { "none".into() } else { vs.join(", ") }
}

/// Split a comma-separated list, dropping empty items.
pub fn split_list(s: &str) -> Vec<String> {
    s.split(',').map(str::trim).filter(|f| !f.is_empty()).map(String::from).collect()
}

/// "N/A" for an empty string.
pub fn or_na(s: &str) -> String {
    if s.is_empty() { "N/A".into() } else { s.to_string() }
}

/// A fresh name in `dir`: `prefix`, random hex, `suffix` (like Go's
/// os.CreateTemp patterns), so temporary files stay under the home.
pub fn temp_path(dir: &Path, prefix: &str, suffix: &str) -> PathBuf {
    let rand = backup::htpasswd::random_bytes(6).unwrap_or_else(|_| std::process::id().to_be_bytes().to_vec());
    let hex: String = rand.iter().map(|b| format!("{b:02x}")).collect();
    dir.join(format!("{prefix}{hex}{suffix}"))
}

/// Removes a temporary file or directory when dropped.
pub struct Cleanup(pub PathBuf);

impl Drop for Cleanup {
    fn drop(&mut self) {
        if self.0.is_dir() {
            let _ = fs::remove_dir_all(&self.0);
        } else {
            let _ = fs::remove_file(&self.0);
        }
    }
}
