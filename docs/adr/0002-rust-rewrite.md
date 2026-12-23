# ADR 0002: Port vttctl to native Rust

- Status: accepted
- Date: 2026-12-22
- Supersedes: the "Go" part of ADR 0001 once the port ships; the single
  binary, the home layout and the compatibility contract stay.

## Context

vttctl 1.1.0 is a Go binary of about 21,000 lines in 20 packages. The
maintainer asked to migrate all of it to Rust, natively, using C only when
strictly necessary.

## Decision

Port vttctl to Rust in `rust/`, package by package, and ship the Rust binary
once it passes the same unit tests and the whole e2e suite. Until then the
Go binary is the one released.

"Native" means pure Rust, with C **only when strictly necessary**
(amended 2026-12-22 at the maintainer's request; the first version allowed
no C at all):

- **Pure-Rust crates by default.** A crate that binds or builds C (`-sys`
  crates, `libc`, `cc`, `cmake`, `bindgen`, `pkg-config`, `openssl`,
  `ring`, `aws-lc`, ...) is allowed only when no reasonable pure-Rust
  alternative exists: none is maintained, or the pure-Rust one is not fit
  for the job (for example unaudited cryptography in TLS). Each one is
  listed in `rust/scripts/c-allowlist.txt` with its reason;
  `rust/scripts/check-pure-rust.sh` fails CI on any other, directly or
  through another crate. A `-sys` crate that contains only Rust (for
  example `linux-raw-sys`, kernel constants) is listed there too, with
  that explanation.
- **No `unsafe` and no FFI in vttctl's own code**: `unsafe_code =
  "forbid"` in `Cargo.toml`, checked again by the script. C, when needed,
  stays inside a well-known crate.
- **System calls through `std`** wherever it has them (file locks with
  `File::try_lock`, processes, sockets, permissions); where it has none
  (terminal raw mode), `rustix` with its pure-Rust `linux_raw` backend.
- **Random bytes from `/dev/urandom`** through `std::fs`, which needs no
  extra crate.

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
- No async runtime: the servers (the `/admin` agent, the login service)
  are small and use `std::net` with a thread per connection, like the
  goroutines they replace. `tokio` would also bring `libc` through `mio`,
  which is not necessary for them.
- HTTPS (downloads, self-update, the Cloudflare list) uses `rustls`. A
  spike compares a pure-Rust crypto provider with the audited C-backed
  ones (`aws-lc-rs`, `ring`); TLS is the most likely case where C is
  strictly necessary.
- Contributors need Rust 1.100.1 (pinned in `rust/rust-toolchain.toml`)
  while both implementations exist, and Go until the switch.
- Since the contract is unchanged, the switch is a minor release; installs
  upgrade with `vttctl self-update` or `install.sh` as usual.
