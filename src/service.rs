//! Renders the files that run vttctl as a service: FoundryVTT and
//! everything around it (nginx, the login service, /admin, Traefik) start
//! when the server boots and stop cleanly when it shuts down, and scheduled
//! jobs keep the Cloudflare address list (and optionally vttctl itself) up
//! to date.
//!
//! It supports systemd (Ubuntu, Debian, RHEL and clones, Fedora, Amazon
//! Linux, openSUSE, Arch and most others) and OpenRC (Alpine, Gentoo).

use std::collections::BTreeMap;
use std::sync::LazyLock;

use anyhow::bail;
use regex::Regex;

/// Main unit.
pub const MAIN: &str = "vttctl.service";
/// Cloudflare list update service.
pub const CLOUDFLARE_SVC: &str = "vttctl-cloudflare.service";
/// Cloudflare list update timer.
pub const CLOUDFLARE_TMR: &str = "vttctl-cloudflare.timer";
/// Self-update service.
pub const UPDATE_SVC: &str = "vttctl-update.service";
/// Self-update timer.
pub const UPDATE_TMR: &str = "vttctl-update.timer";

/// Where systemd units are installed on the host.
pub const DIR: &str = "/etc/systemd/system";

/// Every unit vttctl may install, for uninstalling.
pub const ALL: &[&str] = &[MAIN, CLOUDFLARE_SVC, CLOUDFLARE_TMR, UPDATE_SVC, UPDATE_TMR];

/// Timer units, enabled and started on install.
pub const TIMERS: &[&str] = &[CLOUDFLARE_TMR, UPDATE_TMR];

/// Init system name: systemd.
pub const SYSTEMD: &str = "systemd";
/// Init system name: OpenRC.
pub const OPENRC: &str = "openrc";

/// OpenRC init script.
pub const OPENRC_SCRIPT: &str = "/etc/init.d/vttctl";
/// OpenRC daily Cloudflare job.
pub const OPENRC_CLOUDFLARE: &str = "/etc/periodic/daily/vttctl-cloudflare";
/// OpenRC weekly self-update job.
pub const OPENRC_UPDATE: &str = "/etc/periodic/weekly/vttctl-update";

/// Every OpenRC file vttctl may install.
pub const OPENRC_ALL: &[&str] = &[OPENRC_SCRIPT, OPENRC_CLOUDFLARE, OPENRC_UPDATE];

/// One file to install on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    /// File name in ~/.vttctl/systemd.
    pub name: String,
    /// Path on the host.
    pub dest: String,
    /// Octal mode, e.g. "0644".
    pub mode: String,
    /// Content.
    pub content: Vec<u8>,
}

/// Describes the install.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Login name of `uid` on the host (OpenRC runs vttctl with su).
    pub user: String,
    /// The vttctl home.
    pub home: String,
    /// Its vttctl binary (~/.vttctl/bin/vttctl).
    pub binary: String,
    /// User that runs vttctl.
    pub uid: i64,
    /// Group that runs vttctl.
    pub gid: i64,
    /// Group that owns the Docker socket.
    pub docker_gid: i64,
    /// Adds a weekly `vttctl self-update`.
    pub auto_update: bool,
}

static PATH_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^/[A-Za-z0-9._/+-]+$").expect("valid regex"));
static USER_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z_][a-z0-9_.-]{0,31}$").expect("valid regex"));

const HEADER: &str = "# Managed by vttctl (`vttctl service install`); `vttctl service uninstall` removes it.\n";

impl Options {
    fn check(&self) -> anyhow::Result<()> {
        for p in [&self.home, &self.binary] {
            if !PATH_RE.is_match(p) {
                bail!(
                    "{p:?}: the vttctl home must be a plain path (letters, digits, '.', '_', '+', '-', '/') to run as a service"
                );
            }
        }
        if self.uid < 0 || self.gid < 0 || self.docker_gid < 0 {
            bail!("invalid user {}:{} or Docker group {}", self.uid, self.gid, self.docker_gid);
        }
        Ok(())
    }

    fn unit(&self, name: &str) -> String {
        let (b, h, u, g, d) = (&self.binary, &self.home, self.uid, self.gid, self.docker_gid);
        let body = match name {
            MAIN => format!(
                "[Unit]
Description=FoundryVTT managed by vttctl (nginx, login service, /admin)
Documentation=https://github.com/llozanos81/vttctl
Requires=docker.service
After=docker.service network-online.target
Wants=network-online.target

[Service]
Type=oneshot
RemainAfterExit=yes
User={u}
Group={g}
SupplementaryGroups={d}
Environment=VTTCTL_NO_DELEGATE=1
ExecStart={b} --home {h} --yes start
ExecReload={b} --home {h} --yes refresh
# Stops FoundryVTT cleanly (worlds are saved) before Docker shuts down.
ExecStop={b} --home {h} --yes stop
TimeoutStartSec=15min
TimeoutStopSec=5min

[Install]
WantedBy=multi-user.target
"
            ),
            CLOUDFLARE_SVC => format!(
                "[Unit]
Description=Update the Cloudflare addresses allowed by vttctl (CLOUDFLARE_ONLY)
Requires=docker.service
After=docker.service network-online.target
Wants=network-online.target

[Service]
Type=oneshot
User={u}
Group={g}
SupplementaryGroups={d}
Environment=VTTCTL_NO_DELEGATE=1
ExecStart={b} --home {h} --yes cloudflare update --if-enabled
"
            ),
            CLOUDFLARE_TMR => "[Unit]
Description=Daily update of the Cloudflare addresses allowed by vttctl

[Timer]
OnCalendar=daily
RandomizedDelaySec=1h
Persistent=true

[Install]
WantedBy=timers.target
"
            .to_string(),
            UPDATE_SVC => format!(
                "[Unit]
Description=Upgrade vttctl and /admin to the latest release
Requires=docker.service
After=docker.service network-online.target
Wants=network-online.target

[Service]
Type=oneshot
User={u}
Group={g}
SupplementaryGroups={d}
Environment=VTTCTL_NO_DELEGATE=1
ExecStart={b} --home {h} --yes self-update
"
            ),
            _ => "[Unit]
Description=Weekly upgrade of vttctl to the latest release

[Timer]
OnCalendar=weekly
RandomizedDelaySec=6h
Persistent=true

[Install]
WantedBy=timers.target
"
            .to_string(),
        };
        format!("{HEADER}{body}")
    }
}

