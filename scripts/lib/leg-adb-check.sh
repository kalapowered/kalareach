#!/usr/bin/env bash
# Shows that the capture-silenced leg's one adb client and the launcher that holds its adb server do
# what they promise:
#
#   bash scripts/lib/leg-adb-check.sh
#   KR_LEG_NAMESPACE=1 bash scripts/lib/leg-adb-check.sh      (inside a process namespace of its own)
#
# The client (leg-adb.py) runs against a stand-in for the real adb that records its arguments and its
# environment. The cases show that every form the leg sends reaches the real adb as the server's
# address, the adopted transport id and the verb, with a fixed environment and no `-s`; that every
# other form, a missing or malformed file in the leg's folder, and every call before the device was
# adopted or after the server ended is refused with status 95 before anything runs; that adoption
# keeps the id of the one listed device, once, and refuses every other list; and that the client
# imports nothing from its caller's folders.
#
# The launcher (leg-server.py) starts a server on a socket of its own and keeps the socket after the
# server ends. Its cases start it, signal it and end its stand-in server, so they run only where
# KR_LEG_NAMESPACE=1 says that the process table is the job's own (a build host's `bwrap
# --unshare-pid` with `setsid -w`); elsewhere they are reported as skipped. The cases show that the
# server gets the socket and the fixed environment, that a signal to the launcher changes nothing,
# that the end of its standard input sends the server one TERM and no more, and what it writes when
# the server ends, does not end or does not start, also when it cannot write. The cases S read this
# machine's own `ps` for a process of their own and start and signal nothing, so they run everywhere. The
# cases that wait on a stand-in until a bound ends it (the client's bound on a list that does not answer,
# R1: the call script's reads of the application's result) and J (the driver's signals go through job
# numbers: a process that is no job of this shell is not signalled, not even one that holds the number of
# a job that has ended) run only in the namespace, like the launcher's. It exits non-zero if any case does
# not hold.
set -uo pipefail
# No locale is set by the caller: a read of a start is in this machine's own form only where the call script sets LC_ALL=C.
unset LC_ALL

here="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
wrap_prog="$here/scripts/lib/leg-adb.py"
hold_prog="$here/scripts/lib/leg-server.py"
namespace="${KR_LEG_NAMESPACE:-0}"
work="$(mktemp -d "${TMPDIR:-/tmp}/kr-leg-adb-check.XXXXXX")"
hpid=""
# Signals a job of THIS shell, by its job number. A bare process number could name another process once bash has
# reaped its child (bash reaps an asynchronous job as soon as it ends, before any `wait`), so every signal of this
# driver goes through `kill %n`, which bash checks against its own table of jobs: for a job that has ended it sends
# nothing (`kill_pid` in bash's jobs.c skips a process that is not alive, "to avoid the pid recycling problem"), and
# for a number that is no job it fails. The number is read from the table at the moment of the signal, and this
# function starts no job, so the number cannot name another one. A process that is not a job of this shell is never
# signalled, whatever its process number. Returns 1 when nothing was signalled for want of a job.
kill_job() { # <signal name> <process number of a job of this shell>
    local job
    job="$(jobs -l | awk -v pid="$2" '$2 == pid { n = $1; gsub(/[^0-9]/, "", n); print n; exit }')"
    [ -n "$job" ] || return 1
    kill -s "$1" "%$job" 2>/dev/null
}
cleanup() {
    # The launcher of the case that is running is this shell's own job.
    if [ -n "$hpid" ]; then kill_job KILL "$hpid"; fi
    exec 8>&-
    rm -rf "${work:?}"
}
trap cleanup EXIT

failures=0
ran=0
skipped=0
check() { # <name> <0|1> <why it did not hold>
    ran=$((ran + 1))
    if [ "$2" = 1 ]; then
        printf 'ok   %s\n' "$1"
    else
        printf 'FAIL %s: %s\n' "$1" "$3"
        failures=$((failures + 1))
    fi
}
# <name> <what it was> <what it should be>
same() {
    if [ "$2" = "$3" ]; then check "$1" 1 ""; else check "$1" 0 "got [$(printf '%s' "$2" | tr '\n' '|')], wanted [$(printf '%s' "$3" | tr '\n' '|')]"; fi
}
# 1 when the path exists, else 0.
exists() { if [ -e "$1" ]; then echo 1; else echo 0; fi; }
# The number of lines of a file, 0 when there is none.
lines_of() { if [ -f "$1" ]; then wc -l <"$1" | tr -d ' '; else echo 0; fi; }
# KR_LEG_ONLY, a comma list of H, H10, L1, L2, R1 and J, limits a run in the namespace to those groups of cases (the
# mutant runs use it to run only the group a row names); with it unset every group runs.
ns_group() { # <group>: 0 when the group runs
    if [ -z "${KR_LEG_ONLY:-}" ]; then return 0; fi
    case ",$KR_LEG_ONLY," in *",$1,"*) return 0 ;; esac
    printf 'skip %s: KR_LEG_ONLY names other groups\n' "$1"
    skipped=$((skipped + 1))
    return 1
}
need_namespace() { # <case name>: 0 when the case may run
    if [ "$namespace" = 1 ]; then return 0; fi
    printf 'skip %s: it starts the launcher and signals, so it runs only with KR_LEG_NAMESPACE=1\n' "$1"
    skipped=$((skipped + 1))
    return 1
}

# The stand-in for the real adb. Called with `-L` it is the server: it records its arguments, its
# process number and its environment, then hands over to the stand-in's Python half. Any other call
# is a client call: it records the arguments and the environment, and answers a device list from the
# file `list` (status from `list-status`); a call that holds a line of the file `hang` waits 30 s first.
cat >"$work/stub.sh" <<'STUB'
#!/usr/bin/env bash
d="$(cd "$(dirname "$0")" && pwd)"
record_env() { env | grep -v -E '^(_|PWD|SHLVL|OLDPWD)=' | LC_ALL=C sort >"$d/env"; }
if [ "${1:-}" = -L ]; then
    printf '%s\n' "$*" >"$d/argv"
    echo "$$" >"$d/stub-pid"
    record_env
    exec python3 -I "$d/standin.py" "$d" "$@"
fi
printf '%s\n' "$*" >>"$d/calls"
printf 'adb %s\n' "$*" >>"$d/order"
record_env
# A call whose words hold a line of the file `hang` waits 30 s as one process (the caller's bound ends it) and then
# answers as it would have, so that a caller with no bound takes the answer.
if [ -f "$d/hang" ] && printf '%s\n' "$*" | grep -q -F -f "$d/hang"; then
    case "$*" in
        *"devices -l") answer="$(cat "$d/list" 2>/dev/null)" ;;
        *pidof*) answer=1234 ;;
        *) answer="" ;;
    esac
    exec python3 -I -c 'import sys, time
time.sleep(30)
print(sys.argv[1])' "$answer"
fi
case "$*" in
    *"devices -l")
        if [ -f "$d/list" ]; then cat "$d/list"; fi
        if [ -f "$d/list-status" ]; then exit "$(cat "$d/list-status")"; fi
        ;;
    *pidof*) echo 1234 ;;
    *"getprop sys.boot_completed"*) echo 1 ;;
    *"getprop ro.boot.qemu.avd_name"*) cat "$d/avd-name" 2>/dev/null ;;
esac
exit 0
STUB
# The server's half: it checks that the socket it was given listens on the loopback and is the socket
# whose number is in `port`, records the dispositions of the four signals the launcher handles, and
# then waits for `go` (status 3) or for a TERM, as the case's `mode` says: plain (a TERM ends it),
# record-term (each TERM is logged, it ends 3 s after the first), ignore-term (each TERM is logged).
cat >"$work/standin.py" <<'PYTHON'
import os
import signal
import socket
import sys
import time

rec = sys.argv[1]
args = sys.argv[2:]


def put(name, text):
    with open(os.path.join(rec, name), "w") as handle:
        handle.write(text)


def mode_word():
    try:
        with open(os.path.join(rec, "mode")) as handle:
            return handle.read().strip()
    except OSError:
        return "plain"


good = False
try:
    held = socket.socket(fileno=int(args[1].split(":")[1]))
    wanted = open(os.path.join(rec, "..", "leg", "port")).read().strip()
    host, port = held.getsockname()[:2]
    good = host == "127.0.0.1" and str(port) == wanted and held.getsockopt(socket.SOL_SOCKET, socket.SO_ACCEPTCONN) == 1
except (OSError, ValueError, IndexError):
    good = False
put(
    "sigs",
    " ".join(
        name + "=" + ("ignored" if signal.getsignal(getattr(signal, name)) == signal.SIG_IGN else "default")
        for name in ("SIGTERM", "SIGHUP", "SIGINT", "SIGQUIT")
    ),
)
put("acceptfd-ok", "1" if good else "0")
mode = mode_word()
first = []


def on_term(signum, frame):
    with open(os.path.join(rec, "terms"), "a") as handle:
        handle.write("TERM\n")
    if not first:
        first.append(time.monotonic())


if mode in ("record-term", "ignore-term"):
    signal.signal(signal.SIGTERM, on_term)
began = time.monotonic()
while True:
    if os.path.exists(os.path.join(rec, "go")):
        sys.exit(3)
    if mode == "record-term" and first and time.monotonic() - first[0] >= 3:
        sys.exit(0)
    if time.monotonic() - began > 120:
        sys.exit(4)
    time.sleep(0.1)
PYTHON
# The stand-in emulator, for the cases that run the call script's start and end. It records its
# environment, whether descriptor 8 reached it and, last, its words (that file shows the rest is
# written), then waits for `emu-go`. `emu-mode` says what a TERM does: plain (the default action: it
# ends), record-term (it logs the TERM and ends) or ignore-term (it logs the TERM and goes on).
cat >"$work/emulator-standin.sh" <<'EMU'
#!/usr/bin/env bash
d="$(cd "$(dirname "$0")/../.." && pwd)"
mode=plain
[ ! -f "$d/rec/emu-mode" ] || mode="$(cat "$d/rec/emu-mode")"
on_term() {
    echo TERM >>"$d/rec/emu-terms"
    [ "$mode" = ignore-term ] || exit 0
}
if [ "$mode" != plain ]; then trap on_term TERM; fi
env | LC_ALL=C sort >"$d/rec/emu-env"
if { true >&8; } 2>/dev/null; then echo open >"$d/rec/emu-fd8"; else echo closed >"$d/rec/emu-fd8"; fi
printf '%s\n' "$*" >"$d/rec/emu-argv"
while [ ! -e "$d/rec/emu-go" ]; do sleep 0.2; done
EMU

n=0
cdir=""
status=0
ldir=""
llog=""
# A new case: a folder for the leg (`leg`, what the programs read and write) and one for the
# stand-in's records (`rec`). <wrap> has an adopted id 23, <wrap-fresh> none, <hold> no port either.
new_case() {
    n=$((n + 1))
    cdir="$work/case-$n"
    ldir="$cdir/leg"
    llog="$cdir/leg/refused.log"
    mkdir -p "$cdir/leg" "$cdir/rec" "$cdir/decoy"
    cp "$work/stub.sh" "$cdir/rec/real-adb"
    cp "$work/standin.py" "$cdir/rec/standin.py"
    chmod +x "$cdir/rec/real-adb"
    printf '%s\n' "$cdir/rec/real-adb" >"$cdir/leg/real"
    printf 'emulator-5586\n' >"$cdir/leg/serial"
    case "${1:-wrap}" in
        wrap)
            printf '51234\n' >"$cdir/leg/port"
            printf '23\n' >"$cdir/leg/adopted"
            ;;
        wrap-fresh)
            printf '51234\n' >"$cdir/leg/port"
            ;;
    esac
}
# Runs the client in the case, with the names of other adb servers and devices in its environment.
wrap() { # <words>: sets status; the client's output is in rec/out and rec/err
    (cd "$cdir" && env KR_LEG_DIR="$ldir" ADBHOST=decoy.invalid ANDROID_ADB_SERVER_PORT=5037 \
        ANDROID_ADB_SERVER_ADDRESS=decoy.invalid ADB_SERVER_SOCKET=tcp:decoy.invalid:5037 \
        ANDROID_SERIAL=emulator-5554 ADB_LOCAL_TRANSPORT_MAX_PORT=5599 PYTHONPATH="$cdir/decoy" \
        "$wrap_prog" "$@") >"$cdir/rec/out" 2>"$cdir/rec/err" </dev/null
    status=$?
}
calls() { cat "$cdir/rec/calls" 2>/dev/null; }
want_env() { printf 'ADB_EMU=0\nADB_MDNS=0\nADB_USB=0\nHOME=%s\nPATH=/usr/bin:/bin\n' "$HOME"; }
# What a refusal leaves, as status:the calls the real adb got:lines of the log:lines of stderr. A refusal is status 95,
# nothing reached the real adb, and one line in the log and on stderr. Each case asserts it with its own `same`.
refusal() { printf '%s:%s:%s:%s' "$status" "$(calls | tr '\n' '|')" "$(lines_of "$llog")" "$(lines_of "$cdir/rec/err")"; }
refusal_want="95::1:1"

