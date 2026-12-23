VERSION ?= $(shell git describe --tags --always --dirty 2>/dev/null || echo dev)
# The version `vttctl version` prints (src/main.rs reads it at build time).
export VTTCTL_VERSION := $(VERSION)

# Static musl targets: amd64 and arm64 release assets.
ARCH_amd64 := x86_64-unknown-linux-musl
ARCH_arm64 := aarch64-unknown-linux-musl
HOST_ARCH  := $(if $(filter aarch64 arm64,$(shell uname -m)),arm64,amd64)
RUST_TARGETS ?= $(ARCH_amd64) $(ARCH_arm64)

.PHONY: build test integration lint docs dist rust-build clean e2e e2e-distros e2e-core e2e-features e2e-bg e2e-status e2e-wait

## build: static ./vttctl for this machine
build:
	cargo build --locked --release --target $(ARCH_$(HOST_ARCH))
	cp target/$(ARCH_$(HOST_ARCH))/release/vttctl vttctl
	sh scripts/check-static.sh vttctl

## test: unit tests
test:
	cargo test --locked

## integration: tests that need a Docker daemon (throwaway vttctl-it-* volumes only)
integration:
	cargo test --locked -- --ignored integration

## lint: C only where allow-listed, no unsafe, rustfmt and clippy clean
lint:
	sh scripts/check-pure-rust.sh
	cargo fmt --check
	cargo clippy --locked --all-targets -- -D warnings

## docs: regenerate docs/commands.md from the command tree
docs:
	cargo run --locked -q -- docs > docs/commands.md

## rust-build: static binaries target/{x86_64,aarch64}-unknown-linux-musl/release/vttctl
rust-build:
	for t in $(RUST_TARGETS); do cargo build --locked --release --target $$t || exit 1; done
	sh scripts/check-static.sh $(foreach t,$(RUST_TARGETS),target/$(t)/release/vttctl)

## dist: static Linux binaries for every architecture plus checksums
dist: rust-build
	rm -rf dist && mkdir -p dist
	cp target/$(ARCH_amd64)/release/vttctl dist/vttctl_linux_amd64
	cp target/$(ARCH_arm64)/release/vttctl dist/vttctl_linux_arm64
	sh scripts/check-static.sh dist/vttctl_linux_*
	cd dist && sha256sum vttctl_linux_* > checksums.txt

clean:
	rm -rf dist vttctl

## e2e: full end-to-end suite in Docker-in-Docker (VTTCTL_E2E_ZIPS=dir for real releases)
##      E2E_RUN=<pattern per level> picks tests, e.g. E2E_RUN=TestEndToEnd/admin-web;
##      every TestEndToEnd group runs on its own after the base install.
E2E_TIMEOUT ?= 45m
E2E_RUN ?=
e2e:
	VTTCTL_E2E=1 E2E_RUN='$(E2E_RUN)' E2E_TIMEOUT='$(E2E_TIMEOUT)' cargo test --locked --test e2e

## e2e-distros: install.sh and status on every supported distribution
e2e-distros:
	$(MAKE) e2e E2E_RUN='^TestDistros'

## e2e-core: install, upgrade chain, CLI, /admin page and API, logins, vttctl upgrade
e2e-core:
	$(MAKE) e2e E2E_RUN='^TestEndToEnd/^(upgrades|cli-operations|admin-web|login-security|vttctl-upgrade)$$'

## e2e-features: /admin features (terminal, troubleshoot, Cloudflare, dev, services, self-update), Traefik, teardown
e2e-features:
	$(MAKE) e2e E2E_RUN='^TestEndToEnd/^(admin-features|traefik|teardown)$$'

## e2e-bg: run `make $(E2E_TARGET)` (default e2e) detached from this terminal or agent session;
##         the log, pid and exit code go to $(E2E_RUNS)
E2E_RUNS ?= /var/tmp/vttctl-runs
E2E_TARGET ?= e2e
e2e-bg:
	E2E_RUNS='$(E2E_RUNS)' sh tests/e2e/detach.sh start $(E2E_TARGET)

## e2e-status: state of the last detached run, its results so far and the end of its log
e2e-status:
	E2E_RUNS='$(E2E_RUNS)' sh tests/e2e/detach.sh status

## e2e-wait: wait up to E2E_WAIT (default 10m) for the detached run; exit 0 only when it passed
E2E_WAIT ?= 10m
e2e-wait:
	E2E_RUNS='$(E2E_RUNS)' sh tests/e2e/detach.sh wait $(E2E_WAIT)
