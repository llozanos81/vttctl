VERSION ?= $(shell git describe --tags --always --dirty 2>/dev/null || echo dev)
LDFLAGS := -s -w -X main.version=$(VERSION)
ARCHES  := amd64 arm64
GOFLAGS_BUILD := -trimpath -ldflags "$(LDFLAGS)"

.PHONY: rust-test rust-lint rust-build go-test go-lint go-integration build test integration e2e e2e-distros e2e-core e2e-features e2e-bg e2e-status e2e-wait lint docs dist clean

# The Go implementation is being removed (docs/rust-migration-plan.md).
# Until it is gone, lint, test and integration also check what is left of
# it; build, dist and docs still produce the Go binary until the switch.
LEGACY_GO := $(wildcard go.mod)

## build: build ./vttctl for this machine
build:
	CGO_ENABLED=0 go build $(GOFLAGS_BUILD) -o vttctl ./cmd/vttctl

## test: unit tests
test: rust-test $(if $(LEGACY_GO),go-test)

## integration: tests that need a Docker daemon (throwaway volumes only)
integration: $(if $(LEGACY_GO),go-integration)
	cargo test --locked -- --ignored integration

## lint: C only where allow-listed, no unsafe, rustfmt and clippy clean
lint: rust-lint $(if $(LEGACY_GO),go-lint)

go-test:
	go test -race ./...

go-integration:
	go test -tags integration ./internal/backup

go-lint:
	@test -z "$$(gofmt -l .)" || (echo "gofmt needed:"; gofmt -l .; exit 1)
	go vet ./...
	golangci-lint run --build-tags=e2e,integration

## docs: regenerate docs/commands.md from the command tree
docs:
	go run ./cmd/vttctl docs > docs/commands.md

## dist: static Linux binaries for every architecture plus checksums
dist:
	rm -rf dist && mkdir -p dist
	for arch in $(ARCHES); do \
		CGO_ENABLED=0 GOOS=linux GOARCH=$$arch go build $(GOFLAGS_BUILD) -o dist/vttctl_linux_$$arch ./cmd/vttctl || exit 1; \
	done
	sh scripts/check-static.sh dist/vttctl_linux_*
	cd dist && sha256sum vttctl_linux_* > checksums.txt

clean:
	rm -rf dist vttctl

## e2e: full end-to-end suite in Docker-in-Docker (VTTCTL_E2E_ZIPS=dir for real releases)
##      E2E_RUN=<go test -run pattern> picks tests, e.g. E2E_RUN=TestEndToEnd/admin-web;
##      every TestEndToEnd group runs on its own after the base install.
E2E_TIMEOUT ?= 45m
E2E_RUN ?=
e2e:
	go test -tags e2e -count=1 -timeout $(E2E_TIMEOUT) -v -run '$(E2E_RUN)' ./e2e

## e2e-distros: install.sh and status on every supported distribution
e2e-distros:
	$(MAKE) e2e E2E_RUN='^TestDistros'

## e2e-core: install, upgrade chain, CLI, /admin page and API, logins, vttctl upgrade
e2e-core:
	$(MAKE) e2e E2E_RUN='^TestEndToEnd/^(upgrades|cli-operations|admin-web|login-security|vttctl-upgrade)'

## e2e-features: /admin features (terminal, troubleshoot, Cloudflare, dev, services, self-update), Traefik, teardown
e2e-features:
	$(MAKE) e2e E2E_RUN='^TestEndToEnd/^(admin-features|traefik|teardown)'

## e2e-bg: run `make $(E2E_TARGET)` (default e2e) detached from this terminal or agent session;
##         the log, pid and exit code go to $(E2E_RUNS)
E2E_RUNS ?= /var/tmp/vttctl-runs
E2E_TARGET ?= e2e
e2e-bg:
	E2E_RUNS='$(E2E_RUNS)' sh e2e/detach.sh start $(E2E_TARGET)

## e2e-status: state of the last detached run, its results so far and the end of its log
e2e-status:
	E2E_RUNS='$(E2E_RUNS)' sh e2e/detach.sh status

## e2e-wait: wait up to E2E_WAIT (default 10m) for the detached run; exit 0 only when it passed
E2E_WAIT ?= 10m
e2e-wait:
	E2E_RUNS='$(E2E_RUNS)' sh e2e/detach.sh wait $(E2E_WAIT)

rust-test:
	cargo test --locked

rust-lint:
	sh scripts/check-pure-rust.sh
	cargo fmt --check
	cargo clippy --locked --all-targets -- -D warnings

## rust-build: static binaries target/{x86_64,aarch64}-unknown-linux-musl/release/vttctl
RUST_TARGETS ?= x86_64-unknown-linux-musl aarch64-unknown-linux-musl
rust-build:
	for t in $(RUST_TARGETS); do cargo build --locked --release --target $$t || exit 1; done
	sh scripts/check-static.sh $(foreach t,$(RUST_TARGETS),target/$(t)/release/vttctl)
