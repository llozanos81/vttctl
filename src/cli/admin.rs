//! Logins for /admin and /backups, `vttctl admin` and `vttctl config`
//! (port of `internal/cli/admin.go`).

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};

use super::app::{App, GROUP_SETUP};
use super::cmd::{Args, Command, Flag, Matches};
use crate::backup::htpasswd::{htpasswd_line, random_string};
use crate::config;
use crate::ctx::Ctx;
use crate::docker;

const PASSWORD_ALPHABET: &str = "ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";

/// Keeps password hashes away from other local users.
const LOGIN_FILE_MODE: u32 = 0o600;

/// One nginx basic-auth file.
pub struct Login {
    /// The htpasswd file.
    pub path: PathBuf,
    /// "Backups page" / "Admin interface".
    pub label: &'static str,
    /// The command that changes it.
    pub hint: &'static str,
}

impl App {
    /// The /backups login.
    pub fn backups_login(&self) -> Login {
        Login { path: self.paths.htpasswd(), label: "Backups page", hint: "vttctl backup password" }
    }

    /// The /admin login.
    pub fn admin_login(&self) -> Login {
        Login { path: self.paths.admin_htpasswd(), label: "Admin interface", hint: "vttctl admin password" }
    }

    /// Create a login with a random password the first time. The password
    /// is shown on a terminal; otherwise (cron, /admin jobs) it is saved to
    /// a private file in the secrets directory instead of a log. Existing
    /// files are made private: only the auth service reads them.
    pub fn ensure_login(&self, l: &Login) -> Result<()> {
        if let Ok(m) = fs::metadata(&l.path) {
            if !m.is_dir() && m.len() > 0 {
                if m.permissions().mode() & 0o777 != LOGIN_FILE_MODE {
                    fs::set_permissions(&l.path, fs::Permissions::from_mode(LOGIN_FILE_MODE))
                        .with_context(|| format!("make {} private", l.path.display()))?;
                }
                return Ok(());
            }
            if m.is_dir() {
                // Created by Docker when the file was missing.
                fs::remove_dir(&l.path).with_context(|| format!("{} is a directory; remove it", l.path.display()))?;
            }
        }
        let pw = random_string(20, PASSWORD_ALPHABET)?;
        write_login(&l.path, "admin", &pw)?;
        if self.stdout_tty {
            self.log.warn(format!("{} login created: user admin, password {pw}", l.label));
            self.log.warn(format!("Store it now; change it with `{}`.", l.hint));
            return Ok(());
        }
        let base = l.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let file = self.paths.secrets().join(format!("{}-password.txt", base.trim_end_matches(".htpasswd")));
        let _ = fs::remove_file(&file); // left over from an earlier login
        write_secret_file(&file, &pw)?;
        self.log.warn(format!(
            "{} login created for user admin. Not a terminal, so the password was saved to {}: read it, then delete the file. Change it with `{}`.",
            l.label,
            file.display(),
            l.hint
        ));
        Ok(())
    }
}

/// Write an htpasswd file with one user.
pub fn write_login(path: &Path, user: &str, pw: &str) -> Result<()> {
    let line = htpasswd_line(user, pw)?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    config::write_file_atomic(path, line.as_bytes(), LOGIN_FILE_MODE)
}

/// Store a generated password in a new private file. It refuses to
/// overwrite: the path is chosen by the caller (or the agent).
pub fn write_secret_file(path: &Path, pw: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        // New directories are private; existing ones keep their mode.
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    let mut f =
        OpenOptions::new().write(true).create_new(true).mode(0o600).open(path).context("write password file")?;
    if let Err(e) = writeln!(f, "{pw}") {
        drop(f);
        let _ = fs::remove_file(path);
        return Err(anyhow::Error::from(e).context("write password file"));
    }
    Ok(())
}

const PASSWORD_LONG: &str = "Without flags the new password is asked twice on the terminal. --generate
(or --reset) creates a random one and prints only the password on standard
output, never in the log; with --output-file it is written to a new private
file instead. --stdin reads it from standard input for scripts, and
--password-file from a private file that is deleted after reading (used by
/admin, so the password never appears in a process list). The
password is stored as a SHA-512 crypt hash and applies immediately, without
restarting nginx.";

const PASSWORD_EXAMPLE: &str = "  vttctl admin password             # type a new password
  vttctl admin password --reset     # forgot it: print a new random one
  PW=$(vttctl backup password --generate)
  echo \"$PW\" | vttctl admin password --stdin";

/// A `password` command for a login.
pub fn password_cmd(short: &str, run: super::cmd::RunFn<App>) -> Command<App> {
    Command::new("password", short)
        .long(format!("{short}.\n\n{PASSWORD_LONG}"))
        .example(PASSWORD_EXAMPLE)
        .flag(Flag::string("user", "admin", "user name"))
        .flag(Flag::bool("generate", "generate a random password and print it"))
        .flag(Flag::bool("reset", "same as --generate"))
        .flag(Flag::bool("stdin", "read the password from standard input"))
        .flag(Flag::string(
            "output-file",
            "",
            "with --generate, write the password to this new private file instead of standard output",
        ))
        .flag(Flag::string("password-file", "", "read the password from this private file and delete it"))
        .run(run)
}