run_form() { # <form>: one allowed call of the leg
    case "$1" in
        shell) wrap -s emulator-5586 shell echo hi ;;
        exec-out) wrap -s emulator-5586 exec-out cat /sdcard/x ;;
        install) wrap -s emulator-5586 install -r /tmp/a.apk ;;
        uninstall) wrap -s emulator-5586 uninstall to.kala.reach ;;
        push) wrap -s emulator-5586 push /tmp/a /sdcard/a ;;
        logcat) wrap -s emulator-5586 logcat -d -t 5 ;;
        forward) wrap -s emulator-5586 forward --no-rebind tcp:5600 tcp:5600 ;;
        reverse) wrap -s emulator-5586 reverse --no-rebind tcp:5600 tcp:5600 ;;
    esac
}
form_rest() { # <form>: what the real adb gets after the server's address and the id
    case "$1" in
        shell) echo "shell echo hi" ;;
        exec-out) echo "exec-out cat /sdcard/x" ;;
        install) echo "install -r /tmp/a.apk" ;;
        uninstall) echo "uninstall to.kala.reach" ;;
        push) echo "push /tmp/a /sdcard/a" ;;
        logcat) echo "logcat -d -t 5" ;;
        forward) echo "forward --no-rebind tcp:5600 tcp:5600" ;;
        reverse) echo "reverse --no-rebind tcp:5600 tcp:5600" ;;
    esac
}
forms="shell exec-out install uninstall push logcat forward reverse"

# ---- W1: every allowed form reaches the real adb as the server, the id and the verb ----
for form in $forms; do
    new_case wrap
    run_form "$form"
    same "W1 $form: the real adb gets the server's address, the adopted id and the verb, and no -s" "$(calls)" "-H 127.0.0.1 -P 51234 -t 23 $(form_rest "$form")"
    same "W1 $form: the real adb's environment is the fixed one, with none of the caller's adb names" "$(cat "$cdir/rec/env" 2>/dev/null)" "$(want_env)"
    same "W1 $form: status 0 and nothing written to the log" "$status:$(lines_of "$llog")" "0:0"
done
new_case wrap-fresh
wrap --list
same "W1 --list: the real adb gets the server's address and the list request, before any adoption" "$(calls)" "-H 127.0.0.1 -P 51234 devices -l"
same "W1 --list: the fixed environment" "$(cat "$cdir/rec/env" 2>/dev/null)" "$(want_env)"

# ---- W2: each fault alone, with the id adopted and the server alive, so that the gate is not the cause ----
new_case wrap
wrap
same "W2 no words at all" "$(refusal)" "$refusal_want"
new_case wrap
wrap shell echo
same "W2 no -s" "$(refusal)" "$refusal_want"
new_case wrap
wrap -s emulator-5586
same "W2 -s and the serial, no verb" "$(refusal)" "$refusal_want"
new_case wrap
wrap -s emulator-5586 -s emulator-5586 shell echo
same "W2 a second -s" "$(refusal)" "$refusal_want"
new_case wrap
wrap -s emulator-5588 shell echo
same "W2 another serial" "$(refusal)" "$refusal_want"
new_case wrap
wrap -s emulator-5586 shell ""
same "W2 an empty word" "$(refusal)" "$refusal_want"
new_case wrap
wrap --list extra
same "W2 --list with another word" "$(refusal)" "$refusal_want"
new_case wrap
wrap --adopt extra
same "W2 --adopt with another word" "$(refusal)" "$refusal_want"
for option in -H -P -L -a -d -e -t; do
    new_case wrap
    wrap -s emulator-5586 "$option" 127.0.0.1 shell echo
    same "W2 the option $option before the verb" "$(refusal)" "$refusal_want"
done
for verb in kill-server start-server server reconnect usb tcpip connect disconnect pair mdns emu root unroot devices get-state wait-for-device; do
    new_case wrap
    wrap -s emulator-5586 "$verb"
    first_status=$status
    first_calls="$(calls)"
    wrap -s emulator-5586 "$verb" kill
    if [ "$first_status" = 95 ] && [ "$status" = 95 ] && [ -z "$first_calls" ] && [ -z "$(calls)" ] && [ "$(lines_of "$llog")" = 2 ]; then
        check "W2 the verb $verb, alone and with a word, is refused and nothing reaches the real adb" 1 ""
    else
        check "W2 the verb $verb, alone and with a word, is refused and nothing reaches the real adb" 0 "status $first_status and $status, calls [$first_calls][$(calls)], log lines $(lines_of "$llog")"
    fi
done
for verb in pull bugreport sync remount jdwp sideload; do
    new_case wrap
    wrap -s emulator-5586 "$verb" x
    same "W2 the verb $verb, which the leg does not send" "$(refusal)" "$refusal_want"
done
new_case wrap
wrap -s emulator-5586 install /tmp/a.apk
same "W2 install without -r" "$(refusal)" "$refusal_want"
new_case wrap
wrap -s emulator-5586 install -r
same "W2 install -r without a path" "$(refusal)" "$refusal_want"
new_case wrap
wrap -s emulator-5586 install -r a b
same "W2 install -r with two paths" "$(refusal)" "$refusal_want"
new_case wrap
wrap -s emulator-5586 install -g /tmp/a.apk
same "W2 install -g and a path" "$(refusal)" "$refusal_want"
new_case wrap
wrap -s emulator-5586 install -r -g
same "W2 install -r with an option for the path" "$(refusal)" "$refusal_want"
new_case wrap
wrap -s emulator-5586 uninstall
same "W2 uninstall without a name" "$(refusal)" "$refusal_want"
new_case wrap
wrap -s emulator-5586 uninstall -k to.kala.reach
same "W2 uninstall with an option" "$(refusal)" "$refusal_want"
new_case wrap
wrap -s emulator-5586 uninstall -k
same "W2 uninstall with an option alone" "$(refusal)" "$refusal_want"
new_case wrap
wrap -s emulator-5586 uninstall a b
same "W2 uninstall with two names" "$(refusal)" "$refusal_want"
new_case wrap
wrap -s emulator-5586 push /tmp/a
same "W2 push with one word" "$(refusal)" "$refusal_want"
new_case wrap
wrap -s emulator-5586 push /tmp/a /sdcard/a /sdcard/b
same "W2 push with three words" "$(refusal)" "$refusal_want"
new_case wrap
wrap -s emulator-5586 push --sync /tmp/a /sdcard/a
same "W2 push with an option" "$(refusal)" "$refusal_want"
new_case wrap
wrap -s emulator-5586 push --sync /sdcard/a
same "W2 push with an option and one path" "$(refusal)" "$refusal_want"
new_case wrap
wrap -s emulator-5586 push /tmp/a -p
same "W2 push with a path and an option" "$(refusal)" "$refusal_want"
for verb in forward reverse; do
    new_case wrap
    wrap -s emulator-5586 "$verb" --remove tcp:5600
    same "W2 $verb --remove" "$(refusal)" "$refusal_want"
    new_case wrap
    wrap -s emulator-5586 "$verb" --remove-all
    same "W2 $verb --remove-all" "$(refusal)" "$refusal_want"
    new_case wrap
    wrap -s emulator-5586 "$verb" --list
    same "W2 $verb --list" "$(refusal)" "$refusal_want"
    new_case wrap
    wrap -s emulator-5586 "$verb" tcp:5600 tcp:5600
    same "W2 $verb without --no-rebind" "$(refusal)" "$refusal_want"
    new_case wrap
    wrap -s emulator-5586 "$verb" --remove tcp:5600 tcp:5600
    same "W2 $verb --remove with two specs" "$(refusal)" "$refusal_want"
    new_case wrap
    wrap -s emulator-5586 "$verb" --no-rebind localabstract:x tcp:5600
    same "W2 $verb with a local abstract source" "$(refusal)" "$refusal_want"
    new_case wrap
    wrap -s emulator-5586 "$verb" --no-rebind tcp:5600 localabstract:x
    same "W2 $verb with a local abstract target" "$(refusal)" "$refusal_want"
    new_case wrap
    wrap -s emulator-5586 "$verb" --no-rebind tcp:0 tcp:5600
    same "W2 $verb with tcp:0" "$(refusal)" "$refusal_want"
    new_case wrap
    wrap -s emulator-5586 "$verb" --no-rebind tcp:5600 tcp:65536
    same "W2 $verb with tcp:65536" "$(refusal)" "$refusal_want"
    new_case wrap
    wrap -s emulator-5586 "$verb" --no-rebind tcp:12ab tcp:5600
    same "W2 $verb with tcp:12ab" "$(refusal)" "$refusal_want"
    new_case wrap
    wrap -s emulator-5586 "$verb" --no-rebind tcp:5600
    same "W2 $verb with one spec" "$(refusal)" "$refusal_want"
    new_case wrap
    wrap -s emulator-5586 "$verb" --no-rebind tcp:5600 tcp:5600 tcp:5600
    same "W2 $verb with three specs" "$(refusal)" "$refusal_want"
done
# What the leg's folder holds (W0): each fault alone.
leg_fault() { # <name> <file> <content>: the call is a shell call; the file's content is the fault
    new_case wrap
    printf '%s\n' "$3" >"$cdir/leg/$2"
    wrap -s emulator-5586 shell echo
    same "$1" "$(refusal)" "$refusal_want"
}
leg_fault "W0 the port is the shared server's 5037" port 5037
leg_fault "W0 the port is 12ab" port 12ab
leg_fault "W0 the port is 1023" port 1023
leg_fault "W0 the port is 65536" port 65536
# A serial in the folder that is not an emulator's, named by the call too, so that only the folder's word is at fault.
for bad_serial in emulator-55 emulator-55860 emulator-ab12 phone-5586; do
    new_case wrap
    printf '%s\n' "$bad_serial" >"$cdir/leg/serial"
    wrap -s "$bad_serial" shell echo
    same "W0 the serial in the folder is $bad_serial, and the call names it" "$(refusal)" "$refusal_want"
done
new_case wrap
chmod -x "$cdir/rec/real-adb"
wrap -s emulator-5586 shell echo
same "W0 the real adb is not executable" "$(refusal)" "$refusal_want"
new_case wrap
printf './rec/real-adb\n' >"$cdir/leg/real"
wrap -s emulator-5586 shell echo
same "W0 the real adb is a relative path to an executable" "$(refusal)" "$refusal_want"
new_case wrap
printf '%s\n' "$cdir/rec/missing" >"$cdir/leg/real"
wrap -s emulator-5586 shell echo
same "W0 the real adb is a path with no file" "$(refusal)" "$refusal_want"
for name in port serial real; do
    new_case wrap
    : >"$cdir/leg/$name"
    wrap -s emulator-5586 shell echo
    same "W0 the file $name is empty" "$(refusal)" "$refusal_want"
done
# The folder's name is relative to the working folder and is otherwise the whole, valid folder.
new_case wrap
ldir="leg"
wrap -s emulator-5586 shell echo
same "W0 the folder is a relative path to a whole folder" "$(refusal)" "$refusal_want"
new_case wrap
ldir=""
llog="$cdir/none.log"
wrap -s emulator-5586 shell echo
if [ "$status" = 95 ] && [ -z "$(calls)" ]; then check "W0 the folder is empty: refused, nothing reaches the real adb" 1 ""; else check "W0 the folder is empty: refused, nothing reaches the real adb" 0 "status $status, calls [$(calls)]"; fi

# ---- W3: the gate, and the adoption ----
# Every allowed form is refused while the id is absent or malformed and once the server has ended.
while IFS='|' read -r label adopted marker; do
    new_case wrap-fresh
    case "$adopted" in
        NONE) ;;
        EMPTY) : >"$cdir/leg/adopted" ;;
        TWO) printf '23\n24\n' >"$cdir/leg/adopted" ;;
        *) printf '%s\n' "$adopted" >"$cdir/leg/adopted" ;;
    esac
    if [ -n "$marker" ]; then : >"$cdir/leg/$marker"; fi
    leaks=""
    for form in $forms; do
        : >"$cdir/rec/calls"
        run_form "$form"
        if [ "$status" != 95 ] || [ -s "$cdir/rec/calls" ]; then leaks="$leaks $form"; fi
    done
    if [ -z "$leaks" ]; then check "W3 gate, $label: every form is refused and nothing reaches the real adb" 1 ""; else check "W3 gate, $label: every form is refused and nothing reaches the real adb" 0 "let through:$leaks"; fi
