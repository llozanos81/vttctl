# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Start of the port to native Rust (`rust/`, ADR 0002): pure Rust, with C
  only when strictly necessary (each case listed with its reason) and no
  `unsafe` in vttctl, checked in CI. Ported so far: log lines and
  the log file, the installation lock, and FoundryVTT versions and the
  compatibility table. The released binary is still the Go one.

## [1.1.0] - 2026-12-22

### Added

- One change at a time: every command that changes the installation (CLI,
  `/admin` job, scheduled unit) holds `~/.vttctl/vttctl.lock`; another one
  started meanwhile stops at once and names the holder. Read-only commands
  never wait. `self-update` hands the lock to the `refresh` it runs.

### Changed

- `/admin` has the look of foundryvtt.com: dark cool surfaces, parchment
  text, amber and brick-red accents, Signika and Amiri fonts, Cinzel for
  the title and Font Awesome Free icons on the tabs (free stand-ins for the
  site's commercial Modesto Condensed and Font Awesome Pro; SIL OFL,
  embedded in the binary; the page still loads nothing from other sites).
- The `/admin` dashboard runs its Docker and status queries in parallel
  (as fast as the slowest one) and stops refreshing while the browser tab
  is hidden.
- Passwords for `/admin` and `/backups` set with the CLI now need 15 to 128
  characters, like the web page (NIST SP 800-63B). Existing passwords keep
  working.
- `vttctl cleanup <version>` refuses `DEFAULT_VER` and versions with a
  container, before deleting anything (it used to delete the files and then
  fail on the image). `cleanup --all` also stops the development instance.

### Fixed

- A second backup on the same day no longer replaces the first: it gets the
  time in its name (`…-YYYYMMDD.HHMMSS.tar`).
- A backup that would leave less than 1 GiB free is refused before
  FoundryVTT is stopped.
- The login lockout counts an IPv6 client's whole /64, so changing the
  address inside it no longer resets the count.
- Two `/admin` uploads finishing with the same name can no longer replace a
  backup.
- Listing backups no longer reopens archives without a manifest on every
  dashboard refresh.

### Tests

- The e2e suite runs in groups: `make e2e-distros`, `e2e-core` and
  `e2e-features` (parallel CI jobs), or any `E2E_RUN` pattern. Every
  `TestEndToEnd` group starts from its own base install, so a failing one
  can be rerun alone. `make e2e-bg` runs the suite detached from the
  session that started it, with `make e2e-status` and a bounded
  `make e2e-wait`.
- The `/admin` page is tested in a real Chromium with Playwright instead of
  jsdom: CSP violations, uncaught errors and fonts are checked, and a
  screenshot of every tab is kept (a CI artifact).
- The end-to-end suite cannot hang: every command has a deadline, long ones
  report progress, and interrupted runs clean up their Docker-in-Docker
  daemon (a killed run is cleaned up by the next one).

## [1.0.1] - 2026-12-21

### Changed

- Releases follow Gitflow: `release/X.Y.Z` branches merge into `main`, and
  the release workflow refuses tags that are not on `main`. CI also runs
  on `release/**` and `hotfix/**` branches.

### Fixed

- Downloads and API calls no longer wait forever for a server that accepts
  the connection but never answers (1 minute for the response headers;
  the download itself has no time limit).
- The `/admin` log viewer reads at most 8 MiB from the end of a file, so a
  log with very long lines cannot exhaust the agent's memory.
- "FoundryVTT's log" in the Server tab clears the Logs tab's level filter
  and search, so lines are no longer hidden by a filter set on another log.
- Downloaded log names contain only letters, digits, `.`, `_` and `-`.
- `ci.yml` was invalid YAML (an unquoted `Run: make docs`), so GitHub did
  not run CI.

## [1.0.0] - 2026-12-21

vttctl is rewritten in Go and ships as one static binary per architecture.
The `.env` keys, Docker names and backup file names are unchanged. To move an
existing install, run `vttctl migrate --from <old checkout>`.

### Added

- Logs tab in `/admin`: `vttctl.log`, every vttctl container's output and
  the saved job logs, with line count, warning/error filter, search,
  follow, copy and download. Only files under `~/.vttctl/logs` and
  containers of `foundryvtt_prod` and `foundryvtt_dev` can be read. The
  Server tab's "FoundryVTT's log" button opens it.
- Every vttctl command, `/admin` job and the agent append their log lines to
  `~/.vttctl/logs/vttctl.log`, tagged with the command (rotated at
  10 MiB). The output of finished `/admin` jobs is saved in
  `~/.vttctl/logs/jobs/<id>.log` before their container is removed, and
  `/admin` still shows it. `install.sh` stages its download in
  `~/.vttctl/downloads` instead of `/tmp`.

