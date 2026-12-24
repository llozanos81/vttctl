# vttctl

![Platforms](https://img.shields.io/badge/platforms-amd64%20%7C%20arm64-blue)
![FoundryVTT](https://img.shields.io/badge/FoundryVTT-v9%20%E2%80%93%20v14-orange)

`vttctl` installs and runs [FoundryVTT](https://foundryvtt.com) on a Linux
server with Docker. It is a single static binary. It downloads a FoundryVTT
release and builds a Docker image for that version. It then runs the image
behind nginx with Docker Compose. It also backs up and restores your worlds.

## Requirements

- Linux on `x86_64` or `aarch64`.
- Docker Engine with the Compose v2 plugin (`docker compose`). Run vttctl as
  root or as a user in the `docker` group.
- A FoundryVTT license.

Nothing else is needed. vttctl does not need Python, jq, unzip or bash.

Supported distributions:

| Distribution | Versions | Init (for `vttctl service`) |
| --- | --- | --- |
| Ubuntu | 20.04, 22.04, 24.04, 26.04 | systemd |
| Debian | 10, 11, 12, 13 | systemd |
| CentOS | 7 | systemd |
| Rocky Linux, AlmaLinux, RHEL | 8, 9, 10 | systemd |
| Oracle Linux | 8, 9 | systemd |
| Amazon Linux | 2023 | systemd |
| Fedora | 41, 42, 43 | systemd |
| openSUSE Leap | 15, 16 | systemd |
| openSUSE Tumbleweed, Arch Linux | rolling | systemd |
| Alpine Linux | 3.21, 3.22, 3.23 | OpenRC |

The end-to-end suite (`TestDistros`) installs vttctl with `install.sh` on
each of them and checks that it recognises the system.

vttctl itself only needs Docker: it runs every host command (service files,
reboot) through a short-lived privileged container, so it does not depend on
the distribution's tools. On other distributions it warns, and continues if
Docker works.

## Install

### One-liner

```bash
curl -fsSL https://raw.githubusercontent.com/llozanos81/vttctl/main/install.sh | sh
```

The script finds your CPU architecture and downloads the matching binary
from the latest GitHub release. It checks the binary against the release's
`checksums.txt` and installs it to `/usr/local/bin`, using `sudo` if needed.
If [cosign](https://docs.sigstore.dev/cosign/system_config/installation/)
is installed, it also verifies `checksums.txt`'s Sigstore signature, which
proves the file was produced by this repository's release workflow. Run it
as your normal user, not with `sudo`: it uses `sudo` only to write to
`/usr/local/bin`. Variables change what it does:

```bash
curl -fsSL https://raw.githubusercontent.com/llozanos81/vttctl/main/install.sh \
  | VTTCTL_VERSION=v1.0.0 PREFIX="$HOME/.local/bin" VTTCTL_VERIFY=require sh
```

| Variable | Default | Meaning |
| --- | --- | --- |
| `VTTCTL_VERSION` | `latest` | release tag to install |
| `PREFIX` | `/usr/local/bin` | install directory |
| `VTTCTL_VERIFY` | `auto` | `auto` verifies the signature when cosign is installed; `require` fails without cosign or a signature; `skip` checks the checksum only |
| `VTTCTL_REFRESH` | `auto` | `skip` does not apply an upgrade to the existing install (see [Upgrading vttctl](#upgrading-vttctl)) |
| `VTTCTL_DOWNLOAD_URL` | GitHub releases | base URL of a mirror with the release files |

### Manual

```bash
ARCH=$(uname -m | sed 's/x86_64/amd64/; s/aarch64/arm64/')
curl -fLO "https://github.com/llozanos81/vttctl/releases/latest/download/vttctl_linux_${ARCH}"
curl -fLO "https://github.com/llozanos81/vttctl/releases/latest/download/checksums.txt"
sha256sum --check --ignore-missing checksums.txt
sudo install -m 0755 "vttctl_linux_${ARCH}" /usr/local/bin/vttctl
vttctl version
```

To check where the files come from, verify the signature of
`checksums.txt`, or the binary's build provenance with the GitHub CLI:

```bash
curl -fLO "https://github.com/llozanos81/vttctl/releases/latest/download/checksums.txt.sigstore.json"
cosign verify-blob --bundle checksums.txt.sigstore.json \
  --certificate-identity-regexp '^https://github.com/llozanos81/vttctl/\.github/workflows/release\.yml@refs/tags/v' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com checksums.txt
gh attestation verify "vttctl_linux_${ARCH}" --repo llozanos81/vttctl
```

### From source

Requires rustup; it installs the toolchain pinned in
`rust-toolchain.toml`. The allow-listed C crate (ring) also needs
`musl-tools` (for arm64, also `gcc-aarch64-linux-gnu` and `libc6-dev-arm64-cross`).

```bash
git clone https://github.com/llozanos81/vttctl && cd vttctl
make build          # static ./vttctl (musl) for this machine
```

The binary is static on purpose. The `/admin` agent runs the same binary
inside an Alpine container, where a glibc-linked build cannot start.

### Shell completion

```bash
vttctl completion bash | sudo tee /etc/bash_completion.d/vttctl >/dev/null
# zsh:  vttctl completion zsh  > "${fpath[1]}/_vttctl"
# fish: vttctl completion fish > ~/.config/fish/completions/vttctl.fish
```

## Quick start

```bash
vttctl validate          # check the host, create ~/.vttctl and .env
vttctl download "<TIMED_URL>"
vttctl build             # build foundryvtt:<version>
vttctl start
vttctl info              # is it up? which world is active?
```

To get the timed URL, log in to foundryvtt.com and open **Purchased Licenses**.
Select the **Linux/NodeJS** operating system and copy the link. The link
expires after a few minutes and is personal. vttctl never prints or logs it.

The first `build` sets `DEFAULT_VER`. FoundryVTT is then served at
`http://<HOSTNAME>.<DOMAIN>:<PUBLIC_PROD_PORT>`.

## Where files live

vttctl keeps every file it downloads or generates in `~/.vttctl`. Use
`--home <dir>` or `VTTCTL_HOME=<dir>` to use another directory.

```text
~/.vttctl/
├── .env                     configuration
├── vttctl.lock              held by the command changing the install (see below)
├── downloads/               FoundryVTT release zips (and install.sh's staging)
├── FoundryVTT/
│   ├── <version>/           extracted releases (Docker build context)
│   ├── Dockerfile           rendered by `vttctl build`
│   └── docker-entrypoint.sh, foundryvtt.json, topdirsize.sh
├── backups/FoundryVTT/      backups, *.md5, metadata.json, index.html
├── backups/uploads/         unfinished /admin uploads (resumable)
├── bin/vttctl               copy of vttctl run by the /admin agent (+ vttctl.version)
├── docker/                  Compose files, nginx config and logins
├── logs/vttctl.log          log of every vttctl command, /admin job and the agent
├── logs/jobs/<id>.log       output of finished /admin jobs
├── cloudflare/ips.txt       CLOUDFLARE_ONLY address list
├── troubleshoot/            last report and screenshot
├── traefik/                 managed Traefik routes and certificates
├── systemd/                 copies of the installed service units
└── secrets/                 one-shot password and URL files (0700)
```

`logs/vttctl.log` gets each log line with the command that wrote it, for
example `[2026-12-21 10:00:00] [INFO] [backup] * …`. It is rotated to
`vttctl.log.1` at 10 MiB. The `/admin` page keeps the newest 30 finished job
containers; older ones are removed after their output is saved in
`logs/jobs/` (the newest 500 are kept). Passwords and download URLs never
reach these logs. Terminal sessions are not recorded.

One change at a time: every command that changes the installation (CLI,
`/admin` job or scheduled unit) holds `vttctl.lock` while it runs. Another
one started meanwhile stops at once with `another vttctl command is
changing this installation (vttctl restore, pid …, since …)`. Commands that
only read (`status`, `info`, `logs`, `backup list`, …) never wait. The lock
is released when the command ends, even if it is killed.

Files outside `~/.vttctl` are only those that must live elsewhere: the
binary on your `PATH`, the service units in `/etc` (`vttctl service
install`), Docker images and volumes, and FoundryVTT's own logs inside the
user-data volume.

The Compose files, nginx config, entrypoint and version table are built
into the binary. vttctl rewrites them on `validate`, `build`, `start` and
`refresh`, so upgrading vttctl updates them too. Do not edit them by hand; your changes
will be overwritten.

User data (worlds, systems, modules) lives in the Docker volume
`foundryvtt_UserData`, not in `~/.vttctl`.

## Configuration

`vttctl validate` creates `~/.vttctl/.env`. On a terminal it starts a
wizard; otherwise it writes the defaults. To edit the file later, run
`vttctl wizard`, `vttctl config set KEY=VALUE…`, the Settings tab in
`/admin`, or a text editor. Comments are allowed. See
[`dotenv.example`](dotenv.example).

| Key | Default | Meaning |
| --- | --- | --- |
| `HOSTNAME` | `vtt` | Host part of the public name. Leave it empty to use just `DOMAIN`. |
| `DOMAIN` | `localhost` | Domain part of the public name. |
| `SSL_ENABLED` | `false` | Set to `true` when a proxy in front (Traefik or Cloudflare) terminates HTTPS. FoundryVTT's invitation links then use `https://`. |
| `NGINX_PROD_PORT` | `30000` | Host port nginx listens on. |
| `PUBLIC_PROD_PORT` | `30000` | Port users connect to, if a proxy sits in front. |
| `NGINX_DEV_PORT` | `9043` | Host port of the development instance. |
| `DEFAULT_VER` | *(empty)* | FoundryVTT version that `start` runs. |
| `DEV_ENABLED` | `false` | Also start a development instance with its own volume. See [Development instance](#development-instance). |
| `DEV_VER` | *(empty)* | FoundryVTT version of the development instance; empty runs `DEFAULT_VER`. |
| `TIMEZONE` | `UTC` | Timezone set in the image. |
| `FOUNDRY_UID` / `FOUNDRY_GID` | `3000` | User and group FoundryVTT runs as. |
| `WEB_ADMIN` | `true` | Run the `/admin` web interface. |
| `TRUSTED_PROXIES` | *(empty)* | Reverse proxies in front of vttctl (comma-separated addresses or CIDRs, e.g. `172.16.0.0/12`). The login lockout then uses the client address from their `X-Forwarded-For`. See [Login protection](#login-protection). |
| `TRAEFIK` | `external` | How players reach FoundryVTT: `external` (a Traefik you run), `managed` (a Traefik run by vttctl on 80/443 with Let's Encrypt) or `off`. See [HTTPS with Traefik](#https-with-traefik). |
| `TRAEFIK_NETWORK` | `frontend` | `external`: Docker network shared with your Traefik. |
| `TRAEFIK_ENTRYPOINT` | `web` | `external`: your Traefik's entry point. |
| `TRAEFIK_CERTRESOLVER` | *(empty)* | `external`: your Traefik's certificate resolver; empty uses its default certificate. |
| `ACME_EMAIL` | *(empty)* | `managed`: optional contact email for Let's Encrypt. |
| `ACME_CA_SERVER` | Let's Encrypt | `managed`: ACME directory URL, e.g. Let's Encrypt staging for tests. |
| `CLOUDFLARE_ONLY` | `false` | Accept connections only from Cloudflare's proxies (and the server's own networks). See [Cloudflare](#cloudflare-in-front). |

After changing `.env`, run `vttctl restart`.

## Everyday use

```bash
vttctl info                 # running?, version, active world
vttctl status --json        # same as JSON, for monitoring
vttctl logs -f              # follow container logs
vttctl reload               # restart only the Node.js process
vttctl restart              # stop + start (applies .env changes)
vttctl stop
```

Use `-y` / `--yes` to answer yes to every confirmation, for example in
cron jobs. Commands that need a choice fail when not run on a terminal,
unless you pass the value as an argument.

## Web administration (/admin)

`http(s)://<fqdn>:<port>/admin/` runs vttctl from a browser. Every vttctl
command is available, in these tabs:

- **Dashboard:** FoundryVTT status, active world, versions, containers,
  free disk space, and alerts: server stopped, no recent backup, low disk,
  no HTTPS, missing certificate, an old Cloudflare address list, a newer
  vttctl release.
- **Server:** start, restart, reload and stop; host information,
  status, diagnostics, `validate`, `version`; remove containers or data.
  Upgrade vttctl and `/admin` (`self-update`), restart `/admin`, install or
  remove the boot service, and reboot the Linux server.
- **Releases:** download a release, then extract, build, make default,
  upgrade (with backup) or delete each version.
- **Backups:** create, inspect, restore (into a newer version, merge, take
  a backup first), copy to dev and delete. Upload archives: they are sent in
  64 MiB pieces and resume after an interruption, so archives of tens of
  GiB are fine. vttctl checks free disk space first. Uploaded files appear
  on `/backups`. Set the `/backups` password here too.
- **Dev:** the development instance: start, stop, its FoundryVTT version,
  compare with production, import production, promote to production.
- **HTTPS:** the Traefik mode, the detected Traefik instances and the
  certificate; set up HTTPS (`traefik setup`) with a form, including
  "Cloudflare serves HTTPS" and "Disable HTTPS".
- **Settings:** every `.env` key, grouped, with help. Changed values are
  highlighted; "Save and restart" applies them. Edit, download or reset the
  Cloudflare address list. Change the `/admin` password.
- **Troubleshoot:** connect to FoundryVTT at its public name like a player
  and check each layer, with a screenshot of what players see. See
  [Troubleshooting](#troubleshooting).
- **Terminal:** `attach` (a shell in FoundryVTT's container), `monitor`,
  `logs -f` and `wizard` in a terminal in the page (xterm.js).
- **Logs:** read `vttctl.log` (and the rotated `.1`), the output of each
  vttctl container (FoundryVTT, nginx, the login service, the agent, dev)
  and of finished jobs. Choose how many lines, keep only warnings or
  errors, search, follow new lines every 3 seconds, copy or download.
  Read-only: no file outside `~/.vttctl/logs` and no container outside
  vttctl's two Compose projects can be opened.
- **Jobs:** every action runs as a job; its live log stays available and
  can be copied.
- **All commands:** the full catalog, with every option.

Before an action runs, a dialog shows the exact command (`vttctl -y …`).
Dangerous actions ask you to type the file name, version or action name.
Each action runs the same vttctl binary in a short-lived container. It
behaves exactly like the CLI, and a job keeps running while nginx or the
page restarts (for example during `restart` or `upgrade`). `migrate`,
`refresh`, `serve` and `serve-auth` stay on the CLI: they run on the host.

The Terminal tab only offers those four fixed commands, never a shell on
the server. Each session runs in its own container (`vttctl-term-<id>`)
without a log driver; at most 2 run at a time, and a session closes after
15 minutes without input or 4 hours in total. Input needs the same CSRF
header as every other change. xterm.js is served from the binary, so the
page loads nothing from other sites.

Passwords for `/admin` and `/backups`, chosen in the page or with the CLI,
must have 15 to 128 characters (NIST SP 800-63B's minimum for a single
factor); passwords set earlier keep working. They never
reach a command line or a log: they are passed in a private file
(`--password-file`) that vttctl deletes after reading. After you change the
`/admin` password, the browser asks you to log in again.

`/admin` has its own login, separate from `/backups`. vttctl creates it with
a random password on the first `validate` or `start`. On a terminal the
password is printed once. Otherwise (a script, cron or an `/admin` job) it
is saved to `~/.vttctl/secrets/admin-password.txt` (mode 0600) instead of
a log: read it, then delete the file. Set or reset it on the server:

```bash
vttctl admin password             # type a new password
vttctl admin password --reset     # forgot it: print a new one (stdout only)
vttctl admin password --password-file pw.txt   # read it from a file, then delete the file
PW=$(vttctl admin password --reset)
echo "$PW" | vttctl admin password --stdin
```

A generated password is printed alone on standard output, never in the
log. A new `/backups` password generated from `/admin` is not written to
the job log either: when the job finishes, the page shows it once.

The agent behind `/admin` can control Docker, so treat this password like
root access. Use a strong one, serve the site over HTTPS, and set
`WEB_ADMIN=false` if you do not need the page.

### Login protection

The `/admin` and `/backups` logins are checked by the `auth` service
(`vttctl serve-auth`), which nginx asks about each request. It follows the
OWASP and NIST SP 800-63B guidance on rate-limiting failed logins:

- After **5 consecutive failed logins** from one address, that address is
  locked out for **1 minute**. Each further failure doubles the lockout,
  up to **1 hour**.
- While locked out, every login from that address is refused, **even the
  correct password**, with `429 Too Many Requests` and `Retry-After`. A
  locked-out attacker therefore cannot keep testing guesses.
- Other addresses are not affected, so an attacker cannot lock you out
  from somewhere else. An IPv6 client counts as its whole `/64` network,
  since it can pick any address in it.
- A successful login, or 24 hours without failures, clears the count. The
  browser resending a password that already failed counts once.
- `vttctl restart` clears all lockouts.
- Failures and lockouts are logged with the client address
  (`docker logs foundryvtt_prod-auth-1`), for example for fail2ban.

The `auth` service runs the same vttctl binary with no Docker access, a
read-only file system and no Linux capabilities. It is the only service
that reads the password hashes, so the `htpasswd` files are private
(mode 0600).

Behind a reverse proxy (Traefik, Caddy, a CDN), every request seems to come
from the proxy, so one attacker would lock everyone out. Set
`TRUSTED_PROXIES` to the proxy's addresses. The client address is then the
right-most address in `X-Forwarded-For` that is not a trusted proxy.

## HTTPS with Traefik

```bash
vttctl traefik setup        # guided: use the server's Traefik, or run one
vttctl traefik              # mode, Traefik containers, certificate
```

`vttctl traefik setup` looks for Traefik containers on the server (`vttctl
validate` does it too on a new install):

- **Traefik is running** (`TRAEFIK=external`). vttctl publishes nginx
  through it with Docker labels. It reads Traefik's arguments to suggest the
  network, the entry point and the certificate resolver, joins nginx to that
  network and adds the network to `TRUSTED_PROXIES`, so the login lockout
  sees the players' addresses. Your Traefik is never changed. It must read
  Docker labels (`--providers.docker=true`).
- **No Traefik** (`TRAEFIK=managed`). If you agree, vttctl runs its own
  Traefik on ports 80 and 443:
  - HTTP redirects to HTTPS, which gets a free Let's Encrypt certificate,
    renewed automatically, with HSTS;
  - nginx is then published only on `127.0.0.1:NGINX_PROD_PORT`, so plain
    HTTP no longer reaches the network.

  You need a DNS name (`HOSTNAME.DOMAIN`) pointing to the server and ports
  80 and 443 open to the internet. Setup checks that the ports are free and
  warns if the name does not resolve to the server.

  This Traefik only serves vttctl: its routes come from a file that vttctl
  writes, so it has no Docker socket. It also runs with a read-only file
  system and no Linux capabilities. Certificates and the Let's Encrypt
  account key are in `~/.vttctl/traefik/acme` (mode 0700).

Setup asks before it saves anything and restarts FoundryVTT to apply the
change (`--no-restart` to do it later). Without a terminal:

```bash
vttctl traefik setup --mode managed --hostname vtt --domain example.com --email you@example.com --yes
vttctl traefik setup --mode external --network proxy --entrypoint websecure --certresolver le --yes
vttctl traefik setup --mode off --yes
```

FoundryVTT images built by older vttctl versions do not get the
`proxySSL` setting, so their invitation links keep `http://`. Rebuild once
with `vttctl build --force <version>`.

To disable HTTPS (for example after moving to Cloudflare), choose "Disable
HTTPS" in `/admin` or run `vttctl traefik setup --mode off`. Add `--https`
when another proxy in front of the server still serves HTTPS, so invitation
links keep `https://`.

### Cloudflare in front

When Cloudflare's proxy (the orange cloud) serves HTTPS, this server only
needs to publish HTTP. Then make sure nobody can skip Cloudflare by
connecting to the server's address:

```bash
vttctl traefik setup --mode cloudflare --port 80 --yes   # or the HTTPS tab
vttctl cloudflare                 # state and the allowed ranges
vttctl cloudflare update          # download Cloudflare's current list
vttctl cloudflare set 173.245.48.0/20 2400:cb00::/32 …   # your own list
vttctl cloudflare reset           # back to the list built into vttctl
```

`--mode cloudflare` sets `TRAEFIK=off`, `CLOUDFLARE_ONLY=true`,
`SSL_ENABLED=true` and `PUBLIC_PROD_PORT=443`. nginx then:

- answers `403` to any address outside Cloudflare's ranges (the server's own
  loopback and private networks are always allowed, so `vttctl status` and
  the troubleshooter keep working);
- takes the player's address from `CF-Connecting-IP`, only when the
  connection comes from Cloudflare, so the login lockout counts players and
  not Cloudflare's proxies.

In Cloudflare, set SSL/TLS to **Flexible** and use a port Cloudflare
proxies over HTTP: 80, 8080, 8880, 2052, 2082, 2086 or 2095. With
vttctl's own Traefik (`--mode managed --cloudflare`), Traefik checks the
ranges instead, and Cloudflare can use **Full (strict)**.

The list lives in `~/.vttctl/cloudflare/ips.txt`. `vttctl service install`
adds a daily timer that runs `vttctl cloudflare update --if-enabled`. The
Settings tab in `/admin` edits the list.

## Backups

```bash
vttctl backup               # archive the user data volume
vttctl backup --stop        # stop FoundryVTT during the backup for a consistent copy
vttctl backup list
vttctl backup --cleanup     # pick old backups to delete
```

Backups are written to `~/.vttctl/backups/FoundryVTT/` as
`foundry_userdata_<version>-<YYYYMMDD>.tar`, each with an `.md5` file. A
backup never replaces another: a second one on the same day gets the time,
`foundry_userdata_<version>-<YYYYMMDD>.<HHMMSS>.tar`. vttctl refuses to
start a backup that would leave less than 1 GiB free, before stopping
FoundryVTT. The
first entry of the archive, `vttctl-backup.json` (also kept next to it as
`<file>.json`), records the FoundryVTT version that ran on the data and,
for each world, the version that last migrated it. `vttctl backup inspect
<file>` shows them and the installed versions the backup can be restored
into. You
can download them from `http(s)://<fqdn>:<port>/backups/`. This page uses
HTTP basic auth with the user `admin`, protected like `/admin` (see
[Login protection](#login-protection)). vttctl creates a random password the
first time, the same way as for `/admin`. To change it:

```bash
vttctl backup password            # prompt for a new password
vttctl backup password --reset    # generate one, printed on stdout only
```

To upload a backup made elsewhere, use the Backups tab in `/admin`.

Restore:

```bash
vttctl restore                          # choose one of your backups
vttctl restore <file> --to 13.351       # restore into a newer version (it becomes the default)
vttctl restore <file> --backup-first    # keep a copy of the current data first
vttctl restore-tar ./world.tar.gz       # any FoundryVTT user-data archive
vttctl restoredev                       # latest backup into the dev instance
```

A restore **replaces** the user data: the current files are moved aside,
the archive is extracted, and if anything fails the previous data is put
back. Use `--merge` to extract over the current files instead. vttctl asks
for confirmation first, and stops FoundryVTT during the restore.

The target version (`DEFAULT_VER`, or `--to`) must be able to read the
backup:

- it must be the backup's version or newer, because FoundryVTT never
  downgrades data;
- it must migrate the oldest world in the backup. Each FoundryVTT release
  keeps migrations for about two generations (v14 reads data from v12 and
  v13), as set by `migratesFrom` in `foundryvtt.json`. Older backups are
  upgraded in steps: restore into an intermediate version, launch every
  world once, take a backup, and repeat.

Worlds migrate the first time they are launched in the new version, so
launch each one and then take a new backup. `vttctl upgrade` applies the
same check to the current worlds. `--force` skips the check.

Archives made outside vttctl have no manifest: vttctl reads them once to
find their worlds' versions. Symbolic links, device files and paths with
`..` are never restored.

## Running as a service

```bash
vttctl service install                  # start at boot, stop cleanly at shutdown
vttctl service install --auto-update    # also upgrade vttctl every week
vttctl service                          # state
vttctl service uninstall
vttctl system                           # uptime, pending reboot, service
vttctl system reboot                    # save worlds, then reboot the server
vttctl admin restart                    # restart /admin and the login service
```

Docker restarts the containers at boot anyway. The service adds a clean
stop at shutdown (FoundryVTT saves its worlds), runs `vttctl start` at boot
so `.env` changes apply, and refreshes the Cloudflare list daily. vttctl
writes systemd units (`vttctl.service`, `vttctl-cloudflare.timer`,
`vttctl-update.timer`) or, on Alpine, an OpenRC script and
`/etc/periodic` jobs. They run vttctl as your user, not as root.

vttctl writes these files through a short-lived privileged container
(`nsenter` into the host), so the same commands work from `/admin` and on
every supported distribution. That is also why `/admin` counts as root
access.

## Upgrading vttctl

```bash
vttctl self-update --check    # is there a newer release?
vttctl self-update            # install it and apply it
vttctl self-update --version v1.4.0 --force   # a given (or older) release
```

`self-update` downloads the release for this architecture, checks it
against `checksums.txt` (and its Sigstore signature when cosign is
installed; `--verify require` makes that mandatory), installs it in
`~/.vttctl/bin` and in place of the vttctl you ran when it can write
there, then runs `vttctl refresh`. The Server tab in `/admin` does the
same. When `/admin` upgrades vttctl it cannot replace the copy on your
`PATH`: that copy then runs the newer `~/.vttctl/bin/vttctl` for you and
says so.

You can also run the installer again:

```bash
curl -fsSL https://raw.githubusercontent.com/llozanos81/vttctl/main/install.sh | sh
```

It replaces the binary, then runs `vttctl refresh`, which applies the new
version to your install while FoundryVTT keeps running:

- rewrites the managed files in `~/.vttctl` (Compose, nginx, entrypoint);
- installs the new binary in `~/.vttctl/bin`;
- recreates `/admin`, the login service, nginx and the ddb proxy, only when
  they changed. Players stay connected unless nginx is recreated, and then
  they reconnect after a few seconds.

The `/admin` header shows the vttctl version in use. If the upgrade also
changes FoundryVTT's own container, `refresh` says so: run `vttctl restart`
when no one is playing. If FoundryVTT is stopped, everything applies at the
next `vttctl start`.

Updating the binary by other means (manual download, `go install`)? Run
`vttctl refresh` yourself. `vttctl start` and `restart` apply it too.

To go back to an older version, set `VTTCTL_VERSION`, for example
`curl -fsSL …/install.sh | VTTCTL_VERSION=v1.0.0 sh`.

## Upgrading FoundryVTT

```bash
vttctl download "<TIMED_URL>"     # the newer release
vttctl upgrade 13.346             # build it, make it the default, restart
vttctl cleanup 12.331             # optionally delete an old version
```

FoundryVTT's built-in update button is disabled in the image on purpose:
an in-place update would be lost when the container is recreated.

## Development instance

With `DEV_ENABLED=true`, a second FoundryVTT runs on `NGINX_DEV_PORT` with
its own data (`foundryvtt_dev_UserData`). Production is never changed
until you promote:

```bash
vttctl dev version 14.360      # try a new FoundryVTT in dev (DEV_VER)
vttctl dev import              # copy production's data into dev
vttctl dev import --world mycampaign --pause   # one world, consistent copy
vttctl dev start               # play-test at http://<fqdn>:<NGINX_DEV_PORT>
vttctl dev diff                # worlds, systems and modules that differ
vttctl dev promote --world mycampaign --packages
vttctl dev promote             # everything, and move to dev's version
vttctl dev stop
```

`promote` backs up production first (`….before-promote.tar`; `vttctl
restore` undoes it), checks that the target version can open dev's worlds,
stops both instances during the copy and starts them again. When dev runs a
newer FoundryVTT, production moves to that version too (`--keep-version`
keeps it). `restoredev` restores a backup into dev.

## Troubleshooting

```bash
vttctl troubleshoot                 # every layer, from the server
vttctl troubleshoot --screenshot    # and a screenshot of the public page
vttctl troubleshoot --json
```

It connects to `HOSTNAME.DOMAIN` like a player and checks, in order: the
containers (with the logs of any that stopped), FoundryVTT behind nginx,
nginx on its port, Traefik and its certificate, DNS (this server's resolver
and public DNS, compared with the server's public address or Cloudflare's
ranges), TCP, the HTTPS certificate, the HTTP answer (with what
Cloudflare's 52x errors mean) and the HTTP to HTTPS redirect. Each step
reports what it saw, and failures say where to look. `--screenshot`
renders the page with headless Chromium (`chromedp/headless-shell`,
pinned by digest, amd64 and arm64).

The Troubleshoot tab in `/admin` runs it, shows the screenshot, and can
also test the address from your own browser. Routers without NAT loopback
can make the server unable to reach its own public address although
players connect fine: the browser test tells the two apart.

## Moving from vttctl.sh

Versions before 1.0 were a bash script run from a git checkout. To move an
existing install to the binary:

```bash
cd /path/to/old/vttctl
vttctl migrate --from "$PWD"
vttctl validate
vttctl restart
```

`migrate` moves these into `~/.vttctl`:

- `.env`
- `downloads/`
- `backups/FoundryVTT/`
- the extracted `FoundryVTT/<version>/` directories

It never overwrites existing files. The Docker volume, images and network
names are the same as before, so your worlds stay where they are. The
`vttctl.sh` script is gone: run `vttctl` instead.

## Commands

Run `vttctl --help` or `vttctl <command> --help`, or see
[docs/commands.md](docs/commands.md).

## Development

```bash
make build         # ./vttctl for this machine
make test          # unit tests (cargo test)
make integration   # Docker-backed tests (uses throwaway volumes only)
make e2e           # full end-to-end suite in Docker-in-Docker (see below)
make lint          # C only where allow-listed, rustfmt, clippy
make docs          # regenerate docs/commands.md
make dist          # dist/vttctl_linux_{amd64,arm64} + checksums.txt
```

`make e2e` builds vttctl and starts its own Docker-in-Docker daemon, so it
never touches the host's containers. It then:

1. installs FoundryVTT;
2. upgrades through every supported major (9 → 14), checking that world
   data survives each step;
3. exercises backups and restores;
4. drives the `/admin` API, including a resumable upload and a restore.

It generates small fake releases by default. To test real releases, put
FoundryVTT zips in a directory and set `VTTCTL_E2E_ZIPS=/that/dir`. To also
drive the `/admin` page in a real Chromium with Playwright (CSP, fonts,
every tab, with a screenshot of each in `VTTCTL_E2E_SCREENS`), install it
once and point `VTTCTL_E2E_PLAYWRIGHT` at it:

```bash
mkdir -p /var/tmp/vttctl-playwright && cd /var/tmp/vttctl-playwright
npm install playwright@1.66.1
PLAYWRIGHT_BROWSERS_PATH=$PWD/browsers npx playwright install --with-deps --only-shell chromium
VTTCTL_E2E_PLAYWRIGHT=/var/tmp/vttctl-playwright make e2e
```

The suite is split into groups you can run on their own. Every
`TestEndToEnd` group starts from its own base install, so a failing group
can be rerun alone:

```bash
make e2e-distros    # install.sh and status on every supported distribution
make e2e-core       # upgrade chain, CLI, backups, /admin page and API, logins, vttctl upgrade
make e2e-features   # /admin features (terminal, troubleshoot, Cloudflare, dev, services), Traefik
make e2e E2E_RUN=TestEndToEnd/admin-web       # one group (a regexp per level, like go test -run)
```

A full run takes about 15 minutes. To keep it going when the terminal (or
an agent session) that started it closes, run it detached:

```bash
make e2e-bg                         # or E2E_TARGET=e2e-core make e2e-bg
make e2e-status                     # state, results so far, end of the log
make e2e-wait E2E_WAIT=30m          # exit 0 passed, 1 failed, 2 still running
```

Logs, pids and exit codes are kept in `/var/tmp/vttctl-runs` (`E2E_RUNS`).
Other options are documented in `tests/e2e/main.rs`.

CI runs these on every push and pull request. Pushing a `v*` tag builds
both binaries and publishes a GitHub release with `checksums.txt`, its
Sigstore signature `checksums.txt.sigstore.json`, and build provenance
attestations.

Dependencies are pinned: GitHub Actions by commit SHA, container images by
digest (Compose files, `src/docker.rs`), crates in `Cargo.lock`, and pm2
by version (`src/build.rs`). Dependabot proposes updates every week; update
the images in Rust code together with the Compose files (a test checks that
they match).
Contributors and AI agents should read [AGENTS.md](AGENTS.md).

## License

[MIT](https://choosealicense.com/licenses/mit/)
