//! Wraps the docker CLI and the Compose v2 plugin. Every call passes
//! arguments as argv, never through a shell. Contract names live here.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use serde::{Deserialize, Serialize};
use sha2::Digest;

use crate::config::{Config, Paths, TRAEFIK_MANAGED, write_file_atomic};
use crate::ctx::Ctx;
use crate::encoding::{base64_encode, hex};
use crate::execx::{Capture, Cmd, Input, Out, Runner};

/// Production Compose project.
pub const PROD_PROJECT: &str = "foundryvtt_prod";
/// Development Compose project.
pub const DEV_PROJECT: &str = "foundryvtt_dev";
/// Production user data volume.
pub const VOLUME: &str = "foundryvtt_UserData";
/// Development user data volume.
pub const DEV_VOLUME: &str = "foundryvtt_dev_UserData";
/// External network shared with nginx (and Traefik).
pub const NETWORK: &str = "frontend";
/// Image repository of the FoundryVTT images.
pub const IMAGE_REPO: &str = "foundryvtt";
/// Busybox for volume work and host commands, pinned by digest (keep in
/// step with the Compose files).
pub const BUSYBOX_IMAGE: &str =
    "busybox:1.37.0@sha256:5b0da975d434fb4475a57a353c505122dffbe8b066b7414a3a4391e20bc41028";
/// Runs the vttctl agent and admin jobs: provides the docker CLI and the
/// Compose plugin.
pub const AGENT_IMAGE: &str =
    "docker:29.10.2-cli@sha256:cc8dfc3346c62e18fef4a763004e6a4a09edbe23c2796b5a531bc416fea27439";
/// FoundryVTT service.
pub const APP_SERVICE: &str = "app";
/// nginx service.
pub const WEB_SERVICE: &str = "web";
/// Login service.
pub const AUTH_SERVICE: &str = "auth";
/// D&D Beyond proxy service.
pub const DDB_SERVICE: &str = "ddb";
/// Home of the foundry user in the image.
pub const CONTAINER_HOME: &str = "/home/foundry";
/// Compose profile of the managed Traefik (must match `traefik::PROFILE`).
pub const TRAEFIK_PROFILE: &str = "traefik";
/// Compose profile of the /admin agent.
pub const AGENT_PROFILE: &str = "agent";
/// Compose service of the /admin agent.
pub const AGENT_SERVICE: &str = "agent";
/// Label Compose puts on every container: the project.
pub const COMPOSE_PROJECT_LABEL: &str = "com.docker.compose.project";
/// Label Compose puts on every container: the service.
pub const COMPOSE_SERVICE_LABEL: &str = "com.docker.compose.service";
/// Marks the short-lived containers that run commands on the host.
pub const HOST_LABEL: &str = "io.vttctl.host";
/// Marks admin job containers (value: the job ID).
pub const JOB_LABEL: &str = "io.vttctl.job";
/// The catalog action of a job or terminal.
pub const JOB_ACTION_LABEL: &str = "io.vttctl.action";
/// The title of a job.
pub const JOB_TITLE_LABEL: &str = "io.vttctl.title";
/// Marks the containers of /admin terminal sessions.
pub const TERMINAL_LABEL: &str = "io.vttctl.terminal";
/// How many saved job logs ~/.vttctl/logs/jobs keeps.
pub const MAX_JOB_LOGS: usize = 500;

/// The image reference of a FoundryVTT version.
pub fn image(version: &str) -> String {
    format!("{IMAGE_REPO}:{version}")
}

/// The base64 VARS value decoded by the container entrypoint.
pub fn vars(c: &Config) -> String {
    base64_encode(
        format!("FQDN={}\nPROXY_PORT={}\nUPNP=false\nPROXY_SSL={}\n", c.fqdn(), c.public_prod_port, c.ssl_enabled)
            .as_bytes(),
    )
}

/// The VARS of the development instance: plain HTTP on NGINX_DEV_PORT.
pub fn dev_vars(c: &Config) -> String {
    base64_encode(
        format!("FQDN={}\nPROXY_PORT={}\nUPNP=false\nPROXY_SSL=false\n", c.fqdn(), c.nginx_dev_port).as_bytes(),
    )
}

/// The Docker socket path to mount (a host path): `VTTCTL_DOCKER_SOCKET`
/// inside agent and job containers, `DOCKER_HOST=unix://…`, or the default.
pub fn socket() -> String {
    if let Ok(s) = std::env::var("VTTCTL_DOCKER_SOCKET")
        && !s.is_empty()
    {
        return s;
    }
    if let Ok(h) = std::env::var("DOCKER_HOST")
        && let Some(p) = h.strip_prefix("unix://")
    {
        return p.to_string();
    }
    "/var/run/docker.sock".into()
}

/// The group owning the Docker socket (`VTTCTL_DOCKER_GID` wins).
pub fn socket_gid(path: &str) -> u32 {
    if let Ok(g) = std::env::var("VTTCTL_DOCKER_GID")
        && let Ok(g) = g.parse()
    {
        return g;
    }
    std::fs::metadata(path).map(|m| m.gid()).unwrap_or(0)
}

/// The group that owns the Docker socket.
pub fn socket_group() -> u32 {
    socket_gid(&socket())
}