- Web terminal in `/admin`: `attach`, `monitor`, `logs -f` and `wizard`
  run in xterm.js (vendored, served from the binary) inside a dedicated
  container per session. Output streams as server-sent events that resume
  after a reconnect; at most 2 sessions, closed after 15 idle minutes or
  4 hours.
- Cloudflare mode: `vttctl traefik setup --mode cloudflare` publishes plain
  HTTP for Cloudflare's proxy and sets the new `CLOUDFLARE_ONLY` key, so
  nginx (or the managed Traefik, `--mode managed --cloudflare`) refuses
  addresses outside Cloudflare's ranges and takes the player address from
  `CF-Connecting-IP`. `vttctl cloudflare [update|set|reset]` manages the
  list (`~/.vttctl/cloudflare/ips.txt`); `/admin` edits it in Settings.
- "Disable HTTPS" in `/admin` and `traefik setup --mode off [--https]`.
- `vttctl self-update [--check] [--version] [--verify]`: downloads a release
  for this architecture, checks its checksum (and signature with cosign),
  installs it and applies it like `refresh`. `/admin` can run it, and shows
  when a newer release exists. A vttctl on `PATH` older than
  `~/.vttctl/bin/vttctl` runs the newer one.
- `vttctl service install [--auto-update]` / `uninstall`: systemd units or
  an OpenRC script that start everything at boot and stop it cleanly at
  shutdown, plus a daily Cloudflare list refresh and an optional weekly
  self-update. `vttctl system` and `vttctl system reboot` (worlds saved
  first) and `vttctl admin restart`; all available in `/admin`.
- Development workflow: `vttctl dev [start|stop|diff|version|import|promote]`
  and a Dev tab in `/admin`. `DEV_VER` runs dev on another FoundryVTT
  version; `import` copies production (all data or chosen worlds, optionally
  pausing production); `promote` backs up production, copies dev's data and
  moves production to dev's version.
- `vttctl troubleshoot [--screenshot] [--json]` and a Troubleshoot tab:
  checks containers, FoundryVTT, nginx, Traefik, DNS (local and public),
  TCP, the certificate, the HTTP answer and the redirect at the public name,
  with hints for each failure and a headless-Chromium screenshot. `/admin`
  also tests the address from the user's browser.
- Supported hosts: Debian 13, AlmaLinux, RHEL and Rocky 10, Oracle Linux,
  Amazon Linux 2023, Fedora, openSUSE, Arch Linux and Alpine (OpenRC).

- Single static `vttctl` binary for `linux/amd64` and `linux/arm64`, built
  and published with `checksums.txt` by GitHub Actions on every `v*` tag.
- `install.sh` one-line installer that verifies the SHA-256 checksum and,
  when cosign is installed, the Sigstore signature of `checksums.txt`
  (`VTTCTL_VERIFY=auto|require|skip`). Releases publish
  `checksums.txt.sigstore.json` and build provenance attestations.
- HTTPS through Traefik. `vttctl traefik setup` (offered by `validate` on
  a new install) finds a Traefik already running on the server and
  publishes FoundryVTT through it (`TRAEFIK=external`: its network, entry
  point and certificate resolver, read from its arguments). Without one,
  it offers to run a Traefik for vttctl on ports 80 and 443
  (`TRAEFIK=managed`): HTTP redirects to HTTPS with a Let's Encrypt
  certificate and HSTS, nginx is then published only on 127.0.0.1, and the
  Traefik has no Docker socket, a read-only file system and no
  capabilities. `vttctl traefik` shows the mode and the certificate. New
  `.env` keys: `TRAEFIK`, `TRAEFIK_NETWORK`, `TRAEFIK_ENTRYPOINT`,
  `TRAEFIK_CERTRESOLVER`, `ACME_EMAIL`, `ACME_CA_SERVER`.
- `vttctl refresh` applies a newly installed vttctl to a running install
  without stopping FoundryVTT: it rewrites the managed files and recreates
  nginx, the login service, the ddb proxy and the `/admin` agent when they
  changed. Running `install.sh` again on an existing install upgrades
  vttctl and runs it (`VTTCTL_REFRESH=skip` turns this off).
  `VTTCTL_DOWNLOAD_URL` points `install.sh` at a mirror.
- Failed-login lockout for `/admin` and `/backups`: a new `auth` Compose
  service (`vttctl serve-auth`, read-only, no Docker access) checks logins
  for nginx. After 5 failures an address is locked out for 1 minute,
  doubling up to 1 hour, and every login from it is refused meanwhile
  (429 with `Retry-After`). `TRUSTED_PROXIES` names reverse proxies whose
  `X-Forwarded-For` identifies the client.
