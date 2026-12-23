#!/bin/sh
# Fail if the Rust port depends on C: -sys crates (bindings to C
# libraries), crates that compile or bind C (cc, cmake, bindgen, pkg-config,
# libc, openssl, ring, aws-lc), or unsafe code in vttctl itself (forbidden
# in Cargo.toml [lints], checked here as well).
set -eu
cd "$(dirname "$0")/.."
deps=$(cargo tree -e normal,build --prefix none --no-dedupe --locked | awk '{print $1}' | sort -u)
bad=$(printf '%s\n' "$deps" | grep -E -- '-sys$|^(cc|cmake|bindgen|pkg-config|libc|openssl|ring|aws-lc-rs|libz-rs|nix)$' || true)
if [ -n "$bad" ]; then
	echo "C dependencies are not allowed in the Rust port:" >&2
	printf '  %s\n' $bad >&2
	echo "see: cargo tree -i <crate>" >&2
	exit 1
fi
if grep -rn --include='*.rs' -E '\bunsafe\b|extern +"C"|#\[link' src | grep -vE '^[^:]+:[0-9]+:[[:space:]]*//'; then
	echo "unsafe code and FFI are not allowed in the Rust port" >&2
	exit 1
fi
echo "pure Rust: $(printf '%s\n' "$deps" | wc -l) crates, no C, no unsafe"
