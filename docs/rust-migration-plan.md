# Rust migration plan

The decision and its rules are in
[ADR 0002](adr/0002-rust-rewrite.md): native Rust, C only when strictly
necessary (listed with its reason in `scripts/c-allowlist.txt`), no
`unsafe` in vttctl, same behaviour. The Go binary ships until the last phase.

## How each package is ported

1. Port the Go package to `src/` with the same behaviour and
   messages.
2. Port its Go tests next to it. Tests that use `execx.Fake` assert the
   same docker argv in Rust.
3. `make rust-lint rust-test` must pass, including
   `scripts/check-pure-rust.sh`.
4. Tick it in the table below in the same commit.

## Status

| Go package | Rust (final path) | Status | Notes |
|---|---|---|---|
| `internal/logx` | `src/logx.rs` | done | `jiff` for local time (pure Rust) |
| `internal/lock` | `src/lock.rs` | done | `std::fs::File::try_lock` (flock) |
| `internal/foundry` (versions, table, listings) | `src/foundry/mod.rs` | done | |
| `internal/foundry` (zip inspect, safe extract) | `src/foundry/zip.rs` | todo | pure-Rust zip and deflate |
| `internal/execx` | `src/execx.rs` | done | `std::process` + `rustix` signals; `Fake` for tests; `ctx::Ctx` replaces `context.Context` |
| `internal/config` | `src/config/` | done | godotenv-compatible parser; `netip` for prefixes |
| `internal/prompt` | `src/prompt.rs` | todo | `std::io::IsTerminal` |
| `internal/sysinfo` | `src/sysinfo.rs` | todo | `/proc`, `/etc/os-release` |
| `internal/status` | `src/status.rs` | todo | needs the HTTP client |
| `internal/service` | `src/service.rs` | todo | systemd and OpenRC units |
| `internal/build` | `src/build.rs` | todo | goldens decide the template engine |
| `internal/cloudflare` | `src/cloudflare.rs` | todo | |
| `internal/home` | `src/home.rs` | todo | assets embedded with `include_bytes!` |
| `internal/docker` | `src/docker.rs` | todo | the `docker` CLI with argv |
| `internal/backup` | `src/backup/` | todo | own tar reader/writer, pure-Rust gzip and bzip2 |
| `internal/auth` | `src/auth.rs` | todo | htpasswd checks, lockout |
| `internal/traefik` | `src/traefik.rs` | todo | |
| `internal/troubleshoot` | `src/troubleshoot.rs` | todo | its websocket client is already hand-written |
| `internal/selfupdate` | `src/selfupdate.rs` | todo | HTTPS; cosign stays an external program |
| `internal/agent` (+ `web/`) | `src/agent/`, `web/` | todo | `std::net` HTTP server, uploads, SSE, terminals |
| `internal/cli`, `cmd/vttctl` | `src/cli/`, `src/main.rs` | todo | `clap`; `docs/commands.md` must not change |
| `e2e/` (Go) | `tests/e2e/` | todo | same groups, detached runs and cleanup |
| Makefile, CI, release, `go.mod` | Cargo only | todo | last: release builds the Rust binaries, Go removed |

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
7. **Switch:** the e2e suite, ported to Rust, runs against the Rust
   binary (`make e2e-distros e2e-core e2e-features`); `make dist` and the
   release workflow build the Rust binaries under the same asset names;
   all Go code, `go.mod`, `go.sum` and the Go CI steps are removed.
   Released as the next minor version.
