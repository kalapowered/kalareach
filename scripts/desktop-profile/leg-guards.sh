# shellcheck shell=bash disable=SC2154
# The leg's guards. Sourced after programs.sh by the leg's scripts and by guards-check.sh.
#
# Every refusal is one line that ends in a comment "guard:<tag>". The check replaces such a line by
# a line that does nothing, one at a time, and shows that a named case then fails inside its body.
# A refusal that must not be hidden by a second one stands alone: where a helper decides (the .py
# files), the function here only passes its answer on.
#
# What a guard prints starts with STOP, or says what is missing; a caller that gets a non-zero
# status ends the leg's work and keeps the first failure's status.

# Folder of the scripts; set by the caller before any function here runs.
: "${DP_DIR:?}"

DP_CHROMIUM_REVISION=1243
DP_FIREFOX_REVISION=1543

# Runs one program with a bound of <seconds>. Only the program that bounded.py started is ever
# ended by it.
dp_run() {
    local seconds=$1
    shift
    "$PY" -I "$DP_DIR/bounded.py" "$seconds" -- "$@"
}

# The daemon's command line client, against the run's own runtime and state folders.
dp_kr() {
    dp_run 60 "$ENV" KR_RUNTIME_DIR="$DP_RUNTIME" KR_STATE_DIR="$DP_STATE" "$KR" "$@"
}

# The two variables that would let the product reach the runner's own service manager or replace it
# by a stand-in must be unset.
guard_start_env() {
    [ -z "${KR_ALLOW_ACCOUNT_LAUNCHD:-}" ] || { echo "STOP KR_ALLOW_ACCOUNT_LAUNCHD IS SET"; return 1; }  # guard:allow-launchd-unset
    [ -z "${KR_MANAGER_STAND_IN:-}" ] || { echo "STOP KR_MANAGER_STAND_IN IS SET"; return 1; }  # guard:stand-in-unset
    return 0
}

# A marker beside the programs would make the product refuse the real desktop read and hide the
# desktop. $1 is the folder of the built programs.
guard_no_marker() {
    [ ! -e "$1/kr-manager-stand-in.installation" ] && [ ! -L "$1/kr-manager-stand-in.installation" ] || { echo "STOP MARKED INSTALLATION ON THE RUNNER"; return 1; }  # guard:no-marker
    return 0
}

# The screen-reading program's grants are a start check: with none the leg stops and tries no
# other way to take a picture.
guard_peekaboo() {
    local out rc
    out=$(dp_run 60 "$PEEKABOO" permissions --json --no-remote 2>/dev/null | "$PY" -I "$DP_DIR/peekaboo-gate.py")
    rc=$?
    echo "$out"
    return "$rc"
}

# Every folder named from the second argument on is a real folder that the user $1 (a number) owns
# with mode 0700, as the product requires of its state and runtime folders. The helper decides and
# prints each refusal in the product's own words.
guard_private_dirs() {
    "$PY" -I "$DP_DIR/private-dirs.py" "$@"
}

# The session $1 is listed once, is desktop_bound and holds a desktop session identifier.
guard_receipt() {
    dp_kr list --json 2>/dev/null | "$PY" -I "$DP_DIR/receipt.py" "$1"
}

# The window list for the process $1 shows a window. The raw list is also written to the file $2
# when one is named.
guard_window() {
    local raw
    raw=$(dp_run 60 "$PEEKABOO" window list --pid "$1" --json --no-remote 2>/dev/null)
    [ -z "${2:-}" ] || printf '%s\n' "$raw" >"$2"
    printf '%s\n' "$raw" | "$PY" -I "$DP_DIR/windows.py"
}

# A worker of the session is a child of the daemon $1 (the worker program is $2).
guard_worker_child() {
    local hit
    hit=$("$PS" -axo pid=,ppid=,command= | awk -v d="$1" -v w="$2" '$2 == d && index($0, w) {print $1}')
    [ -n "$hit" ] || { echo "STOP NO WORKER IS A CHILD OF THE DAEMON"; return 1; }  # guard:worker-child
    echo "$hit"
}

# The chain of parents of the process $1 reaches the daemon $2.
guard_chain() {
    local reached
    reached=$("$PS" -axo pid=,ppid= | awk -v p="$1" -v d="$2" '{par[$1] = $2} END {for (i = 0; i < 10 && p + 0 > 1; i++) {if (p + 0 == d + 0) {print "yes"; exit} p = par[p]}}')
    [ "$reached" = yes ] || { echo "STOP THE SHELL'S CHAIN OF PARENTS DOES NOT REACH THE DAEMON"; return 1; }  # guard:chain-reaches-daemon
    return 0
}

# The session shell's own record of itself (file $1): number, parent, group, terminal, start time (five
# words) and command, as one line.
guard_identity() {
    awk 'NR == 1 {ok = (NF >= 10 && $1 ~ /^[0-9]+$/ && $1 > 1 && $2 ~ /^[0-9]+$/ && $3 ~ /^[0-9]+$/ && $3 > 1 && $4 ~ /^ttys[0-9]+$/)} END {exit ok ? 0 : 1}' "$1" 2>/dev/null || { echo "STOP INCOMPLETE IDENTITY RECORD"; return 1; }  # guard:identity-complete
    return 0
}

