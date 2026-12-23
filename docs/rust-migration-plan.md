# Rust migration plan

The decision and its rules are in
[ADR 0002](adr/0002-rust-rewrite.md): native Rust, C only when strictly
necessary (listed with its reason in `rust/scripts/c-allowlist.txt`), no
`unsafe` in vttctl, same behaviour. The Go binary ships until the last phase.

## How each package is ported

1. Port the Go package to `rust/src/<package>` with the same behaviour and
   messages.
2. Port its Go tests next to it. Tests that use `execx.Fake` assert the
   same docker argv in Rust.
3. `make rust-lint rust-test` must pass, including
   `rust/scripts/check-pure-rust.sh`.
4. Tick it in the table below in the same commit.

## Status

| Go package | Rust module | Status | Notes |
|---|---|---|---|
| `internal/logx` | `logx` | done | `jiff` for local time (pure Rust) |
| `internal/lock` | `lock` | done | `std::fs::File::try_lock` (flock) |
| `internal/foundry` (versions, table, listings) | `foundry` | done | |
| `internal/foundry` (zip inspect, safe extract) | `foundry::zip` | todo | `zip` without default features + `flate2`/`miniz_oxide` |
| `internal/execx` | `execx` | todo | `std::process`; `Fake` for tests |
| `internal/config` | `config` | todo | own `.env` parser with godotenv's rules |
| `internal/prompt` | `prompt` | todo | `std::io::IsTerminal` |
| `internal/sysinfo` | `sysinfo` | todo | `/proc`, `/etc/os-release` |
| `internal/status` | `status` | todo | needs the HTTP client |
| `internal/service` | `service` | todo | systemd and OpenRC units |
| `internal/build` | `build` | todo | goldens decide the template engine |
| `internal/cloudflare` | `cloudflare` | todo | |
| `internal/home` | `home` | todo | assets embedded with `include_bytes!` |
| `internal/docker` | `docker` | todo | the `docker` CLI with argv |
| `internal/backup` | `backup` | todo | own tar reader/writer, `flate2`, pure-Rust bzip2 |
| `internal/auth` | `auth` | todo | htpasswd checks, lockout |
| `internal/traefik` | `traefik` | todo | |
| `internal/troubleshoot` | `troubleshoot` | todo | its websocket client is already hand-written |
| `internal/selfupdate` | `selfupdate` | todo | HTTPS; cosign stays an external program |
| `internal/agent` | `agent` | todo | `std::net` HTTP server, uploads, SSE, terminals |
| `internal/cli`, `cmd/vttctl` | `cli`, `main` | todo | `clap`; `docs/commands.md` must not change |

## Phases

1. **Foundations (done):** crate, pinned toolchain, pure-Rust check, CI
   job; `logx`, `lock`, foundry versions.
2. **Leaf packages:** `execx`, `config`, `prompt`, `sysinfo`, `service`,
   `build`, `cloudflare`, `home`, foundry zips.
3. **Spike: HTTP and TLS.** A small HTTP/1.1 client and server on
   `std::net`, plus `rustls`, downloading a GitHub release asset. Try a
   pure-Rust crypto provider first; if it is not fit for production,
   allow `aws-lc-rs` (or `ring`) in `c-allowlist.txt` with that reason.
4. **Docker and data:** `docker`, `backup`, `status`, `traefik`,
   `troubleshoot`, `selfupdate`.
5. **Servers:** `auth` (`serve-auth`) and `agent` (`serve`, `/admin`).
6. **CLI:** every command and flag with `clap`; `make docs` from the Rust
   binary must produce the same `docs/commands.md`.
7. **Switch:** the e2e suite runs against the Rust binary
   (`make e2e-distros e2e-core e2e-features`), `make dist` and the release
   workflow build the Rust binaries under the same asset names, and the Go
   code is removed. Released as the next minor version.
