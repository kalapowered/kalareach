#!/usr/bin/env bash
# shellcheck disable=SC2154,SC1090,SC1091,SC2329,SC2034,SC2016,SC2018,SC2019,SC2086,SC2030,SC2031
# The dry check of the desktop profile leg: nothing here reaches a real tool of the leg.
#
#   guards-check.sh scan    the scan of the folder's scripts
#   guards-check.sh cases   the scan, then every case against recording stubs
#   guards-check.sh rows    every guard line removed in turn from a copy of the folder; a row is
#                           killed when a failed assertion inside its named case says so
#   guards-check.sh all     the three (the default)
# The scan runs first in every mode; a refusal ends the check before anything is sourced or run.
#
# Trust boundary. This file, scan.py, mutate.py and the real Python interpreter are outside any
# mutation. Every program the leg acts on (DP_TARGETS in programs.sh, the signal program included)
# is a recording stub in a folder of the case's own, and a case refuses to start unless every one of
# them resolves, by realpath, inside that folder. A stub appends its name and arguments to the
# case's call log and answers from a file the case wrote. The check sends no signal itself: a
# fixture process ends when a file the case writes appears, or at its own limit.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
mode=${1:-all}
case "$mode" in
    scan|cases|rows|all) ;;
    *) echo "usage: guards-check.sh [scan|cases|rows|all]"; echo "== check exit status 2"; exit 2 ;;
esac
# The scan comes first and alone. Nothing of the folder is sourced or run unless the scan accepts the
# whole folder: a refusal ends the check here, before any case, baseline or row. The interpreter is
# named in this file because programs.sh, which names it for the folder, is one of the files scanned.
echo "== scan of the folder"
if /usr/bin/python3 -I "$HERE/scan.py" "$HERE"; then
    echo "scan: clean"
else
    echo "scan: REFUSED: nothing of the folder was sourced, and no case or row was run"
    echo "== check exit status 1"
    exit 1
fi
[ "$mode" != scan ] || { echo "== check exit status 0"; exit 0; }
. "$HERE/programs.sh"
unset KR_ALLOW_ACCOUNT_LAUNCHD KR_MANAGER_STAND_IN DP_STUBS
REAL_PS=/bin/ps
REAL_NODE=$(command -v node || true)
WORK=$(mktemp -d "${TMPDIR:-/tmp}/dp-check.XXXXXX") || exit 2
echo "== work folder $WORK"

# ---- the stubs and the case frame ----------------------------------------------------------

make_stubs() {
    local folder=$1 name lower
    mkdir -p "$folder"
    for name in $DP_TARGETS; do
        lower=$(echo "$name" | tr 'A-Z' 'a-z')
        cat >"$folder/$lower" <<STUB
#!/bin/sh
printf '%s' '$lower' >>"\$DP_STUB_LOG"
for a in "\$@"; do printf ' %s' "\$a" >>"\$DP_STUB_LOG"; done
printf '\n' >>"\$DP_STUB_LOG"
[ -f "\$DP_STUB_DIR/answer-$lower" ] && cat "\$DP_STUB_DIR/answer-$lower"
if [ '$lower' = kill ] && [ -f "\$DP_STUB_DIR/kill-ends-ps" ]; then printf '1 /sbin/launchd\\n' >"\$DP_STUB_DIR/answer-ps"; fi
if [ '$lower' = kill ] && [ -f "\$DP_STUB_DIR/kill-changes-ps" ]; then cat "\$DP_STUB_DIR/kill-changes-ps" >"\$DP_STUB_DIR/answer-ps"; fi
if [ '$lower' = kill ] && [ -f "\$DP_STUB_DIR/kill-breaks-ps" ] && [ "\$(grep -c '^kill ' "\$DP_STUB_LOG")" -ge "\$(cat "\$DP_STUB_DIR/kill-breaks-ps")" ]; then : >"\$DP_STUB_DIR/answer-ps"; printf '1\n' >"\$DP_STUB_DIR/status-ps"; fi
[ -f "\$DP_STUB_DIR/status-$lower" ] && exit "\$(cat "\$DP_STUB_DIR/status-$lower")"
exit 0
STUB
        chmod +x "$folder/$lower"
    done
}

