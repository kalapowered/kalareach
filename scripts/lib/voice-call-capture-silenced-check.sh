#!/usr/bin/env bash
# Shows that the capture-silenced leg changes a setting of the virtual device only where it can put
# the setting back, and that a record of what it found outlives a run that did not:
#
#   bash scripts/lib/voice-call-capture-silenced-check.sh
#
# The leg runs here against a stand-in for adb that keeps the application operation's mode in a file
# and answers the commands the leg sends, so the cases need no device. They show that the leg makes no
# change when its first read gives no user id mode word (nothing printed, only a package's mode, a
# mode the leg does not put back), when the record cannot be kept and when a record of an earlier
# change is still there; that a run which changes the mode keeps the record while it does and
# removes it only after the mode reads as it was; that a restore the system refuses fails and keeps the
# record, and that the next start puts the mode back from it before anything else; that a record that
# cannot be read or names a mode the leg does not set is refused and kept; that a device command which
# does not answer is ended at its bound; that every script that checks the device's name calls the
# restore right after; and the judgement of native code's record of capture. It exits non-zero if any
# case does not hold.
set -uo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
work="$(mktemp -d "${TMPDIR:-/tmp}/kr-silence-check.XXXXXX")"
trap 'chmod -R u+rwx "${work:?}" 2>/dev/null; rm -rf "${work:?}"' EXIT

# shellcheck source=scripts/lib/android-avd.sh
. "$here/scripts/lib/android-avd.sh"
# shellcheck source=scripts/lib/voice-call-lock-screen.sh
. "$here/scripts/lib/voice-call-lock-screen.sh"
# shellcheck source=scripts/lib/voice-call-capture-silenced.sh
. "$here/scripts/lib/voice-call-capture-silenced.sh"

app_id=to.kala.reach
emulator_serial="emulator-5554"
emulator_avd=Test_AVD
emulator_adb="$work/adb"
said=/dev/null
say() { printf '%s\n' "$*" >>"$said"; }
# The screen's words are not under test here, and a wait that polls must not wait.
screen_says() { return 0; }
lock_press() { return 0; }
lock_control() { return 0; }
sleep() { :; }

# The stand-in: the application operation's mode is the word in `mode`; a set with a mode other than
# ignore is refused when `refuse` exists; `unreadable`, `package-only` and `not-installed` change what
# a read prints; `hang` makes every command wait; the record's presence at each set is noted.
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
        if [ -e "$state/not-installed" ]; then echo "Error: No UID for to.kala.reach in user 0"; exit 0; fi
        echo "Uid mode: RECORD_AUDIO: $(cat "$state/mode")"
        echo "RECORD_AUDIO: allow"
        ;;
    "shell cmd appops set --uid "*)
        for word; do :; done
        if [ -e "${STUB_RECORD:?}" ]; then echo "$word" >>"$state/set-while-record-stands"; fi
        if [ -e "$state/refuse" ] && [ "$word" != ignore ]; then exit 0; fi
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
record=""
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
# 1 when the file exists.
exists() { if [ -e "$1" ]; then echo 1; else echo 0; fi; }
gone() { if [ -e "$1" ]; then echo 0; else echo 1; fi; }
mode_is() { if [ "$(cat "$cdir/state/mode" 2>/dev/null)" = "$1" ]; then echo 1; else echo 0; fi; }

# A new device, a new record place and a new run's folders for each case.
new_case() {
    n=$((n + 1))
    cdir="$work/case-$n"
    mkdir -p "$cdir/state" "$cdir/avd/$emulator_avd.avd" "$cdir/harness" "$cdir/art/capture-silenced"
    echo foreground >"$cdir/state/mode"
    : >"$cdir/state/calls"
    : >"$cdir/said"
    said="$cdir/said"
    export STUB_STATE="$cdir/state" ANDROID_AVD_HOME="$cdir/avd"
    record="$cdir/avd/$emulator_avd.avd/kr-appop-restore"
    export STUB_RECORD="$record"
    harness="$cdir/harness"
    artefacts="$cdir/art"
    kr_android_bound=30
}
leg() { capture_silenced_leg >/dev/null 2>&1; }
applied="check=the system action is applied ok=0"

# A leg whose first read cannot be put back makes no change: no set reaches the device, no record is
# made and the leg's own check says so.
no_change() { # <name>
    check "$1: no set reaches the device" "$(lacks "$cdir/state/calls" "appops set")" "an application operation was set"
    check "$1: no record is made" "$(gone "$record")" "a record stands"
    check "$1: the check \"the system action is applied\" fails and says no change was made" \
        "$(if grep "$applied" "$harness/script-checks.txt" 2>/dev/null | grep -q "no change is made"; then echo 1; else echo 0; fi)" \
        "$(grep 'the system action is applied' "$harness/script-checks.txt" 2>/dev/null | head -1)"
}

