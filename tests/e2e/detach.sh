#!/bin/sh
# Run an e2e make target detached from the terminal or agent session that
# started it, so closing that session does not kill the suite halfway
# (which would leave a Docker-in-Docker daemon behind until the next run
# reaps it).
#
#   sh tests/e2e/detach.sh start [target]   start `make <target>` (default e2e)
#   sh tests/e2e/detach.sh status           state, results so far, end of the log
#   sh tests/e2e/detach.sh wait [duration]  wait at most duration (default 10m,
#                                     units s/m/h); exit 0 on success, 1 on
#                                     failure, 2 while it still runs
#
# Runs live in $E2E_RUNS (default /var/tmp/vttctl-runs): <id>.log,
# <id>.pid, <id>.exit (the exit code, written when make ends), current
# (the id of the last run). The environment, e.g. E2E_RUN or
# VTTCTL_E2E_PLAYWRIGHT, is passed to make.
set -eu

runs=${E2E_RUNS:-/var/tmp/vttctl-runs}
mkdir -p "$runs"

# last sets id and pid of the last run.
last() {
	[ -f "$runs/current" ] || return 1
	read -r id <"$runs/current"
	pid=$(cat "$runs/$id.pid" 2>/dev/null || echo 0)
}

running() {
	last || return 1
	[ ! -f "$runs/$id.exit" ] && [ "$pid" != 0 ] && kill -0 "$pid" 2>/dev/null
}

seconds() {
	case $1 in
	*h) echo $((${1%h} * 3600)) ;;
	*m) echo $((${1%m} * 60)) ;;
	*s) echo "${1%s}" ;;
	*) echo "$1" ;;
	esac
}

status() {
	if ! last; then
		echo "no e2e run yet in $runs"
		return 1
	fi
	log=$runs/$id.log
	if [ -f "$runs/$id.exit" ]; then
		code=$(cat "$runs/$id.exit")
		if [ "$code" = 0 ]; then state="passed"; else state="failed (exit $code)"; fi
	elif [ "$pid" != 0 ] && kill -0 "$pid" 2>/dev/null; then
		state="running (pid $pid)"
	else
		state="stopped without a result (killed?); the next run removes its leftovers"
	fi
	echo "e2e run $id: $state"
	echo "log: $log"
	grep -E -- '^(=== RUN|--- (PASS|FAIL|SKIP)|    --- FAIL|FAIL|ok)' "$log" 2>/dev/null |
		grep -vE '^=== RUN .*/.*/' | tail -n 25 || true
	echo "--- end of the log"
	tail -n 15 "$log" 2>/dev/null || true
}

case ${1:-status} in
start)
	if running; then
		echo "an e2e run is already going: $id (pid $pid); see make e2e-status" >&2
		exit 1
	fi
	target=${2:-e2e}
	id=$(date +%Y%m%d-%H%M%S)-$$
	log=$runs/$id.log
	# setsid: a new session, so the hangup or kill of the caller's session
	# does not reach make; stdin from /dev/null so nothing waits for a TTY.
	echo "$id" >"$runs/current"
	setsid sh -c 'echo $$ >"$1.pid"; make "$2" >"$1.log" 2>&1; echo $? >"$1.exit"' e2e-run "$runs/$id" "$target" \
		</dev/null >/dev/null 2>&1 &
	n=0
	while [ ! -s "$runs/$id.pid" ] && [ "$n" -lt 50 ]; do
		sleep 0.1
		n=$((n + 1))
	done
	echo "started make $target as e2e run $id (pid $(cat "$runs/$id.pid" 2>/dev/null))"
	echo "log: $log"
	echo "follow with: make e2e-status, or make e2e-wait E2E_WAIT=30m"
	;;
status)
	status
	;;
wait)
	limit=$(seconds "${2:-10m}")
	waited=0
	while running && [ "$waited" -lt "$limit" ]; do
		sleep 5
		waited=$((waited + 5))
	done
	status
	last
	if [ -f "$runs/$id.exit" ]; then
		[ "$(cat "$runs/$id.exit")" = 0 ] && exit 0
		exit 1
	fi
	if [ "$pid" != 0 ] && kill -0 "$pid" 2>/dev/null; then exit 2; fi
	exit 1
	;;
*)
	echo "usage: sh tests/e2e/detach.sh start [target] | status | wait [duration]" >&2
	exit 2
	;;
esac