/// SHA-256 of the files' contents, or "" if one is missing or unreadable.
pub fn files_hash(paths: &[PathBuf]) -> String {
    let mut h = sha2::Sha256::new();
    for p in paths {
        let Ok(mut f) = std::fs::File::open(p) else { return String::new() };
        if std::io::copy(&mut f, &mut h).is_err() {
            return String::new();
        }
    }
    hex(&h.finalize())
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn first_line(out: &[u8]) -> String {
    String::from_utf8_lossy(out).trim().lines().next().unwrap_or("").to_string()
}

/// Runs docker commands for one vttctl home.
#[derive(Clone)]
pub struct Client {
    /// Runs the docker CLI.
    pub runner: Arc<dyn Runner>,
    /// The home.
    pub paths: Paths,
    /// Its configuration.
    pub cfg: Config,
    /// Attached to interactive commands.
    pub stdin: Option<Input>,
    /// Interactive commands (`exec -it`, the shell) get this process's own
    /// terminal instead of `stdin`, `stdout` and `stderr`: docker refuses
    /// `-it` when its input is a pipe.
    pub stdio: bool,
    /// Streamed command output.
    pub stdout: Out,
    /// Streamed command errors.
    pub stderr: Out,
    /// The CLOUDFLARE_ONLY address list: the login service trusts these
    /// proxies' X-Forwarded-For when CLOUDFLARE_ONLY is set.
    pub cloudflare: Vec<String>,
    /// Docker socket (host path), see [`socket`].
    pub socket: String,
    /// Its group.
    pub socket_gid: u32,
    /// User and group vttctl runs as.
    pub uid: u32,
    /// See `uid`.
    pub gid: u32,
}

impl Client {
    /// A client for this process: the socket from the environment, the
    /// current user, output to stdout and stderr.
    pub fn new(runner: Arc<dyn Runner>, paths: Paths, cfg: Config) -> Self {
        let sock = socket();
        Client {
            runner,
            paths,
            cfg,
            stdin: Some(Input::stdin()),
            stdout: Out::stdout(),
            stderr: Out::stderr(),
            stdio: true,
            cloudflare: Vec::new(),
            socket_gid: socket_gid(&sock),
            socket: sock,
            uid: rustix::process::getuid().as_raw(),
            gid: rustix::process::getgid().as_raw(),
        }
    }

    fn trusted_proxies(&self) -> String {
        let mut list = self.cfg.trusted_proxies.clone();
        if !self.cfg.cloudflare_only {
            return list;
        }
        for p in &self.cloudflare {
            if !list.is_empty() {
                list.push(',');
            }
            list.push_str(p);
        }
        list
    }

    /// The environment the Compose files interpolate.
    pub fn compose_env(&self) -> Vec<String> {
        let c = &self.cfg;
        let mut profiles = Vec::new();
        if c.web_admin {
            profiles.push(AGENT_PROFILE);
        }
        let mut publish = c.nginx_prod_port.to_string();
        if c.traefik == TRAEFIK_MANAGED {
            profiles.push(TRAEFIK_PROFILE);
            // Plain HTTP stays on this host; players use Traefik's HTTPS.
            publish = format!("127.0.0.1:{publish}");
        }
        vec![
            format!("VARS={}", vars(c)),
            format!("TAG={}", c.default_ver),
            format!("DEV_VARS={}", dev_vars(c)),
            format!("DEV_TAG={}", c.dev_version()),
            format!("FQDN={}", c.fqdn()),
            format!("NGINX_PROD_PORT={}", c.nginx_prod_port),
            format!("NGINX_PROD_PUBLISH={publish}"),
            format!("NGINX_DEV_PORT={}", c.nginx_dev_port),
            format!("FOUNDRY_UID={}", c.foundry_uid),
            format!("FOUNDRY_GID={}", c.foundry_gid),
            format!("VTTCTL_HOME={}", s(&self.paths.home)),
            format!("VTTCTL_UID={}", self.uid),
            format!("VTTCTL_GID={}", self.gid),
            format!("DOCKER_SOCKET={}", self.socket),
            format!("DOCKER_GID={}", self.socket_gid),
            format!("COMPOSE_PROFILES={}", profiles.join(",")),
            format!("TRUSTED_PROXIES={}", self.trusted_proxies()),
            // When the vttctl binary or the nginx config changes, `up -d`
            // recreates the services that use them.
            format!("VTTCTL_BINARY_SHA256={}", files_hash(&[self.paths.agent_binary()])),
            format!("NGINX_CONFIG_SHA256={}", files_hash(&self.paths.nginx_config())),
        ]
    }

    /// Runs `docker args…`, streaming to the client's output.
    pub fn run(&self, ctx: &Ctx, args: Vec<String>, env: Vec<String>) -> anyhow::Result<()> {
        let (mut o, mut e) = (self.stdout.clone(), self.stderr.clone());
        let mut c = Cmd::new("docker", args).stdout(&mut o).stderr(&mut e);
        c.env = env;
        self.runner.run(ctx, c)
    }

    /// Runs `docker args…` and returns its output.
    pub fn output<I, S>(&self, ctx: &Ctx, args: I) -> anyhow::Result<Vec<u8>>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.runner.output(ctx, Cmd::new("docker", args))
    }

    fn succeeds(&self, ctx: &Ctx, args: &[&str]) -> bool {
        self.output(ctx, args.iter().copied()).is_ok()
    }

    /// The project and files; the production project adds the Traefik
    /// override once `vttctl start` generated it.
    pub fn compose_args(&self, dev: bool) -> Vec<String> {
        if dev {
            return vec!["compose".into(), "-p".into(), DEV_PROJECT.into(), "-f".into(), s(&self.paths.compose_dev())];
        }
        let mut args =
            vec!["compose".into(), "-p".into(), PROD_PROJECT.into(), "-f".into(), s(&self.paths.compose_prod())];
        if self.paths.compose_traefik().exists() {
            args.extend(["-f".into(), s(&self.paths.compose_traefik())]);
        }
        args
    }

    /// Runs `docker compose` for the production or development project,
    /// streaming its output.
    pub fn compose(&self, ctx: &Ctx, dev: bool, args: &[&str]) -> anyhow::Result<()> {
        let mut argv = self.compose_args(dev);
        argv.extend(args.iter().map(|a| a.to_string()));
        self.run(ctx, argv, self.compose_env())
    }

    /// The hash Compose computes for a service's configuration (the
    /// `com.docker.compose.config-hash` label).
    pub fn service_config_hash(&self, ctx: &Ctx, dev: bool, service: &str) -> anyhow::Result<String> {
        let mut argv = self.compose_args(dev);
        argv.extend(["config".into(), "--hash".into(), service.into()]);
        let mut c = Cmd::new("docker", argv);
        c.env = self.compose_env();
        let out = self.runner.output(ctx, c)?;
        for line in String::from_utf8_lossy(&out).lines() {
            if let Some((name, hash)) = line.trim().split_once(' ')
                && name == service
            {
                return Ok(hash.trim().to_string());
            }
        }
        bail!("no config hash for service {service}")
    }

    /// The value of a label on a container.
    pub fn container_label(&self, ctx: &Ctx, id: &str, label: &str) -> anyhow::Result<String> {
        let format = format!("{{{{index .Config.Labels {label:?}}}}}");
        let out = self.output(ctx, ["inspect", "--format", &format, id])?;
        Ok(String::from_utf8_lossy(&out).trim().to_string())
    }

    /// The ID of the running container of a Compose service, or "".
    pub fn container(&self, ctx: &Ctx, project: &str, service: &str) -> anyhow::Result<String> {
        let out = self.output(
            ctx,
            [
                "ps".to_string(),
                "--filter".into(),
                format!("label={COMPOSE_PROJECT_LABEL}={project}"),
                "--filter".into(),
                format!("label={COMPOSE_SERVICE_LABEL}={service}"),
                "--format".into(),
                "{{.ID}}".into(),
            ],
        )?;
        Ok(first_line(&out))
    }

    /// Runs a command in a container; with `tty` the terminal is attached.
    pub fn exec(&self, ctx: &Ctx, id: &str, tty: bool, args: &[&str]) -> anyhow::Result<()> {
        let mut argv = vec!["exec".to_string()];
        if tty {
            argv.push("-it".into());
        }
        argv.push(id.into());
        argv.extend(args.iter().map(|a| a.to_string()));
        if tty { self.run_interactive(ctx, argv) } else { self.run(ctx, argv, Vec::new()) }
    }

    fn run_interactive(&self, ctx: &Ctx, argv: Vec<String>) -> anyhow::Result<()> {
        let (mut o, mut e) = (self.stdout.clone(), self.stderr.clone());
        let mut input = self.stdin.clone();
        let mut c = Cmd::new("docker", argv).stdout(&mut o).stderr(&mut e);
        if self.stdio {
            c = c.inherit_stdio();
        } else if let Some(i) = input.as_mut() {
            c = c.stdin(i);
        }
        self.runner.run(ctx, c)
    }

    /// Opens an interactive login shell in a container, starting in `dir`.
    pub fn shell(&self, ctx: &Ctx, id: &str, dir: &str) -> anyhow::Result<()> {
        self.run_interactive(ctx, ["exec", "-it", "-w", dir, id, "/bin/ash", "-l"].map(String::from).to_vec())
    }

    /// Runs a command in a container and returns its output.
    pub fn exec_output(&self, ctx: &Ctx, id: &str, args: &[&str]) -> anyhow::Result<Vec<u8>> {
        self.output(ctx, ["exec", id].iter().chain(args).copied())
    }

    /// Whether an image is present locally.
    pub fn image_exists(&self, ctx: &Ctx, r: &str) -> bool {
        self.succeeds(ctx, &["image", "inspect", "--format", "{{.Id}}", r])
    }

    /// Whether a container (running or stopped) was created from `r`.
    pub fn image_in_use(&self, ctx: &Ctx, r: &str) -> bool {
        self.output(ctx, ["ps".to_string(), "-aq".into(), "--filter".into(), format!("ancestor={r}")])
            .is_ok_and(|o| !String::from_utf8_lossy(&o).trim().is_empty())
    }

    /// The tags of local foundryvtt images, sorted.
    pub fn image_versions(&self, ctx: &Ctx) -> anyhow::Result<Vec<String>> {
        let out = self.output(ctx, ["image", "ls", IMAGE_REPO, "--format", "{{.Tag}}"])?;
        let mut tags: Vec<String> =
            String::from_utf8_lossy(&out).split_whitespace().filter(|t| *t != "<none>").map(String::from).collect();
        tags.sort();
        Ok(tags)
    }

    /// Force-removes a container.
    pub fn remove_container(&self, ctx: &Ctx, id: &str) -> anyhow::Result<()> {
        self.output(ctx, ["rm", "-f", id]).map(drop)
    }

    /// Deletes an image.
    pub fn remove_image(&self, ctx: &Ctx, r: &str) -> anyhow::Result<()> {
        self.output(ctx, ["image", "rm", r]).map(drop)
    }

    /// Creates a named volume if missing; reports whether it did.
    pub fn ensure_volume(&self, ctx: &Ctx, name: &str) -> anyhow::Result<bool> {
        if self.succeeds(ctx, &["volume", "inspect", name]) {
            return Ok(false);
        }
        self.output(ctx, ["volume", "create", name]).map(|_| true)
    }

    /// Whether a named volume exists.
    pub fn volume_exists(&self, ctx: &Ctx, name: &str) -> bool {
        self.succeeds(ctx, &["volume", "inspect", name])
    }

    /// Deletes a named volume.
    pub fn remove_volume(&self, ctx: &Ctx, name: &str) -> anyhow::Result<()> {
        self.output(ctx, ["volume", "rm", name]).map(drop)
    }

    /// Creates a network if missing; reports whether it did.
    pub fn ensure_network(&self, ctx: &Ctx, name: &str) -> anyhow::Result<bool> {
        if self.succeeds(ctx, &["network", "inspect", name]) {
            return Ok(false);
        }
        self.output(ctx, ["network", "create", name]).map(|_| true)
    }

    /// Whether a Docker network exists.
    pub fn network_exists(&self, ctx: &Ctx, name: &str) -> bool {
        self.succeeds(ctx, &["network", "inspect", name])
    }

    /// The IPv4 and IPv6 subnets of a network.
    pub fn network_subnets(&self, ctx: &Ctx, name: &str) -> anyhow::Result<Vec<String>> {
        let out =
            self.output(ctx, ["network", "inspect", "--format", "{{range .IPAM.Config}}{{.Subnet}} {{end}}", name])?;
        Ok(String::from_utf8_lossy(&out).split_whitespace().map(String::from).collect())
    }

    /// The name of a running container that publishes a host port, or "".
    pub fn port_publisher(&self, ctx: &Ctx, port: i64) -> anyhow::Result<String> {
        let out = self.output(
            ctx,
            ["ps".to_string(), "--filter".into(), format!("publish={port}"), "--format".into(), "{{.Names}}".into()],
        )?;
        Ok(first_line(&out))
    }

    /// `docker build`, streaming output; build args sorted by name.
    pub fn build(
        &self,
        ctx: &Ctx,
        dockerfile: &Path,
        context_dir: &Path,
        tag: &str,
        build_args: &BTreeMap<String, String>,
    ) -> anyhow::Result<()> {
        let mut argv = vec!["build".to_string()];
        for (k, v) in build_args {
            argv.extend(["--build-arg".into(), format!("{k}={v}")]);
        }
        argv.extend(["-f".into(), s(dockerfile), "-t".into(), tag.into(), s(context_dir)]);
        self.run(ctx, argv, Vec::new())
    }

    /// Runs a throwaway busybox container with volume mounts
    /// ("name:/path[:ro]"). `stdin` and `stdout` are streamed when given
    /// (stdout defaults to the client's).
    pub fn run_busybox(
        &self,
        ctx: &Ctx,
        mounts: &[String],
        stdin: Option<&mut (dyn Read + Send)>,
        stdout: Option<&mut (dyn Write + Send)>,
        args: &[&str],
    ) -> anyhow::Result<()> {
        let mut argv = vec!["run".to_string(), "--rm".into()];
        if stdin.is_some() {
            argv.push("-i".into());
        }
        for m in mounts {
            argv.extend(["-v".into(), m.clone()]);
        }
        argv.push(BUSYBOX_IMAGE.into());
        argv.extend(args.iter().map(|a| a.to_string()));
        let (mut o, mut e) = (self.stdout.clone(), self.stderr.clone());
        let mut c = Cmd::new("docker", argv).stderr(&mut e);
        c = match stdout {
            Some(w) => c.stdout(w),
            None => c.stdout(&mut o),
        };
        if let Some(r) = stdin {
            c = c.stdin(r);
        }
        self.runner.run(ctx, c)
    }

    /// The Docker Engine version; fails when the daemon is unreachable or
    /// the user lacks permission.
    pub fn server_version(&self, ctx: &Ctx) -> anyhow::Result<String> {
        let out = self.output(ctx, ["version", "--format", "{{.Server.Version}}"])?;
        Ok(String::from_utf8_lossy(&out).trim().to_string())
    }

    /// The Compose v2 plugin version.
    pub fn compose_version(&self, ctx: &Ctx) -> anyhow::Result<String> {
        let out = self.output(ctx, ["compose", "version", "--short"])?;
        Ok(String::from_utf8_lossy(&out).trim().to_string())
    }

    /// Freezes a container's processes.
    pub fn pause(&self, ctx: &Ctx, id: &str) -> anyhow::Result<()> {
        self.output(ctx, ["pause", id]).map(drop)
    }

    /// Resumes a paused container.
    pub fn unpause(&self, ctx: &Ctx, id: &str) -> anyhow::Result<()> {
        self.output(ctx, ["unpause", id]).map(drop)
    }

    /// Runs argv on the host, streaming its output (see [`host_args`]).
    pub fn host_run(&self, ctx: &Ctx, argv: &[&str]) -> anyhow::Result<()> {
        self.run(ctx, host_args(argv), Vec::new())
    }

    /// Runs argv on the host and returns its output.
    pub fn host_output(&self, ctx: &Ctx, argv: &[&str]) -> anyhow::Result<Vec<u8>> {
        self.output(ctx, host_args(argv))
    }
}