done <<'LIST'
the id is absent|NONE|
the id file is empty|EMPTY|
the id is 0|0|
the id is 07x|07x|
the id has nineteen digits|1234567890123456789|
the id file has two lines|TWO|
server-gone exists|23|server-gone
server-unconfirmed exists|23|server-unconfirmed
LIST
new_case wrap-fresh
wrap --list
same "W3 gate: --list runs before the device is adopted" "$status:$(calls)" "0:-H 127.0.0.1 -P 51234 devices -l"

hdr="List of devices attached"
good_line="emulator-5586          device product:sdk_gphone64_arm64 model:sdk_gphone64_arm64 device:emu64a transport_id:41"
# A case with no id yet and a device list for `--adopt` to read.
adopt_case() { # <list text>
    new_case wrap-fresh
    printf '%s\n' "$1" >"$cdir/rec/list"
    wrap --adopt
}
# What a refused adoption leaves, as status:the id file ([text] or -):whether adopted.new is left:the requests:lines
# of the log. A refused adoption is status 95, no id file, no adopted.new, the list as the only request, one log line.
# Each case asserts it with its own `same`.
adoption_seen() {
    printf '%s:%s:%s:%s:%s' "$status" "$(if [ -e "$cdir/leg/adopted" ]; then echo "[$(cat "$cdir/leg/adopted")]"; else echo -; fi)" \
        "$(exists "$cdir/leg/adopted.new")" "$(calls | tr '\n' '|')" "$(lines_of "$llog")"
}
adoption_want="95:-:0:-H 127.0.0.1 -P 51234 devices -l|:1"
adopt_case "$hdr
$good_line"
same "W3 adopt: the one exact line writes its id, 41" "$status:$(cat "$cdir/leg/adopted" 2>/dev/null)" "0:41"
same "W3 adopt: the list was the only request, with the fixed environment" "$(calls)|$(tr '\n' ' ' <"$cdir/rec/env" 2>/dev/null)" "-H 127.0.0.1 -P 51234 devices -l|$(want_env | tr '\n' ' ')"
same "W3 adopt: no file is left beside the id" "$(exists "$cdir/leg/adopted.new")" "0"
wrap -s emulator-5586 shell echo
same "W3 adopt: the next call carries the stored id" "$(calls | tail -1)" "-H 127.0.0.1 -P 51234 -t 41 shell echo"
adopt_case "
$hdr

$good_line

"
same "W3 adopt: blank lines around the one line are not a fault" "$status:$(cat "$cdir/leg/adopted" 2>/dev/null)" "0:41"
adopt_case "$hdr
$good_line
emulator-5588          device product:x model:x device:x transport_id:42"
same "W3 adopt: two device lines" "$(adoption_seen)" "$adoption_want"
adopt_case "$hdr
$good_line
$good_line"
same "W3 adopt: a second line of the same emulator" "$(adoption_seen)" "$adoption_want"
adopt_case "$hdr
emulator-5588          device product:x model:x device:x transport_id:41"
same "W3 adopt: another serial" "$(adoption_seen)" "$adoption_want"
adopt_case "$hdr
emulator-5586          offline product:x model:x device:x transport_id:41"
same "W3 adopt: offline" "$(adoption_seen)" "$adoption_want"
adopt_case "$hdr
emulator-5586          unauthorized product:x model:x device:x transport_id:41"
same "W3 adopt: unauthorized" "$(adoption_seen)" "$adoption_want"
adopt_case "$hdr
emulator-5586          device usb:1-1 product:x model:x device:x transport_id:3"
same "W3 adopt: the one fault is a usb field" "$(adoption_seen)" "$adoption_want"
adopt_case "$hdr"
same "W3 adopt: an empty list" "$(adoption_seen)" "$adoption_want"
adopt_case ""
same "W3 adopt: no list text at all" "$(adoption_seen)" "$adoption_want"
adopt_case "$good_line"
same "W3 adopt: no header" "$(adoption_seen)" "$adoption_want"
adopt_case "$hdr
emulator-5586          device product:x model:x device:x"
same "W3 adopt: no transport id" "$(adoption_seen)" "$adoption_want"
adopt_case "$hdr
emulator-5586          device product:x transport_id:41 model:x device:x"
same "W3 adopt: the transport id is not the last field" "$(adoption_seen)" "$adoption_want"
adopt_case "$hdr
emulator-5586          device product:x transport_id:41 transport_id:41"
same "W3 adopt: two transport ids" "$(adoption_seen)" "$adoption_want"
adopt_case "$hdr
emulator-5586          device product:x model:x device:x transport_id:0"
same "W3 adopt: transport id 0" "$(adoption_seen)" "$adoption_want"
adopt_case "$hdr
emulator-5586          device product:x model:x device:x transport_id:x"
same "W3 adopt: transport id x" "$(adoption_seen)" "$adoption_want"
adopt_case "$hdr
emulator-5586          device product:x model:x device:x transport_id:1234567890123456789"
same "W3 adopt: a transport id of nineteen digits" "$(adoption_seen)" "$adoption_want"
adopt_case "$hdr
0123456789ABCDEF       device usb:1-1 product:x model:x device:x transport_id:41"
same "W3 adopt: a phone" "$(adoption_seen)" "$adoption_want"
# The list's own status.
new_case wrap-fresh
printf '%s\n%s\n' "$hdr" "$good_line" >"$cdir/rec/list"
printf '1\n' >"$cdir/rec/list-status"
wrap --adopt
same "W3 adopt: a list that ends with status 1 writes nothing, however it reads" "$status:$(exists "$cdir/leg/adopted")" "95:0"
# A second adoption, and an adoption after the server ended, send nothing.
new_case wrap
printf '%s\n%s\n' "$hdr" "$good_line" >"$cdir/rec/list"
wrap --adopt
same "W3 adopt: a second adoption is refused, sends nothing and keeps the first id" "$status:$(calls):$(cat "$cdir/leg/adopted")" "95::23"
for marker in server-gone server-unconfirmed; do
    new_case wrap-fresh
    printf '%s\n%s\n' "$hdr" "$good_line" >"$cdir/rec/list"
    : >"$cdir/leg/$marker"
    wrap --adopt
    same "W3 adopt: with $marker present the adoption is refused, sends nothing and writes nothing" "$status:$(calls):$(exists "$cdir/leg/adopted")" "95::0"
done
# A list that does not answer is ended at the client's own bound of 10 s. The bound sends a signal to the
# process the client started, so the case runs only in the namespace. The stand-in answers the good
# one-device list after its 30 s: a client with no bound would take that list, write its id and fail the case.
if need_namespace "W3 adopt: a list that does not answer (the client's bound ends the process it started)"; then
    new_case wrap-fresh
    printf '%s\n%s\n' "$hdr" "$good_line" >"$cdir/rec/list"
    printf 'devices -l\n' >"$cdir/rec/hang"
    started=$SECONDS
    wrap --adopt
    took=$((SECONDS - started))
    same "W3 adopt: a list that does not answer is refused at its bound of 10 s and writes nothing" "$status:$(exists "$cdir/leg/adopted"):$([ "$took" -ge 9 ] && [ "$took" -lt 25 ] && echo bounded || echo "took-$took")" "95:0:bounded"
fi

# ---- W4: the client's text ----
same "W4 the client's first line holds -I" "$(head -1 "$wrap_prog" | grep -c -E '^#!/usr/bin/env -S python3 -I$')" "1"
same "W4 the client has one execve and one subprocess.run" "$(grep -c -F 'os.execve(' "$wrap_prog"):$(grep -c -F 'subprocess.run(' "$wrap_prog")" "1:1"
same "W4 the client has no shell=True, os.system, os.popen, os.spawn, os.fork or Popen" "$(grep -c -E 'shell=True|os\.system|os\.popen|os\.spawn|os\.fork|Popen' "$wrap_prog")" "0"
same "W4 the client's text holds the number 5037 once, in the refusal of that port" "$(grep -c -F 5037 "$wrap_prog"):$(grep -F 5037 "$wrap_prog" | grep -c -F 'int(port) == 5037')" "1:1"
same "W4 the client reads the environment once, for KR_LEG_DIR" "$(grep -c -F 'os.environ' "$wrap_prog"):$(grep -c -F 'os.environ.get("KR_LEG_DIR"' "$wrap_prog")" "1:1"
same "W4 the client names -s in one place, the check of the call's own words" "$(grep -c -F '"-s"' "$wrap_prog"):$(grep -F '"-s"' "$wrap_prog" | grep -c -F 'args[0] != "-s"')" "1:1"
same "W4 both runs of the real adb take the fixed environment" "$(grep -c -F 'env=child_environment()' "$wrap_prog"):$(grep -c -F 'os.execve(real, server + command, child_environment())' "$wrap_prog")" "1:1"
same "W4 the client names -H and -P in one place only, the server's address" "$(grep -c -E '"-H"|"-P"' "$wrap_prog")" "1"

# ---- W5: a program of the same name in the caller's folders is not imported ----
isolation() { # <name> <program> <words...>: the program runs through its first line with a decoy module beside it, in the working folder and on PYTHONPATH
    local name="$1" prog="$2" folder marker
    shift 2
    new_case wrap
    folder="$cdir/decoy"
    marker="$folder/marker"
    cp "$prog" "$folder/program.py"
    chmod +x "$folder/program.py"
    printf 'open(%s, "w").close()\nraise SystemExit(0)\n' "\"$marker\"" >"$folder/subprocess.py"
    (cd "$folder" && env KR_LEG_DIR="$ldir" PYTHONPATH="$folder" "$folder/program.py" "$@") >/dev/null 2>&1 </dev/null
    same "$name: a decoy subprocess module beside it, in the working folder and on PYTHONPATH is not imported" "$(exists "$marker")" "0"
    (cd "$folder" && env KR_LEG_DIR="$ldir" PYTHONPATH="$folder" python3 "$folder/program.py" "$@") >/dev/null 2>&1 </dev/null
    same "$name, control: the same layout without -I does import it" "$(exists "$marker")" "1"
}
isolation "W5 the client" "$wrap_prog" --list

