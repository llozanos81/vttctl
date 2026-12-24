#!/bin/sh
# Checks that release binaries are self-contained and small: statically
# linked (no NEEDED libraries, no ELF interpreter), with no debug sections
# and no symbol table. Usage: scripts/check-static.sh BINARY...
set -eu

if [ "$#" -eq 0 ]; then
	echo "usage: $0 BINARY..." >&2
	exit 2
fi
command -v readelf >/dev/null || { echo "check-static: readelf not found (binutils)" >&2; exit 1; }

fail=0
for bin in "$@"; do
	if [ ! -f "$bin" ]; then
		echo "$bin: not found" >&2
		fail=1
		continue
	fi
	problems=""
	readelf -d "$bin" 2>/dev/null | grep -q '(NEEDED)' && problems="$problems dynamic-libraries"
	readelf -l "$bin" 2>/dev/null | grep -q 'INTERP' && problems="$problems elf-interpreter"
	sections=$(readelf -S -W "$bin" 2>/dev/null)
	echo "$sections" | grep -Eq '\.(debug_|zdebug_)' && problems="$problems debug-info"
	echo "$sections" | grep -Eq '\.symtab([[:space:]]|$)' && problems="$problems symbol-table"
	size=$(wc -c <"$bin" | tr -d ' ')
	if [ -n "$problems" ]; then
		echo "$bin: FAIL:$problems ($size bytes)" >&2
		fail=1
	else
		echo "$bin: static, stripped, $size bytes"
	fi
done
exit "$fail"