/// Runs argv in the host's namespaces. Docker access is already root on the
/// host; this uses it for the few actions that need the host itself
/// (systemd units, reboot). The container is privileged and shares the
/// host's PID namespace, so nsenter enters PID 1's namespaces and argv runs
/// with the host's own programs.
pub fn host_args(argv: &[&str]) -> Vec<String> {
    let mut a: Vec<String> = [
        "run",
        "--rm",
        "--privileged",
        "--pid=host",
        "--network=none",
        "--label",
        &format!("{HOST_LABEL}=1"),
        BUSYBOX_IMAGE,
        "nsenter",
        "-t",
        "1",
        "-m",
        "-u",
        "-i",
        "-n",
        "-p",
        "--",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    a.extend(argv.iter().map(|s| s.to_string()));
    a
}

/// A vttctl Compose container, listed on the /admin dashboard.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LogContainer {
    /// Compose project.
    pub project: String,
    /// Compose service.
    pub service: String,
    /// Container ID.
    #[serde(skip)]
    pub id: String,
    /// e.g. "running".
    pub state: String,
    /// e.g. "Up 2 hours".
    pub status: String,
}

/// vttctl's Compose containers, production first, then by service. Other
/// projects' containers are never included.
pub fn containers(c: &Client, ctx: &Ctx) -> anyhow::Result<Vec<LogContainer>> {
    let format = format!(
        "{{{{.ID}}}}\\t{{{{.Label \"{COMPOSE_PROJECT_LABEL}\"}}}}\\t{{{{.Label \"{COMPOSE_SERVICE_LABEL}\"}}}}\\t{{{{.State}}}}\\t{{{{.Status}}}}"
    );
    let out = c.output(
        ctx,
        [
            "ps".to_string(),
            "-a".into(),
            "--filter".into(),
            format!("label={COMPOSE_PROJECT_LABEL}"),
            "--format".into(),
            format,
        ],
    )?;
    let mut cs: Vec<LogContainer> = String::from_utf8_lossy(&out)
        .trim()
        .lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split('\t').collect();
            (f.len() == 5 && (f[1] == PROD_PROJECT || f[1] == DEV_PROJECT)).then(|| LogContainer {
                id: f[0].into(),
                project: f[1].into(),
                service: f[2].into(),
                state: f[3].into(),
                status: f[4].into(),
            })
        })
        .collect();
    cs.sort_by(|a, b| (a.project != PROD_PROJECT, &a.service).cmp(&(b.project != PROD_PROJECT, &b.service)));
    Ok(cs)
}