realpath_of() { "$PY" -I -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$1"; }

# Every variable of DP_TARGETS resolves, by realpath, to an executable inside the stub folder.
bind_ok() {
    local name real stubs
    stubs=$(realpath_of "$DP_STUBS")
    for name in $DP_TARGETS; do
        real=$(realpath_of "${!name}")
        case "$real" in
            "$stubs"/*) [ -x "$real" ] || { echo "SETUP FAILED $CASE: $name is not executable"; return 1; } ;;
            *) echo "SETUP FAILED $CASE: $name resolves outside the stub folder: $real"; return 1 ;;
        esac
    done
}

# Starts a case: its own folder, fresh stubs and call log, the library under test.
begin() {
    C=$WORK/$ROW/$CASE
    mkdir -p "$C"
    DP_STUBS=$C/stubs
    make_stubs "$DP_STUBS"
    DP_STUB_DIR=$DP_STUBS
    DP_STUB_LOG=$C/calls.log
    : >"$DP_STUB_LOG"
    DP_RUNTIME=$C/r
    DP_STATE=$C/s
    export DP_STUBS DP_STUB_DIR DP_STUB_LOG DP_RUNTIME DP_STATE
    . "$DP_DIR/programs.sh"
    bind_ok || return 1
    . "$DP_DIR/leg-guards.sh" || { echo "SETUP FAILED $CASE: the library does not load"; return 1; }
}

check() { local d=$1; shift; if "$@"; then echo "ok $CASE: $d"; else echo "ASSERT FAILED $CASE: $d"; fi; }
has() { case "$2" in *"$1"*) return 0 ;; esac; return 1; }
lacks() { case "$2" in *"$1"*) return 1 ;; esac; return 0; }
is_empty_file() { [ ! -s "$1" ]; }
answer() { printf '%s\n' "$2" >"$DP_STUB_DIR/answer-$1"; }
calls() { cat "$DP_STUB_LOG"; }

# ---- cases ----------------------------------------------------------------------------------

c_start_env_allow() {
    begin || return
    out=$(KR_ALLOW_ACCOUNT_LAUNCHD=1 guard_start_env); rc=$?
    check "refused when the account's own service manager is allowed" test "$rc" = 1
    check "names the variable" has "STOP KR_ALLOW_ACCOUNT_LAUNCHD IS SET" "$out"
    out=$(guard_start_env); rc=$?
    check "accepted when both variables are unset" test "$rc" = 0
}

c_start_env_stand_in() {
    begin || return
    out=$(KR_MANAGER_STAND_IN=/x/stand-in guard_start_env); rc=$?
    check "refused when a stand-in is named" test "$rc" = 1
    check "names the variable" has "STOP KR_MANAGER_STAND_IN IS SET" "$out"
}

c_no_marker() {
    begin || return
    mkdir -p "$C/plain" "$C/marked" "$C/linked"
    : >"$C/marked/kr-manager-stand-in.installation"
    ln -s "$C/nowhere" "$C/linked/kr-manager-stand-in.installation"
    out=$(guard_no_marker "$C/plain"); rc=$?
    check "a folder without a marker is accepted" test "$rc" = 0
    out=$(guard_no_marker "$C/marked"); rc=$?
    check "a folder with a marker is refused" test "$rc" = 1
    check "names the marked installation" has "STOP MARKED INSTALLATION ON THE RUNNER" "$out"
    out=$(guard_no_marker "$C/linked"); rc=$?
    check "a marker that is a dangling link is refused" test "$rc" = 1
}

c_peekaboo_grant() {
    begin || return
    granted='{"data":{"permissions":[{"name":"Screen Recording","isGranted":true},{"name":"Accessibility","isGranted":true},{"name":"Event Synthesizing","isGranted":false}]}}'
    answer peekaboo "$granted"
    out=$(guard_peekaboo); rc=$?
    check "both grants: accepted" test "$rc" = 0
    check "the grant report was asked for locally" has "peekaboo permissions --json --no-remote" "$(calls)"
    answer peekaboo '{"data":{"permissions":[{"name":"Screen Recording","isGranted":false},{"name":"Accessibility","isGranted":true}]}}'
    out=$(guard_peekaboo); rc=$?
    check "no Screen Recording grant: refused" test "$rc" = 1
    check "names the missing grant" has "PEEKABOO GRANT MISSING: Screen Recording" "$out"
    answer peekaboo '{"data":{"permissions":[{"name":"Screen Recording","isGranted":true}]}}'
    out=$(guard_peekaboo); rc=$?
    check "Accessibility absent from the report: refused" test "$rc" = 1
    check "names the missing grant" has "PEEKABOO GRANT MISSING: Accessibility" "$out"
    answer peekaboo 'not json'
    out=$(guard_peekaboo); rc=$?
    check "an unreadable report: refused" test "$rc" = 1
    check "no picture program ran" lacks screencapture "$(calls)"
}

receipt_list() { # receipt_list <profile> <desktop id or null>
    printf '{"sessions":[{"session_id":"s-1","display_number":1,"worker_profile":"%s","desktop":{"desktop_session_id":%s}}]}\n' "$1" "$2"
}

c_receipt_listed() {
    begin || return
    answer kr "$(receipt_list desktop_bound '"d-1"')"
    out=$(guard_receipt s-1); rc=$?
    check "a bound session with a desktop identifier: accepted" test "$rc" = 0
    check "the receipt names the session and the desktop" has "OK s-1 1 d-1" "$out"
    out=$(guard_receipt s-2); rc=$?
    check "a session that is not listed: refused" test "$rc" = 1
    check "names the listing" has "NO RECEIPT: the session is not listed exactly once" "$out"
}

c_receipt_bound() {
    begin || return
    answer kr "$(receipt_list headless_user '"d-1"')"
    out=$(guard_receipt s-1); rc=$?
    check "a headless session: refused" test "$rc" = 1
    check "names the profile" has "NO RECEIPT: the session is not desktop_bound" "$out"
}

c_receipt_desktop_id() {
    begin || return
    answer kr "$(receipt_list desktop_bound null)"
    out=$(guard_receipt s-1); rc=$?
    check "a bound session with no desktop identifier: refused" test "$rc" = 1
    check "names the identifier" has "NO RECEIPT: the session has no desktop session identifier" "$out"
}

c_window_list_form() {
    begin || return
    answer peekaboo '{"data":{}}'
    out=$(guard_window 4242); rc=$?
    check "a list without a windows field: refused" test "$rc" = 1
    check "names the form" has "NO WINDOW: the window list holds no windows field" "$out"
}

c_window_listed() {
    begin || return
    answer peekaboo '{"data":{"windows":[{"window_id":7}]}}'
    out=$(guard_window 4242); rc=$?
    check "a list with a window: accepted" test "$rc" = 0
    check "the list was asked for by process number" has "peekaboo window list --pid 4242 --json --no-remote" "$(calls)"
    answer peekaboo '{"data":{"windows":[]}}'
    out=$(guard_window 4242); rc=$?
    check "an empty list: refused" test "$rc" = 1
    check "names the empty list" has "NO WINDOW: the list is empty" "$out"
}

c_worker_child() {
    begin || return
    answer ps '  500   400 /w/kr-worker --x
  501   300 /w/kr-worker --y
  502   400 /bin/other'
    out=$(guard_worker_child 400 /w/kr-worker); rc=$?
    check "a worker whose parent is the daemon: accepted" test "$rc" = 0
    check "its number is printed, the other worker's is not" test "$out" = 500
    out=$(guard_worker_child 999 /w/kr-worker); rc=$?
    check "no worker of that daemon: refused" test "$rc" = 1
    check "names the missing worker" has "STOP NO WORKER IS A CHILD OF THE DAEMON" "$out"
}

c_chain() {
    begin || return
    answer ps '900 800
800 700
700 1'
    out=$(guard_chain 900 700); rc=$?
    check "a chain that reaches the daemon: accepted" test "$rc" = 0
    out=$(guard_chain 900 600); rc=$?
    check "a chain that does not: refused" test "$rc" = 1
    check "names the chain" has "STOP THE SHELL'S CHAIN OF PARENTS DOES NOT REACH THE DAEMON" "$out"
}

identity_fixture() { printf '%s\n' "$2" >"$C/$1"; }

c_identity() {
    begin || return
    identity_fixture good '901 800 901 ttys004 Sat Nov 28 21:20:57 2026 /bin/bash /r/half.sh /r'
    out=$(guard_identity "$C/good"); rc=$?
    check "a complete record: accepted" test "$rc" = 0
    for bad in 'short:901 800 901 ttys004 /bin/bash /r/half.sh' \
               'pid1:1 0 1 ttys004 Sat Nov 28 21:20:57 2026 /bin/bash /r/half.sh /r' \
               'notty:901 800 901 ?? Sat Nov 28 21:20:57 2026 /bin/bash /r/half.sh /r' \
               'group1:901 800 1 ttys004 Sat Nov 28 21:20:57 2026 /bin/bash /r/half.sh /r' \
               'empty:'; do
        identity_fixture "${bad%%:*}" "${bad#*:}"
        out=$(guard_identity "$C/${bad%%:*}"); rc=$?
        check "${bad%%:*}: refused" test "$rc" = 1
        check "${bad%%:*}: names the record" has "STOP INCOMPLETE IDENTITY RECORD" "$out"
    done
    out=$(guard_identity "$C/absent"); rc=$?
    check "a missing file: refused" test "$rc" = 1
}

c_group_numbers() {
    begin || return
    answer ps '900 900 /bin/bash half.sh'
    out=$(guard_group abc 900); rc=$?
    check "a group that is not a number: refused" test "$rc" = 1
    check "names the numbers" has "STOP GROUP NUMBERS ARE NOT NUMBERS" "$out"
    out=$(guard_group 900 9x); rc=$?
    check "a shell that is not a number: refused" test "$rc" = 1
    check "names the numbers" has "STOP GROUP NUMBERS ARE NOT NUMBERS" "$out"
}

c_group_above_1() {
    begin || return
    answer ps '900 1 /bin/bash half.sh'
    out=$(guard_group 1 900); rc=$?
    check "group 1: refused" test "$rc" = 1
    check "names the bound" has "STOP GROUP NUMBER IS NOT ABOVE 1" "$out"
    out=$(guard_group 0 900); rc=$?
    check "group 0: refused" test "$rc" = 1
    check "names the bound" has "STOP GROUP NUMBER IS NOT ABOVE 1" "$out"
}

c_group_foreign() {
    begin || return
    answer ps '900 900 /bin/bash half.sh
950 950 /bin/other'
    out=$(guard_group 900 900); rc=$?
    check "only the shell in its group: accepted" test "$rc" = 0
    answer ps '900 900 /bin/bash half.sh
905 900 /bin/waiting-child 1
950 950 /bin/other'
    out=$(guard_group 900 900); rc=$?
    check "a second member of the group: refused" test "$rc" = 1
    check "names the foreign process" has "STOP GROUP HOLDS A FOREIGN PROCESS: 905 900 /bin/waiting-child 1" "$out"
}

# A process read that failed (or showed nothing at all) says nothing about the group: it is unknown,
# and an unknown group never passes.
c_group_unknown() {
    begin || return
    : >"$DP_STUB_DIR/answer-ps"
    printf '%s\n' 1 >"$DP_STUB_DIR/status-ps"
    out=$(guard_group 900 900); rc=$?
    check "a failed read of the process table: refused, not passed" test "$rc" = 1
    check "names the unread table" has "STOP THE PROCESS TABLE COULD NOT BE READ" "$out"
    printf '%s\n' 0 >"$DP_STUB_DIR/status-ps"
    out=$(guard_group 900 900); rc=$?
    check "a read that succeeded and showed nothing: refused" test "$rc" = 1
    check "names the unread table (empty)" has "STOP THE PROCESS TABLE COULD NOT BE READ" "$out"
    answer ps '900 900 /bin/bash half.sh'
    out=$(guard_group 900 900); rc=$?
    check "a table that shows only the shell: accepted" test "$rc" = 0
}

c_daemon_number_form() {
    begin || return
    answer ps '4242 /p/kr-controller --runtime-dir /run/r'
    for bad in abc '' -1 1x; do
        out=$(guard_end_daemon "$bad" /p/kr-controller /run); rc=$?
        check "number '$bad': refused" test "$rc" = 1
        check "number '$bad': names the form" has "STOP DAEMON NUMBER IS NOT A NUMBER" "$out"
    done
    check "no process was read or signalled" is_empty_file "$DP_STUB_LOG"
}

c_daemon_number() {
    begin || return
    answer ps '4242 /p/kr-controller --runtime-dir /run/r'
    for bad in 0 1; do
        out=$(guard_end_daemon "$bad" /p/kr-controller /run); rc=$?
        check "number $bad: refused" test "$rc" = 1
        check "number $bad: names the bound" has "STOP DAEMON NUMBER IS NOT ABOVE 1" "$out"
    done
    check "no process was read or signalled" is_empty_file "$DP_STUB_LOG"
}

c_daemon_ends() {
    begin || return
    answer ps '4242 /p/kr-controller --runtime-dir /run/r'
    : >"$DP_STUB_DIR/kill-ends-ps"
    out=$(guard_end_daemon 4242 /p/kr-controller /run); rc=$?
    check "the daemon of this run is asked to end" test "$rc" = 0
    check "exactly one request to end, and no forced end" test "$(grep -c '^kill ' "$DP_STUB_LOG")" = 1
    check "the request names the number" has "kill -TERM 4242" "$(calls)"
    check "no forced end" lacks "kill -KILL" "$(calls)"
    answer ps '1 /sbin/launchd'
    : >"$DP_STUB_LOG"
    out=$(guard_end_daemon 4242 /p/kr-controller /run); rc=$?
    check "a number that a table which was read does not list: no signal" lacks "kill" "$(calls)"
}

c_daemon_other() {
    begin || return
    answer ps '4242 /usr/sbin/cron'
    out=$(guard_end_daemon 4242 /p/kr-controller /run); rc=$?
    check "another program under the number: left alone" test "$rc" = 0
    check "it says so" has "is not this run's daemon: left alone" "$out"
    check "nothing is signalled" lacks "kill" "$(calls)"
}

c_daemon_ignores_end() {
    begin || return
    answer ps '4242 /p/kr-controller --runtime-dir /run/r'
    out=$(DP_END_WAIT=1 guard_end_daemon 4242 /p/kr-controller /run); rc=$?
    check "a daemon that ignores the request is forced" has "kill -KILL 4242" "$(calls)"
    check "the request came first" has "kill -TERM 4242" "$(calls)"
    check "the order is request, then force" test "$(grep '^kill' "$DP_STUB_LOG" | tr '\n' ' ')" = "kill -TERM 4242 kill -KILL 4242 "
    check "a daemon that is still there after the forced end is a failure" test "$rc" = 1
}

c_daemon_changed() {
    begin || return
    answer ps '4242 /p/kr-controller --runtime-dir /run/r'
    printf '%s\n' '4242 /usr/sbin/cron' >"$DP_STUB_DIR/kill-changes-ps"
    out=$(DP_END_WAIT=1 guard_end_daemon 4242 /p/kr-controller /run); rc=$?
    check "the request was made" has "kill -TERM 4242" "$(calls)"
    check "the number now names another program: left alone" has "is not this run's daemon any more: left alone" "$out"
    check "no forced end" lacks "kill -KILL" "$(calls)"
}

# The caller can only keep a failure that it receives: a daemon whose end is not confirmed after the
# forced end is a failure, whether or not the signals themselves reported one; a signal that failed
# on a process that is gone is not.
c_daemon_survives() {
    begin || return
    answer ps '4242 /p/kr-controller --runtime-dir /run/r'
    printf '%s\n' 1 >"$DP_STUB_DIR/status-kill"
    out=$(DP_END_WAIT=1 guard_end_daemon 4242 /p/kr-controller /run); rc=$?
    check "signals that fail on a daemon that stays: failure" test "$rc" = 1
    check "names the daemon that did not end" has "STOP daemon 4242 did not end" "$out"
    printf '%s\n' 0 >"$DP_STUB_DIR/status-kill"
    out=$(DP_END_WAIT=1 guard_end_daemon 4242 /p/kr-controller /run); rc=$?
    check "signals that succeed on a daemon that stays: failure" test "$rc" = 1
    check "names the daemon that did not end (second form)" has "STOP daemon 4242 did not end" "$out"
    printf '%s\n' 1 >"$DP_STUB_DIR/status-kill"
    : >"$DP_STUB_DIR/kill-ends-ps"
    answer ps '4242 /p/kr-controller --runtime-dir /run/r'
    out=$(DP_END_WAIT=1 guard_end_daemon 4242 /p/kr-controller /run); rc=$?
    check "a signal that failed on a process that is gone: the end is confirmed" test "$rc" = 0
    check "it says the daemon ended" has "daemon 4242 ended" "$out"
}

# A read of the process table that failed (or showed nothing) is not a daemon that ended: before the
# first signal nothing is signalled, and after a signal the end is unknown, so the guard fails and
# says so. The wait for the end does not stop early on an unreadable table.
c_daemon_unknown() {
    begin || return
    local started took
    : >"$DP_STUB_DIR/answer-ps"
    printf '%s\n' 1 >"$DP_STUB_DIR/status-ps"
    out=$(DP_END_WAIT=1 guard_end_daemon 4242 /p/kr-controller /run); rc=$?
    check "a failed read before any signal: failure" test "$rc" = 1
    check "it names the unreadable table" has "THE PROCESS TABLE COULD NOT BE READ" "$out"
    check "it does not say the daemon had ended already" lacks "has ended already" "$out"
    check "it does not say the daemon ended" lacks "daemon 4242 ended" "$out"
    check "nothing was signalled" lacks "kill" "$(calls)"
    printf '%s\n' 0 >"$DP_STUB_DIR/status-ps"
    out=$(DP_END_WAIT=1 guard_end_daemon 4242 /p/kr-controller /run); rc=$?
    check "a read that succeeded and showed nothing, before any signal: failure" test "$rc" = 1
    check "it names the unreadable table (empty)" has "THE PROCESS TABLE COULD NOT BE READ" "$out"
    check "nothing was signalled (empty)" lacks "kill" "$(calls)"
    # The table breaks at the first signal: the request was made, the end is unknown, no forced end.
    answer ps '4242 /p/kr-controller --runtime-dir /run/r'
    : >"$DP_STUB_LOG"
    printf '%s\n' 1 >"$DP_STUB_DIR/kill-breaks-ps"
    started=$SECONDS
    out=$(DP_END_WAIT=2 guard_end_daemon 4242 /p/kr-controller /run); rc=$?
    took=$((SECONDS - started))
    check "a failed read after the request to end: failure" test "$rc" = 1
    check "it names the unreadable table after the request" has "COULD NOT BE READ after the request to end" "$out"
    check "it does not say the daemon ended (after the request)" lacks "daemon 4242 ended" "$out"
    check "the request was made" has "kill -TERM 4242" "$(calls)"
    check "no forced end on an unknown" lacks "kill -KILL" "$(calls)"
    check "the wait did not stop early on an unreadable table" test "$took" -ge 2
    # The table breaks at the forced end: the end is unknown.
    printf '%s\n' 0 >"$DP_STUB_DIR/status-ps"
    answer ps '4242 /p/kr-controller --runtime-dir /run/r'
    : >"$DP_STUB_LOG"
    printf '%s\n' 2 >"$DP_STUB_DIR/kill-breaks-ps"
    out=$(DP_END_WAIT=1 guard_end_daemon 4242 /p/kr-controller /run); rc=$?
    check "a failed read after the forced end: failure" test "$rc" = 1
    check "it names the unreadable table after the forced end" has "COULD NOT BE READ after the forced end" "$out"
    check "it does not say the daemon ended (after the forced end)" lacks "daemon 4242 ended" "$out"
    check "the forced end was made" has "kill -KILL 4242" "$(calls)"
}

c_chromium_revision() {
    begin || return
    out=$(guard_revisions 1243 1543); rc=$?
    check "the pinned revisions: accepted" test "$rc" = 0
    out=$(guard_revisions 1234 1543); rc=$?
    check "another Chromium revision: refused" test "$rc" = 1
    check "names it" has "STOP CHROMIUM REVISION 1234 IS NOT 1243" "$out"
}

c_firefox_revision() {
    begin || return
    out=$(guard_revisions 1243 1538); rc=$?
    check "another Firefox revision: refused" test "$rc" = 1
    check "names it" has "STOP FIREFOX REVISION 1538 IS NOT 1543" "$out"
}

c_picture_exists() {
    begin || return
    : >"$C/empty.png"
    out=$(guard_picture "$C/empty.png"); rc=$?
    check "an empty file: refused" test "$rc" = 1
    check "names it" has "PICTURE MISSING OR EMPTY" "$out"
    out=$(guard_picture "$C/absent.png"); rc=$?
    check "an absent file: refused" test "$rc" = 1
    printf '\211PNG\r\n\032\nrest-of-the-picture' >"$C/good.png"
    out=$(guard_picture "$C/good.png"); rc=$?
    check "a file with a PNG header: accepted" test "$rc" = 0
}

c_picture_png() {
    begin || return
    printf 'this is text, not a picture' >"$C/text.png"
    out=$(guard_picture "$C/text.png"); rc=$?
    check "a text file: refused" test "$rc" = 1
    check "names it" has "PICTURE IS NOT A PNG" "$out"
}

c_binding() {
    begin || return
    ( KR=/bin/ls; bind_ok >"$C/bind.out" 2>&1 ); rc=$?
    check "a variable that resolves outside the stub folder: refused" test "$rc" = 1
    check "names it" has "SETUP FAILED c_binding: KR resolves outside the stub folder" "$(cat "$C/bind.out")"
    ln -s /bin/ls "$C/stubs/lsof.link"
    ( LSOF=$C/stubs/lsof.link; bind_ok >"$C/bind2.out" 2>&1 ); rc=$?
    check "a link inside the folder that leads outside: refused" test "$rc" = 1
}

fixture_loop() { # a fixture process: writes its number, ends at the stop file or at 90 s
    cat >"$C/loop.sh" <<'LOOP'
#!/bin/sh
echo $$ >"$1/pid-$2"
[ "$3" = deaf ] && trap '' TERM
n=0
while [ ! -e "$1/stop" ] && [ "$n" -lt 90 ]; do sleep 1; n=$((n + 1)); done
LOOP
    chmod +x "$C/loop.sh"
}

alive() { [ -n "$("$REAL_PS" -o pid= -p "$1" 2>/dev/null)" ]; }

c_bounded() {
    begin || return
    printf '#!/bin/sh\necho "out:$1"\nexit 3\n' >"$C/status.sh"; chmod +x "$C/status.sh"
    out=$(dp_run 10 "$C/status.sh" x); rc=$?
    check "the program's status is passed on" test "$rc" = 3
    check "its output is passed on" test "$out" = "out:x"
    fixture_loop
    "$C/loop.sh" "$C" decoy plain &
    decoy_started=$!
    for _ in 1 2 3 4 5; do [ -s "$C/pid-decoy" ] && break; sleep 1; done
    start=$SECONDS
    DP_BOUND_GRACE=1 dp_run 2 "$C/loop.sh" "$C" child plain 2>/dev/null; rc=$?
    took=$((SECONDS - start))
    check "a program past its bound ends with status 124" test "$rc" = 124
    check "within the bound and the grace" test "$took" -lt 8
    child=$(cat "$C/pid-child" 2>/dev/null)
    check "the program that bounded.py started is gone" test -n "$child"
    check "its process has ended" test "$(alive "$child" && echo yes || echo no)" = no
    check "a process the case started is untouched" test "$(alive "$(cat "$C/pid-decoy")" && echo yes || echo no)" = yes
    DP_BOUND_GRACE=1 dp_run 2 "$C/loop.sh" "$C" deaf deaf 2>/dev/null; rc=$?
    deaf=$(cat "$C/pid-deaf" 2>/dev/null)
    check "a program that ignores the request is forced" test "$rc" = 124
    check "and has ended" test "$(alive "$deaf" && echo yes || echo no)" = no
    : >"$C/stop"
    wait "$decoy_started" 2>/dev/null
}

scan_text() { # scan_text <name> <text>: scans a folder that holds one file
    mkdir -p "$C/scan-$1"
    printf '%s\n' "$2" >"$C/scan-$1/x.${3:-sh}"
    "$PY" -I "$HERE/scan.py" "$C/scan-$1" >"$C/scan-$1.out"
}

c_scan() {
    begin || return
    n=0
    while IFS= read -r line; do
        n=$((n + 1))
        ext=${line%%|*}; text=${line#*|}
        scan_text "bad$n" "$text" "$ext"; rc=$?
        check "refused: $text" test "$rc" = 1
    done <<'BAD'
sh|kill 1
sh|command kill -9 "$x"
sh|env kill 1
sh|/bin/kill 1
sh|pkill foo
sh|killall foo
sh|launchctl list
sh|systemctl status x
sh|simctl list
sh|prlctl list
sh|osascript -e x
sh|sudo ls
sh|eval "$x"
sh|bash -c 'x'
sh|xargs ls
sh|/usr/bin/ps -p 1
sh|ps -p 1
sh|kr list
sh|peekaboo see
sh|screencapture x
py|os.kill(1, 9)
py|subprocess.run(["x"])
py|proc.terminate()
py|import os; os.system("x")
js|process.kill(1)
js|const c = require('child_process')
cjs|process.kill(1)
cjs|const c = require('child_process')
mjs|process.kill(1)
mjs|import { spawn } from 'node:child_process'
BAD
    scan_text ok1 '"$KILL" -TERM "$n"'; rc=$?
    check "accepted: the signal program through its variable" test "$rc" = 0
    scan_text ok2 '"$PS" -o args= -p "$n" | awk "{print}"'; rc=$?
    check "accepted: a program through its variable" test "$rc" = 0
    scan_text ok3 '# kill is only a word in a comment'; rc=$?
    check "accepted: a comment" test "$rc" = 0
    mkdir -p "$C/two"
    cp "$HERE/bounded.py" "$C/two/bounded.py"
    printf 'import subprocess\nsubprocess.Popen(["x"])\n' >>"$C/two/bounded.py"
    "$PY" -I "$HERE/scan.py" "$C/two" >"$C/two.out"; rc=$?
    check "a second process start in bounded.py: refused" test "$rc" = 1
    "$PY" -I "$HERE/scan.py" "$DP_DIR" >"$C/folder.out"; rc=$?
    check "the folder under test is clean" test "$rc" = 0
}

# A scan that refuses the folder stops the check before anything of the folder is sourced or run: no
# case, no baseline and no row. The copy here holds two lines that the scan refuses and that do
# nothing but leave a mark when they run, one in programs.sh and one in the library that every case
# sources. The nested check runs only inside this case folder and is bounded.
c_scan_refusal_stops() {
    begin || return
    local m
    if [ -n "${DP_NESTED:-}" ]; then check "a nested check does not start another" true; return 0; fi
    mkdir -p "$C/refused" "$C/tmp"
    cp "$DP_DIR"/*.sh "$DP_DIR"/*.py "$C/refused"/
    printf '%s\n' ': pkill >"${DP_MARK_PROGRAMS:-/dev/null}"' >>"$C/refused/programs.sh"
    printf '%s\n' ': /bin/true >"${DP_MARK_LIBRARY:-/dev/null}"' >>"$C/refused/leg-guards.sh"
    for m in cases rows all; do
        out=$(DP_NESTED=1 DP_MARK_PROGRAMS=$C/mark-programs-$m DP_MARK_LIBRARY=$C/mark-library-$m TMPDIR=$C/tmp DP_BOUND_GRACE=2 \
            dp_run 30 "$BASH_BIN" "$C/refused/guards-check.sh" "$m" 2>&1); rc=$?
        check "$m: a refused folder ends the check with status 1" test "$rc" = 1
        check "$m: the scan says it refused" has "scan: REFUSED" "$out"
        check "$m: no case ran" lacks "== cases" "$out"
        check "$m: no row ran" lacks "== rows" "$out"
        check "$m: nothing of programs.sh was run" test ! -e "$C/mark-programs-$m"
        check "$m: nothing of the library was run" test ! -e "$C/mark-library-$m"
    done
}

# The table stub of a leg whose daemon is a stub that the leg starts: the daemon writes its own number,
# and the table lists that number before the text of answer-ps when $1 is yes (a table that does not
# list it shows a daemon that has ended). $2 is the text.
daemon_ps_stub() { # daemon_ps_stub <yes|no> <text>
    cat >"$DP_STUBS/ps" <<'PS_STUB'
#!/bin/sh
printf 'ps %s\n' "$*" >>"$DP_STUB_LOG"
if [ "$(cat "$DP_STUB_DIR/daemon-listed" 2>/dev/null)" = yes ] && [ -f "$DP_STUB_DIR/daemon-pid" ]; then printf '%s ' "$(cat "$DP_STUB_DIR/daemon-pid")"; fi
cat "$DP_STUB_DIR/answer-ps"
PS_STUB
    chmod +x "$DP_STUBS/ps"
    printf '%s\n' "$1" >"$DP_STUB_DIR/daemon-listed"
    answer ps "$2"
}

c_leg_run_no_session() {
    begin || return
    RUN=$C/run; BIN=$C/bin
    mkdir -p "$RUN" "$BIN"
    : >"$BIN/kr-controller"; : >"$BIN/kr-worker"; : >"$BIN/kr"
    cat >"$DP_STUBS/daemon" <<'DAEMON_STUB'
#!/bin/sh
echo $$ >"$DP_STUB_DIR/daemon-pid"
printf 'daemon %s\n' "$*" >>"$DP_STUB_LOG"
n=0
while [ ! -e "$DP_STUB_DIR/stop" ] && [ "$n" -lt 60 ]; do sleep 1; n=$((n + 1)); done
DAEMON_STUB
    cat >"$DP_STUBS/kr" <<'KR_STUB'
#!/bin/sh
printf 'kr %s\n' "$*" >>"$DP_STUB_LOG"
case "$1" in new) echo "no desktop to bind" >&2; exit 1 ;; esac
exit 0
KR_STUB
    chmod +x "$DP_STUBS/daemon" "$DP_STUBS/kr"
    daemon_ps_stub yes "$DP_STUBS/daemon --runtime-dir $RUN/r --state-dir $RUN/s"
    out=$(DP_RUN=$RUN DP_BIN=$BIN DP_END_WAIT=1 DP_QUIET_WAIT=1 "$BASH_BIN" "$DP_DIR/leg-run.sh" 2>&1); rc=$?
    : >"$DP_STUB_DIR/stop"
    dpid=$(cat "$DP_STUB_DIR/daemon-pid" 2>/dev/null)
    check "a session that cannot be made ends the leg with status 4" test "$rc" = 4
    check "the stop is named" has "STOP session not created" "$out"
    check "the session was asked for as a desktop-bound, invisible, native-shell session" has "kr new --shell-mode native_compat --invisible --desktop" "$(calls)"
    check "the daemon was started under its own program" has "daemon --runtime-dir $RUN/r --state-dir $RUN/s --secret-store file" "$(calls)"
    check "the daemon's end was asked for by its number" has "kill -TERM $dpid" "$(calls)"
    check "and forced after the wait, by the same number" has "kill -KILL $dpid" "$(calls)"
    check "no session was closed" lacks "kr close" "$(calls)"
    check "no picture, window or browser program ran" lacks "screencapture" "$(calls)"
    check "no window list was asked for" lacks "peekaboo" "$(calls)"
    check "no browser script ran" lacks "playwright_node" "$(calls)"
    check "the stop is in the evidence" test -s "$RUN/evidence/stop.txt"
}

c_leg_run_marked() {
    begin || return
    RUN=$C/run; BIN=$C/bin
    mkdir -p "$RUN" "$BIN"
    : >"$BIN/kr-manager-stand-in.installation"
    out=$(DP_RUN=$RUN DP_BIN=$BIN "$BASH_BIN" "$DP_DIR/leg-run.sh" 2>&1); rc=$?
    check "a marked installation ends the leg with status 4" test "$rc" = 4
    check "the stop is named" has "STOP MARKED INSTALLATION ON THE RUNNER" "$out"
    check "no program ran" is_empty_file "$DP_STUB_LOG"
    check "nothing was made in the run folder" test ! -e "$RUN/r"
}

c_private_dir_form() {
    begin || return
    me=$(id -u)
    mkdir -p "$C/good"
    chmod 700 "$C/good"
    : >"$C/afile"; chmod 700 "$C/afile"
    ln -s "$C/good" "$C/link"
    out=$(guard_private_dirs "$me" "$C/good"); rc=$?
    check "a folder of mine with mode 0700 is accepted" test "$rc" = 0
    out=$(guard_private_dirs "$me" "$C/afile"); rc=$?
    check "a file with mode 0700 is refused" test "$rc" = 1
    check "the file is named" has "$C/afile" "$out"
    out=$(guard_private_dirs "$me" "$C/link"); rc=$?
    check "a link to a good folder is refused" test "$rc" = 1
    check "the link is named" has "$C/link" "$out"
    out=$(guard_private_dirs "$me" "$C/absent"); rc=$?
    check "a folder that is not there is refused" test "$rc" = 1
    check "the missing folder is named" has "$C/absent is not there" "$out"
}

c_private_dir_owner() {
    begin || return
    me=$(id -u)
    mkdir -p "$C/mine"
    chmod 700 "$C/mine"
    out=$(guard_private_dirs "$me" "$C/mine"); rc=$?
    check "a folder of the user asked about is accepted" test "$rc" = 0
    out=$(guard_private_dirs "$((me + 1))" "$C/mine"); rc=$?
    check "a folder of another owner is refused" test "$rc" = 1
    check "in the product's words" has "$C/mine must be owned by user $((me + 1)) with mode 0700, found owner $me and mode 0700" "$out"
}

c_private_dir_mode() {
    begin || return
    me=$(id -u)
    mkdir -p "$C/wide" "$C/group" "$C/narrow"
    chmod 755 "$C/wide"; chmod 770 "$C/group"; chmod 700 "$C/narrow"
    out=$(guard_private_dirs "$me" "$C/wide"); rc=$?
    check "mode 0755 is refused" test "$rc" = 1
    check "in the product's words" has "$C/wide must be owned by user $me with mode 0700, found owner $me and mode 0755" "$out"
    out=$(guard_private_dirs "$me" "$C/group"); rc=$?
    check "mode 0770 is refused" test "$rc" = 1
    check "the mode found is named" has "found owner $me and mode 0770" "$out"
    out=$(guard_private_dirs "$me" "$C/narrow" "$C/wide"); rc=$?
    check "a refused folder among good ones is refused" test "$rc" = 1
    check "the good folder is not named" lacks "$C/narrow" "$out"
    check "the refused folder is named" has "$C/wide" "$out"
}

# The leg's fixture: a run folder and a folder of programs, a daemon stub that waits for a file, and
# a command line stub that cannot make a session (and answers a doctor request with the file
# doctor-fails, when the case wrote one).
leg_fixture() { # leg_fixture <name>: sets RUN and BIN
    RUN=$C/run-$1; BIN=$C/bin-$1
    mkdir -p "$RUN" "$BIN"
    : >"$BIN/kr-controller"; : >"$BIN/kr-worker"; : >"$BIN/kr"
    cat >"$DP_STUBS/daemon" <<'DAEMON_STUB'
#!/bin/sh
echo $$ >"$DP_STUB_DIR/daemon-pid"
printf 'daemon %s\n' "$*" >>"$DP_STUB_LOG"
n=0
while [ ! -e "$DP_STUB_DIR/stop" ] && [ "$n" -lt 60 ]; do sleep 1; n=$((n + 1)); done
DAEMON_STUB
    cat >"$DP_STUBS/kr" <<'KR_STUB'
#!/bin/sh
printf 'kr %s\n' "$*" >>"$DP_STUB_LOG"
case "$1" in
    new) echo "no desktop to bind" >&2; exit 1 ;;
    doctor) if [ -f "$DP_STUB_DIR/doctor-fails" ]; then cat "$DP_STUB_DIR/doctor-fails"; exit 3; fi ;;
esac
exit 0
KR_STUB
    chmod +x "$DP_STUBS/daemon" "$DP_STUBS/kr"
    daemon_ps_stub yes "$DP_STUBS/daemon --runtime-dir $RUN/r --state-dir $RUN/s"
}

c_leg_run_modes() {
    begin || return
    leg_fixture modes
    out=$( umask 022; DP_RUN=$RUN DP_BIN=$BIN DP_END_WAIT=1 DP_QUIET_WAIT=1 "$BASH_BIN" "$DP_DIR/leg-run.sh" 2>&1 ); rc=$?
    : >"$DP_STUB_DIR/stop"
    check "the leg got as far as the session" has "STOP session not created" "$out"
    me=$(id -un)
    for d in r s home home/tmp; do
        listing=$(ls -ld "$RUN/$d")
        check "$d has mode 0700 under the runner's default umask" test "$(echo "$listing" | awk '{print substr($1, 1, 10)}')" = "drwx------"
        check "$d belongs to the user that runs the leg" test "$(echo "$listing" | awk '{print $3}')" = "$me"
    done
}

c_leg_run_not_private() {
    begin || return
    leg_fixture wide
    mkdir -p "$C/wrap"
    # A make-a-folder that ignores the mode it is given, as the leg's own earlier make did.
    cat >"$C/wrap/mkdir" <<'WRAP'
#!/bin/sh
if [ "$1" = -m ]; then shift 2; fi
exec /bin/mkdir "$@"
WRAP
    chmod +x "$C/wrap/mkdir"
    out=$( umask 022; PATH="$C/wrap:$PATH" DP_RUN=$RUN DP_BIN=$BIN DP_END_WAIT=1 DP_QUIET_WAIT=1 "$BASH_BIN" "$DP_DIR/leg-run.sh" 2>&1 ); rc=$?
    : >"$DP_STUB_DIR/stop"
    me=$(id -u)
    check "folders that are not private end the leg with status 4" test "$rc" = 4
    check "the stop is named" has "STOP a folder of the product is not private" "$out"
    check "the state folder is refused in the product's words" has "$RUN/s must be owned by user $me with mode 0700, found owner $me and mode 0755" "$out"
    check "the stop is in the evidence" has "must be owned by user $me with mode 0700" "$(cat "$RUN/evidence/stop.txt" 2>/dev/null)"
    check "the daemon was not started" lacks "daemon --runtime-dir" "$(calls)"
    check "no session was asked for" lacks "kr new" "$(calls)"
}

c_leg_run_daemon_words() {
    begin || return
    leg_fixture refused
    cat >"$DP_STUBS/daemon" <<'DAEMON_STUB'
#!/bin/sh
echo $$ >"$DP_STUB_DIR/daemon-pid"
printf 'daemon %s\n' "$*" >>"$DP_STUB_LOG"
echo "kr-controller: /x/s must be owned by user 501 with mode 0700, found owner 501 and mode 0755; make it yours alone" >&2
exit 3
DAEMON_STUB
    chmod +x "$DP_STUBS/daemon"
    daemon_ps_stub no '1 /sbin/launchd'
    printf '%s\n' '{"code": "HOST_NOT_CONFIGURED", "message": "the doctor says: not configured"}' >"$DP_STUB_DIR/doctor-fails"
    out=$(DP_RUN=$RUN DP_BIN=$BIN DP_START_WAIT=2 DP_END_WAIT=1 DP_QUIET_WAIT=1 "$BASH_BIN" "$DP_DIR/leg-run.sh" 2>&1); rc=$?
    check "a daemon that refuses ends the leg with status 3" test "$rc" = 3
    check "the stop is named" has "STOP the daemon did not answer" "$out"
    check "the daemon had ended by itself" has "has ended already" "$out"
    check "the daemon's own refusal is in the stop" has "must be owned by user 501 with mode 0700, found owner 501 and mode 0755" "$out"
    check "the same words are in the evidence" has "found owner 501 and mode 0755" "$(cat "$RUN/evidence/stop.txt" 2>/dev/null)"
    check "no session was asked for" lacks "kr new" "$(calls)"
    # A daemon that stays silent: the command line's own message is the words.
    leg_fixture silent
    printf '%s\n' '{"code": "NO_DAEMON", "message": "the daemon is not listening"}' >"$DP_STUB_DIR/doctor-fails"
    out=$(DP_RUN=$RUN DP_BIN=$BIN DP_START_WAIT=2 DP_END_WAIT=1 DP_QUIET_WAIT=1 "$BASH_BIN" "$DP_DIR/leg-run.sh" 2>&1); rc=$?
    : >"$DP_STUB_DIR/stop"
    check "a daemon that does not answer ends the leg with status 3" test "$rc" = 3
    check "the command line's message is in the stop" has "the daemon is not listening" "$out"
}

# ---- the node scripts, the verdict and the process listing ----------------------------------

# Every node script of the folder is started as `node <script> <run folder>` and finds Playwright
# through DP_PW. Here a stand-in package takes Playwright's place: it records that it was loaded and
# refuses to open a browser, so nothing opens and nothing is fetched. The scripts run where the leg
# runs them, inside the repository, so the repository's module type applies to them.
#
# node_run_scripts <folder with node_modules/playwright>: a real Playwright must not be reachable
# through the account's search path, or a stand-in that failed to be written would let a real browser
# open here. The search path is cleared, and no script is started unless the package that resolves is
# the one inside the folder: otherwise the helper says so and fails, and a real Playwright, which the
# folders above the case's folder or a global folder could hold, is never loaded.
node_run_scripts() {
    local f name found=0 out resolved
    resolved=$(NODE_PATH='' DP_PW=$1 dp_run 30 "$REAL_NODE" -e "process.stdout.write(require.resolve('playwright', { paths: [process.env.DP_PW] }))" 2>&1)
    case "$resolved" in
        "$(realpath_of "$1")/node_modules/playwright/"*) echo "ok $CASE: the package that resolves is the stand-in inside the case folder" ;;
        *) echo "REFUSED $CASE: playwright resolves to '$resolved', not to the stand-in inside $1: no script was started"; return 1 ;;
    esac
    for f in "$DP_DIR"/*.js "$DP_DIR"/*.cjs "$DP_DIR"/*.mjs; do
        [ -e "$f" ] || continue
        name=${f##*/}
        found=$((found + 1))
        mkdir -p "$C/run-$name"
        : >"$DP_STUB_LOG"
        out=$(NODE_PATH='' DP_PW=$1 DP_CAMOUFOX='' dp_run 60 "$REAL_NODE" "$f" "$C/run-$name" 2>&1)
        check "$name loads and reaches the Playwright package" has "playwright loaded" "$(calls)"
        check "$name's own words hold no module error" lacks "ES module scope" "$out"
        check "$name runs to its first mark" test -e "$C/run-$name/failed-chromium"
    done
    check "the folder holds a node script" test "$found" -gt 0
}

