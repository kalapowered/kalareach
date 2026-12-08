#!/usr/bin/env bash
# Starts the host of an installed release and has it create and close a session.
#
#   scripts/check-host-start.sh <kr program of the installed release>
#
# `kr host install` copies and admits a release, and `kr --version` reads nothing of the host, so
# neither shows that the control daemon, a worker and a shell of the release start. This does: it
# chooses the standalone start, installs the shells' startup entries, creates a session with no
# terminal attached (`kr new --invisible --headless`), lists it, and closes it. It then stops the
# control daemon that `kr new` started, removes the startup entries it installed, and removes the
# state and runtime directories made for the run, and on Linux the home directory too, so a person's
# own host is never read or written. It runs only on a throwaway machine (a CI runner, which sets CI,
# or a guest, with KR_THROWAWAY_HOST=1): a started host keeps its device keys in the machine's key
# store, which on macOS is the login keychain of the account that runs it, and on macOS the startup
# entries go into that account's shell startup files.
# On macOS this script needs KR_ALLOW_ACCOUNT_LAUNCHD=1: it starts a daemon and sessions, which load jobs into the account's own launchd, and it refuses to start without it.
# With KR_HOST_START_EXPECTS_UPDATE_POINTER set, which the release workflow's install step alone sets,
# it also runs the installed program's doctor while the daemon is up and refuses a build whose doctor
# says that it holds no update pointer (`scripts/check-update-pointer-build.py check-doctor`): the one
# check that the shipped program itself reads its pointer. Without the variable it does not run it.
# The doctor has a bound of KR_START_DOCTOR_SECONDS (180, for the first doctor on a cold host, which
# asks the daemon for launch probes): one that is still running then is ended and refused with words
# on the bound, after the last 20 lines of its error output. Where the reader of its document
# refuses, the script prints the doctor's exit status and those lines before its own refusal line.
# `scripts/check-host-start.sh self-test` runs the check against a stand-in for `kr`, starts no real
# host and needs none of that.

set -euo pipefail

# How long a closed session may stay listed, how long a daemon may take to stop, and how long the
# installed program's doctor may run where the check asks for it. The self-test shortens all three.
close_wait="${KR_START_CLOSE_SECONDS:-20}"
stop_wait="${KR_START_STOP_SECONDS:-10}"
doctor_wait="${KR_START_DOCTOR_SECONDS:-180}"

# The process `kr new` names for the control daemon, whether it says it started it or says that the
# one it started did not answer (`crates/kr-cli/src/startup.rs`).
process_of() { sed -n 's/.*the control daemon.*(process \([0-9][0-9]*\)).*/\1/p' | head -1; }

# The real run: the stand-in's self-test, or the check of an installed release's `kr`. Only this
# function refuses a Mac run that did not ask for the account's own launchd, and it does so before
# anything is made or started; `start_and_check` is the check itself, which the self-test runs
# against its stand-in.
main() {
    if [ "${1:-}" = self-test ]; then
        self_test
        return
    fi
    kr="${1:?name the kr program of the installed release}"
    if [ "${CI:-}" != true ] && [ "${KR_THROWAWAY_HOST:-}" != 1 ]; then
        echo "check-host-start: this starts a host and keeps its keys in the machine's key store; run it on a throwaway machine (CI=true or KR_THROWAWAY_HOST=1)" >&2
        exit 2
    fi

    # shellcheck source=scripts/lib/account-launchd.sh
    . "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/lib/account-launchd.sh"
    require_account_launchd "$(uname -s)"
    start_and_check "$kr"
}