# ---- L: the call script's text for this mode ----
call_script="$here/scripts/e2e-voice-call-device.sh"
cut_function() { # <file> <name>: the text of the function, from its first line to its closing line
    awk -v name="$2" '$0 ~ ("^" name "\\(\\) \\{") { on = 1 } on { print } on && /^}/ { exit }' "$1"
}
# The text of the capture-silenced mode's own functions and the guarded branch of the two shared ones.
private_text="$(
    cut_function "$call_script" android_own_start
    cut_function "$call_script" end_own_instance
    cut_function "$call_script" own_emulator_confirmed
    cut_function "$call_script" adbd | awk '/kr_guarded. = 1/ { on = 1; next } /^    else/ { on = 0 } on { print }'
    cut_function "$call_script" finish | awk '/kr_guarded. = 1/ { on = 1; next } /^    fi/ { on = 0 } on { print }'
)"
check "L3 the own functions and branches are found, and are not short" "$([ "$(printf '%s\n' "$private_text" | wc -l | tr -d ' ')" -gt 120 ] && echo 1 || echo 0)" "the cut text has $(printf '%s\n' "$private_text" | wc -l | tr -d ' ') lines"
same "L3 no -H, -P, 5037, kill-server, start-server, --remove, connect or emu in them" "$(printf '%s\n' "$private_text" | grep -c -E ' -H | -P |5037|kill-server|start-server|--remove|\bconnect\b|\bemu\b')" "0"
same "L3 the real adb's path stands only in the folder's file and the emulator's -adb-path" "$(printf '%s\n' "$private_text" | grep -F '$real' | grep -v -F -e '>"$leg_dir/real"' -e '-adb-path "$real"' | wc -l | tr -d ' ')" "0"
same "L3 ANDROID_ADB_SERVER_PORT stands once in the script, on the emulator's environment" "$(grep -c -F 'ANDROID_ADB_SERVER_PORT' "$call_script"):$(printf '%s\n' "$private_text" | grep -c -F 'ANDROID_ADB_SERVER_PORT=')" "1:1"
same "L3 no ADB or ANDROID name is exported by the script" "$(grep -c -E 'export[[:space:]]+(ADB|ANDROID)' "$call_script")" "0"
same "L3 descriptor 8 is closed on the harness line and the emulator line, and nowhere else" "$(grep -c -F '8>&-' "$call_script"):$(grep -F 'harness.log" 2>&1 8>&-' "$call_script" | wc -l | tr -d ' '):$(grep -F 'emulator.log" 2>&1 8>&-' "$call_script" | wc -l | tr -d ' ')" "3:1:1"
same "L3 the emulator's line holds -adb-path, once" "$(grep -c -F -e '-adb-path "$real"' "$call_script")" "1"
same "L3 the guest's texts hold no nc, toybox, 5037 or host: in the three scripts" "$(cat "$call_script" "$here/scripts/lib/voice-call-capture-silenced.sh" "$here/scripts/lib/voice-call-lock-screen.sh" | grep -c -E '\bnc\b|toybox|5037|host:')" "0"
same "L3 10.0.2.2 stands in the invitation and one comment, and in no other script" "$(grep -c -F '10.0.2.2' "$call_script"):$(grep -F '10.0.2.2' "$call_script" | grep -v '^[[:space:]]*#' | grep -c -F 'start_harness 10.0.2.2'):$(cat "$here/scripts/lib/voice-call-capture-silenced.sh" "$here/scripts/lib/voice-call-lock-screen.sh" | grep -c -F '10.0.2.2')" "2:1:0"
same "L3 every logcat call of the script goes through adbd with a bound" "$(grep -c 'logcat -' "$call_script"):$(grep -c 'adbd [0-9][0-9]* logcat -' "$call_script")" "3:3"
same "L3 the other modes' start function holds nothing of the own server" "$(cut_function "$call_script" android_plain_start | grep -c -E 'kr_guarded|leg_dir|hold_pid|-adb-path')" "0"
same "L3 no device call of the run goes round adbd: android_run, the result readers and run_android hold none" "$({ for fn in android_run android_end_record run_android; do cut_function "$call_script" "$fn"; done; grep -E '^android_(written|runs)\(\) ' "$call_script"; } | grep -c -E '"\$[a-z_]*adb" -s')" "0"
same "L3 every adbd call of the script names its bound in seconds" "$(grep -v '^[[:space:]]*#' "$call_script" | grep -c -E 'adbd [^0-9]')" "0"
same "L3 the result readers and the run's calls are made through adbd (more than twenty calls)" "$({ cut_function "$call_script" android_run; cut_function "$call_script" run_android; grep -E '^android_(written|runs)\(\) ' "$call_script"; } | grep -c -E 'adbd [0-9]+ ' | awk '{ print ($1 > 20) ? 1 : 0 }')" "1"

# L4: the real android_run, the client and a stand-in real adb that answers every verb. Every call of the
# run reaches the real adb as the server's address, the adopted id and the verb, and none is refused.
# shellcheck disable=SC2034,SC2100  # the variables are read by the call script's functions, cut at run time
l4_case() {
    local fn="$cdir/android-run.sh"
    new_case wrap
    cut_function "$call_script" android_run >"$fn"
    cut_function "$call_script" adbd >>"$fn"
    (
        mode=capture-silenced
        kr_guarded=1
        app_id=to.kala.reach
        run=r1
        port=5600
        peer_port=5601
        peer_token=tok
        result_name=result-r1.txt
        harness="$cdir/h"
        artefacts="$cdir/a"
        service_forward=""
        peer_forward=""
        waited_text=""
        emulator_adb="$wrap_prog"
        emulator_serial=emulator-5586
        mkdir -p "$harness" "$artefacts"
        export KR_LEG_DIR="$cdir/leg"
        # shellcheck source=scripts/lib/android-avd.sh
        . "$here/scripts/lib/android-avd.sh"
        # shellcheck disable=SC1090
        . "$fn"
        say() { :; }
        with_peer() { return 0; }
        start_harness() { return 0; }
        write_request() { : >"$1"; }
        wait_for_result() { waited_text="x"; }
        judge() { return 0; }
        judge_host() { return 0; }
        conclude() { return 0; }
        sleep() { :; }
        android_run /tmp/app.apk
    ) >"$cdir/rec/l4.out" 2>&1 </dev/null
}
l4_case
l4_calls="$(calls)"
check "L4 the run's calls were made" "$([ "$(printf '%s\n' "$l4_calls" | wc -l | tr -d ' ')" -gt 12 ] && echo 1 || echo 0)" "calls: [$(printf '%s' "$l4_calls" | tr '\n' '|')] out: [$(head -c 400 "$cdir/rec/l4.out" | tr '\n' '|')]"
same "L4 every call reaches the real adb as the server's address, the adopted id and the verb" "$(printf '%s\n' "$l4_calls" | grep -c -v -E '^-H 127\.0\.0\.1 -P 51234 -t 23 [a-z]')" "0"
same "L4 no call was refused" "$(lines_of "$cdir/leg/refused.log")" "0"
same "L4 the voice service's reverse carries --no-rebind, and so does the peer's forward" "$(printf '%s\n' "$l4_calls" | grep -c -E ' reverse --no-rebind tcp:5600 tcp:5600$'):$(printf '%s\n' "$l4_calls" | grep -c -E ' forward --no-rebind tcp:5601 tcp:5601$')" "1:1"
same "L4 the logcat call of the run's end was made" "$(printf '%s\n' "$l4_calls" | grep -c ' logcat -d --pid=1234$')" "1"

# ---- S: the comparison of an instance's start, read from this machine's own `ps` ----
# They start nothing and signal nothing: the process is this shell, and `ps` for the end's check is a function that
# adds the words of a read-only instance to this shell's real line. The start is taken as the leg takes it
# (`ps -ww -o lstart=`), whatever width this machine's `ps` pads it to (macOS pads it to 28 characters).
s_start="$(LC_ALL=C ps -ww -o lstart= -p "$$")"
s_other="Thu Jan  1 00:00:00 1970"
s_proof() { # <start>: the status of the proof's test (1) for this shell's own process
    (
        # shellcheck source=scripts/lib/android-avd.sh
        . "$here/scripts/lib/android-avd.sh"
        kr_android_proof 1 "$$" "$1" 5598 x 0 0 0 >/dev/null
    )
    echo $?
}
cut_function "$call_script" own_emulator_confirmed >"$work/confirmed.sh"
# shellcheck disable=SC2034,SC2154  # the variables are read by the call script's function, cut at run time
s_confirmed() { # <start> <console port in the words>: the status of the end's check for this shell's own process
    local s_port="$2"
    (
        emulator_pid="$$" emulator_start="$1" emulator_port=5598
        # shellcheck disable=SC1090
        . "$work/confirmed.sh"
        ps() {
            local line
            line="$(command ps "$@")" || return $?
            case "$*" in
                *"lstart=,command= -p "*) printf '%s -port %s -read-only\n' "$line" "$s_port" ;;
                *) printf '%s\n' "$line" ;;
            esac
        }
        own_emulator_confirmed
    )
    echo $?
}
# A ps that prints the start in this machine's form only under LC_ALL=C, as the three reads of a start must ask for.
s_locale_ps() {
    local line
    line="$(command ps "$@")" || return $?
    if [ "${LC_ALL:-}" != C ]; then
        case "$*" in *"lstart="*) line="Do 29. Nov. 02:06:04 2026${line:24}" ;; esac
    fi
    printf '%s\n' "$line"
}
s_proof_locale() { # <start>: the proof's test (1) with the locale-sensitive ps
    (
        # shellcheck source=scripts/lib/android-avd.sh
        . "$here/scripts/lib/android-avd.sh"
        ps() { s_locale_ps "$@"; }
        kr_android_proof 1 "$$" "$1" 5598 x 0 0 0 >/dev/null
    )
    echo $?
}
s_confirmed_locale() { # <start>: the end's check with the locale-sensitive ps (adds the words of a read-only instance)
    (
        emulator_pid="$$" emulator_start="$1" emulator_port=5598
        # shellcheck disable=SC1090
        . "$work/confirmed.sh"
        ps() {
            local line
            line="$(s_locale_ps "$@")" || return $?
            case "$*" in
                *"lstart=,command= -p "*) printf '%s -port 5598 -read-only\n' "$line" ;;
                *) printf '%s\n' "$line" ;;
            esac
        }
        own_emulator_confirmed
    )
    echo $?
}
check "S1 the start was read from this machine's ps and is not empty" "$([ -n "$s_start" ] && echo 1 || echo 0)" "no start"
same "S1 the proof's test (1) holds for the start that ps prints for this process" "$(s_proof "$s_start")" "0"
same "S2 the proof's test (1) fails for another start" "$(s_proof "$s_other")" "3"
same "S3 the proof's test (1) fails for an empty start" "$(s_proof "")" "3"
same "S4 the end's check holds for this process, its start and its words" "$(s_confirmed "$s_start" 5598)" "0"
same "S5 the end's check fails for another start" "$(s_confirmed "$s_other" 5598)" "1"
same "S6 the end's check fails for an empty start" "$(s_confirmed "" 5598)" "1"
same "S7 the end's check fails for another console port in the words" "$(s_confirmed "$s_start" 9)" "1"
same "S8 the proof's test (1) reads the start under LC_ALL=C" "$(s_proof_locale "$s_start")" "0"
same "S9 the end's check reads the start under LC_ALL=C" "$(s_confirmed_locale "$s_start")" "0"

# ---- K: the run fails when the client refused a call ----
# They start nothing and signal nothing: `leg_refusals` is cut from the call script and run in a subshell with a
# leg folder of its own and a `say` that records what it is told.
cut_function "$call_script" leg_refusals >"$work/refusals.sh"
k_said="$work/k-said"
# shellcheck disable=SC2034,SC2154  # leg_dir and say are read by the call script's function, cut at run time
k_run() { # <the leg's folder, empty for none>: the status of leg_refusals and the number of lines it said
    : >"$k_said"
    (
        leg_dir="$1"
        say() { printf '%s\n' "$*" >>"$k_said"; }
        # shellcheck disable=SC1090
        . "$work/refusals.sh"
        leg_refusals
        rc=$?
        printf '%s:%s' "$rc" "$(lines_of "$k_said")"
    )
}
k_dir="$(mktemp -d "$work/k.XXXXXX")"
same "K1 no leg folder (another mode): the run is not failed and nothing is said" "$(k_run "")" "0:0"
same "K2 a leg folder with no refusal log: the run is not failed and nothing is said" "$(k_run "$k_dir")" "0:0"
: >"$k_dir/refused.log"
same "K3 an empty refusal log: the run is not failed and nothing is said" "$(k_run "$k_dir")" "0:0"
printf 'one refusal\n' >"$k_dir/refused.log"
same "K4 a refusal log with a line: the run fails with status 2 and says so once" "$(k_run "$k_dir")" "2:1"
same "K5 what it says names the refusal log" "$(grep -c -F "$k_dir/refused.log" "$k_said")" "1"

# ---- H: the launcher ----
# H7: the launcher's text.
same "H7 the launcher's first line holds -I" "$(head -1 "$hold_prog" | grep -c -E '^#!/usr/bin/env -S python3 -I$')" "1"
same "H7 the launcher starts one process, with one Popen" "$(grep -c -F 'subprocess.Popen(' "$hold_prog")" "1"
same "H7 the launcher sends one signal, a TERM, by the child's own send_signal" "$(grep -c -E 'send_signal\(|os\.kill|killpg|\.kill\(|\.terminate\(' "$hold_prog"):$(grep -c -F 'server.send_signal(signal.SIGTERM)' "$hold_prog")" "1:1"
same "H7 the launcher sets handlers for four signals and SIGCHLD to the default, and no other" "$(grep -c -F 'signal.signal(' "$hold_prog"):$(grep -c -F 'signal.signal(signal.SIGCHLD, signal.SIG_DFL)' "$hold_prog"):$(grep -c -F 'for name in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT, signal.SIGQUIT):' "$hold_prog"):$(grep -c -F 'SIG_IGN' "$hold_prog")" "2:1:1:0"
same "H7 the launcher sets no socket option" "$(grep -c -F 'setsockopt' "$hold_prog")" "0"
same "H7 the launcher reads no process number from a file" "$(grep -c -E 'server-pid|\.pid' "$hold_prog"):$(grep -F 'server-pid' "$hold_prog" | grep -c -F 'write_file(')" "1:1"
same "H7 the loop has one select and one poll" "$(grep -c -F 'select.select(' "$hold_prog"):$(grep -c -F '.poll()' "$hold_prog")" "1:1"
same "H7 the launcher has no os.system, os.fork, os.exec, os.wait, subprocess.run or threading" "$(grep -c -E 'os\.system|os\.fork|os\.exec|os\.wait|subprocess\.run|threading' "$hold_prog")" "0"