c_node_scripts_load() {
    begin || return
    check "a node is on the search path" test -n "$REAL_NODE"
    check "the folder sits under the repository's package.json, which says the type is module" has '"type": "module"' "$(cat "$DP_DIR/../../package.json" 2>/dev/null)"
    [ -n "$REAL_NODE" ] || return 0
    mkdir -p "$C/pw/node_modules/playwright"
    printf '%s\n' '{"name": "playwright", "version": "0.0.0", "main": "index.js"}' >"$C/pw/node_modules/playwright/package.json"
    cat >"$C/pw/node_modules/playwright/index.js" <<'PLAYWRIGHT_STUB'
require('fs').appendFileSync(process.env.DP_STUB_LOG, 'playwright loaded\n');
const refuse = { launchPersistentContext: async () => { throw new Error('no browser in this check'); }, executablePath: () => '' };
module.exports = { chromium: refuse, firefox: refuse };
PLAYWRIGHT_STUB
    node_run_scripts "$C/pw" || echo "ASSERT FAILED $CASE: the stand-in resolved, so the scripts were started"
}

# The stand-in is missing and a package of the same name sits in a folder above it, as a real
# Playwright can: the scripts are not run. The decoy records its load and refuses to open a browser.
c_node_refuses_foreign_package() {
    begin || return
    local rc
    check "a node is on the search path" test -n "$REAL_NODE"
    [ -n "$REAL_NODE" ] || return 0
    mkdir -p "$C/node_modules/playwright" "$C/pw"
    printf '%s\n' '{"name": "playwright", "version": "0.0.0", "main": "index.js"}' >"$C/node_modules/playwright/package.json"
    cat >"$C/node_modules/playwright/index.js" <<'DECOY_PLAYWRIGHT'
require('fs').appendFileSync(process.env.DP_STUB_LOG, 'decoy loaded\n');
const refuse = { launchPersistentContext: async () => { throw new Error('no browser in this check'); }, executablePath: () => '' };
module.exports = { chromium: refuse, firefox: refuse };
DECOY_PLAYWRIGHT
    node_run_scripts "$C/pw" >"$C/refused.out" 2>&1; rc=$?
    check "a package outside the stand-in's folder resolves: the helper fails" test "$rc" != 0
    check "the decoy was not loaded" lacks "decoy loaded" "$(calls)"
    check "no script was started" lacks "run-" "$(ls "$C")"
}