/// The OpenRC init script and crond periodic jobs.
pub fn render_openrc(o: &Options) -> anyhow::Result<Vec<File>> {
    o.check()?;
    if !USER_RE.is_match(&o.user) {
        bail!("user name {:?} is not supported by the OpenRC service", o.user);
    }
    let run = |args: &str| {
        format!("su -s /bin/sh -c 'VTTCTL_NO_DELEGATE=1 {} --home {} --yes {args}' {}", o.binary, o.home, o.user)
    };
    let script = format!(
        "#!/sbin/openrc-run
{HEADER}
description=\"FoundryVTT managed by vttctl (nginx, login service, /admin)\"

depend() {{
\tneed docker
\tafter net
}}

start() {{
\tebegin \"Starting FoundryVTT (vttctl)\"
\t{}
\teend $?
}}

stop() {{
\t# Stops FoundryVTT cleanly (worlds are saved) before Docker shuts down.
\tebegin \"Stopping FoundryVTT (vttctl)\"
\t{}
\teend $?
}}

reload() {{
\tebegin \"Applying vttctl (refresh)\"
\t{}
\teend $?
}}
",
        run("start"),
        run("stop"),
        run("refresh")
    );
    let mut files = vec![File {
        name: "vttctl".into(),
        dest: OPENRC_SCRIPT.into(),
        mode: "0755".into(),
        content: script.into_bytes(),
    }];
    let mut jobs = vec![("vttctl-cloudflare", OPENRC_CLOUDFLARE, "cloudflare update --if-enabled")];
    if o.auto_update {
        jobs.push(("vttctl-update", OPENRC_UPDATE, "self-update"));
    }
    for (name, dest, args) in jobs {
        files.push(File {
            name: name.into(),
            dest: dest.into(),
            mode: "0755".into(),
            content: format!("#!/bin/sh\n{HEADER}exec {}\n", run(args)).into_bytes(),
        });
    }
    Ok(files)
}

/// The systemd units as files, sorted by name.
pub fn render_systemd(o: &Options) -> anyhow::Result<Vec<File>> {
    Ok(render(o)?
        .into_iter()
        .map(|(n, c)| File { dest: format!("{DIR}/{n}"), name: n, mode: "0644".into(), content: c })
        .collect())
}

/// The systemd units to install, by name.
pub fn render(o: &Options) -> anyhow::Result<BTreeMap<String, Vec<u8>>> {
    o.check()?;
    let mut names = vec![MAIN, CLOUDFLARE_SVC, CLOUDFLARE_TMR];
    if o.auto_update {
        names.extend([UPDATE_SVC, UPDATE_TMR]);
    }
    Ok(names.into_iter().map(|n| (n.to_string(), o.unit(n).into_bytes())).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders() {
        let mut o = Options {
            home: "/home/gm/.vttctl".into(),
            binary: "/home/gm/.vttctl/bin/vttctl".into(),
            uid: 1000,
            gid: 1000,
            docker_gid: 998,
            user: "gm".into(),
            auto_update: false,
        };
        assert_eq!(render_systemd(&o).unwrap().len(), 3);
        o.auto_update = true;
        let files = render_systemd(&o).unwrap();
        assert_eq!(files.len(), 5);
        assert_eq!(files[0].dest, "/etc/systemd/system/vttctl-cloudflare.service");
        let m = render(&o).unwrap();
        let main = String::from_utf8(m[MAIN].clone()).unwrap();
        for want in [
            "User=1000",
            "SupplementaryGroups=998",
            "ExecStart=/home/gm/.vttctl/bin/vttctl --home /home/gm/.vttctl --yes start",
            "ExecStop=",
            "WantedBy=multi-user.target",
        ] {
            assert!(main.contains(want), "unit misses {want:?}");
        }
        let rc = render_openrc(&o).unwrap();
        assert_eq!(rc.len(), 3);
        assert_eq!(rc[0].dest, OPENRC_SCRIPT);
        assert_eq!(rc[0].mode, "0755");
        let script = String::from_utf8(rc[0].content.clone()).unwrap();
        assert!(script.contains(
            "su -s /bin/sh -c 'VTTCTL_NO_DELEGATE=1 /home/gm/.vttctl/bin/vttctl --home /home/gm/.vttctl --yes start' gm"
        ));
        for home in ["/home/g m/.vttctl", "/h/'; rm -rf /", "relative"] {
            let bad = Options { home: home.into(), binary: "/x".into(), ..Default::default() };
            assert!(render_systemd(&bad).is_err(), "accepted {home:?}");
        }
        o.user = "gm'x".into();
        assert!(render_openrc(&o).is_err());
    }
}
