//! The fixed catalog of vttctl commands /admin may run, with validated
//! parameters. Never add free-form arguments or shell strings here.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

use anyhow::bail;
use regex::Regex;
use serde::Serialize;

use crate::backup;
use crate::config::{self, Config};

/// A FoundryVTT version, e.g. 13.351.
pub const KIND_VERSION: &str = "version";
/// A file name in the backups directory.
pub const KIND_BACKUP: &str = "backup";
/// A timed download URL (never logged).
pub const KIND_URL: &str = "url";
/// "true" or "false".
pub const KIND_BOOL: &str = "bool";
/// A positive integer.
pub const KIND_INT: &str = "int";
/// .env KEY=VALUE pairs (the params map itself).
pub const KIND_SETTINGS: &str = "settings";
/// One of [`Param::options`].
pub const KIND_CHOICE: &str = "choice";
/// A host, domain, network, entry point or resolver name.
pub const KIND_NAME: &str = "name";
/// An email address.
pub const KIND_EMAIL: &str = "email";
/// A new password: written to a private file, never in argv or logs.
pub const KIND_PASSWORD: &str = "password";
/// A TCP port 1-65535.
pub const KIND_PORT: &str = "port";
/// A vttctl release tag, e.g. v1.4.0.
pub const KIND_TAG: &str = "tag";
/// CIDR ranges separated by spaces, commas or new lines.
pub const KIND_CIDRS: &str = "cidrs";
/// FoundryVTT world IDs separated by spaces or commas.
pub const KIND_WORLDS: &str = "worlds";

/// The shortest password /admin accepts (NIST SP 800-63B rev. 4 asks for
/// 15 characters when the password is the only factor).
pub const MIN_WEB_PASSWORD: usize = backup::htpasswd::MIN_PASSWORD;

/// Parameters by name.
pub type Params = BTreeMap<String, String>;

/// One input of an action.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Param {
    /// The key in the request's params.
    pub name: &'static str,
    /// Shown on the page.
    pub label: &'static str,
    /// One of the `KIND_*` constants.
    pub kind: &'static str,
    /// Whether it must be set.
    pub required: bool,
    /// The page's default value.
    #[serde(skip_serializing_if = "str::is_empty")]
    pub default: &'static str,
    /// The values of a [`KIND_CHOICE`] parameter.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<&'static str>,
    /// The vttctl flag the value is passed with, as `--flag=value` (bool:
    /// `--flag` when true).
    #[serde(skip_serializing_if = "str::is_empty")]
    pub flag: &'static str,
    /// Explains the parameter on the page.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub help: String,
}

pub(super) type Argv = Box<dyn Fn(&Params) -> Vec<String> + Send + Sync>;
pub(super) type TitleFn = Box<dyn Fn(&Params) -> String + Send + Sync>;

/// A vttctl command the admin page may run.
#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Action {
    /// Stable identifier.
    pub id: &'static str,
    /// The page's section.
    pub group: &'static str,
    /// Shown on the button.
    pub title: &'static str,
    /// What it does.
    pub help: &'static str,
    /// Changes nothing (may run next to other jobs).
    pub read_only: bool,
    /// Needs a typed confirmation.
    pub danger: bool,
    /// Only with the dev instance.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub dev_only: bool,
    /// Inputs.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<Param>,
    /// Shown before running, e.g. that /admin goes offline.
    #[serde(skip_serializing_if = "str::is_empty")]
    pub warning: &'static str,
    /// Produces a password that the page fetches once from
    /// /admin/api/jobs/<id>/secret instead of printing it in the job log.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub secret: bool,
    /// Needs a terminal: the page runs it in an interactive session
    /// (/admin/api/terminals) instead of a job.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub terminal: bool,
    #[serde(skip)]
    pub(super) argv: Option<Argv>,
    #[serde(skip)]
    pub(super) title_fn: Option<TitleFn>,
}

impl std::fmt::Debug for Action {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Action").field("id", &self.id).finish_non_exhaustive()
    }
}

const OFFLINE: &str = "nginx restarts during this job: the page reconnects when it is back.";

fn get<'p>(p: &'p Params, k: &str) -> &'p str {
    p.get(k).map_or("", String::as_str)
}

fn or(v: &str, def: &str) -> String {
    if v.is_empty() { def.to_string() } else { v.to_string() }
}

