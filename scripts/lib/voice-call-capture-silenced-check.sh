#!/usr/bin/env bash
# Shows that the capture-silenced leg changes the application's recording operation only where it can
# give it back, and gives it back once:
#
#   bash scripts/lib/voice-call-capture-silenced-check.sh
#
# The leg runs here against a stand-in for adb that keeps the application operation's mode in a file
# and answers the commands the leg sends, so the cases need no device. They show that the leg makes no
# change when its first read gives no user id mode word (nothing printed, only a package's mode, a
# mode the leg does not put back, the mode ignore); that a run which changes the mode ends with the
# first mode again, whichever of allow and foreground it was; that the control which keeps the silence
# and a restore the system refuses are failed by the leg's own check of the undoing; that a device
# command which does not answer is ended at its bound; and the judgement of native code's record of
# capture. It exits non-zero if any case does not hold.
set -uo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
work="$(mktemp -d "${TMPDIR:-/tmp}/kr-silence-check.XXXXXX")"
trap 'rm -rf "${work:?}"' EXIT

# shellcheck source=scripts/lib/android-avd.sh
. "$here/scripts/lib/android-avd.sh"
# shellcheck source=scripts/lib/voice-call-lock-screen.sh
. "$here/scripts/lib/voice-call-lock-screen.sh"
# shellcheck source=scripts/lib/voice-call-capture-silenced.sh
. "$here/scripts/lib/voice-call-capture-silenced.sh"

app_id=to.kala.reach
emulator_serial="emulator-5554"
emulator_adb="$work/adb"
said=/dev/null
say() { printf '%s\n' "$*" >>"$said"; }
# The screen's words are not under test here, and a wait that polls must not wait.
screen_says() { return 0; }
lock_press() { return 0; }
lock_control() { return 0; }
sleep() { :; }

# The stand-in: the application operation's mode is the word in `mode`; a set with a mode other than
# ignore is refused when `refuse` exists, and a set to ignore when `refuse-ignore` exists; `unreadable`
# and `package-only` change what a read prints; `hang` makes every command wait.
cat >"$work/adb" <<'STUB'
#!/usr/bin/env bash
state="${STUB_STATE:?}"
printf '%s\n' "$*" >>"$state/calls"
shift 2
[ ! -e "$state/hang" ] || exec sleep 30
case "$*" in
    "shell cmd appops get "*)
        if [ -e "$state/unreadable" ]; then exit 0; fi
        if [ -e "$state/package-only" ]; then echo "RECORD_AUDIO: allow"; exit 0; fi
        echo "Uid mode: RECORD_AUDIO: $(cat "$state/mode")"
        echo "RECORD_AUDIO: allow"
        ;;
    "shell cmd appops set --uid "*)
        for word; do :; done
        if [ -e "$state/refuse" ] && [ "$word" != ignore ]; then exit 0; fi
        if [ -e "$state/refuse-ignore" ] && [ "$word" = ignore ]; then exit 0; fi
        echo "$word" >"$state/mode"
        ;;
    "shell dumpsys audio")
        if [ "$(cat "$state/mode")" = ignore ]; then silenced=true; else silenced=false; fi
        echo "  -- pack:to.kala.reach -- silenced:$silenced"
        ;;
    "shell date "*) echo 1700000000000000000 ;;
esac
exit 0
STUB
chmod +x "$work/adb"

failed=0
n=0
cdir=""
check() { # <name> <0|1> <why it did not hold>
    if [ "$2" = 1 ]; then
        printf 'ok   %s\n' "$1"
    else
        printf 'FAIL %s: %s\n' "$1" "$3"
        failed=1
    fi
}
# 1 when the file holds the text.
has() { if grep -q -F -- "$2" "$1" 2>/dev/null; then echo 1; else echo 0; fi; }
# 1 when the file does not hold the text.
lacks() { if grep -q -F -- "$2" "$1" 2>/dev/null; then echo 0; else echo 1; fi; }
mode_is() { if [ "$(cat "$cdir/state/mode" 2>/dev/null)" = "$1" ]; then echo 1; else echo 0; fi; }

