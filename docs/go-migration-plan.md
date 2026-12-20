# vttctl: analysis and Go migration plan

Status: **implemented** on branch `feature/go-migration`. The
maintainer asked for the whole migration at once, so phases 0–5 landed
together rather than one per branch. The decision is recorded in
[adr/0001-go-rewrite.md](adr/0001-go-rewrite.md).
Date: 2026-12-19.

## Deviations from this plan

The rest of this document is the original proposal. The implementation
differs in these ways:

- **Docker CLI, not the Engine API SDK.** All Docker access goes through
  `execx.Runner` running `docker …` with an argv list. Backups stream
  `busybox tar` to stdout, and restores stream into `busybox tar -x`. This
  keeps the binary small, avoids pinning a moby API version, and makes
  every call testable with `execx.Fake`.
- **`make dist` + `gh release`, not GoReleaser.** Two static binaries and
  `checksums.txt` don't justify another tool. See
  `.github/workflows/release.yml`.
- **Home directory `~/.vttctl`.** Every runtime file moved out of the git
  checkout. Compose files, nginx config, the entrypoint and
  `foundryvtt.json` are embedded in the binary and synced to the home
  directory. `vttctl migrate --from <checkout>` moves existing data.
- **No bats parity suite.** The Bash commands the suite would have compared
  against were broken (see AGENTS.md history). Parity is instead pinned by
  golden Dockerfiles, which were compared with the Jinja2 output before the
  Python renderer was deleted, and by fake-runner argv tests.
- **`/backups` basic auth shipped in the same release.** The htpasswd file
  uses SHA-512 crypt.
- **`logx` is a small custom logger,** not an `slog` handler. Nothing needs
  structured logs yet.
- **Extra fixes found while porting:** `PROXY_PORT`/`UPNP` were never set,
  `TIMEZONE` was never passed to builds, the v9–v11 Dockerfiles copied the
  whole context, `npm@latest` broke builds older than v13, the
  `setup-menu.hbs` update-button patch had been lost, `clean --all` left the
  volume behind, and `cleanup --all` ran `docker system prune`.
- **Open decisions (section 7) resolved:** Python retired. Atomic backups
  replace the tmux/screen requirement. `--yes` is accepted everywhere.
  `/backups` auth shipped now.

## 1. Summary

`vttctl` today is a Bash script (~2,300 lines) that also needs Python
(Jinja2) and checks for 22 host tools at startup (`jq`, `curl`, `unzip`,
`ip`, `docker-compose`, …). A Python rewrite was started but contains only scaffolding.

The recommendation is to rewrite `vttctl` in **Go** as a single static
binary, keeping the existing `.env`, directory layout, Docker names and
container contract (see "Compatibility contract" in `AGENTS.md`), so existing
installs upgrade by replacing one file.

Why Go fits this tool:

- **One static binary per arch** (`CGO_ENABLED=0`, `linux/amd64` and
  `linux/arm64`). This removes the Python runtime, the venv, Jinja2, `jq`,
  `unzip` and `lsb_release` from the host. It also closes the TODO item
  "Create a binary instead of a script".
- **Docker is written in Go.** The Engine API client is first-class, so
  container listing, exec, logs and copying user data no longer need text
  parsing of `docker ps` output.
- **Standard library covers the rest:** `net/http` (downloads, status),
  `archive/zip`, `archive/tar`, `encoding/json`, `text/template` and
  `html/template`, `crypto/md5`, `log/slog`.
- **Shell completion for free** with Cobra (TODO item "bash autocomplete").
- Fast startup and low memory, which suits small VPS and ARM hosts.

## 2. Analysis of the current application

### 2.1 What it does

| Area | Commands | Main dependencies |
|---|---|---|
| Setup | `validate`, `wizard`, `default`, `upgrade` | `.env`, `sed`, `read` |
| Releases | `download <url>`, `extract <ver>`, `build [--force\|<ver>]`, `cleanup` | `curl`, `unzip`, `python3`, Jinja2, `docker build` |
| Lifecycle | `start`, `stop`, `restart`, `reload`, `logs [--live]`, `attach`, `monitor` | `docker compose`, `docker exec`, PM2 in the container |
| Data | `backup [--cleanup]`, `restore`, `restore-tar <file>`, `restoredev`, `clean [--all]` | busybox container + `tar`, `jq`, `md5sum`, Jinja2 |
| Info | `info`, `status [--json=true]`, `diag`, `web` | `curl`, `jq`, `/proc`, `ip`, `lsb_release`, public IP service |

Runtime architecture (unchanged by the migration):

```
host: vttctl ──► docker compose (project foundryvtt_prod)
                  ├─ web  (nginx:alpine)  :NGINX_PROD_PORT → app:30000, serves /backups
                  ├─ app  (foundryvtt:<ver>, alpine + node + pm2, entrypoint decodes VARS)
                  └─ ddb  (ddb-proxy)
                  volume foundryvtt_UserData (external), networks frontend (external) + backend
```

### 2.2 Problems found