# Loads the leg's functions (the file runs nothing when it is sourced) over a fresh run folder.
leg_functions() { # leg_functions <name>: sets RUN and EVID
    export DP_RUN=$C/run-$1
    mkdir -p "$DP_RUN/evidence"
    . "$DP_DIR/leg-run.sh"
    trap - EXIT
}

# A browsers script that ends before its first mark (here: the module error of the hosted run) must
# give a verdict with the script's own words, at once, and no claim about a browser that never started.
c_leg_run_script_words() {
    begin || return
    local started took verdict rc
    leg_functions crashed
    cat >"$EVID/browsers.log" <<'SCRIPT_LOG'
file:///work/scripts/desktop-profile/browsers.js:9
const fs = require('fs');
           ^

ReferenceError: require is not defined in ES module scope, you can use import instead
This file is being treated as an ES module because it has a '.js' file extension and a package.json contains "type": "module". To treat it as a CommonJS script, rename it to use the '.cjs' file extension.
    at file:///work/scripts/desktop-profile/browsers.js:9:12
SCRIPT_LOG
    echo 1 >"$EVID/browsers.status"
    : >"$RUN/browsers-done"
    started=$SECONDS
    DP_PAGE_WAIT=15 capture chromium >"$C/crashed.out" 2>&1; rc=$?
    took=$((SECONDS - started))
    verdict=$(cat "$EVID/chromium-verdict.txt" 2>/dev/null)
    check "the browser is not complete" test "$rc" != 0
    check "the verdict does not wait for the page wait" test "$took" -lt 6
    check "the verdict holds the script's own error line" has "ReferenceError: require is not defined in ES module scope" "$verdict"
    check "the verdict holds the script's exit status" has "status 1" "$verdict"
    check "the verdict is not an empty reason" lacks "()" "$verdict"
    check "no claim about a browser that did not close, since none started" lacks "did not close" "$verdict"
    # The script's own mark for the browser: its words, while the script runs on to the next browser.
    leg_functions refused
    printf '%s\n' "browserType.launchPersistentContext: Executable doesn't exist at /x/chromium" >"$RUN/failed-chromium"
    started=$SECONDS
    DP_PAGE_WAIT=15 capture chromium >"$C/refused.out" 2>&1; rc=$?
    took=$((SECONDS - started))
    verdict=$(cat "$EVID/chromium-verdict.txt" 2>/dev/null)
    check "a browser that did not start is not complete" test "$rc" != 0
    check "the verdict does not wait for the page wait while the script runs on" test "$took" -lt 6
    check "the verdict holds the script's mark for the browser" has "Executable doesn't exist" "$verdict"
    check "no claim about a browser that did not close, since none started (marked)" lacks "did not close" "$verdict"
}

