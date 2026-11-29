#!/usr/bin/env bash
# shellcheck shell=bash disable=SC1090,SC1091,SC2154,SC2329
# The browsers half on a hosted macOS runner: a daemon of the held testing build, one desktop-bound
# session whose shell starts a headed Chromium and a headed Firefox, and reads and pictures taken
# from outside the session. Needs DP_DIR (this folder, derived), DP_RUN (an existing empty folder),
# DP_BIN (the built programs), DP_NODE, DP_PW (the Playwright install), DP_PEEKABOO.
#
# Exit status: 0 when both browsers are complete; 1 the group guard refused or could not read at the
# end, so the session was neither closed nor released; 3 the daemon did not start; 4 a STOP or no
# session; 5 a browser is not complete; 6 a cleanup step failed or a read was unknown. A failure keeps
# the FIRST status: the one main returned, else one that main noted (an unreadable table at the end of
# the browsers' step), else one that a cleanup step set.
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

# The state of the recorded session in the list file $1 (which holds closed sessions when it was asked
# for them), or "unknown" when the file does not show that session exactly once.
session_state() {
    "$PY" -I "$DP_DIR/session-state.py" "$session_id" <"$1" 2>/dev/null || echo unknown
}

# The end of the run, on every exit. The session is closed by the command line, only when the product
# has not begun its own closure and its shell's group holds nothing foreign; the shell is let go only
# AFTER that close was answered (its exit would start the product's own closure first), and not at all
# when the group read refuses or fails (the product would then stop the group and what is in it). A
# held shell lasts as long as the job: only its own bound (900 s before `go`, 1800 s after the script)
# would end it and start the product's closure, and the hosted job ends before that.
# The daemon is ended, the table is listed, and the report is written last. A status that main
# returned is the first failure and is kept; a status that main only noted is kept when it returned 0.
cleanup() {
    main_status=$?; [ "$main_status" -eq 0 ] || status=$main_status  # guard:status-kept
    trap '' EXIT
    if [ -n "$RUN_STARTED" ]; then
        released=yes
        if [ -n "$session_id" ]; then
            dp_kr list --json --include-closed >"$EVID/list-before-close.json" 2>&1  # guard:list-includes-closed
            before=$(session_state "$EVID/list-before-close.json")
            echo "session $display: state before the close: $before"
            case "$before" in
                closing|closed)
                    echo "SESSION WAS ALREADY $before WHEN THE LEG READ IT: the product's own closure came first (see list-before-close.json)"
                    closed=yes ;;
            esac
            if [ "$closed" = no ]; then
                group_out=$(guard_group "$shell_pgid" "$shell_pid"); rc=$?
                echo "$group_out"
                if [ "$rc" -eq 0 ]; then
                    dp_kr close "$display" >"$EVID/close.txt" 2>&1; crc=$?
                    if [ "$crc" -eq 0 ]; then
                        echo "session $display: the close command answered: $(head -n 1 "$EVID/close.txt")"
                    else
                        echo "SESSION $display: THE CLOSE COMMAND FAILED (status $crc): $(head -n 1 "$EVID/close.txt")"
                        note 6
                    fi
                    dp_kr list --json --include-closed >"$EVID/list-after-close.json" 2>&1
                    echo "session $display: state after the close: $(session_state "$EVID/list-after-close.json")"
                else
                    note "$rc"
                    released=no  # guard:hold-on-refusal
                    echo "THE SHELL IS HELD, NOT RELEASED: it is left for the job's end, and the leg asks for nothing more of the session"
                fi
            fi
        fi
        [ "$released" = no ] || : >"$RUN/release"  # guard:release-after-close
        if [ -n "$dpid" ]; then
            guard_end_daemon "$dpid" "$DAEMON" "$RUN" || note 6
        fi
        list_run_processes
        report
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
    return "$verdicts"
}

