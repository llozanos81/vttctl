#!/bin/sh
# Install vttctl from GitHub releases.
#
#   curl -fsSL https://raw.githubusercontent.com/llozanos81/vttctl/main/install.sh | sh
#
# Environment:
#   VTTCTL_VERSION  release tag to install (default: latest)
#   PREFIX          install directory (default: /usr/local/bin)
#   VTTCTL_VERIFY   signature check of checksums.txt with cosign:
#                   auto (default: when cosign is installed), require, skip
#   VTTCTL_DOWNLOAD_URL  base URL with the release files, for a mirror
#                   (default: this repository's GitHub releases)
#   VTTCTL_REFRESH  after an upgrade, apply it to the existing install
#                   (`vttctl refresh`): auto (default) or skip
#   VTTCTL_HOME     vttctl's home (default: ~/.vttctl); the download is
#                   staged in its downloads/ directory
#
# Run it as the user that owns ~/.vttctl (not with sudo): it uses sudo only
# to write to PREFIX when needed.
set -eu

REPO="llozanos81/vttctl"
VERSION="${VTTCTL_VERSION:-latest}"
PREFIX="${PREFIX:-/usr/local/bin}"
VERIFY="${VTTCTL_VERIFY:-auto}"
REFRESH="${VTTCTL_REFRESH:-auto}"
VTTHOME="${VTTCTL_HOME:-$HOME/.vttctl}"
# checksums.txt is signed keyless by the release workflow for a v* tag.
SIGNER="^https://github.com/$REPO/\.github/workflows/release\.yml@refs/tags/v"
ISSUER="https://token.actions.githubusercontent.com"

fail() { echo "install.sh: $*" >&2; exit 1; }

[ "$(uname -s)" = "Linux" ] || fail "vttctl runs on Linux only"
case "$(uname -m)" in
  x86_64 | amd64) ARCH=amd64 ;;
  aarch64 | arm64) ARCH=arm64 ;;
  *) fail "unsupported architecture $(uname -m) (supported: x86_64, aarch64)" ;;
esac

if [ -n "${VTTCTL_DOWNLOAD_URL:-}" ]; then
  BASE="${VTTCTL_DOWNLOAD_URL%/}"
elif [ "$VERSION" = "latest" ]; then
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

# Everything vttctl downloads lives under its home, this too.
mkdir -p "$VTTHOME/downloads" || fail "cannot create $VTTHOME/downloads"
TMP="$(mktemp -d "$VTTHOME/downloads/.vttctl-install.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT INT TERM

echo "Downloading $ASSET ($VERSION) ..."
fetch "$BASE/$ASSET" "$TMP/$ASSET" || fail "download failed: $BASE/$ASSET"
fetch "$BASE/checksums.txt" "$TMP/checksums.txt" || fail "download failed: $BASE/checksums.txt"

verify_signature() {
  case "$VERIFY" in
    skip) echo "Skipping the signature check (VTTCTL_VERIFY=skip)."; return 0 ;;
    auto | require) ;;
    *) fail "VTTCTL_VERIFY must be auto, require or skip" ;;
  esac
  if ! command -v cosign >/dev/null 2>&1; then
    [ "$VERIFY" = require ] && fail "cosign is required to verify the signature (https://docs.sigstore.dev/cosign/system_config/installation/)"
    echo "cosign not found: checking the SHA-256 checksum only. Install cosign to verify the release signature."
    return 0
  fi
  if ! fetch "$BASE/checksums.txt.sigstore.json" "$TMP/checksums.txt.sigstore.json"; then
    [ "$VERIFY" = require ] && fail "this release has no signature (checksums.txt.sigstore.json)"
    echo "This release has no signature: checking the SHA-256 checksum only."
    return 0
  fi
  echo "Verifying the signature of checksums.txt ..."
  cosign verify-blob \
    --bundle "$TMP/checksums.txt.sigstore.json" \
    --certificate-identity-regexp "$SIGNER" \
    --certificate-oidc-issuer "$ISSUER" \
    "$TMP/checksums.txt" >/dev/null 2>&1 \
    || fail "signature check failed for checksums.txt: do not install this file"
}
verify_signature

echo "Verifying checksum ..."
(cd "$TMP" && grep " $ASSET\$" checksums.txt | sha256sum -c -) >/dev/null \
  || fail "checksum mismatch for $ASSET"

OLD=""
if [ -x "$PREFIX/vttctl" ]; then
  OLD="$("$PREFIX/vttctl" version </dev/null 2>/dev/null || true)"
fi

chmod 0755 "$TMP/$ASSET"
if [ -w "$PREFIX" ]; then
  install -m 0755 "$TMP/$ASSET" "$PREFIX/vttctl"
else
  echo "Installing to $PREFIX with sudo ..."
  sudo install -m 0755 "$TMP/$ASSET" "$PREFIX/vttctl"
fi

NEW="$("$PREFIX/vttctl" version </dev/null)"
if [ -n "$OLD" ] && [ "$OLD" != "$NEW" ]; then
  echo "Upgraded: $OLD -> $NEW"
else
  echo "Installed: $NEW"
fi

FOUND="$(command -v vttctl 2>/dev/null || true)"
if [ -n "$FOUND" ] && [ "$FOUND" != "$PREFIX/vttctl" ]; then
  echo "Warning: \`vttctl\` runs $FOUND, not $PREFIX/vttctl. Remove the old copy or fix PATH." >&2
fi

# An existing install (it has a .env) gets the new managed files, and nginx,
# the login service and the /admin agent are recreated with the new binary.
# FoundryVTT keeps running. stdin is /dev/null: under `curl | sh` it is
# this script.
if [ -f "$VTTHOME/.env" ]; then
  case "$REFRESH" in
    skip)
      echo "Skipping the refresh (VTTCTL_REFRESH=skip): run \`vttctl refresh\` to apply the upgrade."
      ;;
    auto)
      if ! "$PREFIX/vttctl" refresh --help </dev/null >/dev/null 2>&1; then
        echo "This vttctl has no \`refresh\` command: run \`vttctl restart\` to apply it."
      else
        echo "Applying the upgrade to $VTTHOME ..."
        "$PREFIX/vttctl" --home "$VTTHOME" refresh </dev/null \
          || fail "vttctl is installed, but applying it failed; fix the error above and run \`vttctl refresh\`"
      fi
      ;;
    *) fail "VTTCTL_REFRESH must be auto or skip" ;;
  esac
  exit 0
fi

echo
echo "Next steps:"
echo "  vttctl validate                     # prepare ~/.vttctl and check Docker"
echo "  vttctl download \"<timed URL>\"       # Linux/Node.js build from foundryvtt.com"
echo "  vttctl build && vttctl start"
