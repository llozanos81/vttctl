# Rust migration plan

The decision and its rules are in
[ADR 0002](adr/0002-rust-rewrite.md): native Rust, C only when strictly
necessary (listed with its reason in `scripts/c-allowlist.txt`), no
`unsafe` in vttctl, same behaviour. The migration is finished: every
package below is ported and the Go code is deleted.

## How each package is ported

1. Port the Go package to `src/` with the same behaviour and
   messages.
2. Port its Go tests next to it. Tests that use `execx.Fake` assert the
   same docker argv in Rust.
3. `make lint test` must pass, including
   `scripts/check-pure-rust.sh`.
4. Tick it in the table below in the same commit.

## Status

| Go package | Rust (final path) | Status | Notes |
|---|---|---|---|
| `internal/logx` | `src/logx.rs` | done | `jiff` for local time (pure Rust) |
| `internal/lock` | `src/lock.rs` | done | `std::fs::File::try_lock` (flock) |
| `internal/foundry` (versions, table, listings) | `src/foundry/mod.rs` | done | |
| `internal/foundry` (zip inspect, safe extract) | `src/foundry/zip.rs` | done | `zip` + `flate2` (miniz_oxide), pure Rust |
| `internal/execx` | `src/execx.rs` | done | `std::process` + `rustix` signals; `Fake` for tests; `ctx::Ctx` replaces `context.Context` |
| `internal/config` | `src/config/` | done | godotenv-compatible parser; `netip` for prefixes |
| `internal/prompt` | `src/prompt.rs` | done | `std::io::IsTerminal` |
| `internal/sysinfo` | `src/sysinfo.rs` | done | `/proc`, `/etc/os-release` |
| `internal/status` | `src/status.rs` | done | needs the HTTP client |
| `internal/service` | `src/service.rs` | done | systemd and OpenRC units |
| `internal/build` | `src/build.rs` | done | `src/tmpl.rs`: the Go template subset; goldens in `testdata/build` |
| `internal/cloudflare` | `src/cloudflare.rs` | done | |
| `internal/home` | `src/home.rs` | done | assets embedded by `build.rs` (`src/assets.rs`) |
| `internal/docker` | `src/docker.rs` | done | the docker CLI with argv; terminals talk to the Engine socket with `std::os::unix::net` |
| `internal/backup` | `src/backup/` | done | own tar reader/writer (`src/backup/tar.rs`), `flate2` gzip, `bzip2` (pure-Rust libbz2-rs) for old .tar.bz2 |
| `internal/auth` | `src/auth.rs` | done | lockout checked before the password; served by `src/httpd.rs` (std::net, thread per connection) |
| `internal/traefik` | `src/traefik.rs` | done | YAML rendered line by line; goldens from the Go code in `testdata/traefik` |
| `internal/troubleshoot` | `src/troubleshoot/` | done | rustls handshake, a small DER reader (`x509.rs`), hand-written WebSocket for DevTools (`cdp.rs`); test CA in `testdata/troubleshoot` |
| `internal/selfupdate` | `src/selfupdate.rs` | done | HTTPS; cosign stays an external program |
| `internal/agent` (+ `web/`) | `src/agent/`, `web/` | done | served by `src/httpd.rs`; MD5 state kept in memory (the partial file is hashed once after an agent restart); `web/` |
| `internal/cli`, `cmd/vttctl` | `src/cli/`, `src/main.rs` | done | a small cobra/pflag-compatible parser (`src/cli/cmd.rs`) instead of `clap`, so help, errors and `docs/commands.md` stay byte for byte the same; `signal-hook` for Ctrl-C/SIGTERM/SIGHUP; the `completion` command is dropped |
| `e2e/` (Go) | `tests/e2e/` | done | own runner with `go test -v` style output (`harness = false`), same groups, `E2E_RUN` patterns, detached runs and cleanup |
| Makefile, CI, release, `go.mod` | Cargo only | done | release builds the Rust binaries under the same asset names; Go removed |

## Phases

1. **Foundations (done):** crate, pinned toolchain, pure-Rust check, CI
   job; `logx`, `lock`, foundry versions.
2. **Leaf packages:** `execx`, `config`, `prompt`, `sysinfo`, `service`,
   `build`, `cloudflare`, `home`, foundry zips.
3. **HTTP and TLS (decided):** the client is `ureq` with `rustls` and
   `ring` (see ADR 0002 for why `ring`); the servers use `std::net`.
4. **Docker and data:** `docker`, `backup`, `status`, `traefik`,
   `troubleshoot`, `selfupdate`.
5. **Servers:** `auth` (`serve-auth`) and `agent` (`serve`, `/admin`).
6. **CLI:** every command and flag (a cobra-compatible parser rather than
   `clap`); `make docs` from the Rust binary produces the same
   `docs/commands.md`.
7. **Switch:** the e2e suite, ported to Rust, runs against the Rust
   binary (`make e2e-distros e2e-core e2e-features`); `make dist` and the
   release workflow build the Rust binaries under the same asset names;
   all Go code, `go.mod`, `go.sum` and the Go CI steps are removed.
   Released as the next minor version.