/// `args` followed by each set parameter that declares a flag.
fn flags(params: &[Param], p: &Params, args: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    for d in params {
        let v = get(p, d.name);
        if d.flag.is_empty() || v.is_empty() {
            continue;
        }
        match d.kind {
            KIND_BOOL => {
                if v == "true" {
                    out.push(format!("--{}", d.flag));
                }
            }
            KIND_WORLDS => out.extend(v.split_whitespace().map(|w| format!("--{}={w}", d.flag))),
            _ => out.push(format!("--{}={v}", d.flag)),
        }
    }
    out
}

fn with_flags(params: Vec<Param>, args: &'static [&'static str]) -> Argv {
    Box::new(move |p| flags(&params, p, args))
}

fn fixed(args: &'static [&'static str]) -> Option<Argv> {
    Some(Box::new(move |_| args.iter().map(|s| s.to_string()).collect()))
}

fn title(f: impl Fn(&Params) -> String + Send + Sync + 'static) -> Option<TitleFn> {
    Some(Box::new(f))
}

fn param(name: &'static str, label: &'static str, kind: &'static str) -> Param {
    Param { name, label, kind, ..Param::default() }
}

fn flag(name: &'static str, label: &'static str, kind: &'static str, flag: &'static str) -> Param {
    Param { name, label, kind, flag, ..Param::default() }
}

fn required(mut p: Param) -> Param {
    p.required = true;
    p
}

fn restore_params() -> Vec<Param> {
    vec![
        required(param("file", "Backup", KIND_BACKUP)),
        flag("to", "FoundryVTT version (default: current)", KIND_VERSION, "to"),
        flag("backup_first", "Back up the current data first", KIND_BOOL, "backup-first"),
        flag("merge", "Merge over the current files instead of replacing them", KIND_BOOL, "merge"),
        flag("force", "Force (skip the version compatibility check)", KIND_BOOL, "force"),
    ]
}

fn restore_dev_params() -> Vec<Param> {
    vec![
        required(param("file", "Backup", KIND_BACKUP)),
        flag("merge", "Merge over the current files instead of replacing them", KIND_BOOL, "merge"),
        flag("force", "Force (skip the version compatibility check)", KIND_BOOL, "force"),
    ]
}

fn upgrade_params() -> Vec<Param> {
    vec![
        required(param("version", "Version", KIND_VERSION)),
        flag("force", "Force (even if the worlds are too old for it)", KIND_BOOL, "force"),
    ]
}

fn traefik_params() -> Vec<Param> {
    vec![
        Param {
            required: true,
            options: vec!["external", "managed", "cloudflare", "off"],
            help: "external: a Traefik already on this server; managed: vttctl runs Traefik on ports 80 and 443 with Let's Encrypt; cloudflare: Cloudflare serves HTTPS and only its addresses may connect; off: plain HTTP on NGINX_PROD_PORT.".into(),
            ..flag("mode", "Mode", KIND_CHOICE, "mode")
        },
        flag("hostname", "Host name", KIND_NAME, "hostname"),
        flag("domain", "Domain", KIND_NAME, "domain"),
        flag("email", "Let's Encrypt email (managed)", KIND_EMAIL, "email"),
        flag("network", "Traefik network (external)", KIND_NAME, "network"),
        flag("entrypoint", "Traefik entry point (external)", KIND_NAME, "entrypoint"),
        flag("certresolver", "Certificate resolver (external)", KIND_NAME, "certresolver"),
        flag("https", "The entry point serves HTTPS (external), or a proxy in front does (off)", KIND_BOOL, "https"),
        flag("port", "nginx port (cloudflare, off)", KIND_PORT, "port"),
        flag("cloudflare", "Only accept Cloudflare (managed)", KIND_BOOL, "cloudflare"),
        flag("no_restart", "Do not restart now", KIND_BOOL, "no-restart"),
    ]
}

fn dev_copy_params() -> Vec<Param> {
    vec![
        flag("worlds", "Only these worlds (IDs, empty: all user data)", KIND_WORLDS, "world"),
        flag("packages", "With worlds: also copy every system and module", KIND_BOOL, "packages"),
    ]
}

fn dev_import_params() -> Vec<Param> {
    let mut p = dev_copy_params();
    p.push(flag("pause", "Pause production during the copy (consistent databases)", KIND_BOOL, "pause"));
    p
}

