#!/usr/bin/env sh
# vttctl is now a single Go binary. This shim keeps old scripts and habits
# (./vttctl.sh <command>) working by forwarding to the installed binary.
set -eu

if command -v vttctl >/dev/null 2>&1; then
	exec vttctl "$@"
fi

cat >&2 <<'EOF'
vttctl.sh has been replaced by the vttctl binary, which is not installed.

Install it:
  curl -fsSL https://raw.githubusercontent.com/llozanos81/vttctl/main/install.sh | sh

Then move this checkout's data (.env, downloads, extracted releases and
backups) into ~/.vttctl:
  vttctl migrate --from "$(pwd)"

See README.md for details.
EOF
exit 1