- Security headers on `/backups` and `/admin` (CSP, `X-Frame-Options`,
  `nosniff`, `Referrer-Policy`, `Permissions-Policy`); nginx no longer
  sends its version or FoundryVTT's `X-Powered-By`.
- Redesigned `/admin` that runs every vttctl command that does not need a
  terminal. It has these tabs: Dashboard (with health alerts), Server,
  Releases, Backups, HTTPS, Settings, Jobs and All commands.
  - A dialog shows the exact command before it runs
    (`POST /admin/api/preview`); dangerous actions need the target typed.
  - New web actions: `backup inspect`, `traefik`, `traefik setup`,
    `version`, `restore --merge/--force`, `upgrade --force`, and setting
    the `/admin` and `/backups` passwords (15 or more characters).
  - Settings are grouped, with help for every key.
  - It has light and dark themes.
- `admin password --password-file` and `backup password --password-file`
  read a password from a file and delete it, so a password never appears
  in a command line. The CLI rejects passwords shorter than 8 characters.
- `password --output-file` writes a generated password to a new private
  file.
- Ubuntu 26.04 support.
- Backups record the FoundryVTT version and each world's version in a
  `vttctl-backup.json` manifest (first archive entry and `<file>.json`).
  `vttctl backup inspect` shows them and the versions a backup can be
  restored into.
- `restore --to <version>` restores into the backup's version or a newer one
  and makes it the default; restores and `upgrade` refuse versions that
  cannot read the data (older than the backup, or more than two
  generations newer than its oldest world, see `migratesFrom` in
  `foundryvtt.json`). `--force` overrides.
- `restore --backup-first` and `--merge`; `/admin` restores choose the
  target version and back up the current data first.
- FoundryVTT v14 support (Node.js 24 on Alpine 3.24).
- `~/.vttctl` home directory (override with `--home` or `VTTCTL_HOME`) for
  `.env`, downloads, extracted releases, backups and the Compose files.
- `vttctl migrate --from <dir>`, which moves data from a `vttctl.sh`
  checkout into `~/.vttctl`.
- HTTP basic auth on `/backups`. A random password is generated on first
  use; change it with `vttctl backup password`.
- An `.md5` file next to each backup, and an MD5 column on the backups page.
- `vttctl backup --stop`, for a consistent backup taken while FoundryVTT is
  stopped.
- `vttctl backup list` and `vttctl version`.
- Shell completion for bash, zsh and fish (`vttctl completion`).
- `-y/--yes`, so every command can run from scripts and cron.
- FoundryVTT v12 entry in `foundryvtt.json` (Node 20, Alpine 3.20).
- `/admin` web interface (`WEB_ADMIN=true` by default) that runs vttctl
  actions from a browser: status, logs, download, build, upgrade, start,
  stop, restart, backups, restores and `.env` settings. Each action runs the
  vttctl binary in a job container, so jobs survive nginx restarts.
- Resumable, chunked backup uploads in `/admin` for archives of tens of GiB,
  with a free-space check and an MD5 computed while uploading. Uploads
  appear on `/backups`.
- `vttctl admin password` (`--reset`, `--stdin`) for the `/admin` login,
  which is separate from `/backups`. `vttctl backup password` gains
  `--reset` and `--stdin`.
- `vttctl config` and `vttctl config set KEY=VALUE…`.
- `vttctl download --url-file`, which keeps the timed URL out of process
  lists, and `vttctl logs --tail`.
- End-to-end test suite (`make e2e`) in Docker-in-Docker. It covers every
  supported major's upgrade chain with real or generated releases, plus
  backups, restores and the `/admin` API.
- Claude Code skills for operating vttctl and FoundryVTT
  (`.claude/skills/`).
- `AGENTS.md` and `CLAUDE.md` with guidance for coding agents.

### Changed

- The `/admin` dashboard asks Docker the same number of times however many
  backups there are: the version table and the installed versions are read
  once per refresh (before: one `docker image ls` per backup), and the
  containers come from one `docker ps` instead of one per project.
- The Traefik labels moved from `docker-compose.yml` to the generated
  `docker-compose.traefik.yml`. The defaults keep the old behaviour (network
  `frontend`, entry point `web`); the router is now named `vttctl`.
- `DOMAIN` is validated (letters, digits, `-`, `_` and `.`).
- The services that run the vttctl binary or read the nginx config carry
  its SHA-256 as a label, so `docker compose up` recreates them after an
  upgrade. Before, the login service and the `/admin` agent kept running
  the old binary, and nginx kept its old config when `validate` had
  already rewritten it.
- Generated passwords are never written to logs: `password --generate`
  prints only the password on stdout; the first login created without a
  terminal is saved to `~/.vttctl/secrets/<login>-password.txt` (0600); the
  `/admin` "New /backups password" job shows it once in the page instead of
  the job log.