hold_alive() { # <pid>: 0 while the process exists and is not a zombie
    local st
    st="$(ps -o stat= -p "$1" 2>/dev/null | tr -d ' ')"
    case "$st" in
        "" | Z*) return 1 ;;
        *) return 0 ;;
    esac
}
alive_word() { if [ -n "$hpid" ] && hold_alive "$hpid"; then echo 1; else echo 0; fi; }
wait_for() { # <seconds> <file...>: 0 once every file exists
    local limit=$(($1 * 5)) i=0 f all
    shift
    while [ "$i" -lt "$limit" ]; do
        all=1
        for f in "$@"; do [ -e "$f" ] || all=0; done
        if [ "$all" = 1 ]; then return 0; fi
        sleep 0.2
        i=$((i + 1))
    done
    return 1
}
# The port in the case's folder: 1 when it can be bound (nothing holds it), else 0.
port_free() {
    local port
    port="$(cat "$cdir/leg/port" 2>/dev/null)"
    if [ -z "$port" ]; then echo 0; return; fi
    if python3 -I -c 'import socket, sys
s = socket.socket()
s.bind(("127.0.0.1", int(sys.argv[1])))' "$port" 2>/dev/null; then echo 1; else echo 0; fi
}
# Starts the launcher as the leg does: a job of this shell with standard input from a FIFO, then
# this shell opens descriptor 8 on the FIFO for reading and writing, so that closing it is the end
# of the launcher's input.
hold_start() { # <the stand-in's mode> [broken|default-signals]: `broken`: the launcher's standard error has no reader; `default-signals`: INT and QUIT start at their default
    printf '%s\n' "$1" >"$cdir/rec/mode"
    mkfifo "$cdir/leg/hold"
    if [ "${2:-}" = broken ]; then
        "$hold_prog" "$cdir/leg" <"$cdir/leg/hold" >>"$cdir/leg/hold.log" 2> >(exit 0) &
    elif [ "${2:-}" = default-signals ]; then
        # A background job of a script that has no job control starts with INT and QUIT ignored, which would let
        # the launcher survive them with no handler of its own; here they start at their default.
        python3 -I -c 'import os, signal, sys
signal.signal(signal.SIGINT, signal.SIG_DFL)
signal.signal(signal.SIGQUIT, signal.SIG_DFL)
os.execv(sys.argv[1], sys.argv[1:])' "$hold_prog" "$cdir/leg" <"$cdir/leg/hold" >>"$cdir/leg/hold.log" 2>&1 &
    else
        "$hold_prog" "$cdir/leg" <"$cdir/leg/hold" >>"$cdir/leg/hold.log" 2>&1 &
    fi
    hpid=$!
    exec 8<>"$cdir/leg/hold"
}
hold_ready() { wait_for 10 "$cdir/leg/port" "$cdir/leg/server-pid" "$cdir/rec/acceptfd-ok"; }
# Waits up to <seconds> for the launcher to end; sets hold_status to its exit status, or `alive`.
hold_status=""
hold_wait() { # <seconds>
    local i=0 limit=$(($1 * 5))
    if [ -z "$hpid" ]; then return 0; fi
    while hold_alive "$hpid" && [ "$i" -lt "$limit" ]; do
        sleep 0.2
        i=$((i + 1))
    done
    if hold_alive "$hpid"; then
        hold_status=alive
    else
        wait "$hpid"
        hold_status=$?
        hpid=""
    fi
}
# Ends the case: the stand-in leaves, the FIFO's descriptor closes, the launcher gets 20 s to end and
# then, being this shell's own child, is ended.
hold_end() {
    : >"$cdir/rec/go"
    exec 8>&-
    hold_wait 20
    if [ -n "$hpid" ]; then
        kill_job KILL "$hpid"
        wait "$hpid" 2>/dev/null
        hpid=""
    fi
}
hold_log_empty() { if [ -s "$cdir/leg/hold.log" ]; then echo 0; else echo 1; fi; }
argv_shape() { # <file>: the server's words with the socket's number replaced by N
    awk '{ sub(/acceptfd:[0-9]+/, "acceptfd:N"); print }' "$1" 2>/dev/null
}
# H11: the launcher runs through its first line with a decoy module beside it, in the working folder
# and on PYTHONPATH; <-I> is the program as it stands, <no-I> the control that must import the decoy.
hold_isolation() {
    local folder marker
    new_case hold
    folder="$cdir/decoy"
    marker="$folder/marker"
    cp "$hold_prog" "$folder/program.py"
    chmod +x "$folder/program.py"
    printf 'open(%s, "w").close()\nraise SystemExit(0)\n' "\"$marker\"" >"$folder/subprocess.py"
    printf 'plain\n' >"$cdir/rec/mode"
    (cd "$folder" && exec env PYTHONPATH="$folder" "$folder/program.py" "$cdir/leg") </dev/null >/dev/null 2>&1 &
    hpid=$!
    hold_wait 15
    hold_end
    same "H11 the launcher: a decoy subprocess module beside it, in the working folder and on PYTHONPATH is not imported" "$(exists "$marker")" "0"
    (cd "$folder" && env PYTHONPATH="$folder" python3 "$folder/program.py" "$cdir/leg") </dev/null >/dev/null 2>&1
    same "H11 control: the same layout without -I does import it" "$(exists "$marker")" "1"
}

hold_cases() {
    local sig
    # H1: the server gets the socket, the words and the fixed environment.
    new_case hold
    hold_start plain
    hold_ready
    same "H1 the server's words are -L acceptfd:<n> --one-device <serial> server nodaemon" "$(argv_shape "$cdir/rec/argv")" "-L acceptfd:N --one-device emulator-5586 server nodaemon"
    same "H1 the server's socket listens on the loopback at the port in the folder" "$(cat "$cdir/rec/acceptfd-ok" 2>/dev/null)" "1"
    same "H1 the server's environment is the fixed one and holds ADB_REJECT_KILL_SERVER=1" "$(cat "$cdir/rec/env" 2>/dev/null)" "$(printf 'ADB_EMU=0\nADB_MDNS=0\nADB_REJECT_KILL_SERVER=1\nADB_USB=0\nHOME=%s\nPATH=/usr/bin:/bin\n' "$HOME")"
    same "H1 the server's pid is written beside the port" "$(cat "$cdir/leg/server-pid" 2>/dev/null)" "$(cat "$cdir/rec/stub-pid" 2>/dev/null)"
    same "H1 a second bind of the port fails while the launcher lives" "$(port_free)" "0"
    same "H1 the server does not ignore TERM, HUP, INT or QUIT" "$(cat "$cdir/rec/sigs" 2>/dev/null)" "SIGTERM=default SIGHUP=default SIGINT=default SIGQUIT=default"
    same "H1 nothing is written to the launcher's log while all is well" "$(hold_log_empty)" "1"
    hold_end

    # H2 and H5: the server ends by itself; the launcher keeps the port; the end of its input then sends no signal.
    new_case hold
    hold_start plain
    hold_ready
    : >"$cdir/rec/go"
    wait_for 10 "$cdir/leg/server-gone"
    same "H2 a server that ends writes its status to server-gone" "$(cat "$cdir/leg/server-gone" 2>/dev/null)" "3"
    sleep 1
    same "H2 the launcher lives and the port stays bound after the server ended" "$(alive_word):$(port_free)" "1:0"
    exec 8>&-
    hold_wait 15
    same "H5 the end of the input after the server ended: the launcher ends 0, writes no unconfirmed word and no log line, and server-gone stays" "$hold_status:$(exists "$cdir/leg/server-unconfirmed"):$(hold_log_empty):$(cat "$cdir/leg/server-gone" 2>/dev/null)" "0:0:1:3"
    same "H5 the port is free after the launcher ended" "$(port_free)" "1"
    hold_end

    # H3: the end of the input sends one TERM, and the server's status is written.
    new_case hold
    hold_start record-term
    hold_ready
    sleep 1
    same "H3 no TERM reaches the server while the input stays open" "$(exists "$cdir/rec/terms")" "0"
    exec 8>&-
    hold_wait 20
    same "H3 the launcher ends 0 and the server got exactly one TERM" "$hold_status:$(lines_of "$cdir/rec/terms")" "0:1"
    same "H3 server-gone holds the server's status, and there is no unconfirmed word" "$(cat "$cdir/leg/server-gone" 2>/dev/null):$(exists "$cdir/leg/server-unconfirmed")" "0:0"
    same "H3 the port is free after the launcher ended" "$(port_free)" "1"
    hold_end
    new_case hold
    hold_start plain
    hold_ready
    exec 8>&-
    hold_wait 20
    same "H3 a TERM that ends the server is recorded as its status, -15" "$hold_status:$(cat "$cdir/leg/server-gone" 2>/dev/null)" "0:-15"
    hold_end

    # H4: a server that cannot start.
    new_case hold
    chmod -x "$cdir/rec/real-adb"
    hold_start plain
    hold_wait 10
    same "H4 a spawn that fails (the real adb is not executable): server-gone spawn-failed, exit 2, no server-pid, the port free" "$hold_status:$(cat "$cdir/leg/server-gone" 2>/dev/null):$(exists "$cdir/leg/server-pid"):$(port_free)" "2:spawn-failed:0:1"
    hold_end
    new_case hold
    printf '%s\n' "$cdir/rec/missing" >"$cdir/leg/real"
    hold_start plain
    hold_wait 10
    same "H4 a real adb that is not there: the same" "$hold_status:$(cat "$cdir/leg/server-gone" 2>/dev/null):$(exists "$cdir/leg/server-pid"):$(port_free)" "2:spawn-failed:0:1"
    hold_end
    new_case hold
    printf 'x\n' >"$cdir/leg/serial"
    hold_start plain
    hold_wait 10
    same "H4 a serial that is not an emulator's: spawn-failed, exit 2, no port written" "$hold_status:$(cat "$cdir/leg/server-gone" 2>/dev/null):$(exists "$cdir/leg/port")" "2:spawn-failed:0"
    hold_end

    # H6: signals to the launcher change nothing.
    new_case hold
    hold_start record-term default-signals
    hold_ready
    for sig in TERM HUP INT QUIT; do
        kill_job "$sig" "$hpid"
        sleep 0.5
    done
    same "H6 TERM, HUP, INT and QUIT to the launcher: it lives, the port stays bound, the server got no signal and has not ended" "$(alive_word):$(port_free):$(exists "$cdir/rec/terms"):$(exists "$cdir/leg/server-gone")" "1:0:0:0"
    hold_end

    # H8: writes that fail. A directory in the place of the file that is written first makes each write fail.
    new_case hold
    hold_start plain broken
    hold_ready
    mkdir "$cdir/leg/server-gone.new" "$cdir/leg/server-unconfirmed.new"
    : >"$cdir/rec/go"
    sleep 2
    same "H8 an ended server, no file writable, standard error with no reader: the launcher lives, the port stays bound" "$(alive_word):$(port_free):$(exists "$cdir/leg/server-gone")" "1:0:0"
    exec 8>&-
    hold_wait 15
    same "H8 the end of the input then ends the launcher 0, and no signal was due" "$hold_status" "0"
    hold_end
    new_case hold
    hold_start record-term broken
    hold_ready
    mkdir "$cdir/leg/server-gone.new" "$cdir/leg/server-unconfirmed.new"
    exec 8>&-
    hold_wait 20
    same "H8 a live server, no file writable, standard error with no reader: the end of the input still sends its one TERM, and the launcher ends 0" "$hold_status:$(lines_of "$cdir/rec/terms")" "0:1"
    hold_end

    # H9: a server that does not end.
    new_case hold
    hold_start ignore-term
    hold_ready
    exec 8>&-
    hold_wait 20
    same "H9 a server that ignores TERM: the launcher writes server-unconfirmed and no server-gone, and ends 0" "$hold_status:$(exists "$cdir/leg/server-unconfirmed"):$(exists "$cdir/leg/server-gone")" "0:1:0"
    same "H9 the server got exactly one TERM in that time" "$(lines_of "$cdir/rec/terms")" "1"
    hold_end

    hold_isolation
}

if need_namespace "H1 to H6, H8, H9 and H11 (the launcher's cases)"; then ns_group H && hold_cases; fi

