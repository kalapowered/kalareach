#!/usr/bin/env bash
# shellcheck shell=bash disable=SC1090,SC1091,SC2154,SC2329
# The browsers half on a hosted macOS runner: a daemon of the held testing build, one desktop-bound
# session whose shell starts a headed Chromium and a headed Firefox, and reads and pictures taken
# from outside the session. Needs DP_DIR (this folder, derived), DP_RUN (an existing empty folder),
# DP_BIN (the built programs), DP_NODE, DP_PW (the Playwright install), DP_PEEKABOO.
#
# Exit status: 0 when both browsers are complete; 3 the daemon did not start; 4 a STOP or no
# session; 5 a browser is not complete. A failure keeps the FIRST status; a cleanup step that fails
# changes the status only when the run had none.
set -u
DP_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
export DP_DIR
. "$DP_DIR/programs.sh"
. "$DP_DIR/leg-guards.sh"
RUN=${DP_RUN:?}
EVID=$RUN/evidence
DP_RUNTIME=$RUN/r
DP_STATE=$RUN/s
export DP_RUNTIME DP_STATE
RUN_STARTED=""
dpid=""
session_id=""
display=""
shell_pid=""
shell_pgid=""
closed=no
status=0

note() { [ "$status" -ne 0 ] || status=$1; }

# The end of the run, on every exit: the half's shell is let go, the session is closed by the
# command line (only when its shell's group holds nothing foreign), and the daemon is ended.
cleanup() {
    status=$?
    trap '' EXIT
    if [ -n "$RUN_STARTED" ]; then
        : >"$RUN/release"
        if [ -n "$session_id" ]; then
            dp_kr list --json >"$EVID/list-before-close.json" 2>&1
            if grep -q -E '"state" *: *"closed"' "$EVID/list-before-close.json"; then
                echo "SESSION CLOSED BY THE PRODUCT BEFORE THE LEG'S CLOSE (see list-before-close.json)"
                closed=yes
            fi
            if [ "$closed" = no ]; then
                group_out=$(guard_group "$shell_pgid" "$shell_pid"); rc=$?
                echo "$group_out"
                if [ "$rc" -eq 0 ]; then
                    dp_kr close "$display" >"$EVID/close.txt" 2>&1 || note 6
                    echo "session $display closed by the command line"
                else
                    note "$rc"
                fi
            fi
        fi
        if [ -n "$dpid" ]; then
            guard_end_daemon "$dpid" "$DAEMON" "$RUN" || note 6
        fi
        list_run_processes
    fi
    echo "== exit status $status"
    exit "$status"
}
trap cleanup EXIT

stop_with() { echo "$2"; echo "$2" >"$EVID/stop.txt"; return "$1"; }

# What the product said when it did not answer: the first words of the daemon's own log, or, when it
# wrote none, the message of the command line's reply.
product_words() {
    local words
    words=$(head -c 300 "$EVID/controller.log" 2>/dev/null | tr '\n' ' ')
    [ -n "${words// /}" ] || words=$("$PY" -I "$DP_DIR/field.py" message <"$EVID/doctor.json" 2>/dev/null | head -c 300)
    echo "$words"
}

