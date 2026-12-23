# ADR 0002: Port vttctl to native Rust

- Status: accepted
- Date: 2026-12-22
- Supersedes: the "Go" part of ADR 0001 once the port ships; the single
  binary, the home layout and the compatibility contract stay.

## Context

vttctl 1.1.0 is a Go binary of about 21,000 lines in 20 packages. The
maintainer asked to migrate all of it to Rust, natively: no C support of
any kind.

## Decision

Port vttctl to Rust in `rust/`, package by package, and ship the Rust binary
once it passes the same unit tests and the whole e2e suite. Until then the
Go binary is the one released.

"Native, no C" means:

- **No C dependencies.** No `-sys` crates that bind C libraries, no `libc`,
  `cc`, `cmake`, `bindgen`, `pkg-config`, `openssl`, `ring` or `aws-lc`.
  `rust/scripts/check-pure-rust.sh` fails CI if one appears, directly or
  through another crate. A crate whose name ends in `-sys` but contains only
  Rust (for example `linux-raw-sys`, kernel constants) may be allowed, by
  name, in that script with a comment explaining why.
- **No `unsafe` and no FFI** in vttctl: `unsafe_code = "forbid"` in
  `Cargo.toml`, checked again by the script.
- **System calls through `std`** wherever it has them (file locks with
  `File::try_lock`, processes, sockets, permissions). Where `std` has no API
  (terminal raw mode), `rustix` with its pure-Rust `linux_raw` backend.
- **Random bytes from `/dev/urandom`** through `std::fs`, not `getrandom`
  (whose Linux backend uses `libc`).

The Rust standard library itself reaches the kernel through the system C
library on `*-linux-gnu` and `*-linux-musl`. That is part of the toolchain,
not of vttctl, and avoiding it would mean giving up `std` altogether.

The behaviour does not change: same commands, flags, messages, exit codes,
files under `~/.vttctl`, Docker names, `.env` keys, backup names,
`metadata.json`, `status --json` and release asset names (see
"Compatibility contract" in `AGENTS.md`).

## Consequences

- Each Go package's tests are ported with it, so both implementations are
  checked against the same expectations. The e2e suite drives the binary
  from outside and becomes the acceptance test of the switch.
- No async runtime: `tokio` depends on `libc` through `mio`. Servers (the
  `/admin` agent, the login service) use `std::net` with a thread per
  connection, like the goroutines they replace.
- HTTPS (downloads, self-update, the Cloudflare list) needs `rustls` with a
  pure-Rust crypto provider instead of its default C one. This is the
  riskiest choice; a spike decides it before that phase (see the plan).
- Contributors need Rust 1.100.1 (pinned in `rust/rust-toolchain.toml`)
  while both implementations exist, and Go until the switch.
- Since the contract is unchanged, the switch is a minor release; installs
  upgrade with `vttctl self-update` or `install.sh` as usual.