fn dev_promote_params() -> Vec<Param> {
    let mut p = dev_copy_params();
    p.push(flag("keep_version", "Keep production's FoundryVTT version", KIND_BOOL, "keep-version"));
    p.push(flag("no_backup", "Do not back up production first (no way back)", KIND_BOOL, "no-backup"));
    p.push(flag("force", "Force (skip the version compatibility check)", KIND_BOOL, "force"));
    p
}

fn self_update_params() -> Vec<Param> {
    vec![
        flag("version", "Release (empty: the latest)", KIND_TAG, "version"),
        flag("force", "Reinstall the same version, or install an older one", KIND_BOOL, "force"),
    ]
}

fn password_params() -> Vec<Param> {
    vec![Param {
        required: true,
        help: format!("At least {MIN_WEB_PASSWORD} characters. A passphrase of several words is easiest to remember."),
        ..param("password", "New password", KIND_PASSWORD)
    }]
}

fn a(id: &'static str, group: &'static str, title: &'static str) -> Action {
    Action { id, group, title, ..Action::default() }
}

#[allow(clippy::too_many_lines)]
fn build_catalog() -> Vec<Action> {
    let info = "Information";
    let server = "Server";
    let releases = "Releases";
    let backups = "Backups";
    let settings = "Settings";
    let dev = "Dev";
    let term = "Terminal";
    vec![
        // Information (read-only).
        Action {
            help: "Is FoundryVTT running and which world is active (vttctl info).",
            read_only: true,
            argv: fixed(&["info"]),
            ..a("info", info, "FoundryVTT status")
        },
        Action {
            help: "OS, Docker, memory, IPs and URL (vttctl status).",
            read_only: true,
            argv: fixed(&["status"]),
            ..a("status", info, "Host information")
        },
        Action {
            help: "Last lines of the app, nginx and agent logs (vttctl logs).",
            read_only: true,
            params: vec![Param { default: "300", ..param("tail", "Lines", KIND_INT) }],
            argv: Some(Box::new(|p| vec!["logs".into(), "--tail".into(), or(get(p, "tail"), "300")])),
            ..a("logs", info, "Container logs")
        },
        Action {
            help: "FoundryVTT's diagnostics.json (vttctl diag).",
            read_only: true,
            argv: fixed(&["diag"]),
            ..a("diag", info, "Diagnostics")
        },
        Action {
            help: "nginx connection counters (vttctl web).",
            read_only: true,
            argv: fixed(&["web"]),
            ..a("web", info, "nginx statistics")
        },
        Action { read_only: true, argv: fixed(&["backup", "list"]), ..a("backup-list", info, "List backups") },
        Action {
            help: "A backup's FoundryVTT version, its worlds and the versions it can be restored into (vttctl backup inspect).",
            read_only: true,
            params: vec![required(param("file", "Backup", KIND_BACKUP))],
            argv: Some(Box::new(|p| vec!["backup".into(), "inspect".into(), get(p, "file").into()])),
            title_fn: title(|p| format!("Inspect {}", get(p, "file"))),
            ..a("backup-inspect", info, "Inspect backup")
        },
        Action {
            help: "Traefik mode, Traefik containers on this server and the certificate (vttctl traefik).",
            read_only: true,
            argv: fixed(&["traefik"]),
            ..a("traefik", info, "HTTPS and Traefik")
        },
        Action { read_only: true, argv: fixed(&["version"]), ..a("version", info, "vttctl version") },
        Action {
            help: "Check Docker, files and the support matrix (vttctl validate).",
            argv: fixed(&["validate"]),
            ..a("validate", info, "Validate host")
        },
        Action {
            help: "Connect to FoundryVTT at its public address like a player and check every layer: containers, nginx, DNS, TCP, HTTPS, HTTP, plus a screenshot (vttctl troubleshoot).",
            read_only: true,
            params: vec![Param {
                default: "true",
                ..flag(
                    "screenshot",
                    "Take a screenshot (downloads Chromium's image the first time)",
                    KIND_BOOL,
                    "screenshot",
                )
            }],
            argv: Some(with_flags(vec![flag("screenshot", "", KIND_BOOL, "screenshot")], &["troubleshoot"])),
            ..a("troubleshoot", info, "Troubleshoot the public address")
        },
        Action {
            help: "Uptime, pending reboot and the vttctl service (vttctl system).",
            read_only: true,
            argv: fixed(&["system"]),
            ..a("system", info, "Server status")
        },
        Action {
            help: "The systemd or OpenRC service (vttctl service).",
            read_only: true,
            argv: fixed(&["service"]),
            ..a("service", info, "vttctl service state")
        },
        Action {
            help: "CLOUDFLARE_ONLY and the allowed addresses (vttctl cloudflare).",
            read_only: true,
            argv: fixed(&["cloudflare"]),
            ..a("cloudflare", info, "Cloudflare address list")
        },
        Action {
            help: "Compare with the latest release on GitHub (vttctl self-update --check).",
            read_only: true,
            argv: fixed(&["self-update", "--check"]),
            ..a("self-update-check", info, "Check for vttctl updates")
        },
        // Running FoundryVTT.
        Action { help: "Start FoundryVTT (vttctl start).", argv: fixed(&["start"]), ..a("start", server, "Start") },
        Action {
            help: "Stop and start everything; applies .env changes (vttctl restart).",
            warning: OFFLINE,
            argv: fixed(&["restart"]),
            ..a("restart", server, "Restart")
        },
        Action {
            help: "Restart only the Node.js process (vttctl reload).",
            argv: fixed(&["reload"]),
            ..a("reload", server, "Reload FoundryVTT")
        },
        Action {
            danger: true,
            help: "Stop FoundryVTT, nginx and this page (vttctl stop).",
            warning: "This page goes offline too. Start again with `vttctl start` on the server.",
            argv: fixed(&["stop"]),
            ..a("stop", server, "Stop")
        },
        Action {
            help: "Restart this page's agent and the login service; FoundryVTT keeps running (vttctl admin restart).",
            warning: "This page reconnects in a few seconds.",
            argv: fixed(&["admin", "restart"]),
            ..a("admin-restart", server, "Restart /admin")
        },
        Action {
            warning: "The /admin page, nginx and the login service are recreated with the new version: the page reconnects in a moment. FoundryVTT keeps running.",
            help: "Download the latest vttctl release (checksum and, with cosign, signature checked), install it and apply it (vttctl self-update).",
            params: self_update_params(),
            argv: Some(with_flags(self_update_params(), &["self-update"])),
            ..a("self-update", server, "Upgrade vttctl and /admin")
        },
        Action {
            help: "Start FoundryVTT, nginx and /admin when the server boots and stop them cleanly at shutdown (systemd or OpenRC; vttctl service install).",
            params: vec![flag("auto_update", "Also upgrade vttctl every week", KIND_BOOL, "auto-update")],
            argv: Some(with_flags(vec![flag("auto_update", "", KIND_BOOL, "auto-update")], &["service", "install"])),
            ..a("service-install", server, "Run as a service")
        },
        Action {
            danger: true,
            help: "Remove the systemd or OpenRC service; FoundryVTT keeps running (vttctl service uninstall).",
            argv: fixed(&["service", "uninstall"]),
            ..a("service-uninstall", server, "Remove the service")
        },
        Action {
            danger: true,
            help: "Reboot the whole Linux server. FoundryVTT saves its worlds first and starts again with Docker (vttctl system reboot).",
            warning: "Players and this page are disconnected until the server is back, usually one or two minutes.",
            argv: fixed(&["system", "reboot"]),
            ..a("system-reboot", server, "Reboot the server")
        },
        Action {
            danger: true,
            help: "docker compose down (vttctl clean). User data is kept.",
            warning: "This page goes offline. Start again with `vttctl start` on the server.",
            argv: fixed(&["clean"]),
            ..a("clean", server, "Remove containers")
        },
        Action {
            danger: true,
            help: "vttctl clean --all: deletes the user data volumes (worlds, systems, modules). Take a backup first.",
            warning: "Deletes every world. This page goes offline.",
            argv: fixed(&["clean", "--all"]),
            ..a("clean-all", server, "Remove containers and ALL user data")
        },
        // Releases.
        Action {
            help: "Timed Linux/Node.js URL from foundryvtt.com → Purchased Licenses. It is never shown in logs.",
            params: vec![required(param("url", "Timed URL", KIND_URL))],
            ..a("download", releases, "Download release")
        },
        Action {
            params: vec![
                required(param("version", "Version", KIND_VERSION)),
                param("force", "Rebuild if it exists", KIND_BOOL),
            ],
            argv: Some(Box::new(|p| {
                let mut v = vec!["build".to_string(), get(p, "version").into()];
                if get(p, "force") == "true" {
                    v.push("--force".into());
                }
                v
            })),
            title_fn: title(|p| format!("Build {}", get(p, "version"))),
            ..a("build", releases, "Build image")
        },
        Action {
            help: "Build a newer version, make it the default and restart (vttctl upgrade).",
            warning: OFFLINE,
            params: upgrade_params(),
            argv: Some({
                let params = upgrade_params();
                Box::new(move |p| flags(&params, p, &["upgrade", get(p, "version")]))
            }),
            title_fn: title(|p| format!("Upgrade to {}", get(p, "version"))),
            ..a("upgrade", releases, "Upgrade")
        },
        Action {
            help: "Version that start runs; restart to apply (vttctl default).",
            params: vec![required(param("version", "Version", KIND_VERSION))],
            argv: Some(Box::new(|p| vec!["default".into(), get(p, "version").into()])),
            title_fn: title(|p| format!("Default version {}", get(p, "version"))),
            ..a("default", releases, "Set default version")
        },
        Action {
            params: vec![required(param("version", "Version", KIND_VERSION))],
            argv: Some(Box::new(|p| vec!["extract".into(), get(p, "version").into()])),
            title_fn: title(|p| format!("Extract {}", get(p, "version"))),
            ..a("extract", releases, "Extract downloaded zip")
        },
        Action {
            danger: true,
            help: "Delete a version's zip, extracted files and image (vttctl cleanup).",
            params: vec![required(param("version", "Version", KIND_VERSION))],
            argv: Some(Box::new(|p| vec!["cleanup".into(), get(p, "version").into()])),
            title_fn: title(|p| format!("Delete version {}", get(p, "version"))),
            ..a("cleanup", releases, "Delete version")
        },
        Action {
            danger: true,
            help: "vttctl cleanup --all.",
            argv: fixed(&["cleanup", "--all"]),
            ..a("cleanup-all", releases, "Delete all versions")
        },
        // Backups.
        Action {
            help: "Archive the user data volume (vttctl backup).",
            params: vec![param("stop", "Stop FoundryVTT during the backup", KIND_BOOL)],
            argv: Some(Box::new(|p| {
                if get(p, "stop") == "true" { vec!["backup".into(), "--stop".into()] } else { vec!["backup".into()] }
            })),
            ..a("backup", backups, "Create backup")
        },
        Action {
            danger: true,
            help: "Replace the production user data with a backup; FoundryVTT stops meanwhile and the previous data is put back if it fails (vttctl restore). The target version must be the backup's or newer and able to migrate its worlds.",
            params: restore_params(),
            argv: Some({
                let params = restore_params();
                Box::new(move |p| flags(&params, p, &["restore", get(p, "file")]))
            }),
            title_fn: title(|p| {
                if get(p, "to").is_empty() {
                    format!("Restore {}", get(p, "file"))
                } else {
                    format!("Restore {} into {}", get(p, "file"), get(p, "to"))
                }
            }),
            ..a("restore", backups, "Restore")
        },
        Action {
            danger: true,
            help: "Replace the development instance's user data with a backup (vttctl restoredev).",
            params: restore_dev_params(),
            argv: Some({
                let params = restore_dev_params();
                Box::new(move |p| flags(&params, p, &["restoredev", get(p, "file")]))
            }),
            title_fn: title(|p| format!("Restore {} into dev", get(p, "file"))),
            ..a("restoredev", backups, "Restore into dev")
        },
        Action {
            danger: true,
            params: vec![required(param("file", "Backup", KIND_BACKUP))],
            argv: Some(Box::new(|p| vec!["backup".into(), "--cleanup".into(), get(p, "file").into()])),
            title_fn: title(|p| format!("Delete backup {}", get(p, "file"))),
            ..a("backup-delete", backups, "Delete backup")
        },
        Action {
            help: "Generate a random password for the /backups page. It is shown once, when the job finishes, and never written to the job log.",
            secret: true,
            ..a("backup-password", backups, "New random /backups password")
        },
        Action {
            help: "Choose the password of the /backups page (user admin; vttctl backup password).",
            params: password_params(),
            title_fn: title(|_| "Set /backups password".into()),
            ..a("backup-password-set", backups, "Set /backups password")
        },
        // Settings.
        Action {
            help: "Choose a new password for this page (user admin; vttctl admin password). Your browser then asks for it.",
            warning: "Your browser asks for the new password as soon as the job finishes. If it is lost, run `vttctl admin password --reset` on the server.",
            params: password_params(),
            title_fn: title(|_| "Change /admin password".into()),
            ..a("admin-password", settings, "Change /admin password")
        },
        Action {
            danger: true,
            help: "Publish FoundryVTT through the server's Traefik, or let vttctl run one on ports 80 and 443 with Let's Encrypt (vttctl traefik setup).",
            warning: "The public address changes and FoundryVTT restarts. With mode managed, this page moves to https://<host name>/admin/ and the old port only answers on the server itself: check DNS first.",
            params: traefik_params(),
            argv: Some(with_flags(traefik_params(), &["traefik", "setup"])),
            title_fn: title(|p| format!("HTTPS: Traefik {}", get(p, "mode"))),
            ..a("traefik-setup", settings, "Set up HTTPS (Traefik)")
        },
        Action {
            help: "Download Cloudflare's current address list and apply it (vttctl cloudflare update).",
            argv: fixed(&["cloudflare", "update"]),
            ..a("cloudflare-update", settings, "Update Cloudflare addresses")
        },
        Action {
            help: "Replace the CLOUDFLARE_ONLY address list (vttctl cloudflare set).",
            params: vec![required(param("cidrs", "CIDR ranges", KIND_CIDRS))],
            argv: Some(Box::new(|p| {
                let mut v = vec!["cloudflare".to_string(), "set".into()];
                v.extend(get(p, "cidrs").split_whitespace().map(String::from));
                v
            })),
            ..a("cloudflare-set", settings, "Set allowed addresses")
        },
        Action {
            help: "Go back to the Cloudflare list built into vttctl (vttctl cloudflare reset).",
            argv: fixed(&["cloudflare", "reset"]),
            ..a("cloudflare-reset", settings, "Built-in address list")
        },
        Action {
            help: "Write .env (vttctl config set); restart to apply.",
            params: vec![required(param("*", ".env keys", KIND_SETTINGS))],
            ..a("config-set", settings, "Save settings")
        },
        // Development instance.
        Action {
            help: "Is dev running, its version and data (vttctl dev).",
            read_only: true,
            argv: fixed(&["dev"]),
            ..a("dev", dev, "Dev status")
        },
        Action {
            help: "Worlds, systems and modules that differ (vttctl dev diff).",
            read_only: true,
            argv: fixed(&["dev", "diff"]),
            ..a("dev-diff", dev, "Compare dev with production")
        },
        Action {
            help: "Start the development instance (vttctl dev start).",
            argv: fixed(&["dev", "start"]),
            ..a("dev-start", dev, "Start dev")
        },
        Action {
            help: "Stop the development instance (vttctl dev stop).",
            argv: fixed(&["dev", "stop"]),
            ..a("dev-stop", dev, "Stop dev")
        },
        Action {
            help: "Run dev on another FoundryVTT version to try an upgrade first (vttctl dev version).",
            params: vec![param("version", "Version (empty: DEFAULT_VER)", KIND_VERSION)],
            argv: Some(Box::new(|p| {
                let v = get(p, "version");
                if v.is_empty() {
                    vec!["dev".into(), "version".into(), "--reset".into()]
                } else {
                    vec!["dev".into(), "version".into(), v.into()]
                }
            })),
            title_fn: title(|p| format!("Dev version {}", or(get(p, "version"), "default"))),
            ..a("dev-version", dev, "Dev FoundryVTT version")
        },
        Action {
            danger: true,
            help: "Replace dev's user data (or some worlds) with production's; production is not changed (vttctl dev import).",
            params: dev_import_params(),
            argv: Some(with_flags(dev_import_params(), &["dev", "import"])),
            ..a("dev-import", dev, "Import production into dev")
        },
        Action {
            danger: true,
            help: "Back up production, then replace its user data (or some worlds) with dev's, and move to dev's FoundryVTT version (vttctl dev promote).",
            warning: "Players are disconnected for a moment. The backup taken first undoes it with Restore.",
            params: dev_promote_params(),
            argv: Some(with_flags(dev_promote_params(), &["dev", "promote"])),
            ..a("dev-promote", dev, "Promote dev to production")
        },
        // Interactive commands, run in the page's terminal.
        Action {
            terminal: true,
            help: "A shell inside the app container (vttctl attach).",
            argv: fixed(&["attach"]),
            ..a("term-attach", term, "Shell in FoundryVTT's container")
        },
        Action {
            terminal: true,
            help: "FoundryVTT's process monitor (vttctl monitor).",
            argv: fixed(&["monitor"]),
            ..a("term-monitor", term, "PM2 monitor")
        },
        Action {
            terminal: true,
            help: "Live container logs (vttctl logs -f).",
            argv: fixed(&["logs", "-f", "--tail", "200"]),
            ..a("term-logs", term, "Follow the logs")
        },
        Action {
            terminal: true,
            help: "The interactive .env wizard (vttctl wizard).",
            argv: fixed(&["wizard"]),
            ..a("term-wizard", term, "Setup wizard")
        },
    ]
}