main() {
    guard_start_env || return 4
    guard_no_marker "$DP_BIN" || return 4
    # The product's runtime, state and home folders are the runner's user's alone, with mode 0700 given
    # explicitly: the umask of a runner's shell leaves a new folder open to its group and others.
    mkdir -m 700 "$RUN/r" "$RUN/s" "$RUN/home" "$RUN/home/tmp" || return 3
    mkdir "$RUN/evidence" "$RUN/profiles" "$RUN/page" || return 3
    RUN_STARTED=1
    private=$(guard_private_dirs "$(id -u)" "$RUN/r" "$RUN/s" "$RUN/home" "$RUN/home/tmp") || { stop_with 4 "STOP a folder of the product is not private: $(echo "$private" | tr '\n' ' ')"; return 4; }  # guard:leg-private-dirs
    cp "$DP_DIR/page.html" "$RUN/page/index.html"
    {
        echo "export DP_DIR='$DP_DIR' DP_BIN='$DP_BIN' DP_NODE='${DP_NODE:-}' DP_PW='${DP_PW:-}' DP_CAMOUFOX='${DP_CAMOUFOX:-}'"
        echo "export PLAYWRIGHT_BROWSERS_PATH='${PLAYWRIGHT_BROWSERS_PATH:-}'"
    } >"$RUN/half.env"
    "$GIT" -C "$DP_DIR" rev-parse HEAD >"$EVID/head.txt" 2>&1
    "$SHASUM" -a 256 "$DAEMON" "$WORKER" "$KR" >"$EVID/programs-sha256.txt" 2>&1

    # The daemon: a fresh HOME and TMPDIR and a minimal search path, not disclaimed.
    ( cd "$RUN" && exec "$ENV" HOME="$RUN/home" TMPDIR="$RUN/home/tmp" PATH=/usr/bin:/bin:/usr/sbin:/sbin \
        "$DAEMON" --runtime-dir "$RUN/r" --state-dir "$RUN/s" --secret-store file --worker "$WORKER" ) \
        >"$EVID/controller.log" 2>&1 &
    dpid=$!
    for _ in $(seq 1 "${DP_START_WAIT:-90}"); do
        dp_kr doctor --json >/dev/null 2>&1 && break
        sleep 1
    done
    dp_kr doctor --json >"$EVID/doctor.json" 2>&1 || { stop_with 3 "STOP the daemon did not answer: $(product_words)"; return 3; }
    echo "== the daemon answers (number $dpid)"

    # The session: its shell is the half script.
    printf '#!%s\nexec "%s" "%s" "%s"\n' "$BASH_BIN" "$BASH_BIN" "$DP_DIR/half.sh" "$RUN" >"$RUN/session-shell.sh"
    chmod +x "$RUN/session-shell.sh"
    dp_kr new --shell-mode native_compat --invisible --desktop --cwd "$RUN" --shell "$RUN/session-shell.sh" --json \
        >"$EVID/create-session.json" 2>"$EVID/create-session.err"
    created=$?
    session_id=$("$PY" -I "$DP_DIR/field.py" session_id <"$EVID/create-session.json" 2>/dev/null)
    display=$("$PY" -I "$DP_DIR/field.py" display_number <"$EVID/create-session.json" 2>/dev/null)
    if [ "$created" -ne 0 ] || [ -z "$session_id" ] || [ -z "$display" ]; then
        session_id=""
        stop_with 4 "STOP session not created (the browsers half is a LIMIT): $(head -c 300 "$EVID/create-session.err" | tr '\n' ' ')"
        return 4
    fi
    receipt=$(guard_receipt "$session_id"); rc=$?
    echo "$receipt" | tee "$EVID/receipt.txt"
    [ "$rc" -eq 0 ] || { stop_with 4 "STOP session not created (the browsers half is a LIMIT): $receipt"; return 4; }

    # The session shell's identity, its parents up to the daemon, and the worker.
    for _ in $(seq 1 60); do [ -s "$RUN/identity.txt" ] && break; sleep 1; done
    guard_identity "$RUN/identity.txt" || return 4
    shell_pid=$(awk 'NR == 1 {print $1}' "$RUN/identity.txt")
    shell_pgid=$(awk 'NR == 1 {print $3}' "$RUN/identity.txt")
    guard_chain "$shell_pid" "$dpid" || return 4
    worker_child_evidence || return 4
    "$PS" -axo pid=,ppid=,pgid=,tty=,command= >"$EVID/process-table-at-receipt.txt" 2>&1
    dp_run 60 "$LSOF" -p "$shell_pid" >"$EVID/shell-open-files.txt" 2>&1
    echo "== receipt: session $session_id, shell $shell_pid (group $shell_pgid), chain reaches daemon $dpid"
    : >"$RUN/go"

    verdicts=0
    for name in chromium firefox; do
        capture "$name" || verdicts=5
    done
    wait_file "$RUN/browsers-done" 180 || echo "the browsers script did not finish"
    report_remaining_browsers
    [ ! -f "$RUN/camoufox.txt" ] || cp "$RUN/camoufox.txt" "$EVID/camoufox.txt"
    cp "$RUN"/ready-* "$RUN"/closed-* "$EVID"/ 2>/dev/null
    report
    return "$verdicts"
}