new_case
touch "$cdir/state/unreadable"
leg
no_change "the first read prints no mode"

new_case
touch "$cdir/state/package-only"
leg
no_change "the first read shows only the package's mode"

new_case
echo deny >"$cdir/state/mode"
leg
no_change "the first read shows a mode the leg does not put back"
check "a mode the leg does not put back is left as it was" "$(mode_is deny)" "the mode changed"

new_case
chmod 555 "$cdir/avd/$emulator_avd.avd"
leg
check "the record cannot be kept: no set reaches the device" "$(lacks "$cdir/state/calls" "appops set")" "an application operation was set"
check "the record cannot be kept: the check fails and says no change was made" \
    "$(if grep "$applied" "$harness/script-checks.txt" 2>/dev/null | grep -q "no change is made"; then echo 1; else echo 0; fi)" \
    "$(grep 'the system action is applied' "$harness/script-checks.txt" 2>/dev/null | head -1)"
chmod 755 "$cdir/avd/$emulator_avd.avd"

new_case
printf 'to.kala.reach RECORD_AUDIO foreground\n' >"$record"
leg
check "a record of an earlier change is there: no set reaches the device" "$(lacks "$cdir/state/calls" "appops set")" "an application operation was set"
check "a record of an earlier change is there: it is kept" "$(exists "$record")" "the record is gone"

new_case
leg
check "a run that changes the mode: the mode reads ignore only between the action and its undoing, and is the first word again" "$(mode_is foreground)" "the mode is $(cat "$cdir/state/mode")"
check "a run that changes the mode: the record stood at both sets" "$(if [ "$(grep -c . "$cdir/state/set-while-record-stands" 2>/dev/null)" = 2 ]; then echo 1; else echo 0; fi)" "$(cat "$cdir/state/set-while-record-stands" 2>/dev/null | tr '\n' ' ')"
check "a run that changes the mode: the record is removed after the read-back" "$(gone "$record")" "the record stands"
check "a run that changes the mode: the action was applied" "$(has "$harness/script-checks.txt" "check=the system action is applied ok=1")" "the check is not ok"
check "a run that changes the mode: the mode was put back" "$(has "$harness/script-checks.txt" "check=the application operation is put back as the leg found it ok=1")" "the check is not ok"

new_case
KR_SILENCE_ACTION=none leg
check "the control makes no change: no set reaches the device" "$(lacks "$cdir/state/calls" "appops set")" "an application operation was set"
check "the control makes no change: the check says no change was made" "$(has "$harness/script-checks.txt" "no change was made")" "$(grep 'put back' "$harness/script-checks.txt" 2>/dev/null | head -1)"

new_case
KR_SILENCE_ACTION=hold leg
check "the control that holds the silence: the mode still reads ignore when the leg ends" "$(mode_is ignore)" "the mode is $(cat "$cdir/state/mode")"
check "the control that holds the silence: the record stands" "$(exists "$record")" "the record is gone"
check "the control that holds the silence: the check of the undoing fails" "$(has "$harness/script-checks.txt" "check=the application operation is put back as the leg found it ok=0")" "the check is not red"
silence_restore >/dev/null 2>&1
check "the control that holds the silence: the run's end puts the mode back" "$(mode_is foreground)" "the mode is $(cat "$cdir/state/mode")"
check "the control that holds the silence: the run's end removes the record" "$(gone "$record")" "the record stands"

new_case
touch "$cdir/state/refuse"
leg
check "a refused restore: the mode still reads ignore" "$(mode_is ignore)" "the mode is $(cat "$cdir/state/mode")"
check "a refused restore: the record stands" "$(has "$record" "to.kala.reach RECORD_AUDIO foreground")" "the record is $(cat "$record" 2>/dev/null)"
check "a refused restore: the check fails" "$(has "$harness/script-checks.txt" "check=the application operation is put back as the leg found it ok=0")" "the check is not red"
silence_restore >/dev/null 2>&1
restore_rc=$?
check "a refused restore: the run's end fails too" "$(if [ "$restore_rc" = 1 ]; then echo 1; else echo 0; fi)" "status $restore_rc"
check "a refused restore: the record is kept after the run's end" "$(exists "$record")" "the record is gone"
/bin/rm -f "$cdir/state/refuse"
out="$(kr_android_restore_leftover "$emulator_adb" "$emulator_serial" "$emulator_avd" 2>&1)"
start_rc=$?
check "the next start puts the mode back from the record" "$(if [ "$start_rc" = 0 ] && [ "$(cat "$cdir/state/mode")" = foreground ]; then echo 1; else echo 0; fi)" "status $start_rc, mode $(cat "$cdir/state/mode"): $out"
check "the next start removes the record once it reads the mode back" "$(gone "$record")" "the record stands"
out="$(kr_android_restore_leftover "$emulator_adb" "$emulator_serial" "$emulator_avd" 2>&1)"
start_rc=$?
check "a start with no record changes nothing" "$(if [ "$start_rc" = 0 ] && [ -z "$out" ]; then echo 1; else echo 0; fi)" "status $start_rc: $out"