# A worker ends some seconds after the close was accepted (its shell, then its attachments), and the
# daemon may be gone by then. The leg reads the table until nothing names the run folder, within a
# bound, and lists what remains. It signals nothing.
c_leg_run_worker_ends() {
    begin || return
    local out started took
    leg_functions ending
    cat >"$DP_STUBS/ps" <<'PS_STUB'
#!/bin/sh
n=$(cat "$DP_STUB_DIR/ps-reads" 2>/dev/null || echo 0)
n=$((n + 1))
echo "$n" >"$DP_STUB_DIR/ps-reads"
printf 'ps %s\n' "$*" >>"$DP_STUB_LOG"
if [ "$n" -le "$DP_STUB_WORKER_READS" ] && [ "$n" != "${DP_STUB_QUIET_AT:-0}" ]; then cat "$DP_STUB_DIR/worker-line"; fi
PS_STUB
    chmod +x "$DP_STUBS/ps"
    printf '%s\n' "59891     1 59891 /bin/kr-worker --session x --runtime-dir $RUN/r --state-dir $RUN/s" >"$DP_STUBS/worker-line"
    # A worker that ends on its own after three reads.
    export DP_STUB_WORKER_READS=3
    started=$SECONDS
    out=$(DP_QUIET_WAIT=30 list_run_processes)
    took=$((SECONDS - started))
    check "a worker that ends within the bound is not listed" lacks "kr-worker" "$out"
    check "the log says how long the poll waited" has "waited" "$out"
    check "and that the poll stopped because nothing names the run folder" has "nothing names the run folder" "$out"
    check "its listing is empty" is_empty_file "$EVID/processes-naming-the-run.txt"
    check "the table was read again while the worker stood" test "$(cat "$DP_STUB_DIR/ps-reads")" -ge 4
    check "the leg did not wait out the bound" test "$took" -lt 15
    # A worker that never ends: listed after the bound, and left alone.
    echo 0 >"$DP_STUB_DIR/ps-reads"
    export DP_STUB_WORKER_READS=100000
    started=$SECONDS
    out=$(DP_QUIET_WAIT=3 list_run_processes)
    took=$((SECONDS - started))
    check "a worker that stays is listed after the bound" has "kr-worker" "$out"
    check "the log says the poll stopped at its bound" has "the bound of 3 s passed" "$out"
    check "the poll's default bound is 60 s (an observation window, not a promise)" has 'DP_QUIET_WAIT:-60' "$(cat "$DP_DIR/leg-run.sh")"
    check "the bound was waited" test "$took" -ge 3
    check "and no longer than the bound and a read" test "$took" -lt 12
    # A read that shows nothing ends the poll; a final read that then shows a process is not a bound.
    echo 0 >"$DP_STUB_DIR/ps-reads"
    export DP_STUB_WORKER_READS=100000 DP_STUB_QUIET_AT=1
    started=$SECONDS
    out=$(DP_QUIET_WAIT=30 list_run_processes)
    took=$((SECONDS - started))
    unset DP_STUB_QUIET_AT
    check "the poll stopped on the quiet read, at once" test "$took" -lt 10
    check "the process of the final read is listed" has "kr-worker" "$out"
    check "the log does not say that the bound passed after a shorter wait" lacks "the bound of 30 s passed" "$out"
    check "the log says that a read showed nothing and the final read shows a process" has "the poll stopped on a read that showed nothing, and the final read shows a process" "$out"
    check "nothing was signalled" lacks "kill" "$(calls)"
}

