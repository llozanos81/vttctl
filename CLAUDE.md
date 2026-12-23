# CLAUDE.md

@AGENTS.md

## Claude Code notes

- `AGENTS.md` (imported above) is the single source of truth for all agents.
  Put shared rules there. Keep this file for Claude-specific notes.
- Project skills live in `.claude/skills/`:
  - `vttctl`: operating and troubleshooting the CLI.
  - `foundryvtt`: how FoundryVTT behaves inside this stack.

  Load the relevant skill before answering operational questions.
- vttctl is Rust only: write every change in Rust (see "Code rules" in
  `AGENTS.md`). Never add Go code; port what is left of it instead
  (`docs/rust-migration-plan.md`).
- Before you declare a change done, run `make lint test`. If Docker is
  available, also run `make integration`. Report failures verbatim. If
  Docker, `cargo` or (while Go code is left) golangci-lint is unavailable,
  say which checks did not run. Load the Rust toolchain with
  `. ~/.cargo/env` when `cargo` is not on `PATH`.
- A new crate that uses C needs a reason no pure-Rust crate will do, in
  `scripts/c-allowlist.txt`; mention it to the user when you add one.
- Destructive commands need explicit confirmation from the user every time:
  - `clean --all`, `cleanup --all`
  - `restore*`
  - `backup --cleanup`
  - `docker volume rm`
- Branching and releases follow Gitflow as described in `AGENTS.md`
  ("Branches and releases"): features go into `develop` through pull
  requests, releases go through `release/X.Y.Z` into `main`, and only
  commits on `main` are tagged.
- Commits use the configured GitHub `noreply` email. Do not change
  `user.email`.