/// The last `tail` lines of a container's stdout and stderr, with Docker's
/// timestamps.
pub fn container_logs(c: &Client, ctx: &Ctx, id: &str, tail: usize) -> anyhow::Result<String> {
    let b = Capture::new();
    let (mut o, mut e) = (b.clone(), b.clone());
    let r = c.runner.run(
        ctx,
        Cmd::new("docker", ["logs", "--timestamps", "--tail", &tail.to_string(), id]).stdout(&mut o).stderr(&mut e),
    );
    r.map(|_| b.text())
}

/// An admin job container.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct JobInfo {
    /// Job ID (YYYYMMDD-HHMMSS-random).
    pub id: String,
    /// Catalog action.
    pub action: String,
    /// Title.
    pub title: String,
    /// running, done or failed.
    pub state: String,
    /// Exit code, -1 when unknown.
    pub exit_code: i64,
    /// Creation time, RFC 3339 ("0001-01-01T00:00:00Z" when unknown, like
    /// Go's zero time).
    pub created: String,
    /// Docker's status text.
    pub status: String,
}

/// Go's zero time in RFC 3339.
pub const ZERO_TIME: &str = "0001-01-01T00:00:00Z";

fn job_name(id: &str) -> String {
    format!("vttctl-job-{id}")
}

fn terminal_name(id: &str) -> String {
    format!("vttctl-term-{id}")
}

/// Runs vttctl commands in detached containers, so they survive restarts
/// of nginx and of the agent that started them.
pub struct Jobs<'a> {
    /// The client.
    pub c: &'a Client,
    /// How many finished job containers to keep (default 30).
    pub keep: usize,
}

#[derive(Deserialize)]
struct PsLine {
    #[serde(rename = "Labels", default)]
    labels: String,
    #[serde(rename = "State", default)]
    state: String,
    #[serde(rename = "Status", default)]
    status: String,
    #[serde(rename = "CreatedAt", default)]
    created_at: String,
}

fn parse_labels(s: &str) -> BTreeMap<&str, &str> {
    s.split(',').filter_map(|kv| kv.split_once('=')).collect()
}