# ---- H10, L1 and L2: the call script's own start and end, run as the script has them ----
# They start the launcher, a stand-in emulator and a stand-in server, and send TERM to the stand-ins, so
# they run only with KR_LEG_NAMESPACE=1. Every process a case starts is its own child, and the case
# ends it by the number it took from `$!`.
# A console port is four digits (the serial is emulator-<port>); the stand-ins bind none of these ports, the busy cases do.
l1_port=5598
l1_avd=kr_avd
# The functions the cases run, cut from the call script: the start, and the end of the run and of the instance.
own_start_fns="$work/own-start-fns.sh"
{ cut_function "$call_script" adbd; cut_function "$call_script" android_own_start; } >"$own_start_fns"
own_end_fns="$work/own-end-fns.sh"
{
    cut_function "$call_script" end_run
    cut_function "$call_script" own_emulator_confirmed
    cut_function "$call_script" end_own_instance
    cut_function "$call_script" leg_refusals
    cut_function "$call_script" finish
} >"$own_end_fns"
# The start's lines from the folder's making to the open of descriptor 8, as a function.
h10_fns="$work/h10-start-fns.sh"
{
    echo 'h10_start() {'
    cut_function "$call_script" android_own_start | awk 'index($0, "leg_dir=\"$(mktemp") { on = 1 } on { print } on && index($0, "exec 8") { exit }'
    echo '    echo "the open of descriptor 8 returned"'
    echo '}'
} >"$h10_fns"
# The line that opens descriptor 8, alone.
h10_open_line="$(cut_function "$call_script" android_own_start | awk 'index($0, "exec 8") { print; exit }')"

# The access of the descriptors a process holds on a FIFO, as the words r:, w: and rw:, read from /proc.
fifo_access() { # <pid> <fifo>
    local fdpath target number flags
    for fdpath in /proc/"$1"/fd/*; do
        target="$(readlink "$fdpath" 2>/dev/null)" || continue
        [ "$target" = "$2" ] || continue
        number="${fdpath##*/}"
        flags="$(awk '$1 == "flags:" { print $2 }' "/proc/$1/fdinfo/$number" 2>/dev/null)"
        case $((8#${flags:-0} & 3)) in
            0) printf 'r:' ;;
            1) printf 'w:' ;;
            2) printf 'rw:' ;;
        esac
    done
}

# shellcheck disable=SC2034,SC2154  # the variables are read by the call script's functions, cut at run time
h10_cases() {
    local fifo child
    check "H10 the start's lines are found, from the folder to the open of descriptor 8" "$([ "$(wc -l <"$h10_fns" | tr -d ' ')" -gt 9 ] && printf '%s' "$h10_open_line" | grep -q -F 'exec 8' && echo 1 || echo 0)" "the cut text has $(wc -l <"$h10_fns" | tr -d ' ') lines and the open line is [$h10_open_line]"
    new_case hold
    mkdir -p "$cdir/art"
    printf 'plain\n' >"$cdir/rec/mode"
    # shellcheck disable=SC1090
    . "$h10_fns"
    kr_artifacts="$cdir/art" real="$cdir/rec/real-adb" serial=emulator-5586
    say() { printf '%s\n' "$*" >>"$cdir/rec/say"; }
    h10_start >"$cdir/rec/h10.out" 2>&1
    hpid="$hold_pid"
    wait_for 10 "$leg_dir/port" "$leg_dir/server-pid"
    fifo="$leg_dir/hold"
    child="$(cat "$leg_dir/server-pid" 2>/dev/null)"
    same "H10 while descriptor 8 is held: the leg's shell has the FIFO for reading and writing, the launcher for reading only, its child not at all" "$(fifo_access $$ "$fifo")|$(fifo_access "$hold_pid" "$fifo")|$(fifo_access "${child:-0}" "$fifo")" "rw:|r:|"
    hold_end

    # A launcher that dies at once, and no launcher at all: the open of descriptor 8 waits for neither.
    new_case hold
    mkdir -p "$cdir/dying/scripts/lib" "$cdir/art"
    printf '#!/bin/sh\nexit 1\n' >"$cdir/dying/scripts/lib/leg-server.py"
    chmod +x "$cdir/dying/scripts/lib/leg-server.py"
    {
        printf 'here=%s\nkr_artifacts=%s\nreal=%s\nserial=emulator-5586\nsay() { :; }\n' "$cdir/dying" "$cdir/art" "$cdir/rec/real-adb"
        cat "$h10_fns"
        printf 'h10_start\n'
    } >"$cdir/h10-dying.sh"
    (
        # shellcheck source=scripts/lib/android-avd.sh
        . "$here/scripts/lib/android-avd.sh"
        kr_android_bounded 15 bash "$cdir/h10-dying.sh"
    ) >"$cdir/rec/h10-dying.out" 2>&1 </dev/null
    same "H10 a launcher that dies at once does not make the open of descriptor 8 wait" "$?:$(grep -c -F 'the open of descriptor 8 returned' "$cdir/rec/h10-dying.out")" "0:1"
    {
        printf 'leg_dir=%s\nmkdir -p "$leg_dir"\nmkfifo "$leg_dir/hold"\n' "$cdir/art/open"
        printf '%s\n' "$h10_open_line"
        printf 'echo opened\n'
    } >"$cdir/h10-open.sh"
    (
        # shellcheck source=scripts/lib/android-avd.sh
        . "$here/scripts/lib/android-avd.sh"
        kr_android_bounded 15 bash "$cdir/h10-open.sh"
    ) >"$cdir/rec/h10-open.out" 2>&1 </dev/null
    same "H10 with no launcher at all, the open of descriptor 8 returns at once" "$?:$(grep -c -x 'opened' "$cdir/rec/h10-open.out")" "0:1"
}

# L1: the real android_own_start with a stand-in emulator, the stub for the real adb, the real launcher, and
# `ps` and `lsof` as functions that answer for the processes of the case. One case is one run of the start in a
# subshell of its own; it ends the processes it started by their numbers when the start has returned.
# The case's fault, if any: <l1_fail> names the proof test whose answer is spoiled (1 2 3 5 5n 6 6w 7), <l1_when>
# `after` spoils it only once the id is adopted. <l1_pad> 1 pads each start that `ps` prints to 28 characters, as
# macOS does (procps prints 24).
l1_reset() {
    l1_fail=""
    l1_when=always
    l1_name="$l1_avd"
    l1_extra=""
    l1_busy=""
    l1_audio=default
    l1_pad=0
}
l1_spoils() { # <test>: 0 when this call is one that the case spoils
    [ "$l1_fail" = "$1" ] || return 1
    [ "$l1_when" != after ] || [ -e "$leg_dir/adopted" ]
}
l1_ps() {
    local last line
    last="${!#}"
    case "$*" in
        *"lstart=,command= -p "* | *"-o command= -p "*) printf 'proof ps\n' >>"$cdir/rec/order" ;;
    esac
    line="$(command ps "$@")" || return $?
    if [ "$l1_pad" = 1 ]; then
        case "$*" in
            *"lstart=,command= -p "*) line="${line:0:24}    ${line:24}" ;;
            *"lstart= -p "*) line="$line    " ;;
        esac
    fi
    # A start is printed in this machine's own form only under LC_ALL=C; any other locale prints another form.
    if [ "${LC_ALL:-}" != C ]; then
        case "$*" in *"lstart="*) line="Do 29. Nov. 02:06:04 2026${line:24}" ;; esac
    fi
    if [ "$last" = "$emulator_pid" ]; then
        case "$*" in
            *"lstart=,command= -p "*) if l1_spoils 1; then line="Thu Jan  1 00:00:00 1970${line:24}"; fi ;;
            *"-o command= -p "*) if l1_spoils 2; then line="${line// -read-only/}"; fi ;;
        esac
    elif [ "$last" = "$(cat "$leg_dir/server-pid" 2>/dev/null)" ]; then
        case "$*" in
            *"-o command= -p "*) if l1_spoils 6w; then line="python3 -I other.py"; fi ;;
        esac
    fi
    printf '%s\n' "$line"
}
l1_lsof() {
    local all="$*" port server listening dir
    printf 'proof lsof\n' >>"$cdir/rec/order"
    server="$(cat "$leg_dir/server-pid" 2>/dev/null)"
    case "$all" in
        *"-sTCP:LISTEN -t")
            port="${all#*-iTCP:}"
            port="${port%% *}"
            listening="$(cat "$leg_dir/port" 2>/dev/null)"
            if [ "$port" = "$listening" ]; then
                printf '%s\n%s\n' "$hold_pid" "$server"
                if l1_spoils 6; then printf '2\n'; fi
            else
                printf '%s\n' "$emulator_pid"
                if l1_spoils 3; then printf '2\n'; fi
            fi
            ;;
        *"-Ffan")
            dir="$(cd -P "$ANDROID_AVD_HOME/$l1_avd.avd" && pwd -P)"
            if l1_spoils 5n; then
                printf 'f4\nar\nn/dev/null\n'
            elif l1_spoils 5; then
                printf 'f4\naw\nn%s/config.ini\n' "$dir"
            else
                printf 'f4\nar\nn%s/config.ini\n' "$dir"
            fi
            ;;
        *"-sTCP:ESTABLISHED -Fpn")
            printf 'p%s\nn127.0.0.1:%s->127.0.0.1:41234\np%s\nn127.0.0.1:41234->127.0.0.1:%s\n' "$emulator_pid" "$((l1_port + 1))" "$server" "$((l1_port + 1))"
            if l1_spoils 7; then printf 'p%s\nn127.0.0.1:41235->127.0.0.1:%s\n' "$hold_pid" "$((l1_port + 1))"; fi
            ;;
    esac
}
# shellcheck disable=SC2034,SC2154  # the variables are read by the call script's functions, cut at run time
l1_run() {
    local each i
    new_case hold
    mkdir -p "$cdir/sdk/emulator" "$cdir/art" "$cdir/artb" "$cdir/avdhome/$l1_avd.avd"
    cp "$work/emulator-standin.sh" "$cdir/sdk/emulator/emulator"
    chmod +x "$cdir/sdk/emulator/emulator"
    : >"$cdir/avdhome/$l1_avd.avd/config.ini"
    printf 'plain\n' >"$cdir/rec/mode"
    {
        printf '%s\n' "$hdr"
        printf 'emulator-%s          device product:sdk_gphone64_arm64 model:sdk_gphone64_arm64 device:emu64a transport_id:41\n' "$l1_port"
        if [ -n "$l1_extra" ]; then printf '%s\n' "$l1_extra"; fi
    } >"$cdir/rec/list"
    printf '%s\n' "$l1_name" >"$cdir/rec/avd-name"
    (
        kr_guarded=1
        kr_artifacts="$cdir/art"
        artefacts_base="$cdir/artb"
        emulator_pid="" emulator_serial="" emulator_adb="" emulator_checked=0 emulator_start="" emulator_port=""
        hold_pid="" hold_started=0 leg_dir=""
        busy_pid=""
        export ANDROID_AVD_HOME="$cdir/avdhome" ADBHOST=decoy.invalid ANDROID_ADB_SERVER_PORT=5037 \
            ANDROID_ADB_SERVER_ADDRESS=decoy.invalid ADB_SERVER_SOCKET=tcp:decoy.invalid:5037 ANDROID_SERIAL=emulator-5554 \
            ADB_LOCAL_TRANSPORT_MAX_PORT=5599 ANDROID_ADB_EXTRA=decoy
        if [ "$l1_audio" != default ]; then export KR_EMULATOR_AUDIO_ARGS="$l1_audio"; fi
        # shellcheck source=scripts/lib/android-avd.sh
        . "$here/scripts/lib/android-avd.sh"
        # shellcheck disable=SC1090
        . "$own_start_fns"
        say() { printf '%s\n' "$*" >>"$cdir/rec/say"; }
        ps() { l1_ps "$@"; }
        lsof() { l1_lsof "$@"; }
        if [ -n "$l1_busy" ]; then
            python3 -I -c 'import socket, sys, time
s = socket.socket()
s.bind(("127.0.0.1", int(sys.argv[1])))
s.listen(1)
open(sys.argv[2], "w").close()
time.sleep(60)' "$l1_busy" "$cdir/rec/busy-ready" &
            busy_pid=$!
            wait_for 10 "$cdir/rec/busy-ready"
        fi
        rc=0
        android_own_start "$cdir/sdk" "$cdir/rec/real-adb" "$l1_avd" "$l1_port" || rc=$?
        if [ -n "$emulator_pid" ]; then wait_for 5 "$cdir/rec/emu-argv"; fi
        printf 'rc=%s\nchecked=%s\nhold=%s\nleg=%s\n' "$rc" "$emulator_checked" "$hold_started" "$leg_dir" >"$cdir/rec/l1.result"
        : >"$cdir/rec/go"
        : >"$cdir/rec/emu-go"
        exec 8>&-
        for each in "$hold_pid" "$emulator_pid"; do
            [ -n "$each" ] || continue
            i=0
            while [ "$i" -lt 100 ] && hold_alive "$each"; do
                sleep 0.2
                i=$((i + 1))
            done
            if hold_alive "$each"; then kill_job KILL "$each"; fi
        done
        if [ -n "$busy_pid" ]; then kill_job TERM "$busy_pid"; fi
    ) >"$cdir/rec/l1.out" 2>&1 </dev/null
}
l1_res() { awk -v k="$1" 'index($0, k "=") == 1 { print substr($0, length(k) + 2) }' "$cdir/rec/l1.result" 2>/dev/null; }
# The order of the case's calls and proof reads, repeats made one: list, proof, adopt (the list the adoption
# reads), boot, name, or `other` for any call that is none of them.
l1_order() {
    awk '
    function emit(word) { if (word != last) { printf "%s%s", (count++ ? " " : ""), word; last = word } }
    /^proof / { seen = 1; emit("proof"); next }
    /^adb .* devices -l$/ { emit(seen ? "adopt" : "list"); next }
    / getprop sys\.boot_completed$/ { emit("boot"); next }
    / getprop ro\.boot\.qemu\.avd_name$/ { emit("name"); next }
    { emit("other") }
    END { printf "\n" }' "$cdir/rec/order" 2>/dev/null
}
l1_said() { # <text>: the number of lines of the start's words that hold the text
    if [ -f "$cdir/rec/say" ]; then grep -c -F -- "$1" "$cdir/rec/say"; else echo 0; fi
}