# A new device and a new run's folders for each case.
new_case() {
    n=$((n + 1))
    cdir="$work/case-$n"
    mkdir -p "$cdir/state" "$cdir/harness" "$cdir/art/capture-silenced"
    echo foreground >"$cdir/state/mode"
    : >"$cdir/state/calls"
    : >"$cdir/said"
    said="$cdir/said"
    export STUB_STATE="$cdir/state"
    harness="$cdir/harness"
    artefacts="$cdir/art"
    kr_android_bound=30
}
leg() { capture_silenced_leg >/dev/null 2>&1; }
applied="check=the system action is applied ok=0"
# 1 when the check "the system action is applied" is red and says that no change was made.
says_no_change() { if grep "$applied" "$harness/script-checks.txt" 2>/dev/null | grep -q "no change is made"; then echo 1; else echo 0; fi; }
# 1 when the check "the system action is applied" is red and says that the mode did not read ignore after the change was sent.
says_after_sent() { if grep "$applied" "$harness/script-checks.txt" 2>/dev/null | grep -q "after the change was sent"; then echo 1; else echo 0; fi; }
shows_action() { grep 'the system action is applied' "$harness/script-checks.txt" 2>/dev/null | head -1; }

# A leg whose first read cannot be given back makes no change: no set reaches the device and the leg's
# own check says so.
new_case
touch "$cdir/state/unreadable"
leg
check "the first read prints no mode: no set reaches the device" "$(lacks "$cdir/state/calls" "appops set")" "an application operation was set"
check "the first read prints no mode: the check fails and says no change was made" "$(says_no_change)" "$(shows_action)"

new_case
touch "$cdir/state/package-only"
leg
check "the first read shows only the package's mode: no set reaches the device" "$(lacks "$cdir/state/calls" "appops set")" "an application operation was set"
check "the first read shows only the package's mode: the check fails and says no change was made" "$(says_no_change)" "$(shows_action)"

new_case
echo deny >"$cdir/state/mode"
leg
check "the first read shows a mode the leg does not put back: no set reaches the device" "$(lacks "$cdir/state/calls" "appops set")" "an application operation was set"
check "the first read shows a mode the leg does not put back: the check fails and says no change was made" "$(says_no_change)" "$(shows_action)"
check "the first read shows a mode the leg does not put back: the mode is left as it was" "$(mode_is deny)" "the mode changed"

new_case
echo ignore >"$cdir/state/mode"
leg
check "the first read shows the mode ignore: no set reaches the device" "$(lacks "$cdir/state/calls" "appops set")" "an application operation was set"
check "the first read shows the mode ignore: the check fails and says no change was made" "$(says_no_change)" "$(shows_action)"

for first in foreground allow; do
    new_case
    echo "$first" >"$cdir/state/mode"
    leg
    check "a run that changes the mode from $first: the mode is $first again" "$(mode_is "$first")" "the mode is $(cat "$cdir/state/mode")"
    check "a run that changes the mode from $first: the action was applied" "$(has "$harness/script-checks.txt" "check=the system action is applied ok=1")" "the check is not ok"
    check "a run that changes the mode from $first: the check of the undoing is ok" "$(has "$harness/script-checks.txt" "check=the application operation is put back as the leg found it ok=1")" "the check is not ok"
    check "a run that changes the mode from $first: the mode is set to ignore once and back to $first once" "$(if [ "$(grep -c 'appops set --uid to.kala.reach RECORD_AUDIO ignore' "$cdir/state/calls")" = 1 ] && [ "$(grep -c "appops set --uid to.kala.reach RECORD_AUDIO $first\$" "$cdir/state/calls")" = 1 ]; then echo 1; else echo 0; fi)" "$(grep 'appops set' "$cdir/state/calls" | tr '\n' '|')"
done

new_case
KR_SILENCE_ACTION=none leg
check "the control makes no change: no set reaches the device" "$(lacks "$cdir/state/calls" "appops set")" "an application operation was set"
check "the control makes no change: the check says no change was made" "$(has "$harness/script-checks.txt" "no change was made")" "$(grep 'put back' "$harness/script-checks.txt" 2>/dev/null | head -1)"

new_case
KR_SILENCE_ACTION=hold leg
check "the control that holds the silence: the mode still reads ignore when the leg ends" "$(mode_is ignore)" "the mode is $(cat "$cdir/state/mode")"
check "the control that holds the silence: the check of the undoing fails" "$(has "$harness/script-checks.txt" "check=the application operation is put back as the leg found it ok=0")" "the check is not red"

