#!/bin/sh
# The Rust port uses C only when strictly necessary (ADR 0002). Fail if a
# dependency binds or builds C (-sys crates, cc, cmake, bindgen,
# pkg-config, libc, openssl, ring, aws-lc, ...) unless it is listed in
# scripts/c-allowlist.txt with the reason it is needed, and fail on unsafe
# code or FFI in vttctl itself.
set -eu
cd "$(dirname "$0")/.."
allow=$(grep -vE '^[[:space:]]*(#|$)' scripts/c-allowlist.txt | awk '{print $1}' || true)
tree=$(cargo tree -e normal,build --prefix none --no-dedupe --locked) || {
	echo "cargo tree failed: is the Rust toolchain installed?" >&2
	exit 1
}
deps=$(printf '%s\n' "$tree" | awk '{print $1}' | sort -u)
c=$(printf '%s\n' "$deps" | grep -E -- '-sys$|^(cc|cmake|bindgen|pkg-config|libc|openssl|ring|aws-lc-rs|libz-rs|nix)$' || true)
bad=""
for d in $c; do
	printf '%s\n' "$allow" | grep -qx -- "$d" || bad="$bad $d"
done
if [ -n "$bad" ]; then
	echo "C dependencies not in scripts/c-allowlist.txt:" >&2
	printf '  %s\n' $bad >&2
	echo "use a pure-Rust crate, or add it there with the reason C is strictly necessary (cargo tree -i <crate>)" >&2
	exit 1
fi
# The unsafe keyword (blocks, fns, impls, traits, extern blocks), not the
# word in messages; Cargo.toml forbids unsafe_code anyway.
if grep -rn --include='*.rs' -E '\bunsafe[[:space:]]*(\{|fn\b|impl\b|trait\b|extern\b)|extern +"C"|#\[link' src build.rs tests | grep -vE '^[^:]+:[0-9]+:[[:space:]]*//'; then
	echo "unsafe code and FFI are not allowed in vttctl's own code" >&2
	exit 1
fi
n=$(printf '%s\n' "$c" | grep -c . || true)
echo "dependencies: $(printf '%s\n' "$deps" | wc -l) crates, $n flagged and allow-listed with a reason; no unsafe in vttctl"