# The leg's own readers name the folders in their arguments; a table taken while they ran holds them
# (the table of the hosted run held both lines below). They are no browser and no leftover process.
c_leg_run_own_awk() {
    begin || return
    local out pid
    leg_functions table
    answer ps "98468 59517   891 awk -v p $RUN/profiles
98631 59517   891 awk -v r $RUN
59891     1 59891 /bin/kr-worker --session x --runtime-dir $RUN/r --state-dir $RUN/s"
    out=$(report_remaining_browsers)
    check "no browser process remains where only the leg's own awk names the profile folders" lacks "BROWSER PROCESSES REMAIN" "$out"
    check "the profile folders' listing is empty" is_empty_file "$EVID/after-close-processes.txt"
    out=$(naming_processes "$RUN")
    check "the process that names the run folder is listed" has "59891" "$out"
    check "the leg's own awk is not listed beside it" lacks "awk -v" "$out"
    answer ps "98470 59517   891 awk -v p $RUN/profiles/chromium"
    pid=$(browser_main_line chromium | awk '{print $1}')
    check "the leg's own awk is not a browser's main process" test -z "$pid"
    answer ps "98470 59517   891 awk -v p $RUN/profiles/chromium
70001 70000 70000 /x/chromium --type=renderer --user-data-dir=$RUN/profiles/chromium
70000 59896 59896 /x/chromium --user-data-dir=$RUN/profiles/chromium"
    pid=$(browser_main_line chromium | awk '{print $1}')
    check "a real browser's main process is found beside the leg's awk" test "$pid" = 70000
    out=$(report_remaining_browsers)
    check "a real browser process that remains is still reported" has "BROWSER PROCESSES REMAIN" "$out"
    check "and listed" has "70000" "$(cat "$EVID/after-close-processes.txt")"
}

# A process table that could not be read is unknown, never "nothing remains": the poll goes on to its
# bound, the listings say UNKNOWN and the run's status is set.
c_leg_run_unknown_table() {
    begin || return
    local out rc started took
    leg_functions unknown
    : >"$DP_STUB_DIR/answer-ps"
    printf '%s\n' 1 >"$DP_STUB_DIR/status-ps"
    out=$(naming_processes "$RUN"); rc=$?
    check "a failed read fails the listing" test "$rc" = 1
    check "and says the table could not be read" has "THE PROCESS TABLE COULD NOT BE READ" "$out"
    status=0
    started=$SECONDS
    DP_QUIET_WAIT=3 list_run_processes >"$C/unknown.out" 2>&1
    took=$((SECONDS - started))
    out=$(cat "$C/unknown.out")
    check "the poll did not take a failed read for a quiet table" test "$took" -ge 3
    check "the final listing says UNKNOWN" has "UNKNOWN" "$(cat "$EVID/processes-naming-the-run.txt")"
    check "the log does not call the listing a read of what remains" lacks "(read, not ended)" "$out"
    check "the log says why the poll stopped" has "THE PROCESS TABLE COULD NOT BE READ" "$out"
    check "the run's status is set" test "$status" = 6
    out=$(report_remaining_browsers)
    check "the after-close listing says UNKNOWN and does not claim a clean table" has "UNKNOWN" "$out"
    check "and says nothing of remaining browsers" lacks "BROWSER PROCESSES REMAIN" "$out"
    check "the heading does not claim that the browsers were closed (a browser may not have been)" lacks "were closed" "$out"
}

# The end of the run keeps the status that the run itself set: an unreadable table at the end of the
# browsers' step (status 6, set inside main) is not lost when main returns 0, and a status that main
# returned (the first failure) is not replaced by a later unknown read.
c_leg_run_status_kept() {
    begin || return
    local out rc
    leg_functions kept
    : >"$DP_STUB_DIR/answer-ps"
    printf '%s\n' 1 >"$DP_STUB_DIR/status-ps"
    out=$( (report_remaining_browsers >/dev/null; printf '%s\n' 0 >"$DP_STUB_DIR/status-ps"; answer ps '1 0 1 /sbin/launchd'; (exit 0); cleanup) 2>&1 ); rc=$?
    check "an unreadable table when the browsers' step ended: status 6 stays when main returned 0" test "$rc" = 6
    check "the end line says 6" has "== exit status 6" "$out"
    out=$( (report_remaining_browsers >/dev/null; printf '%s\n' 0 >"$DP_STUB_DIR/status-ps"; answer ps '1 0 1 /sbin/launchd'; (exit 5); cleanup) 2>&1 ); rc=$?
    check "a status that main returned is the first failure and is kept over the later unknown read" test "$rc" = 5
    out=$( (answer ps '1 0 1 /sbin/launchd'; (exit 4); cleanup) 2>&1 ); rc=$?
    check "a status that main returned is the run's status" test "$rc" = 4
    out=$( (answer ps '1 0 1 /sbin/launchd'; (exit 0); cleanup) 2>&1 ); rc=$?
    check "a run with no failure ends with status 0" test "$rc" = 0
}

