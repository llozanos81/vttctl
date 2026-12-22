---
name: vttctl
description: Operate, troubleshoot and safely change a FoundryVTT server managed by the vttctl CLI or its /admin web page - install, download, build, start/stop, backups, restore, FoundryVTT upgrades, vttctl upgrades (self-update, install.sh, refresh), HTTPS with Traefik or Cloudflare (CLOUDFLARE_ONLY), running as a systemd/OpenRC service and rebooting, the dev/prod workflow (import, promote), troubleshooting the public address (vttctl troubleshoot), the /admin web terminal, logins and lockouts, migration from vttctl.sh. Use when the user asks how to run or fix vttctl, what /admin can do, or before running any vttctl command on a host.
---

# Operating vttctl

vttctl is one static Go binary. It manages FoundryVTT in Docker:

- builds the image `foundryvtt:<version>`;
- runs the Compose project `foundryvtt_prod`:
  - `app`: FoundryVTT under PM2;
  - `web`: nginx;
  - `ddb`: ddb-proxy;
  - `auth`: login checker for `/admin` and `/backups`, with lockout;
  - `agent`: the `/admin` page (`WEB_ADMIN=true`);
  - `traefik`: only with `TRAEFIK=managed`;
- keeps user data in the external volume `foundryvtt_UserData`; nginx is
  on the external network `frontend`.

All files live in `~/.vttctl`. Use `--home DIR` or `VTTCTL_HOME` for
another directory.

## Before running anything

1. Run `vttctl version` and `vttctl info`. They show the binary, whether
   FoundryVTT runs, its version and the active world.