static CATALOG: LazyLock<Vec<Action>> = LazyLock::new(build_catalog);

/// The actions available with or without the dev instance.
pub fn catalog(dev_enabled: bool) -> Vec<&'static Action> {
    CATALOG.iter().filter(|a| !a.dev_only || dev_enabled).collect()
}

/// An action by ID.
pub fn find(id: &str, dev_enabled: bool) -> Option<&'static Action> {
    catalog(dev_enabled).into_iter().find(|a| a.id == id)
}

static TAG_RE: LazyLock<Regex> = LazyLock::new(|| re(r"^v?\d{1,4}\.\d{1,4}\.\d{1,4}(-[0-9A-Za-z.]{1,32})?$"));
static VERSION_RE: LazyLock<Regex> = LazyLock::new(|| re(r"^\d{1,3}\.\d{1,5}$"));
static NAME_PARAM_RE: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$"));
static EMAIL_RE: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)+$"));

fn re(s: &str) -> Regex {
    Regex::new(s).unwrap_or_else(|e| unreachable!("{e}"))
}

impl Action {
    /// What the user must type for a dangerous action: the version or file
    /// it targets, or the action ID.
    pub fn confirm_word(&self, p: &Params) -> String {
        if !self.danger {
            return String::new();
        }
        for k in ["file", "version"] {
            if !get(p, k).is_empty() {
                return get(p, k).to_string();
            }
        }
        self.id.to_string()
    }