# The report tells a list that was empty from a list that was never read (an early stop writes none).
c_leg_run_report_words() {
    begin || return
    local text
    leg_functions reportwords
    text=$(report)
    check "no list was read: each of the three says so" test "$(printf '%s\n' "$text" | grep -c '^not read$')" = 3
    check "and none is called empty" lacks "none" "$text"
    : >"$EVID/after-close-processes.txt"; : >"$EVID/after-close-groups.txt"; : >"$EVID/processes-naming-the-run.txt"
    text=$(report)
    check "three empty lists: each says none" test "$(printf '%s\n' "$text" | grep -c '^none$')" = 3
    check "and none is called unread" lacks "not read" "$text"
    printf '%s\n' "70000 59896 70000 /x/chromium" >"$EVID/after-close-processes.txt"
    text=$(report)
    check "a list that holds a process shows it" has "70000 59896 70000 /x/chromium" "$text"
    check "the other two lists still say none" test "$(printf '%s\n' "$text" | grep -c '^none$')" = 2
}

# The end of the run for a recorded session: close_fixture <name> sets the leg's variables and the
# stubs. The command line's stub answers `list` from list-answer (and from list-after once a close
# was asked for), and records whether the release file was there when `close` ran.
close_fixture() {
    leg_functions "$1"
    : >"$DP_STUB_LOG"
    RUN_STARTED=1; session_id=s-1; display=7; shell_pid=900; shell_pgid=900; dpid=""
    export RELEASE_FILE=$RUN/release
    cat >"$DP_STUBS/kr" <<'KR_STUB'
#!/bin/sh
printf 'kr %s\n' "$*" >>"$DP_STUB_LOG"
case "$1" in
    list) cat "$DP_STUB_DIR/list-answer" ;;
    close)
        if [ -e "$RELEASE_FILE" ]; then echo "release-present-at-close yes" >>"$DP_STUB_LOG"; else echo "release-present-at-close no" >>"$DP_STUB_LOG"; fi
        [ -f "$DP_STUB_DIR/list-after" ] && cp "$DP_STUB_DIR/list-after" "$DP_STUB_DIR/list-answer"
        if [ -f "$DP_STUB_DIR/close-fails" ]; then echo "the daemon refused the close" >&2; exit 5; fi
        echo "session s-1 is closing" ;;
esac
exit 0
KR_STUB
    chmod +x "$DP_STUBS/kr"
    printf '%s\n' '{"sessions":[{"session_id":"s-0","state":"closed"},{"session_id":"s-1","state":"live"}]}' >"$DP_STUB_DIR/list-answer"
    printf '%s\n' '{"sessions":[{"session_id":"s-0","state":"closed"},{"session_id":"s-1","state":"closing"}]}' >"$DP_STUB_DIR/list-after"
    answer ps "900 900 /bin/bash half.sh
59891 1 59891 /bin/kr-worker --runtime-dir $RUN/r"
    printf '%s\n' "70000 59896 70000 /x/chromium --user-data-dir=$RUN/profiles/chromium" >"$EVID/after-close-processes.txt"
    printf '%s\n' "chromium: COMPLETE yes" >"$EVID/chromium-verdict.txt"
}

line_of() { grep -n -m 1 -F -- "$1" "$DP_STUB_LOG" | cut -d: -f1; }

# The explicit close starts the closure: the shell is still held when `kr close` runs (the release
# comes after the answer), the list asks for closed sessions and picks the recorded session, and the
# log says what the command answered, not a fixed sentence.
c_leg_run_close_order() {
    begin || return
    local out rc
    close_fixture order
    out=$( (exit 0); DP_QUIET_WAIT=1 cleanup 2>&1 ); rc=$?
    check "the run ends with status 0" test "$rc" = 0
    check "the list was asked for closed sessions too" has "kr list --json --include-closed" "$(calls)"
    check "the close was asked for (the other session's closed state did not count)" has "kr close 7" "$(calls)"
    check "the group was read before the close" test "$(line_of 'ps -axo pid=,pgid=,command=')" -lt "$(line_of 'kr close 7')"
    check "the shell was still held when the close ran" has "release-present-at-close no" "$(calls)"
    check "the shell is released after the close" test -e "$RUN/release"
    check "the state before the close is in the log" has "state before the close: live" "$out"
    check "the command line's own answer is in the log" has "the close command answered: session s-1 is closing" "$out"
    check "the state after the close is in the log" has "state after the close: closing" "$out"
    check "no fixed sentence says the command line closed it" lacks "closed by the command line" "$out"
    check "the report holds the browsers that remained after the close" has "chromium" "$(cat "$EVID/report.txt" 2>/dev/null)"
    check "the report holds the processes that still named the run folder" has "kr-worker" "$(cat "$EVID/report.txt" 2>/dev/null)"
    check "the report does not claim that the browsers were closed" lacks "were closed" "$(cat "$EVID/report.txt" 2>/dev/null)"
    # Only the live session is listed: the shell is still held when the close runs, and is released after.
    close_fixture liveonly
    printf '%s\n' '{"sessions":[{"session_id":"s-1","state":"live"}]}' >"$DP_STUB_DIR/list-answer"
    printf '%s\n' '{"sessions":[{"session_id":"s-1","state":"closing"}]}' >"$DP_STUB_DIR/list-after"
    out=$( (exit 0); DP_QUIET_WAIT=1 cleanup 2>&1 ); rc=$?
    check "only the live session listed: the run ends with status 0" test "$rc" = 0
    check "only the live session listed: the close was asked for" has "kr close 7" "$(calls)"
    check "only the live session listed: the shell was still held when the close ran" has "release-present-at-close no" "$(calls)"
    check "only the live session listed: the shell was not released before the close" lacks "release-present-at-close yes" "$(calls)"
    check "only the live session listed: the shell is released after the close" test -e "$RUN/release"
    # A close that the command line refuses: its words and status, and the run's status.
    close_fixture refused
    : >"$DP_STUB_DIR/close-fails"
    out=$( (exit 0); DP_QUIET_WAIT=1 cleanup 2>&1 ); rc=$?
    check "a refused close sets the run's status" test "$rc" = 6
    check "the log says the close failed, with its status" has "THE CLOSE COMMAND FAILED (status 5)" "$out"
    check "and with the command line's words" has "the daemon refused the close" "$out"
    check "and does not say the session closed" lacks "closed by the command line" "$out"
    check "the shell is released after the failed close too" test -e "$RUN/release"
}

# A session that the product has already begun to close (its list state is closing or closed, whatever
# another session's state is) is not closed again by the leg, and the log says whose closure it was.
c_leg_run_close_earlier() {
    begin || return
    local out rc state
    for state in closing closed; do
        close_fixture "earlier-$state"
        printf '%s\n' "{\"sessions\":[{\"session_id\":\"s-0\",\"state\":\"live\"},{\"session_id\":\"s-1\",\"state\":\"$state\"}]}" >"$DP_STUB_DIR/list-answer"
        out=$( (exit 0); DP_QUIET_WAIT=1 cleanup 2>&1 ); rc=$?
        check "$state: the run ends with status 0" test "$rc" = 0
        check "$state: the list asked for closed sessions too" has "kr list --json --include-closed" "$(calls)"
        check "$state: the leg does not close it again" lacks "kr close" "$(calls)"
        check "$state: the log says the session was already $state" has "SESSION WAS ALREADY $state WHEN THE LEG READ IT" "$out"
        check "$state: the log gives the state before the close" has "state before the close: $state" "$out"
        check "$state: the shell is released" test -e "$RUN/release"
    done
}

# What the group guard refuses or cannot read holds the shell: the close is not asked for and the shell
# is not released, since its exit would make the product stop the group and what is in it.
c_leg_run_close_held() {
    begin || return
    local out rc
    close_fixture foreign
    printf '%s\n' '{"sessions":[{"session_id":"s-1","state":"live"}]}' >"$DP_STUB_DIR/list-answer"
    answer ps "900 900 /bin/bash half.sh
905 900 /bin/waiting-child 1"
    out=$( (exit 0); DP_QUIET_WAIT=1 cleanup 2>&1 ); rc=$?
    check "a foreign process in the group: the run's status is set" test "$rc" != 0
    check "the stop is named" has "STOP GROUP HOLDS A FOREIGN PROCESS" "$out"
    check "no close was asked for" lacks "kr close" "$(calls)"
    check "the shell is not released" test ! -e "$RUN/release"
    check "the log says the shell is held" has "THE SHELL IS HELD" "$out"
    close_fixture unread
    printf '%s\n' '{"sessions":[{"session_id":"s-1","state":"live"}]}' >"$DP_STUB_DIR/list-answer"
    : >"$DP_STUB_DIR/answer-ps"
    printf '%s\n' 1 >"$DP_STUB_DIR/status-ps"
    out=$( (exit 0); DP_QUIET_WAIT=1 cleanup 2>&1 ); rc=$?
    check "an unreadable group: the run's status is set" test "$rc" != 0
    check "the unread table is named" has "STOP THE PROCESS TABLE COULD NOT BE READ" "$out"
    check "no close was asked for (unread)" lacks "kr close" "$(calls)"
    check "the shell is not released (unread)" test ! -e "$RUN/release"
}

# A daemon whose end is not confirmed sets the run's status, and keeps an earlier status.
c_leg_run_close_daemon() {
    begin || return
    local out rc
    close_fixture daemon
    printf '%s\n' '{"sessions":[{"session_id":"s-1","state":"closing"}]}' >"$DP_STUB_DIR/list-answer"
    dpid=4242
    answer ps "4242 $DAEMON --runtime-dir $RUN/r --state-dir $RUN/s"
    out=$( (exit 0); DP_END_WAIT=1 DP_QUIET_WAIT=1 cleanup 2>&1 ); rc=$?
    check "a daemon that does not end sets the run's status" test "$rc" = 6
    check "the stop is named" has "STOP daemon 4242 did not end" "$out"
    check "the report does not say that its listing came after the daemon's end" lacks "after the daemon's end" "$(cat "$EVID/report.txt" 2>/dev/null)"
    out=$( (exit 4); DP_END_WAIT=1 DP_QUIET_WAIT=1 cleanup 2>&1 ); rc=$?
    check "an earlier status is kept" test "$rc" = 4
}