2. Check the home directory: is `--home` or `VTTCTL_HOME` set? Read
   `~/.vttctl/.env` (the user's settings; `vttctl config` prints them).
3. Classify the command:
   - **Read-only, always safe:** `info`, `status [--json]`, `diag`, `web`,
     `logs`, `backup list`, `backup inspect`, `config`, `traefik`,
     `version`, `--help`.
   - **Changes state, reversible:** `validate`, `refresh`, `download`,
     `extract`, `build`, `default`, `start`, `stop`, `restart`, `reload`,
     `backup`, `backup password`, `admin password`, `config set`,
     `upgrade`, `migrate`.
   - **Changes how players reach the server.** Confirm first, and name the
     new URL: `traefik setup`. With `--mode managed`, nginx then answers
     only on 127.0.0.1, and `/admin` moves to `https://<fqdn>/admin/`.
   - **Destructive.** Ask the user every time and name the target:
     - `clean --all` deletes the user data volumes;
     - `cleanup [ver|--all]` deletes zips, extracted files and images;
     - `restore`, `restore-tar` and `restoredev` replace the user data
       with the archive. `--merge` overlays it instead. A failed restore
       puts the previous data back;
     - `backup --cleanup` deletes backups;
     - `docker volume rm`.

     Take a `vttctl backup` before any restore unless the user declines.
4. `-y` skips confirmations. Use it only when the user has already
   confirmed that exact action.
5. Never stop, restart or reconfigure a Traefik that vttctl did not start.

## Standard workflows

| Goal | Commands |
|---|---|
| Fresh install | `curl … install.sh \| sh` → `vttctl validate` (wizard, offers HTTPS) → `vttctl download "<timed url>"` → `vttctl build` → `vttctl start` |
| Upgrade vttctl | `vttctl self-update` (or `/admin` → Server, or re-run `install.sh` as the user, not sudo). Checksum (and cosign signature) checked, then `refresh`: managed files rewritten, `auth`/`agent`/nginx/Traefik recreated if changed, FoundryVTT keeps running |
| Start at boot, clean shutdown | `vttctl service install [--auto-update]`; `vttctl service`; `vttctl system reboot` (asks; saves worlds first) |
| "another vttctl command is changing this installation" | Another changing command (CLI, `/admin` job, timer) holds `~/.vttctl/vttctl.lock`; the message names it and its pid. Wait for it; never delete the lock file (the kernel releases it when the process ends). Read-only commands never wait |
| Delete a version | `vttctl cleanup <ver>`: refused for `DEFAULT_VER` (run `vttctl default <other>` first) and for a version with a container (`vttctl clean` or switch versions). `--all` stops prod and dev first |
| Same-day backups | Never replaced: the second gets the time (`…-YYYYMMDD.HHMMSS.tar`). A backup is refused before stopping FoundryVTT if it would leave < 1 GiB free |
| Players can't connect | `vttctl troubleshoot [--screenshot]` (or `/admin` → Troubleshoot): reports the first failing layer with a hint |
| Cloudflare proxy serves HTTPS | `vttctl traefik setup --mode cloudflare --port 80` → Cloudflare SSL "Flexible"; `vttctl cloudflare update` refreshes the allowed ranges |
| Disable HTTPS | `vttctl traefik setup --mode off` (`--https` if another proxy still serves HTTPS) |
| Try changes / an upgrade safely | `DEV_ENABLED=true` → `vttctl dev version <ver>` → `vttctl dev import [--world id] [--pause]` → `vttctl dev start` → test → `vttctl dev promote [--world id] [--packages]` (backs up production first) |
| New FoundryVTT version | `vttctl download "<url>"` → `vttctl backup` → `vttctl upgrade <ver>` |
| Switch version | `vttctl default <ver>` → `vttctl restart` |
| HTTPS | `vttctl traefik setup`: an existing Traefik → labels on its network; none → vttctl's Traefik on 80/443 with Let's Encrypt. Check with `vttctl traefik` |
| Change settings | `vttctl wizard`, or `vttctl config set KEY=VALUE…` → `vttctl restart` |
| Back up | `vttctl backup` (`--stop` for a consistent copy while nobody plays) |
| Restore own backup | `vttctl backup inspect <file>` → `vttctl restore <file> --backup-first` |
| Restore into a newer version | `vttctl restore <file> --to <ver>` (the backup's version or newer, within `migratesFrom`) |
| Restore foreign archive | `vttctl restore-tar <file.tar[.gz/.bz2]>` (or upload it in `/admin` → Backups, then Restore) |
| Process hung, container fine | `vttctl reload` (restarts only PM2's node process) |
| Move from old bash install | `vttctl migrate --from /path/to/checkout` → `vttctl validate` → `vttctl restart` |
| Backup page password | `vttctl backup password` (`--reset` prints a random one) |
| Admin page password | `vttctl admin password` (`--reset`, `--stdin`) |

Timed download URLs are personal and expire within minutes. Never echo,
log or store them. If a download fails with 403, ask for a fresh one.

## Web administration (/admin)

`/admin/` (`WEB_ADMIN=true`, the default) runs vttctl from a browser. Each
action is a job container `vttctl-job-<id>` that runs `~/.vttctl/bin/vttctl
-y …`, so the page behaves exactly like the CLI.

- **Fixed catalog.** The actions are in `internal/agent/actions.go`, with
  validated parameters.
- **Confirmation dialog.** Before running, it shows the exact command
  (`POST /admin/api/preview`). Destructive actions need the target typed
  (backup file, version, or the action ID).
- **One job at a time.** Only one state-changing job runs at once;
  read-only jobs can run alongside.

| Page tab | CLI equivalent |
|---|---|
| Dashboard | `info`, `status --json`; health hints (not running, backup age, disk, HTTPS, certificate, Cloudflare list age, vttctl update) |
| Server | `start`, `restart`, `reload`, `stop`, `info`, `status`, `diag`, `web`, `validate`, `version`, `clean`, `clean --all`, `self-update [--check]`, `admin restart`, `service [install|uninstall]`, `system`, `system reboot` |
| Dev | `dev`, `dev start/stop/diff`, `dev version`, `dev import`, `dev promote` |
| Releases | `download` (URL passed with `--url-file`), `extract`, `build [--force]`, `default`, `upgrade [--force]`, `cleanup <ver>`, `cleanup --all` |
| Backups | `backup [--stop]`, `backup inspect`, `restore --to --backup-first --merge --force`, `restoredev`, `backup --cleanup <file>`, resumable upload (tens of GiB), `backup password` (chosen or generated) |
| HTTPS | `traefik`, `traefik setup --mode external|managed|cloudflare|off --hostname --domain --email --network --entrypoint --certresolver --https --port --cloudflare --no-restart` |
| Settings | `config set KEY=VALUE…` (grouped, with help), `restart`, `admin password`, `cloudflare set/update/reset` |
| Troubleshoot | `troubleshoot --screenshot` (report and screenshot from `~/.vttctl/troubleshoot`), plus a check from the user's browser |
| Terminal | `attach`, `monitor`, `logs -f`, `wizard` in xterm.js (container `vttctl-term-<id>`; max 2, 15 min idle, 4 h total) |
| Logs | `logs/vttctl.log` (+ `.1`), `docker logs` of the `foundryvtt_prod`/`foundryvtt_dev` containers, saved `logs/jobs/<id>.log`; tail, level filter, search, follow, download (`GET /admin/api/logs`, `GET /admin/api/log?source=&tail=&level=&q=&download=1`) |
| Jobs | job logs (`docker logs vttctl-job-<id>`) |
| All commands | every catalog action with all its options |

CLI-only: `migrate`, `refresh` (the agent already runs the installed
copy), `serve`, `serve-auth`. Host commands (`service`, `system`) run in a
privileged helper container (`nsenter -t 1`, label `io.vttctl.host`), so
`/admin` is root-equivalent. Never run `service install` or `system reboot`
on a host without the user's explicit confirmation.

Logins:

- **Separate logins.** `/admin` and `/backups` have their own, user
  `admin`, stored as `nginx/auth/*.htpasswd` with mode 0600.
- **Lockout.** The `auth` service locks an address (IPv6: its /64) out after 5 failures:
  1 minute, doubling up to 1 hour. Meanwhile even the right password gets
  429. `vttctl restart` clears all lockouts.
- **Passwords never in argv or logs.**
  - Chosen in the web or the CLI: 15 to 128 characters, sent with
    `--password-file` (a private file deleted after reading).
  - Generated: shown once on the page.
  - On the CLI: `--reset` prints only the password on stdout.
- **Lost the /admin password?** After changing it in the web, the browser
  asks for the new one. If it is lost, run
  `vttctl admin password --reset` on the server.

## HTTPS and Traefik

`TRAEFIK` in `.env` sets how players connect:

- **`external`** (the default): Docker labels on nginx for a Traefik the
  user runs. It uses `TRAEFIK_NETWORK` (default `frontend`),
  `TRAEFIK_ENTRYPOINT` (default `web`) and `TRAEFIK_CERTRESOLVER`.
  - `traefik setup` reads the Traefik's arguments to suggest these.
  - It also adds the network's subnet to `TRUSTED_PROXIES`.
  - Traefik must read Docker labels (`--providers.docker=true`).
- **`managed`**: vttctl's own Traefik on ports 80 and 443.
  - HTTP redirects to HTTPS, with a Let's Encrypt certificate and HSTS.
  - It needs `SSL_ENABLED=true`, `PUBLIC_PROD_PORT=443`, a public
    `HOSTNAME.DOMAIN` that resolves to the server, and ports 80/443 open.
  - Locked down: file provider (no Docker socket), read-only root file
    system, no capabilities.
  - Certificates live in `~/.vttctl/traefik/acme/acme.json` (mode 0700
    directory).
  - The `auth` service trusts it by name (`TRUSTED_PROXY_HOSTS=traefik`).
  - nginx is published only on `127.0.0.1:NGINX_PROD_PORT`.
  - For tests, use `ACME_CA_SERVER=https://acme-staging-v02.api.letsencrypt.org/directory`.
- **`off`**: nginx's port only (HTTP), or `--https` when another proxy
  in front serves HTTPS.
- **Cloudflare** (`--mode cloudflare`): `TRAEFIK=off` plus
  `CLOUDFLARE_ONLY=true`, `SSL_ENABLED=true`, `PUBLIC_PROD_PORT=443`.
  nginx includes `docker/nginx/vttctl/sources-*.conf`: `403` outside
  Cloudflare's ranges (loopback and private ranges always allowed),
  `real_ip_header CF-Connecting-IP` only from those ranges. Cloudflare SSL
  "Flexible", origin port one of 80, 8080, 8880, 2052, 2082, 2086, 2095.
  With `--mode managed --cloudflare`, Traefik's `ipAllowList` does it and
  SSL can be "Full (strict)". The list is `~/.vttctl/cloudflare/ips.txt`
  (`vttctl cloudflare`, `update`, `set`, `reset`). `CLOUDFLARE_ONLY` with
  `TRAEFIK=external` is rejected: the user's Traefik must filter.

`docker/docker-compose.traefik.yml` is generated from these keys on every
`start`/`refresh`; never edit it.

## Files under ~/.vttctl

- `.env`: user settings, listed in `dotenv.example`; comments allowed.
- `downloads/`: release zips.
- `FoundryVTT/<version>/`: extracted releases.
- `FoundryVTT/Dockerfile`: rendered by `build`.
- `backups/FoundryVTT/`: the backups themselves.
  - Files: `foundry_userdata_<ver>-<YYYYMMDD>.tar`, each with `.md5` and
    a `.json` manifest, plus `metadata.json` and `index.html`.
  - FoundryVTT's own backups go to `native/`.
- `backups/uploads/`: unfinished `/admin` uploads, which resume.
- `docker/`: Compose files, the generated Traefik override, nginx config
  and `nginx/auth/*.htpasswd`.
- `bin/vttctl`: the copy run by `auth`, `agent` and jobs.
- `secrets/`: one-shot URL and password files (0700; files older than
  1 hour are removed).
- `traefik/`: the managed Traefik's routes and certificates.
- `logs/vttctl.log` (+ `.1`): every command's log lines, tagged
  `[command]`; first place to look after a failure. `logs/jobs/<id>.log`:
  output of pruned `/admin` jobs.
- `cloudflare/ips.txt`: the CLOUDFLARE_ONLY list (header: source, date).
- `docker/nginx/vttctl/`: generated nginx includes (source check).
- `troubleshoot/`: last `report.json` and `screenshot.png`.
- `bin/vttctl.version`: version of `bin/vttctl`; a vttctl on `PATH`
  older than it delegates to it.

The Compose files, nginx config, entrypoint and `foundryvtt.json` are
embedded in the binary and rewritten on `validate`, `build`, `start` and
`refresh`, so edits there are lost. To change one, change `assets/` in
the repository and release a new vttctl.

`auth` and `agent` carry the binary's SHA-256 as a label, and nginx carries
the hash of its config. `docker compose up` therefore recreates them
whenever these change.

## Troubleshooting

| Symptom | Check | Fix |
|---|---|---|
| `start` says image missing | `docker image ls foundryvtt` | `vttctl build <DEFAULT_VER>` |
| `info` shows not running | `vttctl logs` | Read the entrypoint output (missing `VARS`, bad `options.json`), then `vttctl restart`. |
| 502 from nginx | `vttctl logs`, `docker ps` | The app is starting or crashed. Wait for PM2, then `vttctl reload`. |
| Wrong URL in invitations | `HOSTNAME`, `DOMAIN`, `PUBLIC_PROD_PORT`, `SSL_ENABLED` | Fix `.env`, then `vttctl restart`. `http://` links with `SSL_ENABLED=true`: the image predates `proxySSL`, so run `vttctl build --force <ver>`. |
| `/admin` shows an old vttctl version | header of the page | `vttctl refresh` (or `start`). |
| `/admin` unreachable after `traefik setup --mode managed` | `vttctl traefik` | Use `https://<fqdn>/admin/`. If DNS or the certificate is not ready, use the CLI on the server: `vttctl traefik setup --mode off --yes`. |
| HTTPS certificate missing (managed) | `vttctl traefik`, `docker logs foundryvtt_prod-traefik-1` | DNS must point to the server and ports 80/443 must be open. Let's Encrypt limits failed attempts per hour. |
| 404 through an existing Traefik | `vttctl traefik` (network, entry point) | The Traefik must read Docker labels and share `TRAEFIK_NETWORK`. Re-run `vttctl traefik setup`. |
| `traefik setup` refuses: port 80/443 in use | message names the container | Use that Traefik (`--mode external`), or stop the other service. |
| `/admin` or `/backups` answers 429 | `docker logs foundryvtt_prod-auth-1` | Failed-login lockout. Wait for `Retry-After`, or `vttctl restart`. Behind a proxy, set `TRUSTED_PROXIES`. |
| `/admin` or `/backups` answers 503 "login service" | `docker ps` (`auth`) | `vttctl start`. `auth` needs a static `~/.vttctl/bin/vttctl`. |
| Lost the `/admin` password | — | `vttctl admin password --reset` on the server. |
| First password not shown | `~/.vttctl/secrets/*-password.txt` | Created without a terminal: read it, then delete the file. |
| A web job fails at once | Jobs tab, `docker logs vttctl-job-<id>` | Same errors as the CLI. Fix and run again. |
| Web upload stalls | Backups tab | Pick the same file and press Upload: it resumes from the server's offset. |
| `install.sh` upgraded but refresh failed | its last message | Usually no Docker access: fix it, then run `vttctl refresh`. |
| `build` fails on `npm`/`apk` | network, Alpine mirror | Retry, with `vttctl --debug build <ver> --force` for details. |
| Unsupported OS warning | `vttctl status` | Informational: vttctl continues if Docker works. |
| Players get 403 "Cloudflare" | `vttctl cloudflare`, DNS proxy status | `CLOUDFLARE_ONLY=true` but the DNS record is not proxied (grey cloud), or the list is stale: `vttctl cloudflare update`. |
| Cloudflare 521/522/523 | `vttctl troubleshoot` | 521: nothing answers on the origin port; 522: firewall drops Cloudflare; 523: wrong DNS target. The HTTP step explains each. |
| `service install` fails "neither systemd nor OpenRC" | `vttctl system` | Docker's restart policy still starts FoundryVTT at boot; there is just no clean stop. |
| `self-update` refuses | its message | Checksum mismatch: do not install. "up to date": `--force` to reinstall. Signature required but cosign missing: install cosign or `--verify auto`. |
| A web terminal closes | — | 15 min without input or 4 h total; at most 2 at once. Open a new one. |
| `dev promote` refused | its message | Production's version can't open dev's worlds: drop `--keep-version`, or build a newer version. Undo with `vttctl restore <….before-promote.tar>`. |
| Non-interactive error | message names the flag | Pass the version, backup name or `--mode` explicitly, and `--yes`. |

`vttctl --debug <cmd>` logs every docker command before it runs.
Environment values are not logged.

## Developing vttctl

Follow `AGENTS.md`:

- run `make lint test`, plus `make integration` and `make e2e` when Docker
  is available;
- run `make docs` after changing commands or flags;
- a new `/admin` action needs a catalog entry and a parameter kind with
  validation. `TestAdminActionsMatchTheCLI` checks it against the real
  CLI;
- tests use only throwaway `vttctl-it-*` volumes or Docker-in-Docker;
- never touch the host's real `foundryvtt_UserData` or another project's
  Traefik.