/// Parses "Exited (3) 2 minutes ago".
pub fn exit_code(status: &str) -> i64 {
    status.split_once('(').and_then(|(_, r)| r.split(')').next()).and_then(|n| n.parse().ok()).unwrap_or(-1)
}

/// Parses Docker's "2026-12-20 15:10:05 +0000 UTC".
fn parse_created(s: &str) -> Option<jiff::Timestamp> {
    let mut f = s.split_whitespace();
    let (d, t, off) = (f.next()?, f.next()?, f.next()?);
    jiff::Timestamp::strptime("%Y-%m-%d %H:%M:%S %z", format!("{d} {t} {off}")).ok()
}

impl Jobs<'_> {
    /// Runs `vttctl --home <home> -y <args…>` in a new job container.
    pub fn start(&self, ctx: &Ctx, id: &str, action: &str, title: &str, args: &[String]) -> anyhow::Result<()> {
        let home = s(&self.c.paths.home);
        let sock = &self.c.socket;
        let gid = self.c.socket_gid.to_string();
        let mut a: Vec<String> = ["run", "-d", "--name", &job_name(id)].map(String::from).to_vec();
        a.extend(
            [
                "--label",
                &format!("{JOB_LABEL}={id}"),
                "--label",
                &format!("{JOB_ACTION_LABEL}={action}"),
                "--label",
                &format!("{JOB_TITLE_LABEL}={title}"),
                // Host networking: downloads work and `status` reaches nginx
                // on localhost like the CLI on the host does.
                "--network",
                "host",
                "--user",
                &format!("{}:{}", self.c.uid, self.c.gid),
                "--group-add",
                &gid,
                "-e",
                "DOCKER_CONFIG=/tmp/.docker",
                "-e",
                &format!("VTTCTL_DOCKER_SOCKET={sock}"),
                "-e",
                &format!("VTTCTL_DOCKER_GID={gid}"),
                "-v",
                &format!("{sock}:/var/run/docker.sock"),
                "-v",
                &format!("{home}:{home}"),
                // Report the host OS, not the job image's, in `vttctl status`.
                "-v",
                "/etc/os-release:/run/host-os-release:ro",
                "-e",
                "VTTCTL_HOST_OS_RELEASE=/run/host-os-release",
                "--entrypoint",
                &format!("{home}/bin/vttctl"),
                AGENT_IMAGE,
                "--home",
                &home,
                "-y",
            ]
            .map(String::from),
        );
        a.extend(args.iter().cloned());
        self.c.output(ctx, a).map(drop).map_err(|e| anyhow!("start job: {e:#}"))
    }

    /// Job containers, newest first.
    pub fn list(&self, ctx: &Ctx) -> anyhow::Result<Vec<JobInfo>> {
        let out = self.c.output(
            ctx,
            [
                "ps".to_string(),
                "-a".into(),
                "--no-trunc".into(),
                "--filter".into(),
                format!("label={JOB_LABEL}"),
                "--format".into(),
                "{{json .}}".into(),
            ],
        )?;
        let mut jobs = Vec::new();
        for line in String::from_utf8_lossy(&out).trim().lines() {
            if line.is_empty() {
                continue;
            }
            let p: PsLine = serde_json::from_str(line).context("parse docker ps")?;
            let l = parse_labels(&p.labels);
            let get = |k: &str| l.get(k).map(|v| v.to_string()).unwrap_or_default();
            let mut info = JobInfo {
                id: get(JOB_LABEL),
                action: get(JOB_ACTION_LABEL),
                title: get(JOB_TITLE_LABEL),
                state: String::new(),
                exit_code: 0,
                created: parse_created(&p.created_at).map_or_else(|| ZERO_TIME.to_string(), crate::status::rfc3339),
                status: p.status.clone(),
            };
            match p.state.as_str() {
                "running" | "created" | "restarting" => info.state = "running".into(),
                _ => {
                    info.exit_code = exit_code(&p.status);
                    info.state = if info.exit_code != 0 { "failed".into() } else { "done".into() };
                }
            }
            jobs.push(info);
        }
        jobs.sort_by(|a, b| b.id.cmp(&a.id));
        Ok(jobs)
    }

    fn log_path(&self, id: &str) -> PathBuf {
        self.c.paths.job_logs().join(format!("{id}.log"))
    }

    fn capture(&self, ctx: &Ctx, args: &[&str]) -> (String, anyhow::Result<()>) {
        let b = Capture::new();
        let (mut o, mut e) = (b.clone(), b.clone());
        let r = self.c.runner.run(ctx, Cmd::new("docker", args.iter().copied()).stdout(&mut o).stderr(&mut e));
        (b.text(), r)
    }

    /// A job's combined output: from its container, or from
    /// ~/.vttctl/logs/jobs/<id>.log once the container was pruned.
    pub fn logs(&self, ctx: &Ctx, id: &str) -> anyhow::Result<String> {
        let (text, r) = self.capture(ctx, &["logs", "--tail", "2000", &job_name(id)]);
        match r {
            Ok(()) => Ok(text),
            Err(e) => std::fs::read_to_string(self.log_path(id)).map_err(|_| e),
        }
    }

    fn save_log(&self, ctx: &Ctx, job: &JobInfo) -> anyhow::Result<()> {
        let (text, r) = self.capture(ctx, &["logs", &job_name(&job.id)]);
        r.map_err(|e| anyhow!("logs of job {}: {e:#}", job.id))?;
        let started = &job.created;
        let head = format!(
            "# job {}: {} ({}), {}, exit code {}, started {started}\n",
            job.id, job.title, job.action, job.state, job.exit_code
        );
        write_file_atomic(&self.log_path(&job.id), format!("{head}{text}").as_bytes(), 0o640)
    }

    fn trim_logs(&self) {
        let Ok(entries) = std::fs::read_dir(self.c.paths.job_logs()) else { return };
        let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".log"))
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
            .collect();
        if files.len() <= MAX_JOB_LOGS {
            return;
        }
        files.sort_by_key(|f| std::cmp::Reverse(f.0));
        for (_, p) in &files[MAX_JOB_LOGS..] {
            let _ = std::fs::remove_file(p);
        }
    }

    /// Removes finished jobs beyond the newest `keep`, saving their output.
    pub fn prune(&self, ctx: &Ctx) -> anyhow::Result<()> {
        let keep = if self.keep == 0 { 30 } else { self.keep };
        let mut finished = 0;
        for job in self.list(ctx)? {
            if job.state == "running" {
                continue;
            }
            finished += 1;
            if finished > keep {
                // Keep the output: a container that cannot be saved stays.
                self.save_log(ctx, &job)?;
                self.c.remove_container(ctx, &job_name(&job.id))?;
            }
        }
        self.trim_logs();
        Ok(())
    }
}