# The worker of the session: its number goes to the evidence, and a refusal goes to the log as well.
c_leg_run_worker_child() {
    begin || return
    local out rc
    leg_functions workerchild
    dpid=400
    answer ps '  500   400 /w/kr-worker --x
  502   400 /bin/other'
    WORKER=/w/kr-worker
    out=$(worker_child_evidence); rc=$?
    check "a worker that is the daemon's child: accepted" test "$rc" = 0
    check "its number is in the evidence" test "$(cat "$EVID/worker-child.txt")" = 500
    dpid=999
    out=$(worker_child_evidence); rc=$?
    check "no worker of the daemon: refused" test "$rc" = 1
    check "the stop is in the log" has "STOP NO WORKER IS A CHILD OF THE DAEMON" "$out"
    check "the stop is in the evidence" has "STOP NO WORKER IS A CHILD OF THE DAEMON" "$(cat "$EVID/worker-child.txt")"
}

# Each browser's process group is recorded at the capture, and after both closed the members of those
# groups are listed (a helper whose arguments do not name the profile folder is found that way). A
# browser in the session shell's own group has no group of its own: nothing is listed for it.
c_leg_run_browser_groups() {
    begin || return
    local out rc
    leg_functions groups
    dpid=59000; shell_pgid=59896
    : >"$RUN/ready-chromium"; : >"$RUN/closed-chromium"
    printf '\211PNG\r\n\032\n' >"$EVID/chromium-window.png"
    cp "$EVID/chromium-window.png" "$EVID/chromium-screen.png"
    answer peekaboo '{"data":{"windows":[{"window_id":7}]}}'
    answer ps "59896 59000 59896 /bin/bash half.sh
70000 59896 70000 /x/chromium --user-data-dir=$RUN/profiles/chromium
70001 70000 70000 /x/chromium --type=renderer --user-data-dir=$RUN/profiles/chromium
70003 70000 70000 /x/chromium-helper --type=gpu-process"
    DP_PAGE_WAIT=5 capture chromium >"$C/groups.out" 2>&1; rc=$?
    check "the browser is complete" test "$rc" = 0
    check "its process group is recorded" test "$(cat "$EVID/chromium-group.txt" 2>/dev/null)" = 70000
    out=$(report_remaining_browsers)
    check "the listing by the profile folder holds the main process" has "70000 59896" "$out"
    check "the members of the browser's group are listed" has "70003" "$out"
    check "the helper is listed under the group's heading" has "chromium-helper" "$(cat "$EVID/after-close-groups.txt" 2>/dev/null)"
    check "browser processes are reported as remaining" has "BROWSER PROCESSES REMAIN" "$out"
    check "no bare awk or session shell line is in the group listing" lacks "half.sh" "$(cat "$EVID/after-close-groups.txt" 2>/dev/null)"
    # A browser in the session shell's own group.
    leg_functions shared
    dpid=59000; shell_pgid=59896
    printf '%s\n' 59896 >"$EVID/firefox-group.txt"
    out=$(report_remaining_browsers)
    check "a browser in the shell's group: the group is not listed" lacks "half.sh" "$out"
    check "and the log says the group is shared" has "shares the session shell's group" "$out"
}

CASES="c_start_env_allow c_start_env_stand_in c_no_marker c_peekaboo_grant c_receipt_listed c_receipt_bound c_receipt_desktop_id c_window_list_form c_window_listed c_worker_child c_chain c_identity c_group_numbers c_group_above_1 c_group_foreign c_group_unknown c_daemon_number_form c_daemon_number c_daemon_ends c_daemon_other c_daemon_ignores_end c_daemon_changed c_daemon_survives c_daemon_unknown c_chromium_revision c_firefox_revision c_picture_exists c_picture_png c_private_dir_form c_private_dir_owner c_private_dir_mode c_binding c_bounded c_leg_run_no_session c_leg_run_marked c_leg_run_modes c_leg_run_not_private c_leg_run_daemon_words c_node_scripts_load c_node_refuses_foreign_package c_leg_run_script_words c_leg_run_own_awk c_leg_run_worker_ends c_leg_run_unknown_table c_leg_run_status_kept c_leg_run_report_words c_leg_run_close_order c_leg_run_close_earlier c_leg_run_close_held c_leg_run_close_daemon c_leg_run_worker_child c_leg_run_browser_groups c_scan c_scan_refusal_stops"

# guard tag = the case that must notice its removal
ROWS="allow-launchd-unset=c_start_env_allow stand-in-unset=c_start_env_stand_in no-marker=c_no_marker peekaboo-grant-missing=c_peekaboo_grant receipt-listed=c_receipt_listed receipt-bound=c_receipt_bound receipt-desktop-id=c_receipt_desktop_id window-list-form=c_window_list_form window-listed=c_window_listed worker-child=c_worker_child chain-reaches-daemon=c_chain identity-complete=c_identity group-numbers=c_group_numbers group-above-1=c_group_above_1 group-foreign=c_group_foreign daemon-number-form=c_daemon_number_form daemon-number=c_daemon_number daemon-args=c_daemon_other daemon-args-again=c_daemon_changed chromium-revision=c_chromium_revision firefox-revision=c_firefox_revision picture-exists=c_picture_exists picture-png=c_picture_png private-dir-form=c_private_dir_form private-dir-owner=c_private_dir_owner private-dir-mode=c_private_dir_mode leg-private-dirs=c_leg_run_not_private page-failed-mark=c_leg_run_script_words script-ended=c_leg_run_script_words script-words=c_leg_run_script_words own-awk=c_leg_run_own_awk wait-for-workers=c_leg_run_worker_ends group-table-read=c_group_unknown daemon-survives=c_daemon_survives table-read=c_leg_run_unknown_table list-includes-closed=c_leg_run_close_order release-after-close=c_leg_run_close_order hold-on-refusal=c_leg_run_close_held own-group=c_leg_run_browser_groups status-kept=c_leg_run_status_kept daemon-read-first=c_daemon_unknown daemon-read-after-term=c_daemon_unknown daemon-read-after-kill=c_daemon_unknown"

# ---- drivers --------------------------------------------------------------------------------

run_case() { # run_case <case> <folder under test> <row label>: output in $WORK/<row>.<case>.out
    ( CASE=$1; DP_DIR=$2; ROW=$3; export DP_DIR; "$1" ) >"$WORK/$3.$1.out" 2>&1
}

do_cases() {
    local c passed=0 failed=0 oks fails
    echo "== cases"
    for c in $CASES; do
        run_case "$c" "$HERE" plain
        oks=$(grep -c '^ok ' "$WORK/plain.$c.out")
        fails=$(grep -c -E '^(ASSERT|SETUP) FAILED' "$WORK/plain.$c.out")
        if [ "$fails" = 0 ] && [ "$oks" -gt 0 ]; then
            passed=$((passed + 1)); echo "case $c: passed ($oks assertions)"
        else
            failed=$((failed + 1)); echo "case $c: FAILED"; grep -E '^(ASSERT|SETUP) FAILED|^[^o].*' "$WORK/plain.$c.out" | head -8
        fi
    done
    echo "CASES: $passed passed, $failed failed"
    [ "$failed" = 0 ]
}

build_ok() { # build_ok <folder>: every script of the copy still parses
    local f
    for f in "$1"/*.sh; do bash -n "$f" 2>/dev/null || return 1; done
    for f in "$1"/*.py; do "$PY" -I -c 'import ast, sys; ast.parse(open(sys.argv[1]).read())' "$f" 2>/dev/null || return 1; done
}

do_rows() {
    # shellcheck disable=SC2086
    local pair tag case folder killed=0 limit=0 notbuilt=0 survivors="" expected_notbuilt=0 listed found
    echo "== rows"
    # every tagged line has a row, and every row a tagged line
    listed=$("$PY" -I "$HERE/mutate.py" list "$HERE" | awk '{print $2}' | sort | tr '\n' ' ')
    found=$(for pair in $ROWS; do echo "${pair%%=*}"; done | sort | tr '\n' ' ')
    if [ "$listed" != "$found" ]; then echo "ROWS: the guard tags and the rows differ: [$listed] [$found]"; return 1; fi
    for pair in $ROWS; do
        tag=${pair%%=*}; case=${pair#*=}
        folder=$WORK/rows/$tag
        mkdir -p "$folder"
        cp "$HERE"/*.sh "$HERE"/*.py "$folder"/
        if ! "$PY" -I "$HERE/mutate.py" remove "$folder" "$tag" >/dev/null 2>&1 || ! build_ok "$folder" || ! "$PY" -I "$HERE/scan.py" "$folder" >/dev/null; then
            notbuilt=$((notbuilt + 1)); echo "row $tag: NOT BUILT"; survivors="$survivors $tag(not built)"; continue
        fi
        [ -f "$WORK/plain.$case.out" ] || run_case "$case" "$HERE" plain
        if grep -q -E '^(ASSERT|SETUP) FAILED' "$WORK/plain.$case.out"; then
            echo "row $tag: BASELINE RED, the unmutated $case fails"; survivors="$survivors $tag(baseline red)"; continue
        fi
        run_case "$case" "$folder" "row-$tag"
        if grep -q "^ASSERT FAILED $case:" "$WORK/row-$tag.$case.out"; then
            killed=$((killed + 1)); echo "row $tag: killed by $case: $(grep -m1 "^ASSERT FAILED $case:" "$WORK/row-$tag.$case.out" | cut -c1-110)"
        else
            echo "row $tag: SURVIVED $case"; survivors="$survivors $tag"
        fi
    done
    # a bypass added to the library is refused by the scan and never run
    folder=$WORK/rows/bypass-added
    mkdir -p "$folder"
    cp "$HERE"/*.sh "$HERE"/*.py "$folder"/
    printf '%s\n' 'kill 1' >>"$folder/leg-guards.sh"
    if "$PY" -I "$HERE/scan.py" "$folder" >/dev/null; then
        echo "row bypass-added: SURVIVED the scan"; survivors="$survivors bypass-added"
    else
        expected_notbuilt=1; notbuilt=$((notbuilt + 1)); echo "row bypass-added: not built (refused by the scan, as intended)"
    fi
    echo "ROWS: killed $killed, limit $limit, not built $notbuilt (the bypass row is one), survivors:${survivors:- none}"
    [ -z "$survivors" ] && [ "$expected_notbuilt" = 1 ] && [ "$killed" = "$(echo $ROWS | wc -w | tr -d ' ')" ]
}

status=0
case "$mode" in
    cases) do_cases || status=1 ;;
    rows) do_rows || status=1 ;;
    all) do_cases || status=1; do_rows || status=1 ;;
esac
echo "== check exit status $status"
exit "$status"
