#!/bin/bash
# shellcheck shell=bash disable=SC1090,SC1091
# The session's shell. It records its own identity, idles until the leg has its receipt, runs the
# browsers script, and then stays alive (waiting on a pipe, not on a child) until the leg has
# finished its reads from outside. Usage: half.sh <run folder>
run=$1
. "$run/half.env"
. "$DP_DIR/programs.sh"
"$PS" -o pid=,ppid=,pgid=,tty=,lstart=,command= -p $$ >"$run/identity.txt"
mkfifo "$run/hold.fifo"
exec 9<>"$run/hold.fifo"
wait_for() { # wait_for <file> <seconds>
    local end=$((SECONDS + $2))
    while [ ! -e "$1" ] && [ "$SECONDS" -lt "$end" ]; do
        read -r -t 1 -u 9 _ || true
    done
    [ -e "$1" ]
}
wait_for "$run/go" 900 || exit 3
"$PLAYWRIGHT_NODE" "$DP_DIR/browsers.cjs" "$run" >"$run/evidence/browsers.log" 2>&1
echo $? >"$run/evidence/browsers.status"
: >"$run/browsers-done"
wait_for "$run/release" 1800
exit 0