/// Runs interactive vttctl commands (wizard, attach, monitor, logs -f) in
/// containers with a TTY for the /admin terminal. Their output is never
/// logged by Docker (log driver none) and the containers remove themselves
/// when the command ends.
pub struct Terminals<'a> {
    /// The client.
    pub c: &'a Client,
    /// The Docker Engine socket inside this process (default
    /// /var/run/docker.sock).
    pub socket: String,
}

impl Terminals<'_> {
    fn sock(&self) -> &str {
        if self.socket.is_empty() { "/var/run/docker.sock" } else { &self.socket }
    }

    /// Creates (without starting) the session's container running
    /// `vttctl --home <home> <args…>` with a TTY and an open stdin.
    pub fn create(&self, ctx: &Ctx, id: &str, action: &str, args: &[String]) -> anyhow::Result<()> {
        let home = s(&self.c.paths.home);
        let sock = &self.c.socket;
        let gid = self.c.socket_gid.to_string();
        let mut a: Vec<String> = [
            "create",
            "--rm",
            "-t",
            "-i",
            "--name",
            &terminal_name(id),
            "--label",
            &format!("{TERMINAL_LABEL}={id}"),
            "--label",
            &format!("{JOB_ACTION_LABEL}={action}"),
            // The session's keystrokes and screen are not kept.
            "--log-driver",
            "none",
            "--network",
            "host",
            "--user",
            &format!("{}:{}", self.c.uid, self.c.gid),
            "--group-add",
            &gid,
            "-e",
            "DOCKER_CONFIG=/tmp/.docker",
            "-e",
            &format!("VTTCTL_DOCKER_SOCKET={sock}"),
            "-e",
            &format!("VTTCTL_DOCKER_GID={gid}"),
            "-e",
            "TERM=xterm-256color",
            "-v",
            &format!("{sock}:/var/run/docker.sock"),
            "-v",
            &format!("{home}:{home}"),
            "-v",
            "/etc/os-release:/run/host-os-release:ro",
            "-e",
            "VTTCTL_HOST_OS_RELEASE=/run/host-os-release",
            "--entrypoint",
            &format!("{home}/bin/vttctl"),
            AGENT_IMAGE,
            "--home",
            &home,
        ]
        .map(String::from)
        .to_vec();
        a.extend(args.iter().cloned());
        self.c.output(ctx, a).map(drop).map_err(|e| anyhow!("create terminal: {e:#}"))
    }

    /// Starts a created session container.
    pub fn start(&self, ctx: &Ctx, id: &str) -> anyhow::Result<()> {
        self.c.output(ctx, ["start".to_string(), terminal_name(id)]).map(drop)
    }

    /// Kills and removes a session container.
    pub fn remove(&self, ctx: &Ctx, id: &str) -> anyhow::Result<()> {
        self.c.output(ctx, ["rm".to_string(), "-f".into(), terminal_name(id)]).map(drop)
    }

    /// Removes every session container (e.g. left by an agent that
    /// restarted).
    pub fn remove_all(&self, ctx: &Ctx) -> anyhow::Result<()> {
        let out = self
            .c
            .output(ctx, ["ps".to_string(), "-aq".into(), "--filter".into(), format!("label={TERMINAL_LABEL}")])?;
        for id in String::from_utf8_lossy(&out).lines().map(str::trim).filter(|l| !l.is_empty()) {
            self.c.remove_container(ctx, id)?;
        }
        Ok(())
    }

    fn connect(&self, ctx: &Ctx) -> anyhow::Result<UnixStream> {
        let conn = UnixStream::connect(self.sock()).with_context(|| format!("dial unix {}", self.sock()))?;
        let t = ctx.remaining().unwrap_or(Duration::from_secs(10)).min(Duration::from_secs(10));
        conn.set_read_timeout(Some(t.max(Duration::from_millis(1))))?;
        Ok(conn)
    }

    /// Sends a request on the Engine socket and returns the status line
    /// and the reader positioned after the headers.
    fn request(
        &self,
        ctx: &Ctx,
        method: &str,
        path: &str,
        upgrade: bool,
    ) -> anyhow::Result<(u16, String, BufReader<UnixStream>)> {
        let mut conn = self.connect(ctx)?;
        let extra = if upgrade {
            "Content-Type: text/plain\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n"
        } else {
            "Connection: close\r\nContent-Length: 0\r\n"
        };
        write!(conn, "{method} {path} HTTP/1.1\r\nHost: docker\r\n{extra}\r\n")?;
        let mut r = BufReader::new(conn);
        let mut status = String::new();
        r.read_line(&mut status)?;
        let mut parts = status.trim_end().splitn(3, ' ');
        let _ = parts.next();
        let code: u16 = parts.next().and_then(|c| c.parse().ok()).ok_or_else(|| anyhow!("bad response {status:?}"))?;
        let text = format!("{code} {}", parts.next().unwrap_or(""));
        loop {
            let mut h = String::new();
            if r.read_line(&mut h)? == 0 || h.trim().is_empty() {
                break;
            }
        }
        Ok((code, text, r))
    }

    /// Sets the session's terminal size.
    pub fn resize(&self, ctx: &Ctx, id: &str, cols: u16, rows: u16) -> anyhow::Result<()> {
        let path = format!("/containers/{}/resize?h={rows}&w={cols}", terminal_name(id));
        let (code, text, _) = self.request(ctx, "POST", &path, false)?;
        if code / 100 != 2 {
            bail!("resize: {text}");
        }
        Ok(())
    }

    /// Connects to the session container's TTY (stdin and output) with the
    /// Engine API's attach endpoint, which upgrades the HTTP connection to
    /// a raw stream. Attach before start so no output is missed. Returns a
    /// reader (buffered past the headers) and a writer on the same stream.
    pub fn attach(&self, ctx: &Ctx, id: &str) -> anyhow::Result<(BufReader<UnixStream>, UnixStream)> {
        let path = format!("/containers/{}/attach?stream=1&stdin=1&stdout=1&stderr=1", terminal_name(id));
        let (code, text, r) = self.request(ctx, "POST", &path, true).map_err(|e| anyhow!("attach: {e:#}"))?;
        if code != 101 && code != 200 {
            bail!("attach: {text}");
        }
        r.get_ref().set_read_timeout(None)?;
        let w = r.get_ref().try_clone()?;
        Ok((r, w))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::base64_decode;
    use crate::execx::{Fake, Response};
    use regex::Regex;

    fn client(f: &Arc<Fake>) -> Client {
        let cfg = Config { default_ver: "13.346".into(), foundry_uid: 1001, foundry_gid: 1002, ..Config::default() };
        Client {
            runner: f.clone(),
            paths: Paths::new("/h"),
            cfg,
            stdin: None,
            stdout: Out::sink(),
            stderr: Out::sink(),
            stdio: false,
            cloudflare: Vec::new(),
            socket: "/run/user/1000/docker.sock".into(),
            socket_gid: 998,
            uid: 1000,
            gid: 1000,
        }
    }

    #[test]
    fn interactive_commands_get_the_terminal() {
        let f = Arc::new(Fake::new());
        let mut c = client(&f);
        c.stdin = Some(Input::new(std::io::Cursor::new(b"ls\n".to_vec())));
        c.shell(&Ctx::background(), "abc", CONTAINER_HOME).unwrap();
        let call = f.calls().pop().unwrap();
        assert!(!call.inherit_stdio && call.stdin == b"ls\n");
        // On the real terminal, docker exec -it gets the file descriptors
        // themselves: through a pipe it refuses to start.
        c.stdio = true;
        c.exec(&Ctx::background(), "abc", true, &["pm2", "monit"]).unwrap();
        let call = f.calls().pop().unwrap();
        assert_eq!(call.line(), "docker exec -it abc pm2 monit");
        assert!(call.inherit_stdio && call.stdin.is_empty());
    }

    #[test]
    fn vars_contract() {
        let mut cfg =
            Config { hostname: "vtt".into(), domain: "example.com".into(), public_prod_port: 443, ..Config::default() };
        let raw = String::from_utf8(base64_decode(&vars(&cfg)).unwrap()).unwrap();
        assert_eq!(raw, "FQDN=vtt.example.com\nPROXY_PORT=443\nUPNP=false\nPROXY_SSL=false\n");
        cfg.ssl_enabled = true;
        let raw = String::from_utf8(base64_decode(&vars(&cfg)).unwrap()).unwrap();
        assert_eq!(raw, "FQDN=vtt.example.com\nPROXY_PORT=443\nUPNP=false\nPROXY_SSL=true\n");
    }

    #[test]
    fn compose_uses_project_file_and_env() {
        let f = Arc::new(Fake::new());
        let c = client(&f);
        let ctx = Ctx::background();
        c.compose(&ctx, false, &["up", "-d"]).unwrap();
        c.compose(&ctx, true, &["stop"]).unwrap();
        assert_eq!(
            f.commands(),
            [
                "docker compose -p foundryvtt_prod -f /h/docker/docker-compose.yml up -d",
                "docker compose -p foundryvtt_dev -f /h/docker/docker-compose-dev.yml stop"
            ]
        );
        let env = f.calls()[0].env.join("\n");
        for kv in
            ["TAG=13.346", "FOUNDRY_UID=1001", "FOUNDRY_GID=1002", "NGINX_PROD_PORT=30000", "VARS=", "DOCKER_GID=998"]
        {
            assert!(env.contains(kv), "compose env misses {kv}:\n{env}");
        }
    }

    #[test]
    fn container_first_id() {
        let f = Arc::new(Fake::new());
        f.on("docker ps", Response::out("abc\ndef\n"));
        assert_eq!(client(&f).container(&Ctx::background(), PROD_PROJECT, APP_SERVICE).unwrap(), "abc");
        let cmd = &f.commands()[0];
        assert!(cmd.contains("label=com.docker.compose.project=foundryvtt_prod"));
        assert!(cmd.contains("label=com.docker.compose.service=app"));
    }

    #[test]
    fn image_versions_skip_untagged() {
        let f = Arc::new(Fake::new());
        f.on("docker image ls", Response::out("13.346\n<none>\n11.315\n"));
        assert_eq!(client(&f).image_versions(&Ctx::background()).unwrap(), ["11.315", "13.346"]);
    }

    #[test]
    fn ensure_volume_and_network() {
        let ctx = Ctx::background();
        let f = Arc::new(Fake::new());
        assert!(!client(&f).ensure_volume(&ctx, "v").unwrap());
        let f = Arc::new(Fake::new());
        f.on("docker volume inspect", Response::fail("no such object"));
        assert!(client(&f).ensure_volume(&ctx, "v").unwrap());
        assert!(f.find("docker volume create v").is_some());
        let f = Arc::new(Fake::new());
        f.on("docker network inspect", Response::fail("no such object"));
        assert!(client(&f).ensure_network(&ctx, NETWORK).unwrap());
    }

    #[test]
    fn build_sorts_args() {
        let f = Arc::new(Fake::new());
        let args = BTreeMap::from([("TIMEZONE".to_string(), "UTC".to_string()), ("BUILD_VER".into(), "13.346".into())]);
        client(&f)
            .build(
                &Ctx::background(),
                Path::new("/h/FoundryVTT/Dockerfile"),
                Path::new("/h/FoundryVTT"),
                &image("13.346"),
                &args,
            )
            .unwrap();
        assert_eq!(
            f.commands()[0],
            "docker build --build-arg BUILD_VER=13.346 --build-arg TIMEZONE=UTC -f /h/FoundryVTT/Dockerfile -t foundryvtt:13.346 /h/FoundryVTT"
        );
    }

    #[test]
    fn busybox_interactive_only_with_stdin() {
        let f = Arc::new(Fake::new());
        let c = client(&f);
        let ctx = Ctx::background();
        c.run_busybox(&ctx, &["vol:/data:ro".into()], None, None, &["ls", "/data"]).unwrap();
        let mut input: &[u8] = b"x";
        c.run_busybox(&ctx, &["vol:/data".into()], Some(&mut input), None, &["tar", "-xf", "-"]).unwrap();
        let cmds = f.commands();
        assert!(!cmds[0].contains(" -i ") && cmds[1].contains(" -i "));
        assert!(cmds[0].contains(&format!("{BUSYBOX_IMAGE} ls /data")));
        assert_eq!(f.calls()[1].stdin, b"x");
    }

    #[test]
    fn shell_uses_workdir() {
        let f = Arc::new(Fake::new());
        client(&f).shell(&Ctx::background(), "abc", CONTAINER_HOME).unwrap();
        assert_eq!(f.commands()[0], "docker exec -it -w /home/foundry abc /bin/ash -l");
    }

    #[test]
    fn host_run_argv() {
        let f = Arc::new(Fake::new());
        client(&f).host_run(&Ctx::background(), &["systemctl", "daemon-reload"]).unwrap();
        assert_eq!(
            f.commands()[0],
            format!(
                "docker run --rm --privileged --pid=host --network=none --label io.vttctl.host=1 {BUSYBOX_IMAGE} nsenter -t 1 -m -u -i -n -p -- systemctl daemon-reload"
            )
        );
    }

    #[test]
    fn images_are_pinned() {
        let digest = Regex::new(r"^[a-z0-9./-]+:[A-Za-z0-9._-]+@sha256:[0-9a-f]{64}$").unwrap();
        assert_eq!(TRAEFIK_PROFILE, crate::traefik::PROFILE);
        for img in [BUSYBOX_IMAGE, AGENT_IMAGE, crate::traefik::IMAGE, crate::troubleshoot::SCREENSHOT_IMAGE] {
            assert!(digest.is_match(img), "{img} is not pinned by digest");
        }
        for name in ["docker/docker-compose.yml", "docker/docker-compose-dev.yml"] {
            let text = String::from_utf8(crate::assets::home(name).unwrap().to_vec()).unwrap();
            for line in text.lines() {
                let Some(img) = line.trim().strip_prefix("image: ") else { continue };
                if img.starts_with("foundryvtt:") {
                    continue;
                }
                assert!(digest.is_match(img), "{name}: {img} is not pinned by digest");
                for want in [BUSYBOX_IMAGE, AGENT_IMAGE] {
                    let repo = &want[..want.find(':').unwrap()];
                    assert!(
                        !(img.starts_with(&format!("{repo}:")) && img != want),
                        "{name} uses {img} but the code uses {want}"
                    );
                }
            }
        }
    }

    #[test]
    fn job_start_argv() {
        let f = Arc::new(Fake::new());
        let c = client(&f);
        Jobs { c: &c, keep: 0 }
            .start(
                &Ctx::background(),
                "20261220-150000-abcdef",
                "build",
                "Build 13.351",
                &["build".into(), "13.351".into()],
            )
            .unwrap();
        let cmd = &f.commands()[0];
        for want in [
            "docker run -d --name vttctl-job-20261220-150000-abcdef",
            "--label io.vttctl.job=20261220-150000-abcdef",
            "--label io.vttctl.action=build",
            "--network host",
            "--group-add 998",
            "-v /run/user/1000/docker.sock:/var/run/docker.sock",
            "-v /h:/h",
            &format!("--entrypoint /h/bin/vttctl {AGENT_IMAGE} --home /h -y build 13.351"),
        ] {
            assert!(cmd.contains(want), "job command misses {want:?}:\n{cmd}");
        }
    }

    #[test]
    fn job_list_and_prune() {
        let ps = [
            r#"{"Names":"vttctl-job-20261220-150000-aaaaaa","Labels":"io.vttctl.job=20261220-150000-aaaaaa,io.vttctl.action=build,io.vttctl.title=Build 13.351","State":"exited","Status":"Exited (0) 1 hour ago","CreatedAt":"2026-12-20 15:00:00 +0000 UTC"}"#,
            r#"{"Names":"vttctl-job-20261220-160000-bbbbbb","Labels":"io.vttctl.job=20261220-160000-bbbbbb,io.vttctl.action=restore,io.vttctl.title=Restore x.tar","State":"exited","Status":"Exited (1) 5 minutes ago","CreatedAt":"2026-12-20 16:00:00 +0000 UTC"}"#,
            r#"{"Names":"vttctl-job-20261220-170000-cccccc","Labels":"io.vttctl.job=20261220-170000-cccccc,io.vttctl.action=backup,io.vttctl.title=Create backup","State":"running","Status":"Up 3 seconds","CreatedAt":"2026-12-20 17:00:00 +0000 UTC"}"#,
        ]
        .join("\n");
        let f = Arc::new(Fake::new());
        f.on("docker ps -a", Response::out(ps))
            .on("docker logs vttctl-job-20261220-150000-aaaaaa", Response::out("[INFO] * built\n"));
        let mut c = client(&f);
        let home = crate::testutil::tempdir("docker-jobs");
        c.paths = Paths::new(&home);
        let j = Jobs { c: &c, keep: 1 };
        let ctx = Ctx::background();
        let jobs = j.list(&ctx).unwrap();
        assert_eq!(jobs.len(), 3);
        assert_eq!((jobs[0].id.as_str(), jobs[0].state.as_str()), ("20261220-170000-cccccc", "running"));
        assert_eq!((jobs[1].state.as_str(), jobs[1].exit_code), ("failed", 1));
        assert_eq!((jobs[2].state.as_str(), jobs[2].title.as_str()), ("done", "Build 13.351"));
        assert_eq!(jobs[2].created, "2026-12-20T15:00:00Z");
        j.prune(&ctx).unwrap();
        assert!(f.find("docker rm -f vttctl-job-20261220-150000-aaaaaa").is_some(), "{:?}", f.commands());
        assert!(f.find("docker rm -f vttctl-job-20261220-170000-cccccc").is_none());
        let saved = std::fs::read_to_string(c.paths.job_logs().join("20261220-150000-aaaaaa.log")).unwrap();
        assert!(saved.contains("Build 13.351 (build), done, exit code 0") && saved.contains("built"), "{saved}");
        f.on("docker logs --tail 2000 vttctl-job-20261220-150000-aaaaaa", Response::fail("no such container"));
        assert!(j.logs(&ctx, "20261220-150000-aaaaaa").unwrap().contains("built"));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn compose_containers_and_logs() {
        let ps = "abc\tfoundryvtt_prod\tapp\trunning\tUp 2 hours\n\
                  def\tfoundryvtt_dev\tweb\texited\tExited (0) 1 day ago\n\
                  zzz\tsomeone_else\tdb\trunning\tUp 1 hour\n\
                  ghi\tfoundryvtt_prod\tweb\trunning\tUp 2 hours\n";
        let f = Arc::new(Fake::new());
        f.on("docker ps -a --filter label=com.docker.compose.project", Response::out(ps))
            .on("docker logs --timestamps --tail 200 abc", Response::out("out\nerr\n"));
        let c = client(&f);
        let ctx = Ctx::background();
        let got: Vec<String> = containers(&c, &ctx)
            .unwrap()
            .iter()
            .map(|c| format!("{}/{}/{}/{}/{}", c.project, c.service, c.id, c.state, c.status))
            .collect();
        assert_eq!(
            got.join(" "),
            "foundryvtt_prod/app/abc/running/Up 2 hours foundryvtt_prod/web/ghi/running/Up 2 hours foundryvtt_dev/web/def/exited/Exited (0) 1 day ago"
        );
        let text = container_logs(&c, &ctx, "abc", 200).unwrap();
        assert!(text.contains("out") && text.contains("err"));
    }
}
