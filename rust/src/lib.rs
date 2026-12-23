//! vttctl in native Rust: installs and runs FoundryVTT on a Linux host
//! with Docker.
//!
//! This crate is the port of the Go implementation under `internal/`,
//! one module per Go package, with the same behaviour and the same
//! compatibility contract (see `AGENTS.md`). Until every package is
//! ported, the Go binary is the one that ships; see
//! `docs/rust-migration-plan.md`.
//!
//! The port is pure Rust: no C libraries, no FFI and no `unsafe` code.

pub mod foundry;
pub mod lock;
pub mod logx;
