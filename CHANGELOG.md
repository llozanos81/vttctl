# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

vttctl is rewritten in Go and ships as one static binary per architecture.
The `.env` keys, Docker names and backup file names are unchanged. To move an
existing install, run `vttctl migrate --from <old checkout>`.

### Added

- Single static `vttctl` binary for `linux/amd64` and `linux/arm64`, built
  and published with `checksums.txt` by GitHub Actions on every `v*` tag.
- `install.sh` one-line installer that verifies the SHA-256 checksum.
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
- `vttctl.sh` is now a shim that runs the installed binary.

### Fixed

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