- The `htpasswd` files are private (0600); only the `auth` service reads
  them.
- Container images are pinned by digest (`nginx:1.30.9-alpine`,
  `docker:29.10.2-cli`, `busybox:1.37.0`, `ddb-proxy:0.0.28`), pm2 by
  version (6.0.14 for FoundryVTT 9-10, 7.1.4 otherwise, installed with
  `--ignore-scripts`), and GitHub Actions by commit SHA. The unused global
  `uuid@latest` is no longer installed. Dependabot proposes updates.
- The release workflow publishes from a separate job that alone has write
  and OIDC permissions.
- Every command is reimplemented in Go. The tool now needs only Docker with
  the Compose v2 plugin. Python, Jinja2, jq, unzip, bash and the Compose v1
  binary are no longer needed.
- Backups are written to a `.partial` file and renamed when complete, so an
  interrupted backup never looks valid. tmux and screen are no longer
  needed.
- Restores detect the archive layout (plain, `./`-prefixed or nested), run
  in a throwaway container, and set ownership to
  `FOUNDRY_UID:FOUNDRY_GID`.
- The Compose files and nginx config are built into the binary and rewritten
  on `validate`, `build` and `start`.
- The default `NGINX_PROD_PORT` is 30000 everywhere.
- `.env` may contain comments and quoted values.
- The `vttctl.sh` script, its shim and the unused Python port (virtual
  environment, pytest files, PRD) are removed. Install the binary with
  `install.sh`; `vttctl migrate --from <old checkout>` moves old data.

### Fixed

- Restoring an archive whose directories lack the execute bit (made on
  another system or tool) no longer leaves FoundryVTT unable to start with
  `EACCES`: restores now give the owner read, write and traverse
  permissions (`chmod -R u+rwX`) after setting the owner.
- `SSL_ENABLED=true` now sets FoundryVTT's `proxySSL`, so invitation links
  use `https://` (rebuild older images once to get it).
- nginx forwards the scheme the client used (`X-Forwarded-Proto` from
  Traefik) instead of always `http`.
- A restore extracted over the current data, so restoring an older backup
  mixed two versions' LevelDB files and kept worlds created after the
  backup. It now replaces the user data and puts the previous data back on
  failure.
- Restores sanitize the archive: `..` paths are rejected, and symbolic
  links (which could expose `Config/` to players through `Data/`), devices
  and setuid bits are dropped.
- Images built from the Electron "Linux" zip no longer include the desktop
  runtime (Chromium, ~700 MB): only `resources/app` is sent to the build.
- FoundryVTT 9.280 zips were rejected: their `package.json` says
  `"version": "9.0.0"`. The version now comes from `release.generation` and
  `release.build` when present.
- `validate`, `monitor`, `reload` and `restoredev` called functions that did
  not exist, so a fresh install failed immediately.
- `backup` aborted with "unbound variable", treated `"false"` as true, and
  `backup --cleanup` called the wrong function.
- A missing `HOSTNAME` no longer falls back to the machine's hostname.
- The container now runs as `FOUNDRY_UID:FOUNDRY_GID` instead of a
  hardcoded `3000:3000`.
- `PROXY_PORT` is now passed to the container (from `PUBLIC_PROD_PORT`), and
  `TIMEZONE` is now passed to image builds.
- v12 releases were skipped by `build`.
- Images for v9–v11 copied the whole build context, and `npm@latest` broke
  every build older than v13.
- The FoundryVTT update button is disabled again on v11 and newer.
- `clean --all` now removes the user data volume, after confirmation.
- The update button is also disabled on v13, where it moved to
  `update-notes.hbs`.
- nginx redirects keep the published port (`absolute_redirect off`).
- `/backups` no longer answers 403 before the first backup exists.
- `vttctl backup password` applies immediately; the htpasswd file now lives
  in a mounted `docker/nginx/auth/` directory.
- `attach` and `monitor` explain that they need a terminal, and `attach`
  no longer builds a shell string.

### Removed

- The bash implementation (`src/`) and its bats tests.
- The Python Phase 1 package (`vttctl/`, `tests/`, `requirements.txt`) and
  the Python template renderer.
- Unused Handlebars backup templates (`FoundryVTT/templates/*.hbs`).
- `.github/copilot-instructions.md`, which `AGENTS.md` replaces.

### Security

- No command builds a shell string. Docker is always called with an
  argument list, so file names and versions cannot inject commands.
- Zip extraction rejects absolute paths, `..` entries and symlinks that
  point outside the target directory.
- `cleanup --all` no longer runs `docker system prune`, so it cannot remove
  other projects' resources.
- Timed download URLs are never printed or logged.
