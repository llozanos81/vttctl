#!/bin/sh
# Install vttctl from GitHub releases.
#
#   curl -fsSL https://raw.githubusercontent.com/llozanos81/vttctl/main/install.sh | sh
#
# Environment:
#   VTTCTL_VERSION  release tag to install (default: latest)
#   PREFIX          install directory (default: /usr/local/bin)
set -eu

REPO="llozanos81/vttctl"
VERSION="${VTTCTL_VERSION:-latest}"
PREFIX="${PREFIX:-/usr/local/bin}"

fail() { echo "install.sh: $*" >&2; exit 1; }

[ "$(uname -s)" = "Linux" ] || fail "vttctl runs on Linux only"
case "$(uname -m)" in
  x86_64 | amd64) ARCH=amd64 ;;
  aarch64 | arm64) ARCH=arm64 ;;
  *) fail "unsupported architecture $(uname -m) (supported: x86_64, aarch64)" ;;
esac

if [ "$VERSION" = "latest" ]; then
  BASE="https://github.com/$REPO/releases/latest/download"
else
  BASE="https://github.com/$REPO/releases/download/$VERSION"
fi
ASSET="vttctl_linux_$ARCH"

fetch() {
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL -o "$2" "$1"
  elif command -v wget >/dev/null 2>&1; then
    wget -qO "$2" "$1"
  else
    fail "curl or wget is required"
  fi
}

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT INT TERM

echo "Downloading $ASSET ($VERSION) ..."
fetch "$BASE/$ASSET" "$TMP/$ASSET" || fail "download failed: $BASE/$ASSET"
fetch "$BASE/checksums.txt" "$TMP/checksums.txt" || fail "download failed: $BASE/checksums.txt"

echo "Verifying checksum ..."
(cd "$TMP" && grep " $ASSET\$" checksums.txt | sha256sum -c -) >/dev/null \
  || fail "checksum mismatch for $ASSET"

chmod 0755 "$TMP/$ASSET"
if [ -w "$PREFIX" ]; then
  install -m 0755 "$TMP/$ASSET" "$PREFIX/vttctl"
else
  echo "Installing to $PREFIX with sudo ..."
  sudo install -m 0755 "$TMP/$ASSET" "$PREFIX/vttctl"
fi

"$PREFIX/vttctl" version
echo
echo "Next steps:"
echo "  vttctl validate                     # prepare ~/.vttctl and check Docker"
echo "  vttctl download \"<timed URL>\"       # Linux/Node.js build from foundryvtt.com"
echo "  vttctl build && vttctl start"