# start_and_check <kr program>: starts the host of an installed release through that `kr` and has
# it create and close a session, then ends what it started. It refuses nothing itself.
start_and_check() {
    kr="$1"
    work="$(mktemp -d "${TMPDIR:-/tmp}/kr-host-start.XXXXXX")"
    chmod 700 "$work"
    mkdir -m 700 "$work/home" "$work/state" "$work/run"
    export KR_STATE_DIR="$work/state" KR_RUNTIME_DIR="$work/run"
    if [ "$(uname -s)" = Linux ]; then
        mkdir -m 700 "$work/home/.config"
        export HOME="$work/home" XDG_CONFIG_HOME="$work/home/.config"
    fi
    daemon=""
    failed=0
    cleanup() {
        local status=$?
        "$kr" close 1 > /dev/null 2>&1 || true
        # The daemon is the process `kr new` reported starting; nothing else is ended. A process that
        # is still alive after the wait fails the check, and the directories it uses stay where they
        # are, since removing them under a running daemon proves nothing.
        if [ -n "$daemon" ]; then
            kill "$daemon" 2> /dev/null || true
            for ((waited = 0; waited < stop_wait; waited++)); do kill -0 "$daemon" 2> /dev/null || break; sleep 1; done
            if kill -0 "$daemon" 2> /dev/null; then
                echo "check-host-start: the control daemon (process $daemon) is still running $stop_wait seconds after it was asked to stop; $work stays" >&2
                exit 1
            fi
        fi
        "$kr" shell remove > /dev/null 2>&1 || true
        chmod -R u+w "${work:?}" 2> /dev/null || true
        rm -rf "${work:?}"
        # A step that ended the script under `set -e` keeps its own status.
        if [ "$failed" -ne 0 ]; then exit 1; fi
        exit "$status"
    }
    trap cleanup EXIT
    # The last 20 lines of what the installed kr's doctor wrote on its error output, each cut at 300
    # characters: a doctor that fails on a runner shows nothing else, and the folder is removed after.
    show_doctor_error() {
        if [ -s "$work/doctor.err" ]; then
            echo "check-host-start: the last lines of the doctor's error output:" >&2
            tail -n 20 "$work/doctor.err" | cut -c1-300 | awk '{ print "    " $0 }' >&2
        else
            echo "check-host-start: the doctor wrote nothing on its error output" >&2
        fi
    }

    "$kr" host startup --set standalone
    "$kr" shell install
    if ! created="$("$kr" new --invisible --headless 2>&1)"; then
        printf '%s\n' "$created"
        daemon="$(printf '%s\n' "$created" | process_of)"
        echo "check-host-start: kr new failed" >&2
        failed=1
        exit 1
    fi
    printf '%s\n' "$created"
    daemon="$(printf '%s\n' "$created" | process_of)"
    if [ -z "$daemon" ]; then
        echo "check-host-start: kr new did not say which process it started as the control daemon, so its stop cannot be shown" >&2
        failed=1
        exit 1
    fi
    if ! listed="$("$kr" list)"; then
        echo "check-host-start: kr list failed" >&2
        failed=1
        exit 1
    fi
    printf '%s\n' "$listed"
    case "$listed" in
        *"no sessions"* | "") echo "check-host-start: the host lists no session after it created one" >&2; failed=1; exit 1 ;;
    esac
    # Only where KR_HOST_START_EXPECTS_UPDATE_POINTER is set, which the release workflow's install step
    # alone sets: the control daemon is up here, which the doctor needs, and the installed program's own
    # doctor must not say that this build holds no update pointer. Without the variable nothing here runs.
    if [ -n "${KR_HOST_START_EXPECTS_UPDATE_POINTER:-}" ]; then
        checker="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/check-update-pointer-build.py"
        # The doctor runs with a bound of its own, in the background, so that one that hangs on a runner
        # does not hold the step until the job's limit. It is ended by its own process number.
        "$kr" --json doctor > "$work/doctor.json" 2> "$work/doctor.err" &
        doctor_process=$!
        doctor_status=running
        for ((waited = 0; waited < doctor_wait; waited++)); do
            if ! kill -0 "$doctor_process" 2> /dev/null; then
                if wait "$doctor_process"; then doctor_status=0; else doctor_status=$?; fi
                break
            fi
            sleep 1
        done
        # A doctor that ended in the last second of the wait is read as ended, and its document is read.
        if [ "$doctor_status" = running ] && ! kill -0 "$doctor_process" 2> /dev/null; then
            if wait "$doctor_process"; then doctor_status=0; else doctor_status=$?; fi
        fi
        if [ "$doctor_status" = running ]; then
            kill "$doctor_process" 2> /dev/null || true
            for ((waited = 0; waited < 5; waited++)); do kill -0 "$doctor_process" 2> /dev/null || break; sleep 1; done
            if kill -0 "$doctor_process" 2> /dev/null; then kill -9 "$doctor_process" 2> /dev/null || true; fi
            { wait "$doctor_process"; } 2> /dev/null || true
            echo "check-host-start: the installed kr's doctor was still running $doctor_wait seconds after it was started, and was ended" >&2
            show_doctor_error
            failed=1
            exit 1
        fi
        if ! python3 -I -B "$checker" check-doctor --document "$work/doctor.json"; then
            echo "check-host-start: the installed kr's doctor ended with status $doctor_status" >&2
            show_doctor_error
            echo "check-host-start: the installed kr's doctor does not show that this build holds an update pointer" >&2
            failed=1
            exit 1
        fi
    fi
    "$kr" close 1
    # A close is asked for and takes a moment: the daemon is stopped once no session is left.
    closed=no
    list_failed=no
    for ((waited = 0; waited < close_wait; waited++)); do
        if listed="$("$kr" list)"; then
            list_failed=no
            case "$listed" in *"no sessions"*) closed=yes; break ;; esac
        else
            list_failed=yes
        fi
        sleep 1
    done
    if [ "$closed" != yes ]; then
        if [ "$list_failed" = yes ]; then
            echo "check-host-start: kr list failed while the session was being closed, so its closing was not seen" >&2
        else
            echo "check-host-start: the session was still listed $close_wait seconds after it was closed" >&2
        fi
        failed=1
        exit 1
    fi
    echo "check-host-start: the control daemon, a worker and a shell of $("$kr" --version) started, and the session closed"
}