# A worker of the session is a child of the daemon: its number, or the refusal, goes to the evidence.
worker_child_evidence() {
    guard_worker_child "$dpid" "$WORKER" >"$EVID/worker-child.txt"
}

wait_file() { # wait_file <file> <seconds>
    local i=0
    while [ ! -e "$1" ] && [ "$i" -lt "$2" ]; do sleep 1; i=$((i + 1)); done
    [ -e "$1" ]
}

# Waits for the page of the browser called $1 to load: true at its ready mark; false at the script's
# mark for that browser, at the end of the script (it writes no mark after that) or after $2 seconds.
wait_page() {
    local end=$((SECONDS + $2))
    while [ "$SECONDS" -lt "$end" ]; do
        [ ! -e "$RUN/ready-$1" ] || return 0
        [ ! -e "$RUN/failed-$1" ] || return 1  # guard:page-failed-mark
        [ ! -e "$RUN/browsers-done" ] || return 1  # guard:script-ended
        sleep 1
    done
    [ -e "$RUN/ready-$1" ]
}

# The browsers script's words when it ended: its exit status and the first line of its log that names
# an error (the first line, when none does).
script_words() {
    local first
    first=$(grep -m 1 'Error' "$EVID/browsers.log" 2>/dev/null | head -c 300)
    [ -n "$first" ] || first=$(head -n 1 "$EVID/browsers.log" 2>/dev/null | head -c 300)
    echo "the browsers script ended with status $(cat "$EVID/browsers.status" 2>/dev/null): $first"
}

# Why the page of the browser called $1 did not load, in the script's own words: its mark for the
# browser or for itself, or, when it has ended, its status and error line.
page_words() {
    local words
    words=$(head -c 300 "$RUN/failed-$1" 2>/dev/null | tr '\n' ' ')
    [ -z "${words// /}" ] || { echo "$words"; return 0; }
    words=$(head -c 300 "$RUN/failed-script" 2>/dev/null | tr '\n' ' ')
    [ -z "${words// /}" ] || { echo "$words"; return 0; }
    [ ! -e "$RUN/browsers-done" ] || { script_words; return 0; }  # guard:script-words
    echo "no page within ${DP_PAGE_WAIT:-600} seconds"
}

# The processes whose command line names $1: pid, parent, group and command, one per line.
# The table is read once. A line of awk is dropped from it: the leg's own readers name the folders
# in their arguments, and no browser or worker is an awk.
naming_processes() {
    local table
    table=$("$PS" -axo pid=,ppid=,pgid=,command=)
    table=$(printf '%s\n' "$table" | awk '$4 !~ /(^|\/)awk$/')  # guard:own-awk
    printf '%s\n' "$table" | awk -v p="$1" 'index($0, p)'
}

# Reads the table until nothing names the run folder, or $1 seconds have passed. A worker ends once
# its shell has ended (15 seconds at most) and every attachment has the closure (5 more), so the
# bound is longer than the sum; the leg only reads.
wait_quiet() {
    local end=$((SECONDS + $1))
    while [ "$SECONDS" -lt "$end" ] && [ -n "$(naming_processes "$RUN")" ]; do sleep 1; done  # guard:wait-for-workers
}