# Before the session is closed, its shell's process group ($1) holds no process but the shell ($2).
guard_group() {
    local table="" foreign
    case "$1$2" in ''|*[!0-9]*) echo "STOP GROUP NUMBERS ARE NOT NUMBERS"; return 1 ;; esac  # guard:group-numbers
    [ "$1" -gt 1 ] || { echo "STOP GROUP NUMBER IS NOT ABOVE 1"; return 1; }  # guard:group-above-1
    # The table is read before it is filtered: a read that failed, or showed nothing, is unknown.
    table=$("$PS" -axo pid=,pgid=,command=) && [ -n "$table" ] || { echo "STOP THE PROCESS TABLE COULD NOT BE READ"; return 1; }  # guard:group-table-read
    foreign=$(printf '%s\n' "$table" | awk -v g="$1" -v a="$2" '$2 == g && $1 != a')
    [ -z "$foreign" ] || { echo "STOP GROUP HOLDS A FOREIGN PROCESS: $foreign"; return 1; }  # guard:group-foreign
    return 0
}

# The command line of the process $1, as a process table that was READ shows it: printed when the
# process is there, nothing printed when that table does not list it. A table that could not be read,
# or showed nothing, is unknown and the function fails: a failed read of one process looks the same
# as a missing process, so only a whole table that was read can say that a process is gone.
guard_process_args() {
    local table=""
    table=$("$PS" -axo pid=,command=) && [ -n "$table" ] || return 1
    printf '%s\n' "$table" | awk -v p="$1" '$1 == p {sub(/^[ \t]*[0-9]+[ \t]+/, ""); print; exit}'
}

# Waits until the table shows no process $1, for at most $2 seconds. A table that cannot be read does
# not show that the process is gone: the wait goes on.
guard_wait_gone() {
    local waited=0 args
    while [ "$waited" -lt "$2" ]; do
        if args=$(guard_process_args "$1") && [ -z "$args" ]; then return 0; fi
        sleep 1
        waited=$((waited + 1))
    done
}

# Ends the daemon: $1 its process number (the number the leg's own shell kept when it started it),
# $2 its program, $3 the run's folder. The arguments are read before the end is asked for and again
# before it is forced. DP_END_WAIT bounds each wait (default 15 s). The end is confirmed by a table
# that was read after the last signal and does not list the daemon, whatever the signals reported: a
# daemon that is still there, or a table that cannot be read, is a failure, since the end is unknown.
guard_end_daemon() {
    local n=$1 args
    case "$n" in ''|*[!0-9]*) echo "STOP DAEMON NUMBER IS NOT A NUMBER"; return 1 ;; esac  # guard:daemon-number-form
    [ "$n" -gt 1 ] || { echo "STOP DAEMON NUMBER IS NOT ABOVE 1"; return 1; }  # guard:daemon-number
    args=$(guard_process_args "$n") || { echo "STOP THE PROCESS TABLE COULD NOT BE READ before any signal: daemon $n is not known to have ended"; return 1; }  # guard:daemon-read-first
    if [ -z "$args" ]; then echo "daemon $n has ended already"; return 0; fi
    case "$args" in *"$2"*"$3"*) ;; *) echo "daemon $n is not this run's daemon: left alone"; return 0 ;; esac  # guard:daemon-args
    "$KILL" -TERM "$n"
    guard_wait_gone "$n" "${DP_END_WAIT:-15}"
    args=$(guard_process_args "$n") || { echo "STOP THE PROCESS TABLE COULD NOT BE READ after the request to end: daemon $n is not known to have ended"; return 1; }  # guard:daemon-read-after-term
    if [ -z "$args" ]; then echo "daemon $n ended"; return 0; fi
    case "$args" in *"$2"*"$3"*) ;; *) echo "daemon $n is not this run's daemon any more: left alone"; return 0 ;; esac  # guard:daemon-args-again
    echo "daemon $n ignored the request to end: forcing it"
    "$KILL" -KILL "$n"
    guard_wait_gone "$n" "${DP_END_WAIT:-15}"
    args=$(guard_process_args "$n") || { echo "STOP THE PROCESS TABLE COULD NOT BE READ after the forced end: daemon $n is not known to have ended"; return 1; }  # guard:daemon-read-after-kill
    if [ -n "$args" ]; then
        case "$args" in *"$2"*"$3"*) echo "STOP daemon $n did not end after the forced end"; return 1 ;; esac  # guard:daemon-survives
    fi
    echo "daemon $n ended"
    return 0
}

# The revisions of the two browsers that the installed package names ($1 Chromium, $2 Firefox).
guard_revisions() {
    [ "$1" = "$DP_CHROMIUM_REVISION" ] || { echo "STOP CHROMIUM REVISION $1 IS NOT $DP_CHROMIUM_REVISION"; return 1; }  # guard:chromium-revision
    [ "$2" = "$DP_FIREFOX_REVISION" ] || { echo "STOP FIREFOX REVISION $2 IS NOT $DP_FIREFOX_REVISION"; return 1; }  # guard:firefox-revision
    return 0
}

# A picture file ($1) exists and is a PNG.
guard_picture() {
    [ -s "$1" ] || { echo "PICTURE MISSING OR EMPTY: $1"; return 1; }  # guard:picture-exists
    [ "$(head -c 8 "$1" | od -An -tx1 | tr -d ' \n')" = 89504e470d0a1a0a ] || { echo "PICTURE IS NOT A PNG: $1"; return 1; }  # guard:picture-png
    return 0
}