# A worker of the session is a child of the daemon: its number, or the refusal, goes to the evidence.
worker_child_evidence() {
    local out rc
    out=$(guard_worker_child "$dpid" "$WORKER"); rc=$?
    printf '%s\n' "$out" | tee "$EVID/worker-child.txt"
    return "$rc"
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

# The process table: pid, parent, group and command, one per line. A line of awk is dropped: the
# leg's own readers name the folders in their arguments, and no browser or worker is an awk. A read
# that failed prints the words below and fails: the table is then unknown, never empty.
process_table() {
    local table=""
    table=$("$PS" -axo pid=,ppid=,pgid=,command=) || { echo "THE PROCESS TABLE COULD NOT BE READ"; return 1; }  # guard:table-read
    table=$(printf '%s\n' "$table" | awk '$4 !~ /(^|\/)awk$/')  # guard:own-awk
    printf '%s\n' "$table"
}

# The processes whose command line names $1, one per line; fails (with the words of process_table)
# when the table could not be read.
naming_processes() {
    local table
    table=$(process_table) || { echo "$table"; return 1; }
    printf '%s\n' "$table" | awk -v p="$1" 'index($0, p)'
}

# The members of the process group $1, one per line; fails when the table could not be read.
group_members() {
    local table
    table=$(process_table) || { echo "$table"; return 1; }
    printf '%s\n' "$table" | awk -v g="$1" '$3 == g'
}

# True when the table was read and nothing names the run folder.
quiet_now() {
    local out
    out=$(naming_processes "$RUN") && [ -z "$out" ]
}

# Reads the table until it is quiet, or $1 seconds have passed, and sets quiet_took and quiet_why
# (quiet: a read showed nothing; bound: none did before the bound). This is an
# observation window, not a promise about the product: after a close is accepted a worker waits for
# the closure's confirmations (5 s), the shell's grace (5 s) and drain (2 s), its servers (10 s), the
# closure notices (5 s) and its diagnostics (2 s), about 29 s together, and then for its output to be
# ingested, which has no bound. A worker that still stands at the end is an observed process, not
# proof of a leak. A table that cannot be read is not quiet. The leg only reads.
wait_quiet() {
    local start=$SECONDS end=$((SECONDS + $1))
    quiet_why=bound
    while [ "$SECONDS" -lt "$end" ]; do
        if quiet_now; then quiet_why=quiet; break; fi  # guard:wait-for-workers
        sleep 1
    done
    quiet_took=$((SECONDS - start))
}

# After the daemon's end was asked for: the processes that still name the run folder, read and not
# ended, with how long the poll waited and why it stopped (the reason of the poll, not of the final
# read). A final read that fails is unknown evidence.
list_run_processes() {
    local listed rc
    wait_quiet "${DP_QUIET_WAIT:-60}"
    listed=$(naming_processes "$RUN"); rc=$?
    if [ "$rc" -ne 0 ]; then
        echo "== waited $quiet_took s: $listed"
        echo "UNKNOWN: $listed" >"$EVID/processes-naming-the-run.txt"
        echo "== processes that still name the run folder: UNKNOWN (no claim about what remains)"
        note 6
    elif [ -z "$listed" ]; then
        echo "== waited $quiet_took s: nothing names the run folder"
        : >"$EVID/processes-naming-the-run.txt"
        echo "== processes that still name the run folder (read, not ended): none"
    else
        if [ "$quiet_why" = quiet ]; then
            echo "== waited $quiet_took s: the poll stopped on a read that showed nothing, and the final read shows a process"
        else
            echo "== waited $quiet_took s: the bound of ${DP_QUIET_WAIT:-60} s passed"
        fi
        printf '%s\n' "$listed" >"$EVID/processes-naming-the-run.txt"
        echo "== processes that still name the run folder (read, not ended):"
        cat "$EVID/processes-naming-the-run.txt"
    fi
}

# When the browsers' step has ended: the processes that still name the profile folders, and the members
# of each browser's own process group (a helper whose arguments name no folder is found that way). A
# read that fails is unknown, and a browser in the session shell's group has no group of its own.
report_remaining_browsers() {
    local listed members name group remain=no
    echo "== processes that name the profile folders when the browsers' step ended (each verdict says whether its browser closed):"
    if listed=$(naming_processes "$RUN/profiles"); then
        [ -z "$listed" ] || remain=yes
    else
        listed="UNKNOWN: $listed"
        note 6
    fi
    : >"$EVID/after-close-processes.txt"
    [ -z "$listed" ] || printf '%s\n' "$listed" | tee "$EVID/after-close-processes.txt"
    echo "== members of the browsers' own process groups when the browsers' step ended:"
    : >"$EVID/after-close-groups.txt"
    for name in chromium firefox; do
        group=$(cat "$EVID/$name-group.txt" 2>/dev/null)
        case "$group" in ''|*[!0-9]*) continue ;; esac
        [ "$group" -gt 1 ] || continue
        if [ "$group" = "$shell_pgid" ]; then echo "the $name browser shares the session shell's group: its group is not listed"; continue; fi  # guard:own-group
        if members=$(group_members "$group"); then
            [ -z "$members" ] || { printf '%s\n' "$members" | tee -a "$EVID/after-close-groups.txt"; remain=yes; }
        else
            echo "UNKNOWN: $members" | tee -a "$EVID/after-close-groups.txt"
            note 6
        fi
    done
    [ "$remain" = no ] || echo "BROWSER PROCESSES REMAIN (listed above; Playwright owns their end, the leg leaves them)"
}