    /// The job title shown in the job list.
    pub fn title_for(&self, p: &Params) -> String {
        self.title_fn.as_ref().map_or_else(|| self.title.to_string(), |f| f(p))
    }

    /// The fixed argv of a terminal or simple action.
    pub fn argv(&self, p: &Params) -> Vec<String> {
        self.argv.as_ref().map(|f| f(p)).unwrap_or_default()
    }

    /// Validate `p` against the declared inputs and replace each value
    /// with its normalised form.
    pub fn check(&self, p: &mut Params, backups_dir: &Path) -> anyhow::Result<()> {
        if self.params.len() == 1 && self.params[0].kind == KIND_SETTINGS {
            return check_settings(p);
        }
        if let Some(k) = p.keys().find(|k| !self.params.iter().any(|d| d.name == k.as_str())) {
            bail!("{}: unexpected parameter {k:?}", self.id);
        }
        for d in &self.params {
            let raw = get(p, d.name).to_string();
            // Passphrases may have spaces at either end.
            let v = if d.kind == KIND_PASSWORD { raw.clone() } else { raw.trim().to_string() };
            if v.trim().is_empty() {
                if d.required {
                    bail!("{} is required", d.label);
                }
                p.insert(d.name.to_string(), String::new());
                continue;
            }
            let v = validate(d, v, backups_dir)?;
            p.insert(d.name.to_string(), v);
        }
        Ok(())
    }

