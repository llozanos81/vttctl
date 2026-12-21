# ADR 0001: Rewrite vttctl in Go as a single binary

- Status: accepted
- Date: 2026-12-19
- Supersedes: `.github/prd_vttctl_python_migration.md`

## Context

vttctl was a ~2,300-line Bash script that also needed Python and Jinja2 at
runtime, and checked for 22 host tools. Several commands were broken,
including `validate`, which a fresh install runs first. A Python rewrite
had been started, but only its scaffolding existed. Installing meant
cloning the repository, and all runtime data lived inside the git checkout.

## Decision

Rewrite vttctl in Go and ship one static binary per architecture
(`linux/amd64`, `linux/arm64`). GitHub Actions builds and publishes the
binaries on each `v*` tag.

- All runtime state lives in `~/.vttctl`. Managed assets (Compose files,
  nginx config, entrypoint, version table) are embedded with `go:embed`.
- Docker is driven through the `docker` CLI with argv lists. No shell
  strings are built.
- The compatibility contract in `AGENTS.md` is kept: `.env` keys, image,
  volume, network and project names, the `VARS` container contract, backup
  file names, `metadata.json`, and the `status --json` schema.
- The Bash and Python implementations are removed. `vttctl.sh` becomes a
  shim that runs the installed binary.

## Consequences

- Installing takes one command and needs only Docker with Compose v2.
- Existing installs move over with `vttctl migrate --from <checkout>`. Their
  Docker data is untouched.
- Contributors need Go 1.27+. CI enforces gofmt, vet, golangci-lint, race
  tests and Docker integration tests.
- Embedded assets change only with a new vttctl release. Hand edits in
  `~/.vttctl/docker` are overwritten.