Verified defects are listed in `AGENTS.md` ("Known defects in the Bash
script"). Grouped by impact:

- **Broken commands:** `build` for v12 (missing from `foundryvtt.json`), `validate`, `monitor`, `reload`, `restoredev`
  (undefined functions), `backup` (unbound `VTTCTL_MAJ`), `backup --cleanup`
  (shadowed function). Because a missing `.env` triggers `validate`, a fresh
  install cannot get past its first command.
- **Fragile configuration:** `.env` parsed with `xargs` (comments abort the
  script), the `HOSTNAME` collision, three different `NGINX_PROD_PORT`
  defaults, `FOUNDRY_UID/GID` ignored by Compose.
- **Security:** values interpolated into `ash -c` and `sed`, backup table
  HTML built by string concatenation (unescaped file names), backups
  published under `/backups` without authentication (TODO item), zip
  extraction without a path-traversal check.
- **Maintainability:** one 1,466-line script with global state, ~14 dead
  functions, two JSON normalizers (jq and Python) with different schemas,
  Bash calling Python for templating and JSON.
- **Operational:** backups require tmux/screen because an interrupted backup
  leaves a partial `.tar` that looks valid. Status is fetched three times
  per backup.
- **Process:** no CI workflow, `bats` not installed, the PRD and
  `.github/copilot-instructions.md` are Python-specific.

### 2.3 What to keep

- The Docker architecture, Compose files, Nginx config and
  `docker-entrypoint.sh` (it runs inside Alpine and stays shell).
- `FoundryVTT/foundryvtt.json` as the version → Node/Alpine mapping.
- The command set and the user experience (numbered menus, `[OK]`/`[fail]`
  log lines).
- The intent of the Python Phase 1 work: typed config with defaults,
  structured logging, testable system utilities. These map directly to Go
  packages.

## 3. Target design

### 3.1 Layout

```
cmd/vttctl/main.go          wires Cobra root command, version via -ldflags
internal/cli/               one file per command group; thin, no business logic
internal/config/            .env read/validate/write, derived FQDN and WebProto
internal/logx/              slog handler printing "[ts] [LEVEL] * msg", colors only on a TTY
internal/execx/             Runner interface over os/exec (real + fake for tests)
internal/docker/            compose up/stop/logs, find app container, exec, volumes
internal/foundry/           version parsing, zip validation, safe extraction, foundryvtt.json
internal/build/             Dockerfile rendering + docker build
internal/backup/            create, restore, list, delete, metadata.json, index.html
internal/status/            GET /api/status → canonical Status struct
internal/sysinfo/           /etc/os-release, /proc/cpuinfo, /proc/meminfo, routes, public IP
internal/prompt/            numbered choice, confirm; honours --yes and non-TTY
assets/                     go:embed templates (Dockerfile.tmpl, backup_index.html.tmpl)
```

Each package exposes a small API and takes its dependencies as
constructor arguments (config, `execx.Runner`, `io.Writer`), so every
command can be tested without Docker.

### 3.2 Replacing each Bash dependency

| Today | Go replacement | Notes |
|---|---|---|
| `export $(cat .env \| xargs)` | `config.Load()` using `github.com/joho/godotenv` into a typed struct | Comments and quotes work; read `HOSTNAME` from `.env` only, never from the process environment. |
| `curl` | `net/http` with timeouts | Stream downloads to a temp file, then rename. |
| `unzip`, `python3 json` | `archive/zip`, `encoding/json` | Reject entries whose cleaned path escapes the target dir (zip slip). |
| Jinja2 templates | `text/template` (Dockerfile), `html/template` (backup index) | The Dockerfile contains literal Handlebars `{{…}}`; use `Delims("[[", "]]")`. Pass backup rows as structs so `html/template` escapes them. |
| `jq` | `encoding/json` + `Status` struct | One schema instead of two normalizers. |
| `docker ps \| awk` | Docker Engine API client (`github.com/moby/moby/client`, formerly `github.com/docker/docker/client`), filter by compose labels | Label filters instead of grepping names for "vtt"/"app". |
| `docker compose …` | keep the CLI via `execx` (`docker compose -p foundryvtt_prod -f … up -d`) | There is no stable Compose library. Always use the v2 plugin. |
| busybox `tar` in a container | Engine API `CopyFromContainer` streamed to `archive/tar`, hashing with `io.MultiWriter` | Single pass, MD5 computed while writing. For restore, use `CopyToContainer` or busybox with argv (no `sh -c`). |
| `lsb_release`, `ip route`, `free` | parse `/etc/os-release`, `/proc/net/route`, `/proc/meminfo`; `net.Interfaces()` | Works on minimal hosts. |
| `read -p` menus | `internal/prompt` (stdlib `bufio`) | `--yes` and version arguments make every command scriptable. |
| tmux/screen requirement | write to `name.tar.partial`, `fsync`, rename on success; trap SIGINT/SIGHUP to clean up | Removes the reason for the requirement. Keep a warning instead of a hard block. |

### 3.3 Libraries

Keep the dependency set small and well maintained:

- `github.com/spf13/cobra` for the CLI and completions.
- `github.com/joho/godotenv` to parse `.env`.
- `github.com/moby/moby/client` for the Engine API (phase 3 onward).
- `golang.org/x/term` for TTY detection and colors.
- Standard library for everything else. Tests use the standard `testing`
  package with table-driven cases.

## 4. Migration phases

Each phase is one branch off `develop`, merged after review, with a
`CHANGELOG.md` entry. The Bash script stays the shipped tool until phase 5.
The Go binary is developed alongside it and checked against it with parity
tests.

| Phase | Scope | Done when | Size |
|---|---|---|---|
| 0. Decide | Approve this plan. Record it as `docs/adr/0001-go-rewrite.md`. Mark the Python PRD as superseded. Update `.github/copilot-instructions.md` for Go. Add CI (`go vet`, `golangci-lint`, `go test -race`, build amd64+arm64). | ADR merged, CI green on an empty module. | S |
| 1. Foundation (read-only) | `go.mod`, `cmd/vttctl`, `config`, `logx`, `sysinfo`, `status`. Commands: `help`, `version`, `status`, `status --json=true`, `info`, `validate` (including creating the external volume and network). | Output and JSON match the Bash version on the same host. `validate` works on a fresh install (it is broken in Bash). | M |
| 2. Releases | `foundry`, `build`, `assets`. Commands: `download`, `extract`, `build`, `default`, `upgrade`, `cleanup`. | Rendered Dockerfiles are byte-identical to golden files produced by the current Jinja2 renderer for v9, v10, v11, v13. v12 is added to `foundryvtt.json` and builds. | M |
| 3. Lifecycle | `docker` package. Commands: `start`, `stop`, `restart`, `reload`, `logs`, `attach`, `monitor`, `web`, `diag`, `clean`. | Fake-runner tests assert the exact docker argv. Manual smoke test on a real host. | M |
| 4. Data | `backup` package. Commands: `backup`, `backup --cleanup`, `restore`, `restore-tar`, `restoredev`. | Round trip (backup → wipe test volume → restore) passes in an integration test. `metadata.json` and `index.html` match the current format. | L |
| 5. Cut over | Release with GoReleaser (static binaries + checksums). An install script puts `vttctl` in `/usr/local/bin`. Replace `vttctl.sh` with a stub that prints the new command. Remove `src/`, `python/`, `tools/`, `vttctl/`, `tests/`, `requirements.txt`. | One release used on a real install for a full backup/upgrade cycle. | S |

Fix the Bash defects only when they block users before phase 5. Do not
spend effort refactoring the Bash code itself.

## 5. Testing strategy

- **Unit tests** per package with table-driven cases: version parsing,
  `.env` edge cases (comments, quotes, missing `HOSTNAME`), status
  normalization, zip-slip rejection, metadata generation.
- **Fake runner:** `execx.Fake` records argv. Command tests assert the exact
  `docker` invocations, which documents parity with the Bash script.
- **Golden files** in `testdata/`: generate the expected Dockerfiles and
  `index.html` once with the current Python renderer, commit them, and
  compare Go output byte for byte. Refresh with `go test ./... -update`.
- **Integration tests** behind `//go:build integration`, needing Docker:
  start a throwaway volume, back up, restore, compare.
- **Parity tests:** keep the useful bats tests as black-box tests that run
  against `$VTTCTL_BIN`, so the same suite can exercise both the Bash script
  and the Go binary until cut-over.
- Target ≥ 80 % coverage on `internal/`, which matches the existing project
  rule.

## 6. Go conventions

- Go 1.27 (installed at `/usr/local/go`). Module path
  `github.com/llozanos81/vttctl`.
- `gofmt` and `go vet` clean. `golangci-lint` with the default linters plus
  `errorlint`, `gosec` and `revive`.
- Wrap errors with context (`fmt.Errorf("extract %s: %w", ver, err)`).
  Commands return errors and `main` maps them to exit codes. No `os.Exit`
  inside packages.
- Pass `context.Context` to anything that does I/O or runs a process, so
  Ctrl-C cancels cleanly.
- Never build shell strings. Use `exec.Command(name, args...)`.
- Business logic lives in `internal/`. `internal/cli` only parses flags,
  calls packages and prints.
- Doc comments on every exported identifier, in English.
- Build with `CGO_ENABLED=0`. Inject the version with
  `-ldflags "-X main.version=…"`.

## 7. Open decisions for the maintainer

1. Approve Go and retire the Python Phase 1 code (about 580 lines plus
   tests)? The recommendation is yes: its design carries over, and keeping
   two rewrites in flight doubles the work.
2. Keep requiring tmux/screen for backups, or switch to atomic writes with
   signal handling (recommended)?
3. Should `cleanup` and `clean --all` keep interactive confirmation only, or
   also accept `--yes` for automation (recommended)?
4. Protect `/backups` behind authentication in the same release, or as a
   follow-up?