new_case
printf 'garbage\n' >"$record"
out="$(kr_android_restore_leftover "$emulator_adb" "$emulator_serial" "$emulator_avd" 2>&1)"
start_rc=$?
check "a record that cannot be read is refused" "$(if [ "$start_rc" = 1 ] && [ "$(exists "$record")" = 1 ]; then echo 1; else echo 0; fi)" "status $start_rc: $out"
check "a record that cannot be read: no set reaches the device" "$(lacks "$cdir/state/calls" "appops set")" "an application operation was set"

new_case
printf 'to.kala.reach RECORD_AUDIO ignore\n' >"$record"
out="$(kr_android_restore_leftover "$emulator_adb" "$emulator_serial" "$emulator_avd" 2>&1)"
start_rc=$?
check "a record that names ignore is refused and kept" "$(if [ "$start_rc" = 1 ] && [ "$(exists "$record")" = 1 ]; then echo 1; else echo 0; fi)" "status $start_rc: $out"
check "a record that names ignore: no set reaches the device" "$(lacks "$cdir/state/calls" "appops set")" "an application operation was set"

new_case
printf 'to.kala.reach RECORD_AUDIO foreground\n' >"$record"
touch "$cdir/state/not-installed"
out="$(kr_android_restore_leftover "$emulator_adb" "$emulator_serial" "$emulator_avd" 2>&1)"
start_rc=$?
check "an application that is not installed holds no mode: the record is removed and nothing is set" "$(if [ "$start_rc" = 0 ] && [ "$(gone "$record")" = 1 ] && [ "$(lacks "$cdir/state/calls" "appops set")" = 1 ]; then echo 1; else echo 0; fi)" "$out"

new_case
printf 'to.kala.reach RECORD_AUDIO foreground\n' >"$record"
touch "$cdir/state/unreadable"
out="$(kr_android_restore_leftover "$emulator_adb" "$emulator_serial" "$emulator_avd" 2>&1)"
start_rc=$?
check "a mode that cannot be read at a start fails and keeps the record" "$(if [ "$start_rc" = 1 ] && [ "$(exists "$record")" = 1 ] && [ "$(lacks "$cdir/state/calls" "appops set")" = 1 ]; then echo 1; else echo 0; fi)" "$out"

new_case
printf 'to.kala.reach RECORD_AUDIO foreground\n' >"$record"
touch "$cdir/state/hang"
kr_android_bound=2
started=$SECONDS
out="$(kr_android_restore_leftover "$emulator_adb" "$emulator_serial" "$emulator_avd" 2>&1)"
restore_rc=$?
took=$((SECONDS - started))
check "a device that does not answer: the restore ends at its bound and fails" "$(if [ "$restore_rc" = 1 ] && [ "$took" -lt 20 ]; then echo 1; else echo 0; fi)" "status $restore_rc after $took seconds: $out"
check "a device that does not answer: the record is kept" "$(exists "$record")" "the record is gone"
started=$SECONDS
lock_device shell dumpsys audio >/dev/null 2>&1
lock_rc=$?
took=$((SECONDS - started))
check "a device that does not answer: a command of the leg ends at its bound with status 124" "$(if [ "$lock_rc" = 124 ] && [ "$took" -lt 10 ]; then echo 1; else echo 0; fi)" "status $lock_rc after $took seconds"
kr_android_bound=30

# Every script that checks the device's name restores a left-over record right after it, before it
# installs or starts anything.
wired=1
unwired=""
for each in "$here"/scripts/*.sh "$here"/apps/companion/e2e/*.sh; do
    [ -f "$each" ] || continue
    named="$(grep -n 'kr_android_device_name "' "$each" | head -1 | cut -d: -f1)"
    [ -n "$named" ] || continue
    restored="$(grep -n 'kr_android_restore_leftover "' "$each" | head -1 | cut -d: -f1)"
    if [ -z "$restored" ] || [ "$restored" -le "$named" ]; then
        wired=0
        unwired="$unwired ${each#"$here"/}"
    fi
done
check "every script that checks the device's name restores a left-over record right after" "$wired" "not after the name check in:$unwired"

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