# The line of the main process of the browser called $1 (pid, parent, group, command): its arguments
# name the profile folder, and it is not a helper (a Chromium helper has --type= or is the crash
# handler, a Firefox one -contentproc).
browser_main_line() {
    local table
    table=$(naming_processes "$RUN/profiles/$1") || return 1
    printf '%s\n' "$table" | awk '!index($0, "--type=") && !index($0, "-contentproc") && !index($0, "crashpad") {print; exit}'
}

# Reads and pictures for one browser, from outside the session. Writes its verdict to the evidence.
capture() {
    local name=$1 pid line why="" verdict loaded=no
    if ! wait_page "$name" "${DP_PAGE_WAIT:-600}"; then
        why="the page did not load: $(page_words "$name")"
    else
        loaded=yes
        line=$(browser_main_line "$name")
        pid=$(printf '%s\n' "$line" | awk '{print $1}')
        printf '%s\n' "$line" | awk '{print $3}' >"$EVID/$name-group.txt"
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

# One list of the report: "not read" when its file was never written (an early stop), "none" when it
# was written and is empty, else its lines.
report_list() {
    if [ ! -e "$1" ]; then echo "not read"; elif [ -s "$1" ]; then cat "$1"; else echo "none"; fi
}

# The row's evidence, written by the end of the run after the last listing: the verdicts, what remained
# when the browsers' step ended, and what named the run folder at the last listing (taken after the
# cleanup's close and daemon steps, whether or not the daemon ended).
report() {
    {
        echo "browsers half, row evidence"
        [ ! -s "$EVID/stop.txt" ] || echo "stopped: $(head -c 300 "$EVID/stop.txt")"
        cat "$EVID/chromium-verdict.txt" "$EVID/firefox-verdict.txt" 2>/dev/null
        echo "camoufox: $(cat "$EVID/camoufox.txt" 2>/dev/null)"
        echo "processes that named the profile folders when the browsers' step ended:"
        report_list "$EVID/after-close-processes.txt"
        echo "members of the browsers' own process groups when the browsers' step ended:"
        report_list "$EVID/after-close-groups.txt"
        echo "processes that named the run folder at the last listing:"
        report_list "$EVID/processes-naming-the-run.txt"
        echo "not covered by this leg: the simulator half, the Parallels guest, the shipped launchd path"
    } | tee "$EVID/report.txt"
}

# Sourced by the check for its functions, the file runs nothing.
if [ "${BASH_SOURCE[0]}" = "$0" ]; then
    main
    exit $?
fi