    /// Validate `p` and return the vttctl arguments, with placeholders for
    /// secret files. It starts nothing and writes no file.
    pub fn command_line(&self, p: &mut Params, backups_dir: &Path) -> anyhow::Result<Vec<String>> {
        self.check(p, backups_dir)?;
        self.args(p, &mut |kind, _| Ok(format!("<private {kind} file>")), "<private file>")
    }

    /// The vttctl arguments. `secret` stores a download URL or password and
    /// returns the file to pass; `password_file` is where a Secret action
    /// writes the password it generates.
    pub fn args(
        &self,
        p: &Params,
        secret: &mut dyn FnMut(&str, &str) -> anyhow::Result<String>,
        password_file: &str,
    ) -> anyhow::Result<Vec<String>> {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        match self.id {
            "backup-password" => Ok(v(&["backup", "password", "--generate", "--output-file", password_file])),
            "backup-password-set" | "admin-password" => {
                let path = secret("newpassword", get(p, "password"))?;
                let cmd = if self.id == "admin-password" { "admin" } else { "backup" };
                Ok(v(&[cmd, "password", "--password-file", &path]))
            }
            "download" => {
                let path = secret("url", get(p, "url"))?;
                Ok(v(&["download", "--url-file", &path]))
            }
            "config-set" => {
                let mut args = v(&["config", "set"]);
                args.extend(p.iter().map(|(k, val)| format!("{k}={val}")));
                Ok(args)
            }
            _ => match &self.argv {
                Some(f) => Ok(f(p)),
                None => bail!("{}: no command", self.id),
            },
        }
    }
}