fn exclusive(m: &Matches, group: &[&str]) -> Result<()> {
    let set: Vec<&str> = group.iter().copied().filter(|f| m.changed(f)).collect();
    if set.len() > 1 {
        bail!(
            "if any flags in the group [{}] are set none of the others can be; [{}] were all set",
            group.join(" "),
            set.join(" ")
        );
    }
    Ok(())
}

/// Set a login's password as the flags say.
pub fn set_password(a: &mut App, l: Login, m: &Matches) -> Result<()> {
    exclusive(m, &["generate", "stdin", "password-file"])?;
    exclusive(m, &["reset", "stdin", "password-file"])?;
    let generate = m.bool("generate") || m.bool("reset");
    let (user, out_file, pw_file) = (m.str("user"), m.str("output-file"), m.str("password-file"));
    if !out_file.is_empty() && !generate {
        bail!("--output-file needs --generate");
    }
    let pw = if generate {
        random_string(20, PASSWORD_ALPHABET)?
    } else if !pw_file.is_empty() {
        let data = fs::read_to_string(&pw_file).context("read password file")?;
        fs::remove_file(&pw_file).context("delete password file")?;
        data.split('\n').next().unwrap_or("").trim_end_matches('\r').to_string()
    } else if m.bool("stdin") {
        let mut line = String::new();
        let n = BufReader::new(a.stdin.clone()).read_line(&mut line).context("read password from stdin")?;
        if n == 0 {
            bail!("read password from stdin: EOF");
        }
        line.trim_end_matches(['\r', '\n']).to_string()
    } else {
        let pw = a.prompt.password("New password")?;
        let again = a.prompt.password("Repeat password")?;
        if pw != again {
            bail!("passwords do not match");
        }
        pw
    };
    write_login(&l.path, &user, &pw)?;
    if generate {
        if out_file.is_empty() {
            a.out(format!("{pw}\n"));
        } else {
            write_secret_file(Path::new(&out_file), &pw)?;
        }
    }
    a.log.ok(format!("{} login updated for user {user}.", l.label));
    Ok(())
}

fn admin_password(a: &mut App, _: &Ctx, m: &Matches) -> Result<()> {
    let l = a.admin_login();
    set_password(a, l, m)
}

fn admin_restart(a: &mut App, ctx: &Ctx, _: &Matches) -> Result<()> {
    let mut services = vec![docker::AUTH_SERVICE];
    if a.cfg.web_admin {
        services.push(docker::AGENT_SERVICE);
    }
    let mut args = vec!["restart"];
    args.extend(&services);
    a.docker.compose(ctx, false, &args)?;
    a.log.ok(format!("Restarted {}.", services.join(" and ")));
    Ok(())
}

/// `vttctl admin`.
pub fn admin_cmd() -> Command<App> {
    Command::new("admin", "Manage the /admin web interface login")
        .group(GROUP_SETUP)
        .long(
            "The /admin page runs vttctl commands from a browser: status, downloads,
builds, upgrades, start/stop, backups, uploads and restores. It needs
WEB_ADMIN=true (the default) and its own login, separate from /backups.",
        )
        .subs([
            password_cmd("Set or reset the login for the /admin web interface", admin_password),
            Command::new("restart", "Restart the /admin agent and the login service (FoundryVTT keeps running)")
                .env()
                .run(admin_restart),
        ])
}

fn config_show(a: &mut App, _: &Ctx, _: &Matches) -> Result<()> {
    let mut s = String::new();
    for (k, v) in a.cfg.values() {
        s.push_str(&format!("{k}={v}\n"));
    }
    a.out(s);
    Ok(())
}

fn config_set(a: &mut App, _: &Ctx, m: &Matches) -> Result<()> {
    let mut cfg = a.cfg.clone();
    let mut changes = std::collections::BTreeMap::new();
    for arg in &m.args {
        let (k, v, ok) = match arg.split_once('=') {
            Some((k, v)) => (k, v, true),
            None => (arg.as_str(), "", false),
        };
        let k = k.trim().to_uppercase();
        if !ok || !config::KEYS.contains(&k.as_str()) {
            bail!("{arg:?}: expected KEY=VALUE with KEY one of {}", config::KEYS.join(", "));
        }
        if v.contains(['\n', '\r']) {
            bail!("{k}: value must be on one line");
        }
        cfg.set(&k, v)?;
        changes.insert(k, v.trim().to_string());
    }
    cfg.validate()?;
    for (k, v) in &changes {
        config::set_key(&a.paths.env(), k, v)?;
        a.log.info(format!("{k}={v}"));
    }
    a.log.ok(format!("Saved {}. Run `vttctl restart` to apply the changes.", a.paths.env().display()));
    Ok(())
}

/// `vttctl config`.
pub fn config_cmd() -> Command<App> {
    Command::new("config", "Show the .env settings (config set KEY=VALUE changes them)")
        .group(GROUP_SETUP)
        .env()
        .run(config_show)
        .subs([Command::new("set KEY=VALUE...", "Change .env settings (validated; other lines and comments are kept)")
            .long(
                "Change one or more .env settings. Values are validated together before
anything is written. Run `vttctl restart` to apply them.",
            )
            .example("  vttctl config set HOSTNAME=vtt DOMAIN=example.com PUBLIC_PROD_PORT=443 SSL_ENABLED=true")
            .args(Args::Min(1))
            .env()
            .run(config_set)])
}