l1_cases() {
    local t tn leg want_argv want_env
    l1_reset
    l1_run
    leg="$(l1_res leg)"
    same "L1 a start with nothing wrong returns 0, with the instance checked and the holder started" "$(l1_res rc):$(l1_res checked):$(l1_res hold)" "0:1:1"
    same "L1 the order of the calls: the list, the proof, the adoption's list, the proof again, the boot reads, the name read" "$(l1_order)" "list proof adopt proof boot name"
    same "L1 the adopted id is the listed device's, and the folder holds the real adb and the serial" "$(cat "$leg/adopted" 2>/dev/null):$(cat "$leg/real" 2>/dev/null):$(cat "$leg/serial" 2>/dev/null)" "41:$cdir/rec/real-adb:emulator-$l1_port"
    same "L1 the holder is started before the emulator" "$(awk '/the run.s adb server: pid/ { a = NR } /^starting the emulator/ { b = NR } END { print (a > 0 && b > a) ? 1 : 0 }' "$cdir/rec/say")" "1"
    want_argv="-avd $l1_avd -port $l1_port -read-only -no-snapshot-load -no-snapshot-save -adb-path $cdir/rec/real-adb -no-boot-anim -no-window -audio none -no-metrics -gpu swiftshader_indirect -netdelay none -netspeed full"
    same "L1 the emulator's words: the read-only instance, no snapshot, the real adb by -adb-path, the run's console port" "$(cat "$cdir/rec/emu-argv" 2>/dev/null)" "$want_argv"
    want_env="$(printf 'ADB_EMU=0\nADB_MDNS=0\nADB_USB=0\nANDROID_ADB_SERVER_ADDRESS=127.0.0.1\nANDROID_ADB_SERVER_PORT=%s' "$(cat "$leg/port" 2>/dev/null)")"
    same "L1 the emulator's environment: the four names with the run's own port, and no other ADB name, none of ANDROID_ADB_* or ANDROID_SERIAL" "$(grep -E '^(ADB|ANDROID_ADB|ANDROID_SERIAL)' "$cdir/rec/emu-env" 2>/dev/null)" "$want_env"
    same "L1 the run's own port is not the caller's 5037" "$([ "$(cat "$leg/port" 2>/dev/null)" != 5037 ] && echo 1 || echo 0)" "1"
    same "L1 descriptor 8 does not reach the emulator" "$(cat "$cdir/rec/emu-fd8" 2>/dev/null)" "closed"

    l1_reset
    l1_pad=1
    l1_run
    same "L1 a start whose ps pads each start to 28 characters, as macOS does, returns 0 with the instance checked and the holder started" "$(l1_res rc):$(l1_res checked):$(l1_res hold)" "0:1:1"

    for t in 1 2 3 5 5n 6 6w 7; do
        l1_reset
        l1_fail=$t
        l1_run
        tn="${t%%[a-z]*}"
        same "L1 test ($t) failing alone: the start returns 3 before the adoption, with the instance unchecked" "$(l1_res rc):$(l1_res checked):$(l1_order):$(exists "$(l1_res leg)/adopted"):$(l1_said "test ($tn):")" "3:0:list proof:0:1"
    done
    for t in 1 3 7; do
        l1_reset
        l1_fail=$t
        l1_when=after
        l1_run
        same "L1 test ($t) failing after the adoption: the start returns 3 with the instance unchecked" "$(l1_res rc):$(l1_res checked):$(l1_order):$(exists "$(l1_res leg)/adopted"):$(l1_said "test ($t):"):$(l1_said 'after the adoption, so the device is left alone')" "3:0:list proof adopt proof:1:1:1"
    done
    l1_reset
    l1_extra='emulator-5584          device product:sdk_gphone64_arm64 model:sdk_gphone64_arm64 device:emu64a transport_id:42'
    l1_run
    same "L1 a second emulator on the server: the adoption is refused, the start returns 3, and nothing but the lists was sent" "$(l1_res rc):$(l1_res checked):$(l1_order):$(exists "$(l1_res leg)/adopted"):$(l1_said 'the connection was not adopted'):$(grep -c -v ' devices -l$' "$cdir/rec/calls")" "3:0:list proof adopt:0:1:0"
    l1_reset
    l1_extra='R58M12ABCDE          device usb:1-1 product:sdk model:phone device:dev transport_id:7'
    l1_run
    same "L1 a phone on the server: the adoption is refused, the start returns 3, and nothing but the lists was sent" "$(l1_res rc):$(l1_res checked):$(l1_order):$(exists "$(l1_res leg)/adopted"):$(l1_said 'the connection was not adopted'):$(grep -c -v ' devices -l$' "$cdir/rec/calls")" "3:0:list proof adopt:0:1:0"
    l1_reset
    l1_name=other_avd
    l1_run
    same "L1 a device that reports another name: the start returns 3 after the adoption, the boot reads and the name read" "$(l1_res rc):$(l1_res checked):$(l1_order):$(l1_said "reports other_avd, not $l1_avd")" "3:0:list proof adopt proof boot name:1"
    for t in "$l1_port" "$((l1_port + 1))"; do
        l1_reset
        l1_busy=$t
        l1_run
        same "L1 port $t in use on the machine: the start returns 3 and starts no holder, no server and no emulator" "$(l1_res rc):$(l1_res hold):$(l1_res leg):$(exists "$cdir/rec/emu-argv"):$(lines_of "$cdir/rec/order"):$(ls -A "$cdir/art" | wc -l | tr -d ' ')" "3:0::0:0:0"
    done
    for t in '-audio none -no-window' '-audio None'; do
        l1_reset
        l1_audio=$t
        l1_run
        same "L1 audio words [$t] are refused: the start returns 2 and starts nothing" "$(l1_res rc):$(l1_res hold):$(exists "$cdir/rec/emu-argv"):$(ls -A "$cdir/art" | wc -l | tr -d ' ')" "2:0:0:0"
    done
}