new_case
touch "$cdir/state/refuse"
leg
check "a refused give-back: the mode still reads ignore" "$(mode_is ignore)" "the mode is $(cat "$cdir/state/mode")"
check "a refused give-back: the check fails" "$(has "$harness/script-checks.txt" "check=the application operation is put back as the leg found it ok=0")" "the check is not red"

# A refused action: the set to ignore is sent and the system does not take it, so the mode does not read ignore
# after the change was sent.
new_case
touch "$cdir/state/refuse-ignore"
leg
check "a refused action: the set to ignore reached the device once" "$(if [ "$(grep -c 'appops set --uid to.kala.reach RECORD_AUDIO ignore' "$cdir/state/calls")" = 1 ]; then echo 1; else echo 0; fi)" "$(grep 'appops set' "$cdir/state/calls" | tr '\n' '|')"
check "a refused action: the check of the action fails and says that the mode did not read ignore after the change was sent" "$(says_after_sent)" "$(shows_action)"
check "a refused action: the mode is the one the leg found" "$(mode_is foreground)" "the mode is $(cat "$cdir/state/mode")"
check "a refused action: the check of the undoing is ok" "$(has "$harness/script-checks.txt" "check=the application operation is put back as the leg found it ok=1")" "$(grep 'put back' "$harness/script-checks.txt" 2>/dev/null | head -1)"

# The bound ends a command that does not answer by a signal to the process it started, so this case runs
# only where KR_LEG_NAMESPACE=1 says that the process table is the job's own.
if [ "${KR_LEG_NAMESPACE:-0}" = 1 ]; then
    new_case
    touch "$cdir/state/hang"
    kr_android_bound=2
    started=$SECONDS
    lock_device shell dumpsys audio >/dev/null 2>&1
    lock_rc=$?
    took=$((SECONDS - started))
    check "a device that does not answer: a command of the leg ends with status 124" "$(if [ "$lock_rc" = 124 ]; then echo 1; else echo 0; fi)" "status $lock_rc"
    check "a device that does not answer: a command of the leg ends inside 10 s, at its bound of 2 s" "$(if [ "$took" -lt 10 ]; then echo 1; else echo 0; fi)" "ended after $took seconds"
    kr_android_bound=30
else
    echo "skip a device that does not answer: it signals, so it runs only with KR_LEG_NAMESPACE=1"
fi

# The judgement of native code's record of capture: carried, silenced only after the action, carried
# again only after the undoing, and nothing after that.
verdict() { # <the states> <action ms> <undoing ms>
    silence_trail_verdict "check=native code held the capture the system silenced ok=1 detail=$1" "$(($2 * 1000000))" "$(($3 * 1000000))"
}
# 1 when the verdict's first word is the one given (the shell that macOS ships cannot parse a case
# inside a command substitution, so the word is compared here).
verdict_is() { # <0|1> <the states> <action ms> <undoing ms>
    local word="$1"
    shift
    if [ "$(verdict "$@" | cut -d' ' -f1)" = "$word" ]; then echo 1; else echo 0; fi
}
good="capturing@1000/900 suspended_by_system@2000/1500 capturing@3000/2500"
late="capturing@1000/900 suspended_by_system@2600/1500 capturing@3000/2500"
held="capturing@1000/900 suspended_by_system@2000/1500"
again="$good suspended_by_system@4000/3500"
check "the trail: carried, silenced after the action, carried after the undoing" "$(verdict_is 1 "$good" 1500 2500)" "$(verdict "$good" 1500 2500)"
check "the trail: a silence seen only after the undoing fails" "$(verdict_is 0 "$late" 1500 2500)" "$(verdict "$late" 1500 2500)"
check "the trail: a silence that is never given back fails" "$(verdict_is 0 "$held" 1500 2500)" "$(verdict "$held" 1500 2500)"
check "the trail: a later suspension after the recovery fails" "$(verdict_is 0 "$again" 1500 2500)" "$(verdict "$again" 1500 2500)"

if [ "$failed" = 0 ]; then
    echo "voice-call-capture-silenced-check: every case holds"
else
    echo "voice-call-capture-silenced-check: a case does not hold"
fi
exit "$failed"