# After the daemon has ended: the processes that still name the run folder, read and not ended.
list_run_processes() {
    wait_quiet "${DP_QUIET_WAIT:-30}"
    naming_processes "$RUN" >"$EVID/processes-naming-the-run.txt" 2>&1
    echo "== processes that still name the run folder (read, not ended):"
    cat "$EVID/processes-naming-the-run.txt"
}

# After both browsers were closed: the processes that still name the profile folders.
report_remaining_browsers() {
    echo "== processes that name the profile folders after both browsers were closed:"
    naming_processes "$RUN/profiles" | tee "$EVID/after-close-processes.txt"
    [ -s "$EVID/after-close-processes.txt" ] && echo "BROWSER PROCESSES REMAIN (listed above; Playwright owns their end, the leg leaves them)"
}

# The main process of the browser called $1: its arguments name the profile folder, and it is not a
# helper (a Chromium helper has --type= or is the crash handler, a Firefox one -contentproc).
browser_main_pid() {
    naming_processes "$RUN/profiles/$1" | awk '!index($0, "--type=") && !index($0, "-contentproc") && !index($0, "crashpad") {print $1; exit}'
}

# Reads and pictures for one browser, from outside the session. Writes its verdict to the evidence.
capture() {
    local name=$1 pid why="" verdict loaded=no
    if ! wait_page "$name" "${DP_PAGE_WAIT:-600}"; then
        why="the page did not load: $(page_words "$name")"
    else
        loaded=yes
        pid=$(browser_main_pid "$name")
        naming_processes "$RUN/profiles/$name" >"$EVID/$name-processes.txt"
        if [ -z "$pid" ]; then why="no process of the browser was found by its profile folder"; fi
        if [ -n "$pid" ]; then
            guard_chain "$pid" "$dpid" >"$EVID/$name-chain.txt" 2>&1 || why="$why; the browser's parents do not reach the daemon"
            guard_window "$pid" "$EVID/$name-window-list.json" >"$EVID/$name-window.txt" 2>&1 || why="$why; $(cat "$EVID/$name-window.txt")"
            dp_run 90 "$PEEKABOO" see --pid "$pid" --mode window --no-elements --path "$EVID/$name-window.png" --json --no-remote >"$EVID/$name-see.json" 2>&1
            guard_picture "$EVID/$name-window.png" >"$EVID/$name-picture.txt" 2>&1 || why="$why; $(cat "$EVID/$name-picture.txt")"
        fi
        dp_run 30 "$SCREENCAPTURE" -x "$EVID/$name-screen.png" >/dev/null 2>&1
        guard_picture "$EVID/$name-screen.png" >/dev/null 2>&1 || why="$why; the whole-screen picture is missing"
        if [ "$name" = chromium ] && [ -s "$RUN/ready-chromium" ]; then
            exe=$("$PY" -I "$DP_DIR/field.py" executable <"$RUN/ready-chromium" 2>/dev/null)
            dp_run 30 "$PLUTIL" -p "${exe%/MacOS/*}/Info.plist" >"$EVID/chromium-info-plist.txt" 2>&1
        fi
    fi
    : >"$RUN/shot-$name"
    # A browser that never started has nothing to close.
    [ "$loaded" = no ] || wait_file "$RUN/closed-$name" 120 || why="$why; the browser did not close"
    if [ -z "$why" ]; then verdict="COMPLETE yes"; else verdict="COMPLETE no ($why)"; fi
    echo "$name: $verdict" | tee "$EVID/$name-verdict.txt"
    [ -z "$why" ]
}

report() {
    {
        echo "browsers half, row evidence"
        cat "$EVID/chromium-verdict.txt" "$EVID/firefox-verdict.txt" 2>/dev/null
        echo "camoufox: $(cat "$EVID/camoufox.txt" 2>/dev/null)"
        echo "not covered by this leg: the simulator half, the Parallels guest, the shipped launchd path"
    } | tee "$EVID/report.txt"
}

# Sourced by the check for its functions, the file runs nothing.
if [ "${BASH_SOURCE[0]}" = "$0" ]; then
    main
    exit $?
fi