# L2: the real `finish` (with the end of the run, the check of the emulator and the end of the instance) in a
# subshell, entered with the status 0 or 143. The stand-in emulator logs each TERM it gets (its mode names what
# it does with one); `ps` answers with the process's real line, spoiled as the case says; `sleep` is the real
# one, and first records whether descriptor 8 is still open. The case's inputs: <l2_emu> the stand-in's mode or
# `none`, <l2_psmode> real, start, words, port, first-only, pad (`ps` pads each start to 28 characters, as macOS does)
# or empty (the logged start is empty), <l2_hold> skip (the holder was not started), neither,
# gone, unconfirmed or late (the word comes after 2 s), <l2_entry>, <l2_wait> the seconds the end waits for the emulator,
# <l2_refused> 1 when the client's refusal log holds a line when the run ends.
l2_ps() {
    local line count
    line="$(command ps "$@")" || return $?
    case "$*" in
        *"lstart=,command= -p "*)
            case "$l2_psmode" in
                start) line="Thu Jan  1 00:00:00 1970${line:24}" ;;
                pad) line="${line:0:24}    ${line:24}" ;;
                words) line="${line// -read-only/}" ;;
                port) line="${line// -port $emulator_port / -port 9 }" ;;
                first-only)
                    count=$(($(cat "$cdir/rec/ps-count" 2>/dev/null || echo 0) + 1))
                    echo "$count" >"$cdir/rec/ps-count"
                    if [ "$count" -gt 1 ]; then line="Thu Jan  1 00:00:00 1970${line:24}"; fi
                    ;;
            esac
            ;;
    esac
    # A start is printed in this machine's own form only under LC_ALL=C; any other locale prints another form.
    if [ "${LC_ALL:-}" != C ]; then
        case "$*" in *"lstart="*) line="Do 29. Nov. 02:06:04 2026${line:24}" ;; esac
    fi
    printf '%s\n' "$line"
}
l2_sleep() {
    if [ "$hold_started" = 1 ]; then
        if { true >&8; } 2>/dev/null; then echo open >>"$cdir/rec/fd8-during"; else echo closed >>"$cdir/rec/fd8-during"; fi
    fi
    command sleep "$@"
}
# shellcheck disable=SC2034,SC2154  # the variables are read by the call script's functions, cut at run time
l2_run() {
    local i
    # The word stands in a variable: the conformance scan reads a script with a bare -avd as one that starts a device.
    local avd_flag=-avd
    new_case wrap
    mkdir -p "$cdir/sdk/emulator"
    cp "$work/emulator-standin.sh" "$cdir/sdk/emulator/emulator"
    chmod +x "$cdir/sdk/emulator/emulator"
    printf '%s\n' "$l2_emu" >"$cdir/rec/emu-mode"
    (
        kr_guarded=1
        emulator_pid="" emulator_start="" emulator_port="$l1_port" kr_end_wait="$l2_wait"
        emulator_checked=1 emulator_serial=emulator-5586 emulator_adb="$wrap_prog"
        harness="$cdir/harness" harness_pid="" app_data_directory="" peer_forward=x service_forward=5600 peer_port=5601
        leg_dir="$cdir/leg" hold_started=0
        export KR_LEG_DIR="$cdir/leg"
        mkdir -p "$harness"
        if [ "$l2_refused" = 1 ]; then printf 'one refusal\n' >"$leg_dir/refused.log"; fi
        # shellcheck disable=SC1090
        . "$own_end_fns"
        say() { printf '%s\n' "$*" >>"$cdir/rec/say"; }
        ps() { l2_ps "$@"; }
        sleep() { l2_sleep "$@"; }
        if [ "$l2_emu" != none ]; then
            "$cdir/sdk/emulator/emulator" "$avd_flag" "$l1_avd" -port "$l1_port" -read-only >/dev/null 2>&1 &
            emulator_pid=$!
            wait_for 5 "$cdir/rec/emu-argv"
            emulator_start="$(command ps -ww -o lstart= -p "$emulator_pid")"
            if [ "$l2_psmode" = pad ]; then emulator_start="$emulator_start    "; fi
            if [ "$l2_psmode" = empty ]; then emulator_start=""; fi
        fi
        if [ "$l2_hold" != skip ]; then
            hold_started=1
            exec 8>"$cdir/rec/fd8file"
        fi
        case "$l2_hold" in
            gone) : >"$leg_dir/server-gone" ;;
            unconfirmed) : >"$leg_dir/server-unconfirmed" ;;
            late) ( command sleep 2; : >"$leg_dir/server-gone" ) & ;;
        esac
        ( ( exit "$l2_entry" ); finish ) >/dev/null 2>&1
        printf 'rc=%s\n' "$?" >"$cdir/rec/l2.result"
        if [ -n "$emulator_pid" ]; then
            : >"$cdir/rec/emu-go"
            i=0
            while [ "$i" -lt 25 ] && hold_alive "$emulator_pid"; do
                command sleep 0.2
                i=$((i + 1))
            done
            if hold_alive "$emulator_pid"; then kill_job KILL "$emulator_pid"; fi
        fi
    ) >"$cdir/rec/l2.out" 2>&1 </dev/null
}
l2_said() { # <text>
    if [ -f "$cdir/rec/say" ]; then grep -c -F -- "$1" "$cdir/rec/say"; else echo 0; fi
}
# The case's result: the status, the TERMs the emulator got, the emulator's unconfirmed-end words, the server's
# unconfirmed-end words and its no-word words, the lines the real adb and the client's refusal log got, and the
# states of descriptor 8 during the waits (`-` when no wait ran).
l2_got() {
    local fd8="-"
    if [ -s "$cdir/rec/fd8-during" ]; then fd8="$(sort -u "$cdir/rec/fd8-during" | tr '\n' ',')"; fi
    printf '%s:%s:%s:%s:%s:%s:%s:%s' "$(awk -F= '$1 == "rc" { print $2 }' "$cdir/rec/l2.result" 2>/dev/null)" "$(lines_of "$cdir/rec/emu-terms")" \
        "$(l2_said 'emulator pid')" "$(l2_said 'adb server was not confirmed ended')" "$(l2_said 'did not report its end within 15 seconds')" \
        "$(lines_of "$cdir/rec/calls")" "$(lines_of "$cdir/leg/refused.log")" "$fd8"
}
l2_cases() {
    local label want
    l2_refused=0
    while IFS='|' read -r label l2_emu l2_psmode l2_hold l2_entry l2_wait want; do
        l2_run
        same "L2 $label" "$(l2_got)" "$want"
    done <<'LIST'
an emulator that shows another start gets no TERM, and the end is not confirmed|record-term|start|skip|0|2|2:0:1:0:0:0:0:-
an emulator that shows other words gets no TERM|record-term|words|skip|0|2|2:0:1:0:0:0:0:-
an emulator that shows another console port gets no TERM|record-term|port|skip|0|2|2:0:1:0:0:0:0:-
a confirmed emulator that ends inside the wait gets one TERM and the status stays 0|record-term|real|skip|0|5|0:1:0:0:0:0:0:-
a confirmed emulator that ends inside the wait gets one TERM and the status stays 143|record-term|real|skip|143|5|143:1:0:0:0:0:0:-
a start that ps pads to 28 characters is confirmed: one TERM and the status stays 0|record-term|pad|skip|0|5|0:1:0:0:0:0:0:-
an emulator with an empty logged start gets no TERM, and the end is not confirmed|record-term|empty|skip|0|2|2:0:1:0:0:0:0:-
an emulator that never ends gets two TERMs, and the end is not confirmed, status 2|ignore-term|real|skip|0|2|2:2:1:0:0:0:0:-
a second TERM waits for a second confirmation|ignore-term|first-only|skip|0|2|2:1:1:0:0:0:0:-
no emulator and a holder that reports its end at once: no wait, the status stays|none|real|gone|0|2|0:0:0:0:0:0:0:-
no emulator and a holder that reports late: descriptor 8 is closed during the wait, the status stays|none|real|late|0|2|0:0:0:0:0:0:0:closed,
no emulator and a holder that was not confirmed ended: status 2|none|real|unconfirmed|0|2|2:0:0:1:0:0:0:-
no emulator and a holder that reports nothing in 15 seconds: status 2, descriptor 8 closed during the wait|none|real|neither|0|2|2:0:0:0:1:0:0:closed,
the holder was not started: no wait, the status stays 0|none|real|skip|0|2|0:0:0:0:0:0:0:-
the holder was not started: no wait, the status stays 143|none|real|skip|143|2|143:0:0:0:0:0:0:-
an emulator not confirmed and a holder that reports late: both ends run, status 2|record-term|words|late|0|2|2:0:1:0:0:0:0:closed,
LIST
    # The client refused a call during the run: nothing else is wrong, and the run ends with status 2 and says so.
    l2_refused=1 l2_emu=none l2_psmode=real l2_hold=skip l2_entry=0 l2_wait=2
    l2_run
    same "L2 a run whose client refused a call ends with status 2 and says so" "$(l2_got):$(l2_said 'refused a call')" "2:0:0:0:0:0:1:-:1"
    l2_refused=0
}
# R1: a result read that blocks after the action. The stand-in real adb waits 30 s for a call whose words hold
# `cat kr-probe/` (the lines the application wrote) or `pidof` (whether its process runs) and then answers as it
# would have; the readers of the 420 s wait are the call script's own, cut from it, and each holds its call to
# 15 s through `adbd`. A reader with no bound would take 30 s. The bound signals the process it started, so the
# case runs only in the namespace.
r1_bucket() { # <seconds>: `bounded` when the read ended at its bound of 15 s, else how long it took
    if [ "$1" -ge 14 ] && [ "$1" -lt 25 ]; then echo bounded; else echo "took-$1"; fi
}
# shellcheck disable=SC2034,SC2100,SC2154  # the variables are read by the call script's functions, cut at run time
r1_cases() {
    local fn
    new_case wrap
    fn="$cdir/readers.sh"
    printf 'cat kr-probe/\npidof\n' >"$cdir/rec/hang"
    grep -E '^android_(written|runs)\(\) ' "$call_script" >"$fn"
    cut_function "$call_script" adbd >>"$fn"
    (
        kr_guarded=1
        app_id=to.kala.reach
        result_name=result-r1.txt
        emulator_adb="$wrap_prog"
        emulator_serial=emulator-5586
        export KR_LEG_DIR="$cdir/leg"
        # shellcheck source=scripts/lib/android-avd.sh
        . "$here/scripts/lib/android-avd.sh"
        # shellcheck disable=SC1090
        . "$fn"
        ( s=$SECONDS; android_written >/dev/null 2>&1; echo $((SECONDS - s)) >"$cdir/rec/took-written" ) &
        ( s=$SECONDS; android_runs >/dev/null 2>&1; echo $((SECONDS - s)) >"$cdir/rec/took-runs" ) &
        wait
    ) >"$cdir/rec/r1.out" 2>&1 </dev/null
    same "R1 a read of the lines the application wrote that blocks after the action ends at its bound of 15 s" "$(r1_bucket "$(cat "$cdir/rec/took-written" 2>/dev/null || echo none)")" "bounded"
    same "R1 a read of whether the application's process runs that blocks after the action ends at its bound of 15 s" "$(r1_bucket "$(cat "$cdir/rec/took-runs" 2>/dev/null || echo none)")" "bounded"
}

# J: the driver's signals go through job numbers (`kill_job`). The canary is a python process that records each
# signal it gets in a file and ends by itself or when a file appears, so that no case kills it.
j_canary() { # <folder>: writes the canary program into the folder
    cat >"$1/canary.py" <<'PY'
import os
import signal
import sys
import time

mark, stop = sys.argv[1], sys.argv[2]


def got(number, frame):
    with open(mark, "a") as f:
        f.write(signal.Signals(number).name + "\n")


for each in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT, signal.SIGQUIT, signal.SIGUSR1):
    signal.signal(each, got)
open(mark + ".ready", "w").close()
end = time.time() + 60
while time.time() < end and not os.path.exists(stop):
    time.sleep(0.1)
PY
}
# Gives a new process the number <pid> (the kernel hands out numbers in turn: it is written into ns_last_pid
# where that is allowed, else numbers are used up until the one wanted comes round, within <seconds>) and starts
# the command in it; the process is a child of the python program, which then ends, so it is no job of the shell
# that started the program. Writes `ok <how>` or `none <how>` to <result file>.
j_reuse() { # <folder>
    cat >"$1/reuse.py" <<'PY'
import os
import sys
import time

want = int(sys.argv[1])
out = sys.argv[2]
cap = float(sys.argv[3])
command = sys.argv[4:]
how = "wrap"
try:
    with open("/proc/sys/kernel/ns_last_pid", "w") as f:
        f.write(str(want - 1))
    how = "ns_last_pid"
except OSError:
    pass
deadline = time.time() + cap
taken = False
while time.time() < deadline:
    pid = os.fork()
    if pid == 0:
        if os.getpid() == want:
            os.execvp(command[0], command)
        os._exit(0)
    if pid == want:
        taken = True
        break
    os.waitpid(pid, 0)
with open(out, "w") as f:
    f.write(("ok " if taken else "none ") + how)
PY
}
j_cases() {
    local jpid kpid cpid4 krc i how mark stop mark2 stop2 mark3 stop3 mark4 stop4
    new_case hold
    j_canary "$cdir/rec"
    j_reuse "$cdir/rec"
    mark="$cdir/rec/canary-mark"
    stop="$cdir/rec/canary-stop"
    mark2="$cdir/rec/canary2-mark"
    stop2="$cdir/rec/canary2-stop"
    mark3="$cdir/rec/canary3-mark"
    stop3="$cdir/rec/canary3-stop"
    mark4="$cdir/rec/canary4-mark"
    stop4="$cdir/rec/canary4-stop"
    # J2: a live job of this shell is signalled by its number.
    python3 -I "$cdir/rec/canary.py" "$mark2" "$stop2" >/dev/null 2>&1 </dev/null &
    kpid=$!
    wait_for 10 "$mark2.ready"
    kill_job TERM "$kpid"
    wait_for 5 "$mark2"
    same "J2 a live job of this shell gets the signal that kill_job sends it, once" "$(lines_of "$mark2"):$(head -1 "$mark2" 2>/dev/null)" "1:SIGTERM"
    : >"$stop2"
    wait "$kpid" 2>/dev/null
    # J2: a live process that is no job of this shell (a subshell that has ended started it) is not signalled, and a
    # live job of this shell that stands in the table beside it gets nothing either: a kill_job that took the job number
    # from the table without the process number it was given would signal that job. The call is made in this shell, as
    # the call above is, so that `jobs` reads this shell's table.
    python3 -I "$cdir/rec/canary.py" "$mark4" "$stop4" >/dev/null 2>&1 </dev/null &
    cpid4=$!
    wait_for 10 "$mark4.ready"
    ( python3 -I "$cdir/rec/canary.py" "$mark3" "$stop3" >/dev/null 2>&1 </dev/null & echo $! >"$cdir/rec/pid3" )
    wait_for 10 "$mark3.ready"
    kill_job TERM "$(cat "$cdir/rec/pid3")"
    krc=$?
    sleep 0.5
    same "J2 a live process that is no job of this shell is not signalled, a live job beside it gets no signal, and kill_job says so" "$krc:$(lines_of "$mark3"):$(lines_of "$mark4")" "1:0:0"
    : >"$stop3"
    : >"$stop4"
    wait "$cpid4" 2>/dev/null
    # J1: a job of this shell ends and bash reaps it; a process that is no job of this shell then holds its process
    # number, and the signal sent to the ended job reaches nothing.
    # The kernel hands out the numbers below 300 only once; the job gets one above, so that its number can come round.
    python3 -I -c 'import os
for _ in range(400):
    pid = os.fork()
    if pid == 0:
        os._exit(0)
    os.waitpid(pid, 0)'
    sleep 0.2 &
    jpid=$!
    i=0
    while [ "$i" -lt 100 ] && [ -n "$(ps -o stat= -p "$jpid" 2>/dev/null | tr -d ' ')" ]; do
        sleep 0.1
        i=$((i + 1))
    done
    python3 -I "$cdir/rec/reuse.py" "$jpid" "$cdir/rec/reuse.out" 300 python3 -I "$cdir/rec/canary.py" "$mark" "$stop" >/dev/null 2>&1 </dev/null
    how="$(cat "$cdir/rec/reuse.out" 2>/dev/null)"
    if [ "${how%% *}" = ok ] && wait_for 10 "$mark.ready" && ps -ww -o command= -p "$jpid" 2>/dev/null | grep -q -F canary.py; then
        kill_job TERM "$jpid"
        kill_job KILL "$jpid"
        sleep 1
        same "J1 a process that is no job of this shell and holds the number of a job that ended and was reaped is not signalled" "$(lines_of "$mark"):$(hold_alive "$jpid" && echo alive || echo gone)" "0:alive"
        : >"$stop"
        i=0
        while [ "$i" -lt 50 ] && hold_alive "$jpid"; do
            sleep 0.1
            i=$((i + 1))
        done
    else
        printf 'skip J1: no process could be given the number of the ended job here (%s)\n' "${how:-no result}"
        skipped=$((skipped + 1))
    fi
}
if need_namespace "H10, L1, L2, R1 and J (the call script's start and end, the result reads, the signals by job number)"; then
    ns_group H10 && h10_cases
    ns_group L1 && l1_cases
    ns_group L2 && l2_cases
    ns_group R1 && r1_cases
    ns_group J && j_cases
fi

printf 'leg-adb-check: %s checks, %s failed, %s skipped\n' "$ran" "$failures" "$skipped"
[ "$failures" = 0 ]
