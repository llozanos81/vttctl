VERSION ?= $(shell git describe --tags --always --dirty 2>/dev/null || echo dev)
LDFLAGS := -s -w -X main.version=$(VERSION)
ARCHES  := amd64 arm64
GOFLAGS_BUILD := -trimpath -ldflags "$(LDFLAGS)"

.PHONY: build test integration e2e lint docs dist clean

## build: build ./vttctl for this machine
build:
	CGO_ENABLED=0 go build $(GOFLAGS_BUILD) -o vttctl ./cmd/vttctl

## test: unit tests with the race detector
test:
	go test -race ./...

## integration: tests that need a Docker daemon (throwaway volumes only)
integration:
	go test -tags integration ./internal/backup

## lint: formatting, vet and golangci-lint
lint:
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
	cd dist && sha256sum vttctl_linux_* > checksums.txt

clean:
	rm -rf dist vttctl

## e2e: full end-to-end suite in Docker-in-Docker (VTTCTL_E2E_ZIPS=dir for real releases)
E2E_TIMEOUT ?= 45m
e2e:
	go test -tags e2e -count=1 -timeout $(E2E_TIMEOUT) -v ./e2e