self_test() {
    local work status=0 expected_exit
    work="$(mktemp -d "${TMPDIR:-/tmp}/kr-host-start-test.XXXXXX")"
    trap 'rm -rf "${work:?}"; trap - RETURN' RETURN
    # A stand-in for `kr` that answers as the real one does, as far as this script reads it. The text
    # it prints when the daemon does not answer is the real one.
    cat > "$work/kr" << 'KR'
#!/usr/bin/env bash
state="$KR_STAND_IN_STATE"
case "$1" in
    host) [ "$SCENARIO" = startup_fails ] && exit 3; exit 0 ;;
    shell) exit 0 ;;
    new)
        case "$SCENARIO" in
            no_pid) echo "session 1 created"; : > "$state/open"; exit 0 ;;
            stuck) bash -c "trap '' TERM; while :; do sleep 1; done" > /dev/null 2>&1 & ;;
            *) sleep 300 > /dev/null 2>&1 & ;;
        esac
        pid=$!
        echo "$pid" > "$state/pid"
        if [ "$SCENARIO" = new_fails ]; then
            echo "the control daemon this command started for environment test (process $pid) did not answer within 30 seconds: no answer; it is still running, and its log holds nothing since it started; what it writes is in $state/log"
            exit 7
        fi
        echo "started the control daemon for environment test (process $pid) under the standalone start"
        echo "session 1 created"; : > "$state/open"; exit 0 ;;
    list)
        [ "$SCENARIO" = list_fails ] && exit 9
        [ "$SCENARIO" = list_fails_after_close ] && [ -e "$state/closed" ] && exit 9
        if [ -e "$state/open" ]; then echo "1 running"; else echo "no sessions"; fi ;;
    close) : > "$state/closed"; [ "$SCENARIO" = never_closes ] || [ "$SCENARIO" = list_fails_after_close ] || rm -f "$state/open" ;;
    --version) echo "kr stand-in" ;;
    --json)
        case "$SCENARIO" in
            doctor_fails)
                for line in $(seq 1 25); do
                    if [ "$line" = 24 ]; then echo "doctor stand-in error line 24 $(printf '%0400d' 0)" >&2; else echo "doctor stand-in error line $line" >&2; fi
                done
                exit 3 ;;
            doctor_hangs) echo "$$" > "$state/doctor-pid"; exec sleep 30 ;;
            *) cat "$state/doctor.json" ;;
        esac ;;