fn validate(d: &Param, v: String, dir: &Path) -> anyhow::Result<String> {
    let matching = |re: &Regex, msg: &str| -> anyhow::Result<String> {
        if re.is_match(&v) { Ok(v.clone()) } else { bail!("{}: {:?} {msg}", d.label, v) }
    };
    let int_range = |lo: i64, hi: i64, msg: String| -> anyhow::Result<String> {
        match v.parse::<i64>() {
            Ok(n) if (lo..=hi).contains(&n) => Ok(v.clone()),
            _ => bail!("{msg}"),
        }
    };
    match d.kind {
        KIND_VERSION => matching(&VERSION_RE, "must look like 13.351"),
        KIND_NAME => matching(&NAME_PARAM_RE, "may only contain letters, digits, '.', '_' and '-'"),
        KIND_TAG => matching(&TAG_RE, "must look like v1.4.0"),
        KIND_EMAIL => matching(&EMAIL_RE, "is not an email address"),
        KIND_INT => int_range(1, 100_000, format!("{} must be a number between 1 and 100000", d.label)),
        KIND_PORT => int_range(1, 65535, format!("{} must be a port between 1 and 65535", d.label)),
        KIND_BACKUP => {
            super::valid_name(&v)?;
            if !dir.join(&v).exists() {
                bail!("backup {v} not found");
            }
            Ok(v)
        }
        KIND_URL => {
            let host = v.strip_prefix("https://").map(|r| r.split(['/', '?', '#']).next().unwrap_or(""));
            if host.is_none_or(str::is_empty) || v.contains([' ', '\t', '\r', '\n']) || v.len() > 4096 {
                bail!("the download URL must be an https:// timed URL");
            }
            Ok(v)
        }
        KIND_BOOL => {
            if v != "true" && v != "false" {
                bail!("{} must be true or false", d.label);
            }
            Ok(v)
        }
        KIND_CHOICE => {
            if !d.options.contains(&v.as_str()) {
                bail!("{} must be one of {}", d.label, d.options.join(", "));
            }
            Ok(v)
        }
        KIND_CIDRS => {
            let ranges = crate::cloudflare::parse(&v).map_err(|e| anyhow::anyhow!("{}: {e:#}", d.label))?;
            Ok(ranges.iter().map(ToString::to_string).collect::<Vec<_>>().join(" "))
        }
        KIND_WORLDS => {
            let ids: Vec<&str> = v.split([',', ' ', '\n', '\t']).filter(|s| !s.is_empty()).collect();
            if ids.len() > 50 {
                bail!("{}: at most 50 worlds", d.label);
            }
            if let Some(bad) = ids.iter().find(|id| !backup::WORLD_ID_RE.is_match(id)) {
                bail!("{}: {bad:?} is not a world ID", d.label);
            }
            Ok(ids.join(" "))
        }
        KIND_PASSWORD => {
            backup::htpasswd::check_password(&v).map_err(|e| anyhow::anyhow!("{}: {e:#}", d.label))?;
            Ok(v)
        }
        _ => Ok(v),
    }
}

fn check_settings(p: &Params) -> anyhow::Result<()> {
    if p.is_empty() {
        bail!("no settings to save");
    }
    let mut cfg = Config::defaults();
    for (k, v) in p {
        if !config::KEYS.contains(&k.as_str()) {
            bail!("unknown setting {k:?}");
        }
        if v.contains(['\r', '\n']) {
            bail!("{k}: value must be on one line");
        }
        cfg.set(k, v)?;
    }
    Ok(())
}
