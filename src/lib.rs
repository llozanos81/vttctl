//! vttctl in native Rust: installs and runs FoundryVTT on a Linux host
//! with Docker.
//!
//! The library holds all the logic, one module per area; `src/cli` parses
//! flags and prints, `src/main.rs` is the entry point. It keeps the
//! behaviour and the compatibility contract of the 1.x Go implementation
//! it replaced (see `AGENTS.md` and `docs/rust-migration-plan.md`).
//!
//! vttctl is pure Rust, with C only when strictly necessary (inside a
//! well-known crate, listed in `scripts/c-allowlist.txt`); vttctl's own
//! code has no `unsafe` and no FFI.

pub mod agent;
pub mod assets;
pub mod auth;
pub mod backup;
pub mod build;
pub mod cli;
pub mod cloudflare;
pub mod config;
pub mod ctx;
pub mod docker;
pub mod encoding;
pub mod execx;
pub mod foundry;
pub mod home;
pub mod http;
pub mod httpd;
pub mod lock;
pub mod logx;
pub mod netip;
pub mod prompt;
pub mod selfupdate;
pub mod service;
pub mod status;
pub mod sysinfo;
#[cfg(test)]
#[allow(dead_code)]
pub(crate) mod testutil;
pub mod tmpl;
pub mod traefik;
pub mod troubleshoot;