esac
KR
    chmod +x "$work/kr"
    run_case() { # <scenario> <wanted exit: 0 or 1> <text the output must hold> <whether the daemon is gone afterwards: yes or no> <what it shows> [<a further text the output must hold, or "!" and a text it must not hold>...]
        local out rc=0 gone=yes exit_ok asks="" also=yes i needle
        mkdir -p "$work/state" "$work/tmp"
        rm -f "$work/state/pid" "$work/state/open" "$work/state/closed" "$work/state/doctor.json" "$work/state/doctor-pid"
        # The two scenarios that ask for the doctor's answer: the stand-in prints the document that the
        # real doctor writes for the check, of a build that holds a pointer (read turned off here) and
        # of one that holds none.
        case "$1" in
            pointer_held) asks=1; printf '%s\n' '{"doctor":{"checks":[{"id":"update-check","status":"ok","detail":"KR_NO_UPDATE_CHECK is set, so the daily read does not run"}]}}' > "$work/state/doctor.json" ;;
            no_pointer) asks=1; printf '%s\n' '{"doctor":{"checks":[{"id":"update-check","status":"not_applicable","detail":"this build holds no update pointer, so the daily read does not run"}]}}' > "$work/state/doctor.json" ;;
            doctor_fails | doctor_hangs) asks=1 ;;
        esac
        out="$(SCENARIO="$1" KR_HOST_START_EXPECTS_UPDATE_POINTER="$asks" KR_STAND_IN_STATE="$work/state" TMPDIR="$work/tmp" KR_START_CLOSE_SECONDS=2 KR_START_STOP_SECONDS=2 KR_START_DOCTOR_SECONDS=2 bash -c 'set -euo pipefail; . "$1"; start_and_check "$2"' check-host-start "${BASH_SOURCE[0]}" "$work/kr" 2>&1)" || rc=$?
        if [ -f "$work/state/pid" ] && kill -0 "$(cat "$work/state/pid")" 2> /dev/null; then
            gone=no
            kill -9 "$(cat "$work/state/pid")" 2> /dev/null || true
        fi
        # A doctor stand-in that does not end is no daemon, but it counts as one that is not gone. It is
        # only looked at: it ends by itself, since it was started to sleep for a short time.
        if [ -f "$work/state/doctor-pid" ] && kill -0 "$(cat "$work/state/doctor-pid")" 2> /dev/null; then
            gone=no
        fi
        expected_exit="$2"
        exit_ok=no
        if [ "$expected_exit" = 0 ] && [ "$rc" -eq 0 ]; then exit_ok=yes; fi
        if [ "$expected_exit" = 1 ] && [ "$rc" -ne 0 ]; then exit_ok=yes; fi
        for ((i = 6; i <= $#; i++)); do
            needle="${!i}"
            case "$needle" in
                '!'*) if grep -q -F -- "${needle#!}" <<< "$out"; then also=no; fi ;;
                *) if ! grep -q -F -- "$needle" <<< "$out"; then also=no; fi ;;
            esac
        done
        if [ "$exit_ok" = yes ] && grep -q -F -- "$3" <<< "$out" && [ "$also" = yes ] && [ "$gone" = "$4" ]; then
            echo "self-test ok: $5"
        else
            echo "self-test FAILED: $5 (exit $rc, daemon gone: $gone)"
            printf '%s\n' "$out" | sed 's/^/    /'
            status=1
        fi
        rm -rf "${work:?}/tmp" "${work:?}/state"
    }
    run_case ok 0 "and the session closed" yes "a host that starts, lists a session and closes it passes, and its daemon is stopped"
    run_case new_fails 1 "kr new failed" yes "a kr new that fails with the real text names its daemon, fails, and the daemon is stopped"
    run_case no_pid 1 "did not say which process" yes "a kr new that names no process fails"
    run_case list_fails 1 "kr list failed" yes "a kr list that fails is named as that"
    run_case list_fails_after_close 1 "while the session was being closed" yes "a kr list that fails after the session was closed is named as that, and not as a session still listed"
    run_case never_closes 1 "still listed" yes "a session that stays listed after it is closed fails"
    run_case startup_fails 1 "" yes "a startup step that fails fails the check"
    run_case stuck 1 "is still running" no "a daemon that ignores the stop is named and its directories stay"
    run_case pointer_held 0 "and the session closed" yes "where the variable asks, a doctor that does not say the build holds no update pointer passes"
    run_case no_pointer 1 "does not show that this build holds an update pointer" yes "where the variable asks, a doctor that says the build holds no update pointer fails, and the daemon is stopped"
    run_case doctor_fails 1 "doctor stand-in error line 25" yes "a doctor that fails and writes no document: its status and the last 20 of its 25 error lines are printed, each cut at 300 characters" "ended with status 3" "doctor stand-in error line 6" "!doctor stand-in error line 5" "line 24 $(printf '%0270d' 0)" "!$(printf '%0271d' 0)"
    run_case doctor_hangs 1 "was still running 2 seconds after it was started" yes "a doctor that does not end is ended at its bound and refused, and nothing of it is left running"
    [ "$status" -eq 0 ] && echo "check-host-start: the self-test passed"
    return "$status"
}


# A script that is sourced only defines its functions, which the self-test's stand-in runs use.
if [ "${BASH_SOURCE[0]}" = "$0" ]; then
    main "$@"
fi
