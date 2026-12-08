#!/usr/bin/env bash
#
# Runs a phone's notifications on the iOS Simulator or the Android emulator, with the real
# application, the real gateway and a real host, and nothing real of the provider.
#
# The gateway is the web repository's Worker under `wrangler dev`, started on this machine by the
# local deployment driver with a recording stand-in for Firebase in place of Google's servers
# (`local-restore.mjs start --fcm-stand-in`). The host is `kr-controller`'s ignored `push_device`
# suite: the real daemon on the loopback interface, a worker with a session, and that stand-in. The
# daemon takes a credential from the gateway and delivers through it, and refuses any origin that
# is not loopback. This script builds the debug application and that suite, starts one device and
# the gateway, and has the host issue a direct invitation. The application pairs with the host and
# turns notifications on through the commands the page uses (companion-tauri's
# `probe::notifications`), and the gateway sends the phone's challenge to the stand-in. Neither
# platform has a provider here, so this script puts each message the stand-in recorded on the phone
# the way the provider would hand it over: on Android as a broadcast to the application's own
# Firebase receiver, from inside the application's own user; on the simulator as `xcrun simctl
# push`. The host then asks a question, which is delivered through the gateway the same way.
#
# The Android run adds two states of the phone, after the host has answered a question first: a
# question asked while the emulator is in deep Doze (`scripts/lib/android-doze.py`), and two
# questions that run out of time, one of them after the person has chosen an answer to it and one
# before the person has touched it. They are set with `KR_PUSH_ANDROID_STATES=1`, which this script
# gives the host for the emulator and for nothing else. The Doze run shows our side of a delivery to a
# phone in deep Doze: the gateway's request (high priority, a time to live) as the stand-in recorded
# it, and the application's own receiver showing the alert with no network and no web view. It does
# not show Google's handling of that request in Doze, which needs a live provider, or any maker's
# battery rules: an adb broadcast stands in for the message, as it does for every delivery here.
#
# What the run shows, and what it does not:
#   shows       the phone answers the gateway's challenge from its receiver and no other message,
#               becomes a destination at the host under the authorisation the gateway issued, files
#               the host's preview key in the limited store, and shows the host's generic alert
#               for a question; the host's text reaches neither the provider's message nor the
#               screen. A message it was not waiting for is not answered. On the simulator the
#               first tapped banner is tapped with the application in the background and the
#               second with its process ended, so the tap starts a new one; each opens the
#               page on its Attention screen.
#   does not    a real Firebase or APNs delivery, a real registration token, background limits of a
#               phone, the notification service extension on a device, or a force-quit
#               application. A staging run with the staging sender credentials, or the person's
#               own phone, adds those.
#
# It needs one build slot for the builds and the Mac's single device lease for the simulator or the
# emulator. Run it only where both are held, with KR_WEB_TREE naming a built checkout of the web
# repository:
#
#   KR_WEB_TREE=<a built checkout of the web repository> scripts/e2e-push-device.sh android
#
# Usage:
#   scripts/e2e-push-device.sh ios
#   scripts/e2e-push-device.sh android
#
# KR_PUSH_ANDROID_APK and KR_PUSH_IOS_APP name a build to install instead of making one.
# KR_PUSH_SHOTS is where the screenshots go (default screenshots/push-phone in the artefact directory).
# KR_IOS_PACKAGES names an absolute folder that the iOS test build keeps the Swift packages in, so
# that builds share one copy instead of fetching one each (see scripts/lib/xcode.sh).
# The driving test's result bundle is written to driving-test.xcresult in the run's raw folder, which
# stays on the internal disk, and reaches the artefacts folder through the scan like every other raw
# output. A run that passes removes it; a run that fails keeps it, and the next run that drives the
# test replaces it. KR_KEEP_XCRESULT=1 keeps it after a pass too.
#
# What a run writes goes to a folder inside its own run folder, and nothing of it reaches the
# artefacts or the terminal until `scripts/lib/push-scan.py` has read it for the marks of a credential
# (the scan lists what it reads): a file with a mark is not copied, and the judge's lines, which hold
# what the phone reported, are said only after a clean scan. The host ends and the gateway's `stop`
# runs before that scan, and the device is ended after it. The run folder is removed only when every
# process of the run ended, the stop ended every deployment, the scan copied every file and the device
# is gone; otherwise it stays, its path is said, and the exit status is not 0.
#
# Exit codes: 0 every check passed, 2 bad usage or a failed check, 3 the device is not available.
set -uo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
companion="$here/apps/companion"
platform="${1:-}"
case "$platform" in
    ios | android) ;;
    *) printf 'usage: %s ios|android\n' "$0" >&2; exit 2 ;;
esac
web="${KR_WEB_TREE:-}"
[ -f "$web/infra/scripts/testing/local-restore.mjs" ] && [ -d "$web/apps/site/dist" ] \
    || { printf 'KR_WEB_TREE names a built checkout of the web repository (pnpm install, then pnpm build)\n' >&2; exit 2; }

# shellcheck source=scripts/lib/android-avd.sh
. "$here/scripts/lib/android-avd.sh"
# shellcheck source=scripts/lib/xcode.sh
. "$here/scripts/lib/xcode.sh"

# shellcheck source=scripts/lib/artifacts-dir.sh
. "$here/scripts/lib/artifacts-dir.sh"
# shellcheck source=scripts/lib/host-program.sh
. "$here/scripts/lib/host-program.sh"
# shellcheck source=scripts/lib/launcher-holder.sh
. "$here/scripts/lib/launcher-holder.sh"
kr_artifacts_dir
artefacts="$kr_artifacts/push-device-$platform"
kr_artifacts_shots KR_PUSH_SHOTS push-phone
shots="$kr_shots"
cache="${HOME}/Library/Caches/kalareach-tests/push-device"
log="$artefacts/run.log"
# The run's output folder and its log are this script's own: a link at either would take what the run
# writes to a place that is not its own, so neither is written to while it is one.
if [ -L "${artefacts:?}" ] || [ -L "${log:?}" ]; then
    printf 'the run'\''s output folder or its run.log is a link, so the run is refused\n' >&2
    exit 2
fi
mkdir -p "${artefacts:?}" "${shots:?}" "${cache:?}"
app_id=to.kala.reach
: >"${log:?}"
# What the harness and the gateway hold lives on the internal disk, for this run. Every raw output of
# the run is written to `$raw` and nowhere else: only a scan of that folder (and of the gateway's
# logs and local folders) lets a file into the artefacts, which `run.log` alone is written to directly.
# Its device and inode right after it was made: it is removed only while it still has them.
harness="$(mktemp -d "${TMPDIR:-/tmp}/kr-push-device.XXXXXX")"
harness_identity="$(launcher_identity "$harness")"
raw="$harness/raw"
mkdir -p "${raw:?}"
# The messages' outcomes are this run's alone: the judge keeps the last line of each message, and a
# message this run never sent must not be judged on an earlier run's.
: >"${raw:?}/challenge-outcomes.txt"
: >"${raw:?}/delivery-outcomes.txt"
gateway_state="$harness/gateway"
# Set before the gateway's launcher is run, so that a start that fails after it made state or
# processes is still ended: a gateway that never started is one that no launch was tried for.
gateway_launched=""
run="r$(uuidgen | tr -d - | tr 'A-F' 'a-f' | cut -c1-10)"
token="kr-device-run-$(uuidgen | tr 'A-F' 'a-f')"
harness_pid=""
pump_pid=""
steps_pid=""
log_pid=""
processes_ended=""
# Whether every process this script started has ended, as read, and whether the simulator it made
# is deleted: only then may the run's folder go.
processes_gone=1
simulator_ok=1
xcode_pid=""
# What the judge said, kept with the other raw output and said only once the scan has read it.
judged_file="$raw/judge.txt"
judged_shown=""
stop_ok=""
scan_done=""
scan_ok=""
app_installed=""
# `standin` is the only mode this script runs in; the real provider's mode sets `real`, which takes
# the leg's own virtual device, waits for the phone's whole run (pairing, connection and
# notifications, 90 + 60 + 480 seconds) and reads the phone's token for the scan.
mode=standin
phone_wait=600
[ "$mode" != real ] || phone_wait=720
# The sender's account file, once a gateway is started with one: the scan looks for its key.
sender_file=""
emulator_pid=""
emulator_serial=""
emulator_adb=""
# Whether the device on the serial was shown to be KalaReach's virtual device. Until it is, nothing is
# installed into it, changed in it or stopped through it, and the only end it gets is a request to the
# process this script started for it (its `$!`) to end.
emulator_checked=0
simulator_made=""
xcconfig="$companion/src-tauri/gen/apple/Local.xcconfig"
xcconfig_saved=""
xcconfig_made=""
plist="$companion/src-tauri/gen/apple/companion-tauri_iOS/Info.plist"
plist_saved=""

say() { printf '== [push-device] %s\n' "$*" | tee -a "$log"; }

# A free loopback port.
free_port() {
    python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()'
}

gateway_port="$(free_port)"
fcm_port="$(free_port)"
gateway_origin="http://127.0.0.1:$gateway_port"

# What the gateway's `stop` said it could not end, as plain words only: each running deployment's
# name, group and reason when each is a short lower-case word or a number, and `unreadable` for
# anything else. A word is at most 31 characters: the driver's longest refusal is 26, and a word
# shorter than the scan's 32-character window cannot hold a window of a key. The answer itself is raw
# output that has not been scanned, so it is not printed.
stop_reasons() { # <the file the answer is in>
    python3 - "$1" <<'PY'
import json
import re
import sys

WORD = re.compile(r"[a-z][a-z0-9-]{0,30}")
NUMBER = re.compile(r"[0-9]{1,10}")
try:
    with open(sys.argv[1], encoding="utf-8") as answer:
        running = json.load(answer)["running"]
except Exception:
    running = None
if not isinstance(running, list) or not running:
    print("its answer names no deployment that is still running")
for each in (running if isinstance(running, list) else [])[:10]:
    fields = []
    for key, shape in (("name", WORD), ("group", NUMBER), ("why", WORD)):
        value = each.get(key) if isinstance(each, dict) else None
        ok = isinstance(value, (str, int)) and shape.fullmatch(str(value))
        fields.append(f"{key}={value}" if ok else f"{key}=unreadable")
    print(" ".join(fields) + ";")
PY
}

# Ends the host and the gateway, once, and keeps what the gateway's `stop` said. The driver's `stop`
# ends the send gate first and then every deployment of the state folder, and refuses to end a
# process group whose leader it cannot prove is the one it started: a refusal, or a state folder it
# could not read, leaves the run's folder where it is. It is tried whenever the state folder exists,
# whether or not the gateway said it started. A process of this script that is still running after
# it was asked to end leaves the folder where it is too: it may write to it.
end_processes() {
    [ -z "$processes_ended" ] || return 0
    processes_ended=1
    touch "$harness/finish" 2>/dev/null
    local pid waited
    for pid in "$pump_pid" "$steps_pid" "$harness_pid"; do
        [ -n "$pid" ] || continue
        waited=0
        while kill -0 "$pid" 2>/dev/null && [ "$waited" -lt 20 ]; do
            sleep 1
            waited=$((waited + 1))
        done
        kill -0 "$pid" 2>/dev/null && kill "$pid" 2>/dev/null
    done
    [ -z "$log_pid" ] || kill "$log_pid" 2>/dev/null
    # The driving test of the iOS run ends when it sees the finish file: it is waited for, not signalled.
    if [ -n "$xcode_pid" ]; then
        waited=0
        while kill -0 "$xcode_pid" 2>/dev/null && [ "$waited" -lt 60 ]; do
            sleep 1
            waited=$((waited + 1))
        done
    fi
    for pid in "$pump_pid" "$steps_pid" "$harness_pid" "$log_pid" "$xcode_pid"; do
        [ -n "$pid" ] || continue
        waited=0
        while kill -0 "$pid" 2>/dev/null && [ "$waited" -lt 10 ]; do
            sleep 1
            waited=$((waited + 1))
        done
        if kill -0 "$pid" 2>/dev/null; then
            say "a process of this run has not ended (its number is $pid)"
            processes_gone=""
        fi
    done
    stop_ok=1
    if [ -d "$gateway_state" ]; then
        if ! node "$web/infra/scripts/testing/local-restore.mjs" stop --state "$gateway_state" >"$raw/gateway-stop.json" 2>&1; then
            stop_ok=""
            say "the gateway did not stop: $(stop_reasons "$raw/gateway-stop.json" | tr '\n' ' ')"
        fi
    fi
    # The gateway's launcher is a job of this shell: after the stop it prints its last line and its job
    # goes, within one deadline, and only then is it waited for. A launcher that is still there keeps
    # the run's folder, since it writes into it.
    if [ -n "$gateway_launched" ] && ! launcher_end_all; then
        processes_gone=""
        say "the gateway's launcher did not end ($launcher_why); its answer and its errors are kept in $artefacts/gateway-start.json and gateway-start.log once the scan passes them"
    fi
    return 0
}

# What the injections said, kept with the raw output: the judge and the scan read this copy.
record_injections() {
    mkdir -p "$raw/recorded"
    cp "$harness"/inject-*.json "$raw/recorded/" 2>/dev/null
}

# The one scan of everything the run kept, after the processes have ended (`push-scan.py` says what
# it reads). With `token` and in the real mode, and only for a device that was shown to be this run's
# own, it also reads the phone's registration token through `adb`: the stand-in mode's token is a
# made-up word that the run's own files hold by design. A file that holds a mark is not copied, and
# neither is any file when the token was asked for and could not be read.
scan_run() { # [token]
    [ -z "$scan_done" ] || return 0
    scan_done=1
    record_injections
    local arguments=(--raw "$raw" --out "$artefacts" --state "$gateway_state" --in-place "$log") answer line status=0
    [ -z "$sender_file" ] || arguments+=(--sender "$sender_file")
    if [ "${1:-}" = token ] && [ "$mode" = real ] && [ "$emulator_checked" = 1 ] && kill -0 "$emulator_pid" 2>/dev/null; then
        arguments+=(--adb "$emulator_adb" --serial "$emulator_serial" --app "$app_id")
    fi
    answer="$(python3 "$here/scripts/lib/push-scan.py" "${arguments[@]}")" || status=$?
    while IFS= read -r line; do
        [ -z "$line" ] || say "$line"
    done <<<"$answer"
    [ "$status" != 0 ] || scan_ok=1
    return 0
}

# The judge's lines, said once the scan has read them (they hold what the phone reported). When the
# scan kept files back they are not said: how many checks failed is, and the lines stay in the
# run's folder.
show_judged() {
    [ -z "$judged_shown" ] || return 0
    judged_shown=1
    [ -f "$judged_file" ] || return 0
    local line
    if [ "$scan_ok" = 1 ]; then
        while IFS= read -r line; do
            say "$line"
        done <"$judged_file"
    else
        say "the judge's lines are not said, since the scan kept files back (checks failed: $(grep -c ' ok=0' "$judged_file"))"
    fi
}

# The debug bridge for the emulator this script started and shown to be KalaReach's. It runs only
# while the process that was started for that emulator still runs: the check of the device's name was
# made once, the process can end at any moment, and another emulator can then take its serial. A call
# after the process ended is not made and fails. Between the look and the call the process can still
# end: that window is one call.
own_adb() {
    [ "$emulator_checked" = 1 ] && kill -0 "$emulator_pid" 2>/dev/null || return 1
    "$emulator_adb" "$@"
}

# Whether the application is gone from the device. Each read has to reach the device and be answered:
# the device says it is there before and after, and its package list is a list of packages that holds
# no entry for the application. A read that fails, or answers with nothing, is not an absent package.
package_gone() { # <adb> <serial>
    local listing
    [ "$("$1" -s "$2" get-state 2>/dev/null)" = device ] || return 1
    listing="$("$1" -s "$2" shell pm list packages 2>/dev/null | tr -d '\r')" || return 1
    printf '%s\n' "$listing" | grep -q '^package:' || return 1
    if printf '%s\n' "$listing" | grep -qx "package:$app_id"; then
        return 1
    fi
    [ "$("$1" -s "$2" get-state 2>/dev/null)" = device ]
}

# Ends the emulator this script started. The device was shown to be KalaReach's at boot, and that
# check is history: the process can end, and another emulator can take its serial. So only while the
# process this script started for it is still running does anything go to the serial: what this run
# installed is taken off the device and it is asked to stop through its serial. Then the process this
# script started, by the number it was given when it was started, is asked to end and waited for:
# that is also the only end for a device that was not shown to be ours, where nothing is sent to the
# serial. Each call to the device goes through `own_adb`, which looks at the process first, so a
# process that ends during this cleanup is sent nothing more. Succeeds only when the process has ended
# and, for a device that was ours and whose process had not ended when this began, the application is
# gone (when this run installed it) and the serial is no longer listed. A read that fails is an
# unknown, which is not an end.
end_device() {
    local ended=1 stopped=0 ours="" listing
    case "$emulator_pid" in '' | *[!0-9]* | 0 | 1)
        say "the emulator's process number is not one to signal: '$emulator_pid'"
        return 1
        ;;
    esac
    if [ "$emulator_checked" = 1 ] && kill -0 "$emulator_pid" 2>/dev/null; then
        ours=1
        own_adb -s "$emulator_serial" reverse --remove-all >/dev/null 2>&1
        if [ -n "$app_installed" ]; then
            own_adb -s "$emulator_serial" uninstall "$app_id" >/dev/null 2>&1
            package_gone own_adb "$emulator_serial" \
                || { say "the application is still on $emulator_serial, or its absence could not be read"; ended=""; }
        fi
        own_adb -s "$emulator_serial" emu kill >/dev/null 2>&1
        while kill -0 "$emulator_pid" 2>/dev/null && [ "$stopped" -lt 30 ]; do
            sleep 1
            stopped=$((stopped + 1))
        done
    fi
    if kill -0 "$emulator_pid" 2>/dev/null; then
        kill "$emulator_pid" 2>/dev/null
        stopped=0
        while kill -0 "$emulator_pid" 2>/dev/null && [ "$stopped" -lt 10 ]; do
            sleep 1
            stopped=$((stopped + 1))
        done
    fi
    if kill -0 "$emulator_pid" 2>/dev/null; then
        say "the emulator's process $emulator_pid has not ended"
        ended=""
    elif [ -n "$ours" ]; then
        if ! listing="$("$emulator_adb" devices 2>/dev/null)"; then
            say "the devices could not be listed, so it is not known that $emulator_serial is free"
            ended=""
        elif printf '%s\n' "$listing" | awk '{print $1}' | grep -qx "$emulator_serial"; then
            say "$emulator_serial is still listed after the emulator's process ended"
            ended=""
        fi
    fi
    [ -n "$ended" ]
}

# Ends what this script started and removes what it made: the host and the gateway (`end_processes`),
# the scan, the emulator (`end_device`), the simulator this script made is shut down and deleted, and
# the two files of the iOS build are put back as they were. The run's folder is removed only when
# the run passed, every process ended, the gateway's stop said every deployment ended and its
# launcher is gone, the scan copied every file and the device is gone, and the folder is the one
# this script made; otherwise it stays, its path is said, and the exit status is not 0.
finish() {
    local status=$? device_ok=1
    end_processes
    # The iOS run's application stream is written beside its other files: it is raw output too.
    [ ! -f "$harness/ios.log" ] || cp "$harness/ios.log" "$raw/application.log" 2>/dev/null
    scan_run
    show_judged
    [ -z "$emulator_pid" ] || end_device || device_ok=""
    if [ -n "$simulator_made" ]; then
        xcrun simctl shutdown "$simulator_made" >/dev/null 2>&1
        xcrun simctl delete "$simulator_made" >/dev/null 2>&1 \
            || { say "the simulator $simulator_made could not be deleted"; simulator_ok=""; }
    fi
    if [ -n "$xcconfig_saved" ]; then
        cp "$xcconfig_saved" "$xcconfig" 2>/dev/null
    elif [ -n "$xcconfig_made" ]; then
        /bin/rm -f "${xcconfig:?}"
    fi
    [ -z "$plist_saved" ] || cp "$plist_saved" "$plist" 2>/dev/null
    if [ "$status" = 0 ] && [ "$processes_gone" = 1 ] && [ "$stop_ok" = 1 ] && launcher_all_gone && [ "$scan_ok" = 1 ] && [ "$device_ok" = 1 ] && [ "$simulator_ok" = 1 ]; then
        if ! launcher_remove_own_folder "$harness" "$harness_identity"; then
            say "the run's folder is not the folder this run made, or could not be removed, so it is kept: $harness"
            [ "$status" != 0 ] || status=2
        fi
    else
        say "the run's folder is kept: $harness (exit status: $status, processes ended: ${processes_gone:-no}, gateway stopped: ${stop_ok:-no}, launcher ended: $(launcher_all_gone && echo 1 || echo no), scan clean: ${scan_ok:-no}, device ended: ${device_ok:-no}, simulator deleted: ${simulator_ok:-no})"
        [ "$status" != 0 ] || status=2
    fi
    exit "$status"
}
trap finish EXIT

# ---- The gateway and the host ----------------------------------------------------------------

start_gateway() {
    say "starting the gateway at $gateway_origin, with the provider stand-in on port $fcm_port"
    gateway_launched=1
    launcher_start push "$raw/gateway-start.json" "$raw/gateway-start.log" node "$web/infra/scripts/testing/local-restore.mjs" start \
        --state "$gateway_state" --name push --port "$gateway_port" --fcm-stand-in "http://127.0.0.1:$fcm_port" \
        || {
            say "the gateway did not start ($launcher_why); its answer and its errors are kept in $artefacts/gateway-start.json and gateway-start.log once the scan passes them"
            return 2
        }
}

# Builds the host once, copies its executable to the internal disk, and says where it is.
build_harness() {
    say "building the host and the provider stand-in"
    cargo test --manifest-path "$here/Cargo.toml" -p kr-controller --test push_device --no-run \
        --message-format=json >"$raw/harness-build.json" 2>"$raw/harness-build.log" \
        || { say "the harness did not build; its output is in $artefacts/harness-build.log once the scan has passed it"; return 2; }
    local built
    built="$(python3 - "$raw/harness-build.json" <<'PY'
import json
import sys

found = ""
for line in open(sys.argv[1], encoding="utf-8"):
    try:
        message = json.loads(line)
    except ValueError:
        continue
    if (
        message.get("reason") == "compiler-artifact"
        and message.get("executable")
        and message["target"]["name"] == "push_device"
    ):
        found = message["executable"]
print(found)
PY
)"
    [ -n "$built" ] && [ -x "$built" ] || { say "the harness left no executable"; return 2; }
    harness_exe="$cache/push_device"
    cp "$built" "$harness_exe" || return 2
}

# Starts the host for a phone that reaches this machine as `peer`, and waits until it is up.
start_harness() { # <peer>
    local states=0
    [ "$platform" = android ] && states=1
    KR_HARNESS_DIR="$harness" KR_HARNESS_PEER="$1" KR_HARNESS_SECONDS=1500 KR_PUSH_ANDROID_STATES="$states" \
        KR_PUSH_GATEWAY="$gateway_origin" KR_PUSH_FCM_PORT="$fcm_port" KR_PUSH_TOKEN="$token" \
        host_start "$harness_exe" --ignored --exact a_phone_registers_with_a_gateway_and_is_delivered_to_through_it --nocapture \
        >"$raw/harness.log" 2>&1 &
    harness_pid=$!
    local waited=0
    while [ ! -s "$harness/ready.json" ]; do
        kill -0 "$harness_pid" 2>/dev/null || { say "the host ended before it was ready; its output is in $artefacts/harness.log once the scan has passed it"; return 2; }
        sleep 1
        waited=$((waited + 1))
        [ "$waited" -lt 180 ] || { say "the host was not ready in time"; return 2; }
    done
    say "the host is up, reached as $1"
}

# The request the application reads when it starts.
write_request() { # <file> <run> <json fields after the run, with a leading comma, or nothing>
    python3 - "$1" "$2" "$gateway_origin" "$token" "${3:-}" <<'PY'
import json
import sys

path, run, origin, token, extra = sys.argv[1:6]
request = {"run": run, "origin": origin, "token": token}
if extra:
    request.update(json.loads(extra))
with open(path, "w", encoding="utf-8") as out:
    json.dump(request, out)
PY
}

# Waits for the host to say it is done, by its report.
wait_for_report() {
    local waited=0
    while [ ! -s "$harness/report.json" ]; do
        kill -0 "$harness_pid" 2>/dev/null || { say "the host ended before it reported; its output is in $artefacts/harness.log once the scan has passed it"; return 2; }
        sleep 2
        waited=$((waited + 2))
        [ "$waited" -lt 900 ] || { say "the host did not report in time"; return 2; }
    done
}

# ---- What the run must have shown ------------------------------------------------------------

# Decides the run from the lines the phone reported and the host's report, and says each check.
# Needs the files `$raw/phone-register.txt`, `phone-pending.json`, `phone-push.json` and
# `phone-limited.txt` which the platform's run leaves.
judge() {
    python3 - "$raw/report.json" "$raw" "$platform" "$run" <<'PY'
import json
import os
import re
import sys

report = json.load(open(sys.argv[1], encoding="utf-8"))
art = sys.argv[2]
platform = sys.argv[3]
bad = 0
# How long after a message is handed over a notification is seen posted, at most: the phone is asked
# about every quarter of a second, and four runs read 282 to 856 ms for the awake deliveries and 493 to
# 514 ms for the Doze one.
DOZE_GAP_BOUND_MS = 2000


def say(name, ok, detail=""):
    global bad
    print(f"check={name} ok={int(bool(ok))}" + (f" detail={detail}" if detail else ""))
    if not ok:
        bad = 1


def read(name):
    try:
        return open(os.path.join(art, name), encoding="utf-8").read()
    except OSError:
        return ""


phone = read("phone-register.txt")
lines = [line for line in phone.splitlines() if line.startswith("check=")]
say("the phone's own checks ran and reported done", "done=1" in phone and lines, f"{len(lines)} lines")
for line in lines:
    say("phone " + line.split(" ok=")[0][len("check="):], " ok=1 " in line + " ", line.split(" detail=", 1)[-1] if " detail=" in line else "")

pending = read("phone-pending.json")
try:
    state = json.loads(pending)["state"]
except Exception:
    state = "none"
say("the phone's registration record is answered", state == "answered", f"state {state}")
outcomes = {}
for line in read("challenge-outcomes.txt").splitlines():
    number, _, text = line.partition("|")
    if number.isdigit():
        outcomes[int(number)] = text
expected = {1: "registration", 2: "token", 3: "origin", 4: "expired", 5: "malformed"}
for number, reason in expected.items():
    text = outcomes.get(number, "")
    say(f"message {number} was a challenge the phone left unanswered for its reason: {reason} (16.06)",
        "ignored" in text and reason in text, text)
say("the real challenge was answered (16.06)", "answered" in outcomes.get(6, "") and "ignored" not in outcomes.get(6, ""), outcomes.get(6, ""))
say("the same challenge again was not answered a second time (16.06)", "ignored" in outcomes.get(7, "") and "not_pending" in outcomes.get(7, ""), outcomes.get(7, ""))
say("the host had no destination before the answer",
    report.get("destinations_before_the_challenge") == 0, f"destinations {report.get('destinations_before_the_challenge')}")
say("the host holds the phone as a destination (16.08)", report.get("destination_present") is True)
say("the destination is in service", report.get("destination_enabled") is True)
try:
    kept = json.loads(read("phone-push.json"))
    ids = {entry.get("sender_record_id") for entry in kept.get("hosts", {}).values()}
except Exception:
    ids = set()
say("the host's destination is under the authorisation the phone issued",
    report.get("sender_record_id") in ids and report.get("sender_record_id") is not None,
    f"host {report.get('sender_record_id')} phone {sorted(ids)}")
own = ""
for line in phone.splitlines():
    if line.startswith("check=this phone's preview key identifier"):
        own = line.split(" detail=", 1)[-1].strip()
say("the key the host seals to is the key this phone holds (16.11)", own != "" and own == report.get("preview_key_id"),
    f"phone {own} host {report.get('preview_key_id')}")
if platform == "android":
    # The store names a file by the digest of the item's name, and holds one sealed item: the set of
    # preview keys the application handed over, whole. What is in it is sealed under the keystore.
    import hashlib
    expected = hashlib.sha256(b"preview-keys").hexdigest()
    limited = read("phone-limited.txt").split()
    say("the limited store holds the one item that is the set of preview keys, and nothing else (16.11, 10.48)",
        limited == [expected], f"store {limited} expected {expected}")
else:
    print("note=the iOS keychain cannot be listed from outside: the key's filing is shown by the write that preceded 'on' and by the Swift cases (10.48)")
say("the key's revision is 1", report.get("preview_key_revision") == 1, f"revision {report.get('preview_key_revision')}")
say("the delivery reached the provider", report.get("delivery_reached_the_provider") is True)
say("the provider's message is under 3,500 bytes (16.12)",
    isinstance(report.get("provider_message_bytes"), int) and report["provider_message_bytes"] < 3500,
    f"{report.get('provider_message_bytes')} bytes")
say("the provider's message carries none of the question's text (16.13)",
    report.get("provider_message_carries_the_marker") is False)
say("the host recorded the event before the provider received the send (16.12)",
    report.get("event_recorded_before_the_provider_received_it") is True)
shape = report.get("provider_message_shape", {})
if platform == "android":
    say("the gateway sent an Android delivery as a data message of high priority, with the alert in its data",
        shape.get("android_data_only") is True and shape.get("android_priority") == "high", f"{shape}")
else:
    say("the gateway's iOS delivery carries an alert, mutable content, an expiry and a collapse identifier (16.02)",
        shape.get("apns_alert") is True and shape.get("apns_mutable_content") == 1
        and shape.get("apns_expiration") is True and shape.get("apns_collapse_id") is True, f"{shape}")
if platform == "android":
    # The receiver logs why the alert it showed stands, never what the preview held. The question the
    # worker asks carries no sentence of the host's own, so the host seals nothing to show: the real
    # receiver opened the real host's seal, found it authentic and addressed to this phone, and had
    # nothing to put in the alert's place.
    outcomes = {}
    for line in read("delivery-outcomes.txt").splitlines():
        number, _, text = line.partition("|")
        if number.isdigit():
            outcomes[int(number)] = text.strip()
    # The message the host sent with previews off carries none, and its alert stands for that reason.
    unsealed = {report.get("previews_off_message")} - {None}
    sealed = [text for number, text in outcomes.items() if number not in unsealed]
    say("the receiver opened each sealed preview the host sent and found nothing to show (16.11, 16.13)",
        len(sealed) > 0 and all(text == "delivery: shown (empty_preview)" for text in sealed), f"{sealed}")
    say("the receiver showed the generic alert for the message the host sent with previews off, which carried no preview (16.11)",
        report.get("previews_off_message") in outcomes
        and outcomes[report["previews_off_message"]] == "delivery: shown (no_preview)",
        f"{outcomes.get(report.get('previews_off_message'))}")
    cold = read("cold-start.txt")
    before_pid = cold.split("pid before the message: '")[1].split("'")[0] if "pid before the message: '" in cold else "?"
    after_pid = cold.split("pid after the message: '")[1].split("'")[0] if "pid after the message: '" in cold else ""
    say("the application had no process when the delivery came, and the system started one for it alone (13.24, 16.15)",
        before_pid == "" and after_pid != "", f"before '{before_pid}' after '{after_pid}'")
say("the message went under the access token the stand-in issued", report.get("provider_message_authorised") is True)
paths = set(report.get("provider_paths", []))
say("the provider was asked only for a token and for sends",
    all(path == "/token" or path.endswith("/messages:send") for path in paths), f"{sorted(paths)}")
say("the delivery was shown on the phone, with the host's generic alert and none of the question's text (16.13)",
    report.get("delivery_shown") is True)

tapped = report.get("tap_step") or ""
if platform == "android":
    left_on_hosts = "PUSH-ON-HOSTS" in tapped
else:
    notes = read("test-notes.txt")
    left_on_hosts = "left the page on Hosts: true" in notes and "left the page on Hosts: false" not in notes
say("the application was on its Hosts screen when the notification was tapped, and the tap opened it on its Attention screen (09.21)",
    left_on_hosts and "PUSH-TAPPED" in tapped and "Attention" in tapped, tapped[:200].replace("\n", " "))
if platform == "ios":
    cold = read("tapped-cold.txt")
    ended = read("cold-ended.txt").strip() == "yes"
    before = read("cold-pid-before.txt").strip()
    after = read("cold-pid-after.txt").strip()
    heard_by = set(re.findall(r"KalaReach\[(\d+):\w+\] \(Foundation\) KalaReach: a tap on a notification was heard", read("application.log")))
    say("the process that took the first tap ended before the second banner, and a new process heard the second tap and stood in front on its Attention screen (09.21)",
        ended and before != "" and after != "" and before != after and after in heard_by and len(heard_by) >= 2
        and "foreground=true" in cold and "Attention" in cold,
        f"ended {ended}, process {before} -> {after}, taps heard by {sorted(heard_by)}; {cold[:120]}".replace("\n", " "))
say("the person answered Yes from there, and the worker's ledger holds that answer as this paired device's (09.21)",
    report.get("question_answered_from_the_notification") is True and report.get("answer_is_the_paired_devices") is True
    and report.get("answer_is_yes") is True)
late_seen = report.get("late_observe_step") or ""
late_chosen = report.get("late_step") or ""
say("a second question answered at the host while the person had chosen Yes and not sent it: the phone says it was answered by someone else and what the person had chosen, and offers nothing to send (09.21)",
    report.get("second_resolved_at_the_host") is True and "PUSH-ENDED" in late_seen
    and "answered by someone else" in late_seen and re.search(r"You had chosen( \| | )Yes", late_seen) and "Send answer" not in late_seen
    and "still offered" not in late_seen
    and ("PUSH-CHOSEN" in late_chosen or "chosen" in late_chosen),
    late_seen[:300].replace("\n", " "))
say("and the host's answer is the one the worker keeps (09.21)", report.get("host_answer_kept") is True)
if platform == "android":
    # An answer the person sends is told as theirs: the page does not say that another device answered.
    for step, what in (("tap_step", "from the notification"), ("doze_tap_step", "from the notification posted in Doze")):
        if step == "doze_tap_step" and "doze_on_step" not in report:
            continue
        text = report.get(step) or ""
        sent = text.split("PUSH-SENT", 1)[1] if "PUSH-SENT" in text else ""
        say(f"the page says the person's own answer {what} was recorded, and does not say that another device answered it",
            "PUSH-SENT" in text and "Your answer was recorded." in sent and "answered by someone else" not in sent,
            sent[:240].replace("\n", " "))

if platform == "android":
    injected = os.path.join(art, "recorded")

    def doze_line(text, label):
        """The key=value pairs of the first line the Doze driver printed with `label`."""
        for each in text.splitlines():
            if each.startswith(label + " "):
                return dict(pair.split("=", 1) for pair in each[len(label) + 1:].split() if "=" in pair)
        return {}

    def delivery_state(number):
        """What the pump wrote about a delivery of this run: its state before and after, its clock."""
        text = read(f"delivery-state-{number}.txt")
        values = {}
        if f"run={sys.argv[4]}" not in text.splitlines():
            return values
        for each in text.splitlines():
            if each.startswith("clock_before="):
                values["clock_before"] = each.split("=", 1)[1]
            elif each.startswith("posted_seen_at="):
                values["posted_seen_at"] = each.split("=", 1)[1]
            elif each.startswith("before DOZE-READ "):
                values["before"] = doze_line(each[len("before "):], "DOZE-READ")
            elif each.startswith("after DOZE-READ "):
                values["after"] = doze_line(each[len("after "):], "DOZE-READ")
        return values

    def gap_of(state):
        """How long after the message was handed over the notification was first seen posted, or None."""
        clock, seen = state.get("clock_before"), state.get("posted_seen_at")
        return int(seen) - int(clock) if str(clock).isdigit() and str(seen).isdigit() else None

    if "doze_on_step" not in report:
        say("the Doze and expiry phases ran", False, "the host did not reach them")
    else:
        say("the Doze and expiry phases began with the daemon at rest",
            report.get("states_started_quiet") is True and report.get("expiry_started_quiet") is True
            and report.get("untouched_started_quiet") is True)
        entered = report.get("doze_on_step") or ""
        held = doze_line(entered, "DOZE-ENTERED")
        say("the phone was put in deep Doze: deep idle, the screen off, no power source, and the application not on the allowlist",
            "DOZE-ENTERED" in entered and "exit=0" in entered and held.get("deep") == "IDLE"
            and held.get("idle_mode") == "true" and held.get("wakefulness") == "Asleep"
            and held.get("powered") == "false" and held.get("allowlisted") == "false", entered.strip().replace("\n", " | ")[:300])
        request = report.get("doze_request") or {}
        ttl = re.fullmatch(r"(\d+)s", str(request.get("ttl")))
        say("the gateway's request to the provider's stand-in for the delivery asked for high priority, a data message, a collapse key and a time to live near the notification's four hours",
            report.get("doze_delivered") is True and request.get("priority") == "high" and request.get("data_only") is True
            and request.get("collapse_key") is True and ttl is not None and 4 * 60 * 60 - 600 <= int(ttl.group(1)) <= 4 * 60 * 60, f"{request}")
        number = report.get("doze_message_number")
        alert_text = ""
        if isinstance(number, int):
            try:
                alert_text = json.load(open(os.path.join(injected, f"inject-{number}.json"), encoding="utf-8"))["message"]["message"]["data"]["alert"]
            except (OSError, ValueError, KeyError):
                alert_text = ""
        posted_dump = read(f"notifications-{number}.txt").split("Enqueued Notification List", 1)[0] if isinstance(number, int) else ""
        say("the Doze question carried a marker, and neither the provider's message nor the notification the phone listed for it holds the marker or the question's words, only the generic alert",
            request.get("carries_the_marker") is False and alert_text != "" and alert_text in posted_dump
            and "kr-marker-4f1c9a" not in posted_dump and "Publish the release" not in posted_dump, f"alert {alert_text!r}")
        state = delivery_state(number) if isinstance(number, int) else {}
        before, after = state.get("before", {}), state.get("after", {})
        say("the delivery was put on the phone while it was in deep Doze, with the screen off, and the application's receiver showed the generic alert with none of the question's text",
            report.get("doze_put_on_the_phone") is True and report.get("doze_shown") is True
            and before.get("deep") == "IDLE" and before.get("idle_mode") == "true" and before.get("wakefulness") == "Asleep"
            and any(line.startswith(f"{number}|delivery: shown") for line in read("delivery-outcomes.txt").splitlines()),
            f"before {before}")
        gap = gap_of(state)
        controls = []
        for each in sorted(int(name[len("delivery-state-"):-len(".txt")]) for name in os.listdir(art) if re.fullmatch(r"delivery-state-\d+\.txt", name)):
            other = delivery_state(each)
            if each != number and other.get("before", {}).get("deep") == "ACTIVE" and gap_of(other) is not None:
                controls.append(gap_of(other))
        say("the phone listed the notification as posted, and not only enqueued, within the bound of the message being handed over, by the phone's own clock, with the awake deliveries' times beside it",
            gap is not None and 0 <= gap <= DOZE_GAP_BOUND_MS, f"Doze {gap} ms, awake {controls} ms, bound {DOZE_GAP_BOUND_MS} ms")
        say("the phone still reported deep Doze, asleep, after the notification was listed as posted",
            after.get("deep") == "IDLE" and after.get("idle_mode") == "true" and after.get("wakefulness") == "Asleep", f"after {after}")
        read_step = report.get("doze_read_step") or ""
        awake = doze_line(read_step, "DOZE-AWAKE")
        say("with the screen on the phone was still in deep Doze, and the notification posted in Doze was in the shade",
            "DOZE-READ" in read_step and awake.get("deep") == "IDLE" and awake.get("wakefulness") == "Awake" and "PUSH-SHADE" in read_step,
            read_step.strip().replace("\n", " | ")[:300])
        left = report.get("doze_off_step") or ""
        say("the phone left Doze", "DOZE-LEFT" in left and "exit=0" in left and doze_line(left, "DOZE-LEFT").get("deep") == "ACTIVE",
            left.strip().replace("\n", " | ")[:300])
        tapped = report.get("doze_tap_step") or ""
        say("the notification posted in Doze opened the Attention screen, and the person's Yes is the paired device's answer in the worker's ledger",
            "PUSH-TAPPED" in tapped and "Attention" in tapped and report.get("doze_answered") is True
            and report.get("doze_answer_is_yes_and_the_paired_devices") is True, tapped[:200].replace("\n", " "))

        left_ms = report.get("expire_chosen_with_ms_left")
        chosen = report.get("expire_step") or ""
        say("a question that lives two minutes was chosen Yes on the phone before it ran out, and not sent",
            report.get("expiring_lives_ms") == 120_000 and report.get("expiring_shown") is True and "PUSH-CHOSEN" in chosen
            and isinstance(left_ms, int) and left_ms > 0 and report.get("expiring_still_waiting_when_chosen") is True,
            f"{left_ms} ms left when chosen")
        ended = report.get("expire_observe_step") or ""
        say("five seconds after the deadline the host holds the question as expired with no answer, and the phone says that it expired and what the person had chosen, and offers nothing to send",
            report.get("expiring_expired_without_an_answer") is True and "PUSH-EXPIRED" in ended and "no longer waiting" in ended.lower()
            and "This question expired" in ended and re.search(r"You had chosen( \| | )Yes", ended) and "Send answer" not in ended,
            ended[:300].replace("\n", " "))
        print("note=the refusal sentence of a press after the deadline, 'so this attempt changed nothing', was "
              + ("on the screen" if "so this attempt changed nothing" in ended else "not on the screen") + " in that read")
        late = report.get("expire_tap_step") or ""
        shown_ms = report.get("untouched_shown_with_ms_left")
        say("a notification the person left alone until its question had run out of time opened the Attention screen, which says that no item there says that anything needs the person and offers nothing to send, and the host holds the question as expired with no answer",
            report.get("untouched_shown") is True and isinstance(shown_ms, int) and shown_ms > 0
            and report.get("untouched_expired_without_an_answer") is True and "PUSH-TAPPED" in late and "Attention" in late
            and "PUSH-EMPTY" in late and "No item here says that anything needs you." in late.split("PUSH-EMPTY", 1)[1]
            and "Send answer" not in late.split("PUSH-EMPTY", 1)[1] and "A question is waiting" not in late.split("PUSH-EMPTY", 1)[1]
            and report.get("untouched_still_expired_without_an_answer") is True,
            late[:300].replace("\n", " "))

if report.get("later_phases_ran") is not True:
    say("the phases after the registration ran", False, "the host had no destination to go on with")
else:
    reissue = read("phone-reissue.txt")
    say("the phone's installation had the gateway issue its authorisation again (16.09)",
        "the gateway issued the authorisation again ok=1" in reissue, reissue.strip().splitlines()[-2] if reissue.strip() else "no result")
    say("the application was ended when the host renewed (16.09)", report.get("reissue_step") == "ended", f"{report.get('reissue_step')}")
    say("the host renewed through the gateway and the delivery arrived (16.09)", report.get("renewal_delivered") is True)
    before, after = report.get("revision_before_the_reissue"), report.get("revision_after_the_renewal")
    say("the credential the host holds is the revision after the reissue's own: the host renewed over it (16.09)",
        isinstance(before, int) and isinstance(after, int) and after == before + 2, f"before {before} after {after}")
    say("the renewal left the destination as it was and in service (16.09)", report.get("renewal_left_the_destination_as_it_was") is True)
    say("the renewal kept the authorisation the destination delivers under (16.09)", report.get("renewal_kept_the_authorisation") is True)
    say("the provider answered a send as it answers an unknown token (16.16)", report.get("provider_answered_unregistered") is True)
    say("the host took the destination out of service (16.16)", report.get("destination_out_of_service") is True)
    say("nothing was sent while it was out of service (16.16)", report.get("nothing_sent_while_out_of_service") is True)
    say("a replacement token was sent a challenge and the phone answered it (16.16)",
        report.get("replacement_challenged") is True and report.get("replacement_challenge_put_on_the_phone") is True)
    say("the phone's second registration ended in the host holding it again (16.16)",
        report.get("destination_back_in_service") is True)
    say("delivery resumed on the new token (16.16)", report.get("delivery_resumed_on_the_new_token") is True)
    for choice in ("off", "on"):
        ran = read(f"phone-previews-{choice}.txt")
        say(f"the phone made the choice of previews {choice} through the command the page's switch uses, and the host was told (16.11)",
            "the choice of previews was made ok=1" in ran and "done=1" in ran and report.get(f"previews_{choice}_host_told") is True,
            ran.strip().splitlines()[-2] if ran.strip() else "no result")
    say("the notification the host sent with previews off carried no preview, and the one with previews on carried one (16.11)",
        report.get("previews_off_delivered") is True and report.get("previews_off_carries_a_preview") is False
        and report.get("previews_on_delivered") is True and report.get("previews_on_carries_a_preview") is True,
        f"off {report.get('previews_off_carries_a_preview')} on {report.get('previews_on_carries_a_preview')}")
    say("both were put on the phone and shown",
        report.get("previews_off_put_on_the_phone") is True and report.get("previews_on_put_on_the_phone") is True)
    asked = report.get("burst_asked")
    allowance = report.get("burst_policy_burst")
    say("the host's journal retained every one of the burst's events (16.17)",
        report.get("burst_settled") is True and report.get("burst_events_retained") == asked, f"events {report.get('burst_events_retained')} of {asked}")
    # What the host sends is the allowance, and what the burst's own time refilled: a whole allowance
    # every `burst_refill_ms` of its own clock, and one fewer when a notification a moment before the
    # burst had spent one. The rest is collapsed into at most one attention update, which is an
    # accepted delivery of its own and is counted apart.
    span = report.get("burst_span_ms")
    refill = report.get("burst_refill_ms")
    sends = report.get("burst_sends")
    updates = report.get("burst_updates")
    ints = all(isinstance(value, int) for value in (asked, allowance, span, refill, sends, updates))
    most = allowance + allowance * span // refill if ints else None
    say("each event is one delivery record: the host sent as many as its allowance gives, and what the burst's own time refilled, collapsed the rest, and sent at most one attention update (16.17)",
        report.get("burst_deliveries_written") == asked and ints
        and min(asked, allowance) - 1 <= sends <= min(asked, most)
        and updates <= 1
        and report.get("burst_collapsed") == asked - sends - updates and report.get("burst_other") == 0,
        f"states {report.get('burst_states')} sends {sends} updates {updates} allowance {allowance} span {span} ms")
    say("what reached the provider is exactly what the host's journal says the gateway accepted (16.17)",
        report.get("burst_provider_caught_up") is True and report.get("burst_at_the_provider") == report.get("burst_accepted"),
        f"provider {report.get('burst_at_the_provider')} accepted {report.get('burst_accepted')}")
    say("unpairing succeeded (16.10)", report.get("unpaired") is True)
    say("the destination ended (16.10)", report.get("destination_ended") is True)
    say("the daemon forgot the credential and its secret store gave the bearer up (16.10)",
        report.get("credential_forgotten") is True and report.get("secret_store_gave_the_bearer_up") is True
        and report.get("bearer_was_in_the_secret_store") is True, "the control: the store held it before")
    say("the gateway took the revocation (16.10)", report.get("revocation_no_longer_owed") is True)
    say("nothing was sent after unpairing (16.10)", report.get("nothing_sent_after_unpairing") is True)
sys.exit(bad)
PY
}

# ---- The Android emulator --------------------------------------------------------------------

# Puts each message the host writes on the phone, in order, and says when the phone has had it.
# On Android a message is a broadcast to the application's own Firebase receiver, sent from the
# application's own user: the receiver is not exported to anyone else, and the application has no
# Firebase project here, so the provider's delivery is the one thing this stands in for. The
# application logs what became of each message (by kind, never by content), which is what this
# waits for.
pump_android() { # <adb> <serial>
    local adb="$1" serial="$2" n=1 file outcome
    while [ ! -e "$harness/finish" ]; do
        file="$harness/inject-$n.json"
        if [ ! -s "$file" ]; then
            sleep 1
            continue
        fi
        local before after waited=0
        before="$("$adb" -s "$serial" logcat -d -s KalaReachPush:I 2>/dev/null | grep -c 'KalaReachPush')"
        python3 "$here/scripts/lib/push-inject.py" android "$file" >"$harness/inject-$n.sh" \
            || { say "message $n could not be turned into a broadcast"; return 1; }
        if python3 "$here/scripts/lib/push-inject.py" kind "$file" | grep -q '^delivery$' && [ ! -e "$harness/cold-done" ]; then
            # The first delivery meets an application with no process: the system starts one for the
            # message alone, with no activity and no WebView. The registration run has ended by now.
            : >"$harness/cold-done"
            local ended=0
            until "$adb" -s "$serial" shell run-as "$app_id" cat kr-probe/push-result-register.txt 2>/dev/null | grep -q 'done=1'; do
                ended=$((ended + 1))
                [ "$ended" -lt 30 ] || break
                sleep 1
            done
            "$adb" -s "$serial" shell input keyevent KEYCODE_HOME >/dev/null 2>&1
            "$adb" -s "$serial" shell am force-stop "$app_id" >/dev/null 2>&1
            echo "pid before the message: '$("$adb" -s "$serial" shell pidof "$app_id" | tr -d '\r')'" >"$raw/cold-start.txt"
        fi
        local clock_before="" state_before=""
        if python3 "$here/scripts/lib/push-inject.py" kind "$file" | grep -q '^delivery$'; then
            state_before="$(python3 "$here/scripts/lib/android-doze.py" read "$adb" "$serial")"
            clock_before="$("$adb" -s "$serial" shell date +%s%3N | tr -d '\r')"
        fi
        "$adb" -s "$serial" shell "run-as $app_id sh" <"$harness/inject-$n.sh" >"$harness/inject-$n.out" 2>&1
        while :; do
            after="$("$adb" -s "$serial" logcat -d -s KalaReachPush:I 2>/dev/null | grep -c 'KalaReachPush')"
            [ "$after" -gt "$before" ] && break
            waited=$((waited + 1))
            [ "$waited" -lt 40 ] || break
            sleep 1
        done
        python3 "$here/scripts/lib/push-inject.py" note "$file" >>"$raw/injected.txt"
        [ ! -e "$raw/cold-start.txt" ] || grep -q 'after' "$raw/cold-start.txt" || echo "pid after the message: '$("$adb" -s "$serial" shell pidof "$app_id" | tr -d '\r')'" >>"$raw/cold-start.txt"
        outcome="$("$adb" -s "$serial" logcat -d -s KalaReachPush:I 2>/dev/null | tail -n 1 | sed 's/^.*KalaReachPush: //')"
        say "message $n handed over"
        if python3 "$here/scripts/lib/push-inject.py" kind "$file" | grep -q '^delivery$'; then
            printf '%s|%s\n' "$n" "$outcome" >>"$raw/delivery-outcomes.txt"
            check_android_notification "$adb" "$serial" "$n" "$clock_before"
            # The phone's state around the delivery, and its clock when the message was handed over and
            # when its notification was first seen posted.
            {
                echo "run=$run"
                echo "posted_seen_at=$posted_seen_ms"
                echo "note=$(python3 "$here/scripts/lib/push-inject.py" note "$file")"
                echo "clock_before=$clock_before"
                echo "before $state_before"
                echo "after $(python3 "$here/scripts/lib/android-doze.py" read "$adb" "$serial")"
            } >"$raw/delivery-state-$n.txt"
        else
            printf '%s|%s\n' "$n" "$outcome" >>"$raw/challenge-outcomes.txt"
        fi
        : >"$harness/injected-$n"
        n=$((n + 1))
    done
}

# Waits until the phone lists the delivery's notification as posted, and not only as enqueued, and
# reads it: it says so when it is the generic alert and holds none of the question's text. The phone's
# own clock when the notification was first seen posted is `posted_seen_ms`.
check_android_notification() { # <adb> <serial> <n> <the phone's clock when the message was handed over>
    local adb="$1" serial="$2" n="$3" before="$4" dump waited=0
    posted_seen_ms=""
    while :; do
        dump="$("$adb" -s "$serial" shell dumpsys notification --noredact 2>/dev/null)"
        printf '%s\n' "$dump" >"$raw/notifications-$n.txt"
        # The posted list comes before the enqueued one: a record of the application there, made at or
        # after the message, is a notification that is up.
        if awk -v before="${before:-0}" '
            /Enqueued Notification List/ { exit }
            /pkg=to\.kala\.reach / { seen = 1 }
            seen && match($0, /when=[0-9]+/) && substr($0, RSTART + 5, RLENGTH - 5) + 0 >= before + 0 { found = 1 }
            END { exit !found }' "$raw/notifications-$n.txt"; then
            posted_seen_ms="$("$adb" -s "$serial" shell date +%s%3N | tr -d '\r')"
            break
        fi
        waited=$((waited + 1))
        [ "$waited" -lt 60 ] || break
        sleep 0.25
    done
    # Read from the file: a search that stops at its first match would end a pipe early, which a
    # script that sets pipefail takes for a failure.
    local alert
    alert="$(python3 "$here/scripts/lib/push-inject.py" alert "$harness/inject-$n.json")"
    if [ -n "$posted_seen_ms" ] && grep -q "pkg=$app_id" "$raw/notifications-$n.txt" && grep -q -F "$alert" "$raw/notifications-$n.txt" \
        && ! grep -q 'kr-marker-4f1c9a' "$raw/notifications-$n.txt"; then
        : >"$harness/shown-$n"
    fi
}

# Writes the request for one launch into the application's data directory and starts the
# application, then waits for the result the application writes for it, which it keeps in
# `phone-<name>.txt`.
android_launch() { # <adb> <serial> <name> <json fields>
    local adb="$1" serial="$2" name="$3" extra="$4"
    local request="$harness/request-$name.json" remote="/data/local/tmp/kr-push-$name.json"
    write_request "$request" "$name" "$extra"
    "$adb" -s "$serial" shell run-as "$app_id" mkdir -p kr-probe
    "$adb" -s "$serial" push "$request" "$remote" >/dev/null
    "$adb" -s "$serial" shell run-as "$app_id" cp "$remote" kr-probe/push-request.json
    "$adb" -s "$serial" shell rm -f "$remote"
    say "starting the application, run $name"
    # A request is read when the process starts, so a process that is running is ended first.
    "$adb" -s "$serial" shell am force-stop "$app_id"
    "$adb" -s "$serial" shell am start -n "$app_id/.MainActivity" >/dev/null
    local text="" until=$((SECONDS + phone_wait))
    while :; do
        text="$("$adb" -s "$serial" shell run-as "$app_id" cat "kr-probe/push-result-$name.txt" 2>/dev/null | tr -d '\r')"
        case "$text" in *done=1*) break ;; esac
        sleep 2
        [ "$SECONDS" -lt "$until" ] || break
    done
    printf '%s\n' "$text" >"$raw/phone-$name.txt"
}

# Taps the notification the host's generic alert is on, opens the question on the Attention screen
# and chooses an answer; for `send` it then sends it. What the phone showed is written to the step's
# done file.
action_android() { # <adb> <serial> <step> <words of the question> <choice> <send|stop> [<picture prefix>]
    local adb="$1" serial="$2" step="$3" words="$4" choice="$5" ending="$6" alert out="$harness/done-$3.tmp" blind=blind
    local KR_PUSH_SHOT_PREFIX="${7:-}"
    export KR_PUSH_SHOT_PREFIX
    alert="$(python3 "$here/scripts/lib/push-inject.py" alert "$(ls -t "$harness"/inject-*.json | head -1)")"
    # The sheet a notification's tap opens is not always in the tree the web view hands over, so the
    # person who answers from it presses where the form draws its choices. Every question's form is
    # laid out from the foot of the sheet, so a question with more or fewer lines above its choices
    # leaves them where they were.
    : >"$out"
    if python3 "$here/scripts/lib/push-android.py" tap "$adb" "$serial" "$shots" "$alert" >>"$out" 2>&1 \
        && python3 "$here/scripts/lib/push-android.py" choose "$adb" "$serial" "$shots" "$words" "$choice" $blind >>"$out" 2>&1 \
        && [ "$ending" = send ]; then
        python3 "$here/scripts/lib/push-android.py" send "$adb" "$serial" "$shots" $blind >>"$out" 2>&1
    fi
    mv "$out" "$harness/done-$step"
}

# Does what the host asks of the phone besides what messages do: the gateway issues the phone's
# authorisation again and the application ends, and the application registers again with a new
# token. Each is done once, when its file appears.
steps_android() { # <adb> <serial>
    local adb="$1" serial="$2" ended
    while [ ! -e "$harness/finish" ]; do
        if [ -e "$harness/step-reissue.json" ] && [ ! -e "$harness/started-reissue" ]; then
            : >"$harness/started-reissue"
            android_launch "$adb" "$serial" reissue '{"reissue": true}'
            "$adb" -s "$serial" shell am force-stop "$app_id"
            ended="$("$adb" -s "$serial" shell pidof "$app_id" 2>/dev/null | tr -d '\r')"
            if [ -z "$ended" ]; then
                echo "ended" >"$harness/done-reissue.tmp"
            else
                echo "running $ended" >"$harness/done-reissue.tmp"
            fi
            mv "$harness/done-reissue.tmp" "$harness/done-reissue"
        fi
        if [ -e "$harness/step-tap.json" ] && [ ! -e "$harness/started-tap" ]; then
            : >"$harness/started-tap"
            action_android "$adb" "$serial" tap "A question is waiting for an answer" "Yes" send
        fi
        if [ -e "$harness/step-late.json" ] && [ ! -e "$harness/started-late" ]; then
            : >"$harness/started-late"
            action_android "$adb" "$serial" late "A question is waiting for an answer" "Yes" stop
        fi
        if [ -e "$harness/step-late-observe.json" ] && [ ! -e "$harness/started-late-observe" ]; then
            : >"$harness/started-late-observe"
            python3 "$here/scripts/lib/push-android.py" observe "$adb" "$serial" "$shots" >"$harness/done-late-observe.tmp" 2>&1
            mv "$harness/done-late-observe.tmp" "$harness/done-late-observe"
        fi
        if [ -e "$harness/step-doze-on.json" ] && [ ! -e "$harness/started-doze-on" ]; then
            : >"$harness/started-doze-on"
            { python3 "$here/scripts/lib/android-doze.py" enter "$adb" "$serial"; echo "exit=$?"; } >"$harness/done-doze-on.tmp" 2>&1
            mv "$harness/done-doze-on.tmp" "$harness/done-doze-on"
        fi
        if [ -e "$harness/step-doze-read.json" ] && [ ! -e "$harness/started-doze-read" ]; then
            : >"$harness/started-doze-read"
            # The phone asleep, then awake with the screen on and still in Doze, with the shade's picture.
            local alert
            alert="$(python3 "$here/scripts/lib/push-inject.py" alert "$(ls -t "$harness"/inject-*.json | head -1)")"
            {
                python3 "$here/scripts/lib/android-doze.py" read "$adb" "$serial"
                python3 "$here/scripts/lib/android-doze.py" wake "$adb" "$serial"
                KR_PUSH_SHOT_PREFIX=doze python3 "$here/scripts/lib/push-android.py" shade "$adb" "$serial" "$shots" "$alert"
                python3 "$here/scripts/lib/android-doze.py" read "$adb" "$serial"
            } >"$harness/done-doze-read.tmp" 2>&1
            mv "$harness/done-doze-read.tmp" "$harness/done-doze-read"
        fi
        if [ -e "$harness/step-doze-off.json" ] && [ ! -e "$harness/started-doze-off" ]; then
            : >"$harness/started-doze-off"
            { python3 "$here/scripts/lib/android-doze.py" leave "$adb" "$serial"; echo "exit=$?"; } >"$harness/done-doze-off.tmp" 2>&1
            mv "$harness/done-doze-off.tmp" "$harness/done-doze-off"
        fi
        if [ -e "$harness/step-doze-tap.json" ] && [ ! -e "$harness/started-doze-tap" ]; then
            : >"$harness/started-doze-tap"
            action_android "$adb" "$serial" doze-tap "A question is waiting for an answer" "Yes" send doze
        fi
        if [ -e "$harness/step-expire.json" ] && [ ! -e "$harness/started-expire" ]; then
            : >"$harness/started-expire"
            action_android "$adb" "$serial" expire "A question is waiting for an answer" "Yes" stop expire
        fi
        if [ -e "$harness/step-expire-observe.json" ] && [ ! -e "$harness/started-expire-observe" ]; then
            : >"$harness/started-expire-observe"
            KR_PUSH_SHOT_PREFIX=expire python3 "$here/scripts/lib/push-android.py" expired "$adb" "$serial" "$shots" >"$harness/done-expire-observe.tmp" 2>&1
            mv "$harness/done-expire-observe.tmp" "$harness/done-expire-observe"
        fi
        if [ -e "$harness/step-expire-tap.json" ] && [ ! -e "$harness/started-expire-tap" ]; then
            : >"$harness/started-expire-tap"
            local alert_late
            alert_late="$(python3 "$here/scripts/lib/push-inject.py" alert "$(ls -t "$harness"/inject-*.json | head -1)")"
            KR_PUSH_SHOT_PREFIX=expire-late python3 "$here/scripts/lib/push-android.py" tap-empty "$adb" "$serial" "$shots" "$alert_late" >"$harness/done-expire-tap.tmp" 2>&1
            mv "$harness/done-expire-tap.tmp" "$harness/done-expire-tap"
        fi
        if [ -e "$harness/step-newtoken.json" ] && [ ! -e "$harness/started-newtoken" ]; then
            : >"$harness/started-newtoken"
            android_launch "$adb" "$serial" newtoken "{\"token\": \"$token-replaced\", \"enable\": true}"
            grep -c 'ok=1' "$raw/phone-newtoken.txt" >"$harness/done-newtoken.tmp" 2>/dev/null
            mv "$harness/done-newtoken.tmp" "$harness/done-newtoken"
        fi
        for choice in off on; do
            if [ -e "$harness/step-previews-$choice.json" ] && [ ! -e "$harness/started-previews-$choice" ]; then
                : >"$harness/started-previews-$choice"
                local flag=false
                [ "$choice" = on ] && flag=true
                android_launch "$adb" "$serial" "previews-$choice" "{\"token\": \"$token-replaced\", \"previews\": $flag}"
                grep -c 'ok=1' "$raw/phone-previews-$choice.txt" >"$harness/done-previews-$choice.tmp" 2>/dev/null
                mv "$harness/done-previews-$choice.tmp" "$harness/done-previews-$choice"
            fi
        done
        sleep 1
    done
}

run_android() {
    local sdk="${ANDROID_HOME:-$HOME/Library/Android/sdk}" avd apk="${KR_PUSH_ANDROID_APK:-}"
    local adb="${KR_ADB:-$sdk/platform-tools/adb}" serial_port=5596
    local serial="emulator-$serial_port"
    [ -x "$adb" ] || { say "no adb at $adb"; return 3; }
    local pick=kr_android_avd
    [ "$mode" != real ] || pick=kr_android_push_avd
    if ! avd="$("$pick" "$sdk/emulator/emulator")"; then
        say "$avd"
        return 3
    fi

    if [ -z "$apk" ]; then
        say "building the application for the emulator"
        ( cd "$companion" && pnpm android --debug --target aarch64 ) >"$raw/build.log" 2>&1 \
            || { say "the build failed; its output is in $artefacts/build.log once the scan has passed it"; return 2; }
        apk="$companion/src-tauri/gen/android/app/build/outputs/apk/universal/debug/app-universal-debug.apk"
    fi
    [ -f "$apk" ] || { say "there is no package at $apk"; return 2; }
    build_harness || return 2

    if "$adb" devices 2>/dev/null | awk '{print $1}' | grep -qx "$serial"; then
        say "a device is already on $serial, which is left alone"
        return 3
    fi
    say "starting the emulator $avd"
    "$sdk/emulator/emulator" -avd "$avd" -port "$serial_port" -no-snapshot-save -no-boot-anim \
        -no-window -no-audio -no-metrics -gpu swiftshader_indirect >"$raw/emulator.log" 2>&1 &
    emulator_pid=$!
    emulator_serial=$serial
    emulator_adb=$adb
    local booted=0
    for _ in $(seq 1 180); do
        kill -0 "$emulator_pid" 2>/dev/null || break
        if [ "$("$adb" -s "$serial" shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ]; then booted=1; break; fi
        sleep 2
    done
    { [ "$booted" = 1 ] && kill -0 "$emulator_pid" 2>/dev/null; } || { say "the emulator did not come up"; return 3; }
    # And the device on the serial is KalaReach's virtual device: one that took the serial after the
    # check that it was free would have answered the boot wait too. Before anything is installed,
    # set or stopped on it.
    local reported
    reported="$(kr_android_device_name "$adb" "$serial")"
    if [ "$reported" != "$avd" ]; then
        say "the device on $serial reports ${reported:-no name}, not $avd, so it is left alone: nothing is installed into it, changed in it or stopped through it"
        return 3
    fi
    if ! kill -0 "$emulator_pid" 2>/dev/null; then
        say "the emulator's process ended while the name of the device on $serial was read, so nothing is sent to $serial"
        return 3
    fi
    emulator_checked=1

    own_adb -s "$serial" uninstall "$app_id" >/dev/null 2>&1
    own_adb -s "$serial" install -r "$apk" >/dev/null || { say "the package did not install"; return 2; }
    app_installed=1
    # The person's answer to the system's question is given up front: this run is about what
    # follows it, and the permission dialog is the system's own.
    own_adb -s "$serial" shell pm grant "$app_id" android.permission.POST_NOTIFICATIONS 2>/dev/null

    start_gateway || return 2
    # The gateway is the phone's loopback address on the emulator too, so that the origin the phone
    # signs for is the origin the gateway signs for.
    own_adb -s "$serial" reverse "tcp:$gateway_port" "tcp:$gateway_port" >/dev/null \
        || { say "the emulator's loopback interface could not be tied to the gateway"; return 2; }
    start_harness 10.0.2.2 || return 2
    pump_android "$adb" "$serial" &
    pump_pid=$!

    : >"$harness/go"
    local waited=0
    while [ ! -s "$harness/invitation.txt" ]; do
        kill -0 "$harness_pid" 2>/dev/null || { say "the host ended before it issued an invitation"; return 2; }
        sleep 1
        waited=$((waited + 1))
        [ "$waited" -lt 90 ] || { say "the host issued no invitation"; return 2; }
    done
    steps_android "$adb" "$serial" &
    steps_pid=$!
    own_adb -s "$serial" logcat -G 16M >/dev/null 2>&1
    own_adb -s "$serial" logcat -c
    android_launch own_adb "$serial" register "$(python3 -c 'import json,sys; print(json.dumps({"invitation": open(sys.argv[1]).read().strip(), "enable": True}))' "$harness/invitation.txt")"
    wait_for_report || return 2
    own_adb -s "$serial" shell run-as "$app_id" cat no_backup/push-pending.json >"$raw/phone-pending.json" 2>/dev/null
    own_adb -s "$serial" shell run-as "$app_id" cat push/push.json >"$raw/phone-push.json" 2>/dev/null
    own_adb -s "$serial" shell run-as "$app_id" ls no_backup/limited-keys 2>/dev/null | tr -d '\r' >"$raw/phone-limited.txt"
    own_adb -s "$serial" logcat -d -b all 2>/dev/null | grep -v -E 'CompositionEngine|AccessibilityNodeInfoDumper|s_gl|HWUI|RustStdoutStderr: s_' | tail -40000 >"$raw/logcat.log"
    own_adb -s "$serial" logcat -d -b crash >"$raw/crash.log" 2>&1
    # A crash or a stop of the application that the run does not expect is kept with its trace.
    own_adb -s "$serial" shell dumpsys dropbox --print data_app_native_crash data_app_crash data_app_anr >"$raw/dropbox.log" 2>&1
    touch "$harness/finish"
    cat "$harness/report.json" >"$raw/report.json"
    # The host ends and the gateway stops before the judge reads and the scan runs, and the stop's
    # status counts beside the judge's.
    end_processes
    record_injections
    # The judge's own status counts beside its lines: a judge that ends in error after a passing line
    # leaves no failed check to read. Its lines and its errors are raw output: they are said after
    # the scan has read them.
    local status=0 line judge_status
    judge >"$judged_file" 2>"$raw/judge-errors.txt"
    judge_status=$?
    while IFS= read -r line; do
        case "$line" in *" ok=0"*) status=2 ;; esac
    done <"$judged_file"
    [ "$judge_status" = 0 ] || { say "the judge ended with status $judge_status"; status=2; }
    [ "$stop_ok" = 1 ] || status=2
    [ "$processes_gone" = 1 ] || status=2
    scan_run token
    [ "$scan_ok" = 1 ] || { say "the scan kept files back: nothing of them is in $artefacts"; status=2; }
    [ "$status" = 0 ] || return 2
}


# ---- The iOS Simulator -----------------------------------------------------------------------

# Puts each message the host writes on the phone, in order, with `xcrun simctl push`, and says when
# the phone has had it. A challenge is a background push: the application's own delegate method
# receives it and logs what became of it, which is what this waits for. A delivery is an alert: the
# system shows its banner, which the test that drives the phone reads and, where it is asked to,
# taps. The application is sent to the background before the first delivery, so that the banner is
# the system's and the process is suspended.
# Says where the application is to be, and waits until the test that drives it has put it there.
# The process identifier of the application on the simulator, when it runs. Fails when the simulator's
# process list could not be read, so that an unreadable list is never taken for an absent process.
app_pid() { # <udid>
    local list
    list="$(xcrun simctl spawn "$1" launchctl list 2>/dev/null)" || return 1
    printf '%s\n' "$list" \
        | awk -v id="UIKitApplication:${app_id}[" 'index($3, id) == 1 && $1 ~ /^[0-9]+$/ { print $1; exit }'
}

want_ios() { # foreground|background
    # The place is written before `is` is taken away, since the test serves a place when it finds `is`
    # gone, and must then read this one and not the last.
    printf '%s\n' "$1" >"$harness/want.tmp"
    mv "$harness/want.tmp" "$harness/want"
    /bin/rm -f "$harness/is"
    local waited=0
    until [ "$(cat "$harness/is" 2>/dev/null)" = "$1" ]; do
        sleep 1
        waited=$((waited + 1))
        [ "$waited" -lt 90 ] || { say "the application did not go to the $1"; return 1; }
    done
}

pump_ios() { # <udid>
    local udid="$1" n=1 file kind before after waited place=foreground deliveries=0 outcome
    while [ ! -e "$harness/finish" ]; do
        file="$harness/inject-$n.json"
        if [ ! -s "$file" ]; then
            sleep 1
            continue
        fi
        kind="$(python3 "$here/scripts/lib/push-inject.py" kind "$file")"
        python3 "$here/scripts/lib/push-inject.py" ios "$file" >"$harness/payload-$n.json" \
            || { say "message $n could not be turned into a payload"; return 1; }
        waited=0
        if [ "$kind" = challenge ]; then
            # The application is in front while a challenge is answered: the simulator hands a
            # background push to no delegate, so a push that wakes a suspended application is one
            # only a real device shows.
            [ "$place" = foreground ] || { want_ios foreground; place=foreground; }
            before="$(grep -c 'a registration challenge' "$harness/ios.log" 2>/dev/null)"
            if [ "$n" = 1 ]; then
                # What the simulator does with a push that only wakes the application is found out
                # once, here: the message as the gateway sent it goes through `simctl push`, and the
                # delegate is not called. The system's own log of it is kept for whoever reads this.
                xcrun simctl push "$udid" "$app_id" "$harness/payload-$n.json" >"$harness/push-$n.out" 2>&1
                waited=0
                while [ "$waited" -lt 12 ]; do
                    after="$(grep -c 'handed the delegate a push' "$harness/ios.log" 2>/dev/null)"
                    [ "$after" -gt 0 ] && break
                    waited=$((waited + 1))
                    sleep 1
                done
                echo "simctl push of the challenge: the delegate was called $(grep -c 'handed the delegate a push' "$harness/ios.log" 2>/dev/null) time(s)" >>"$raw/ios-push-variants.txt"
                xcrun simctl spawn "$udid" log show --last 5m --style compact \
                    --predicate 'process == "usernoted" OR process == "SpringBoard" OR process == "apsd" OR process == "KalaReach"' 2>/dev/null \
                    | grep -i -E 'to\.kala\.reach|kalareach' | grep -v -i 'sandbox extension' | tail -120 >"$raw/ios-push-system-log.txt"
            fi
            # The message reaches the application's delegate method the way the system would call it:
            # the simulator will not make the call, so a debug build is handed the data and makes it.
            python3 "$here/scripts/lib/push-inject.py" data "$file" >"$harness/push-message.json"
            support="$(xcrun simctl get_app_container "$udid" "$app_id" data)/Library/Application Support/$app_id/kr-probe"
            cp "$harness/push-message.json" "$support/push-message.json"
            xcrun simctl spawn "$udid" notifyutil -p to.kala.reach.probe.push-message >/dev/null 2>&1
            waited=0
            while :; do
                after="$(grep -c 'a registration challenge' "$harness/ios.log" 2>/dev/null)"
                [ "$after" -gt "$before" ] && break
                waited=$((waited + 1))
                [ "$waited" -lt 40 ] || break
                sleep 1
            done
            outcome="$(grep 'a registration challenge' "$harness/ios.log" 2>/dev/null | tail -n 1 | sed 's/^.*KalaReach: //')"
            say "message $n handed over"
            printf '%s|%s\n' "$n" "$outcome" >>"$raw/challenge-outcomes.txt"
        else
            # A delivery is shown by the system while the application is in the background: the
            # person's acts bring it to the front, so it is asked to go every time.
            want_ios background
            deliveries=$((deliveries + 1))
            # The second tap is the one that starts the application: the process is ended first, so the
            # tap is a cold start and not a return to a process that was kept.
            if [ "$deliveries" -eq 2 ]; then
                app_pid "$udid" >"$harness/cold-pid-before-$n"
                xcrun simctl terminate "$udid" "$app_id" >/dev/null 2>&1
                cold_gone=no
                cold_tries=0
                while [ "$cold_tries" -lt 20 ]; do
                    if gone="$(app_pid "$udid")" && [ -z "$gone" ]; then cold_gone=yes; break; fi
                    sleep 1
                    cold_tries=$((cold_tries + 1))
                done
                echo "$cold_gone" >"$harness/cold-ended-$n"
                xcrun simctl spawn "$udid" launchctl list 2>/dev/null | grep -F "$app_id" >"$harness/cold-labels-$n"
                : >"$harness/cold-$n"
            fi
            python3 "$here/scripts/lib/push-inject.py" banner "$file" >"$harness/banner-expect-$n.txt"
            xcrun simctl push "$udid" "$app_id" "$harness/payload-$n.json" >"$harness/push-$n.out" 2>&1
            : >"$harness/banner-wanted-$n"
            # The person taps the banner of the first two questions, which the host's acts on the
            # phone start from; the banners after those are only read.
            if [ "$deliveries" -le 2 ]; then
                echo "$n" >>"$harness/tap-order"
                : >"$harness/tap-$n"
            else
                : >"$harness/no-tap-$n"
            fi
            until [ -s "$harness/banner-$n.txt" ]; do
                sleep 1
                waited=$((waited + 1))
                [ "$waited" -lt 90 ] || break
            done
            cp "$harness/banner-$n.txt" "$raw/banner-$n.txt" 2>/dev/null
            if [ -e "$harness/tap-$n" ]; then
                # The tap brought the application to the front, where the person's acts are.
                until [ -s "$harness/tapped-$n" ]; do
                    sleep 1
                    waited=$((waited + 1))
                    [ "$waited" -lt 150 ] || break
                done
                cp "$harness/tapped-$n" "$raw/tapped-$n.txt" 2>/dev/null
                if [ -e "$harness/cold-$n" ]; then
                    cp "$harness/tapped-$n" "$raw/tapped-cold.txt" 2>/dev/null
                    cp "$harness/cold-ended-$n" "$raw/cold-ended.txt" 2>/dev/null
                    cp "$harness/cold-pid-before-$n" "$raw/cold-pid-before.txt" 2>/dev/null
                    cp "$harness/cold-labels-$n" "$raw/cold-labels.txt" 2>/dev/null
                    app_pid "$udid" >"$raw/cold-pid-after.txt"
                fi
                want_ios foreground && place=foreground
            fi
            if [ -s "$harness/banner-$n.txt" ]; then
                say "message $n handed over; the banner was read"
            else
                say "message $n handed over; no banner was read"
            fi
            if [ -s "$harness/banner-$n.txt" ] && ! grep -q 'kr-marker-4f1c9a' "$harness/banner-$n.txt" \
                && grep -q -F -f "$harness/banner-expect-$n.txt" "$harness/banner-$n.txt"; then
                : >"$harness/shown-$n"
            fi
        fi
        python3 "$here/scripts/lib/push-inject.py" note "$file" >>"$raw/injected.txt"
        : >"$harness/injected-$n"
        n=$((n + 1))
    done
}

# Asks the test that drives the phone to do one thing a person does, and waits for what the screen
# showed after it. The acts are numbered, in the order they are asked.
act_ios() { # <verb>
    local k waited=0
    k=$(( $(cat "$harness/act-count" 2>/dev/null || echo 0) + 1 ))
    echo "$k" >"$harness/act-count"
    printf '%s\n' "$1" >"$harness/act-$k.tmp"
    mv "$harness/act-$k.tmp" "$harness/act-$k"
    until [ -s "$harness/acted-$k" ]; do
        sleep 1
        waited=$((waited + 1))
        [ "$waited" -lt 120 ] || { echo "no answer to act $k"; return 1; }
    done
    cat "$harness/acted-$k"
}

# What the screen showed after the person tapped the banner of the <k>th question: the test that
# drives the phone writes it when it has tapped the banner.
tapped_ios() { # <k>
    local k="$1" n waited=0 complete
    while :; do
        # Line k is read only when the file holds k lines that end in a newline: a last line that is
        # still being written is not one.
        complete="$(wc -l 2>/dev/null <"$harness/tap-order" | tr -d ' ')"
        n=""
        if [ "${complete:-0}" -ge "$k" ]; then
            n="$(awk -v k="$k" 'NR == k { print; exit }' "$harness/tap-order" 2>/dev/null)"
        fi
        [ -n "$n" ] && [ -s "$harness/tapped-$n" ] && break
        sleep 1
        waited=$((waited + 1))
        [ "$waited" -lt 150 ] || { echo "no banner $k was tapped"; return 1; }
    done
    cat "$harness/tapped-$n"
}

# Does what the host asks of the phone besides what messages do, on the simulator: the person taps
# the notification, chooses an answer and sends it; the gateway issues the authorisation again and
# the application ends; and the application registers again with a new token.
steps_ios() { # <udid>
    local udid="$1" out
    while [ ! -e "$harness/finish" ]; do
        if [ -e "$harness/step-tap.json" ] && [ ! -e "$harness/started-tap" ]; then
            : >"$harness/started-tap"
            out="$(tapped_ios 1; act_ios choose; act_ios send)"
            printf 'PUSH-TAPPED %s\n' "$out" >"$harness/done-tap.tmp" && mv "$harness/done-tap.tmp" "$harness/done-tap"
        fi
        if [ -e "$harness/step-late.json" ] && [ ! -e "$harness/started-late" ]; then
            : >"$harness/started-late"
            out="$(tapped_ios 2; act_ios choose)"
            printf '%s\n' "$out" >"$harness/done-late.tmp" && mv "$harness/done-late.tmp" "$harness/done-late"
        fi
        if [ -e "$harness/step-late-observe.json" ] && [ ! -e "$harness/started-late-observe" ]; then
            : >"$harness/started-late-observe"
            out="$(act_ios observe)"
            printf 'PUSH-ENDED %s\n' "$out" >"$harness/done-late-observe.tmp" && mv "$harness/done-late-observe.tmp" "$harness/done-late-observe"
        fi
        if [ -e "$harness/step-reissue.json" ] && [ ! -e "$harness/started-reissue" ]; then
            : >"$harness/started-reissue"
            ios_launch "$udid" reissue '{"reissue": true}'
            xcrun simctl terminate "$udid" "$app_id" >/dev/null 2>&1
            echo "ended" >"$harness/done-reissue.tmp"
            mv "$harness/done-reissue.tmp" "$harness/done-reissue"
        fi
        if [ -e "$harness/step-newtoken.json" ] && [ ! -e "$harness/started-newtoken" ]; then
            : >"$harness/started-newtoken"
            ios_launch "$udid" newtoken "{\"token\": \"$token-replaced\", \"enable\": true}"
            grep -c 'ok=1' "$raw/phone-newtoken.txt" >"$harness/done-newtoken.tmp" 2>/dev/null
            mv "$harness/done-newtoken.tmp" "$harness/done-newtoken"
        fi
        for choice in off on; do
            if [ -e "$harness/step-previews-$choice.json" ] && [ ! -e "$harness/started-previews-$choice" ]; then
                : >"$harness/started-previews-$choice"
                local flag=false
                [ "$choice" = on ] && flag=true
                ios_launch "$udid" "previews-$choice" "{\"token\": \"$token-replaced\", \"previews\": $flag}"
                grep -c 'ok=1' "$raw/phone-previews-$choice.txt" >"$harness/done-previews-$choice.tmp" 2>/dev/null
                mv "$harness/done-previews-$choice.tmp" "$harness/done-previews-$choice"
            fi
        done
        sleep 1
    done
}

# Writes the request for one launch into the application's data directory and starts the
# application, then waits for the result the application writes for it, which it keeps in
# `phone-<name>.txt`.
ios_launch() { # <udid> <name> <json fields>
    local udid="$1" name="$2" extra="$3" support text="" until=$((SECONDS + 600))
    support="$(xcrun simctl get_app_container "$udid" "$app_id" data)/Library/Application Support/$app_id/kr-probe"
    write_request "$support/push-request.json" "$name" "$extra"
    say "starting the application, run $name"
    xcrun simctl terminate "$udid" "$app_id" >/dev/null 2>&1
    xcrun simctl launch "$udid" "$app_id" >/dev/null
    while :; do
        text="$(cat "$support/push-result-$name.txt" 2>/dev/null)"
        case "$text" in *done=1*) break ;; esac
        sleep 2
        [ "$SECONDS" -lt "$until" ] || break
    done
    printf '%s\n' "$text" >"$raw/phone-$name.txt"
}

run_ios() {
    local device="${KR_IOS_DEVICE:-iPhone 17 Pro}" udid app="${KR_PUSH_IOS_APP:-}"
    local template
    template="$(xcrun simctl list devices available -j | python3 "$here/scripts/simulator-identity.py" template "$device")"
    [ -n "$template" ] || { say "no iOS simulator named $device"; return 3; }

    if [ -z "$app" ]; then
        say "building the application for the simulator"
        # No push configuration: the build names no Firebase project, so no Google host is reached.
        # The file is a developer's own when it exists, and is put back as it was; the build also
        # rewrites the end of one tracked file.
        if [ -f "$xcconfig" ]; then
            xcconfig_saved="$(mktemp "${TMPDIR:-/tmp}/kr-xcconfig.XXXXXX")"
            cp "$xcconfig" "$xcconfig_saved"
        else
            xcconfig_made=1
        fi
        plist_saved="$(mktemp "${TMPDIR:-/tmp}/kr-info-plist.XXXXXX")"
        cp "$plist" "$plist_saved"
        printf 'KR_GOOGLE_SERVICE_INFO =\n' >"$xcconfig"
        /bin/rm -rf "${companion:?}/src-tauri/gen/apple/build"
        ( cd "$companion" && pnpm ios build --debug --ci --target aarch64-sim ) >"$raw/build.log" 2>&1 \
            || { say "the build failed; its output is in $artefacts/build.log once the scan has passed it"; return 2; }
        cp "$plist_saved" "$plist"
        app="$companion/src-tauri/gen/apple/build/arm64-sim/KalaReach.app"
    fi
    [ -d "$app" ] || { say "there is no application at $app"; return 2; }

    say "building the tests that drive it"
    local derived="$cache/ios-tests"
    kr_shared_packages || { say "the folder that KR_IOS_PACKAGES names cannot be used"; return 2; }
    ( cd "$companion/src-tauri/gen/apple" && kr_with_packages_lock xcodebuild build-for-testing -project companion-tauri.xcodeproj \
        -scheme KalaReachUITests -sdk iphonesimulator -destination 'generic/platform=iOS Simulator' \
        -derivedDataPath "$derived" ${kr_package_options[@]+"${kr_package_options[@]}"} ) >"$raw/build-tests.log" 2>&1 \
        || { say "the tests did not build; their output is in $artefacts/build-tests.log once the scan has passed it"; return 2; }
    local plan
    plan="$(ls "$derived"/Build/Products/*.xctestrun 2>/dev/null | head -1)"
    [ -f "$plan" ] || { say "the test build left no plan"; return 2; }
    build_harness || return 2

    say "making and starting a simulator like $device"
    # shellcheck disable=SC2086
    udid="$(xcrun simctl create "kr-push-device-$$" $template)" \
        || { say "the simulator could not be made"; return 3; }
    simulator_made="$udid"
    xcrun simctl boot "$udid" >/dev/null 2>&1
    xcrun simctl bootstatus "$udid" -b >/dev/null 2>&1
    xcrun simctl install "$udid" "$app" || { say "the application did not install"; return 2; }

    start_gateway || return 2
    # A simulator shares this machine's network: the gateway and the host are where they say.
    start_harness 127.0.0.1 || return 2
    xcrun simctl spawn "$udid" log stream --style compact \
        --predicate 'process == "KalaReach" AND eventMessage CONTAINS "KalaReach"' >"$harness/ios.log" 2>&1 &
    log_pid=$!
    pump_ios "$udid" &
    pump_pid=$!
    steps_ios "$udid" &
    steps_pid=$!

    : >"$harness/go"
    local waited=0
    while [ ! -s "$harness/invitation.txt" ]; do
        kill -0 "$harness_pid" 2>/dev/null || { say "the host ended before it issued an invitation"; return 2; }
        sleep 1
        waited=$((waited + 1))
        [ "$waited" -lt 90 ] || { say "the host issued no invitation"; return 2; }
    done

    # The application's data directory exists after its first start, which is made and ended here
    # so that the request can be put where the application reads it.
    xcrun simctl launch "$udid" "$app_id" >/dev/null || { say "the application did not start"; return 2; }
    local data support
    data="$(xcrun simctl get_app_container "$udid" "$app_id" data)"
    support="$data/Library/Application Support/$app_id"
    waited=0
    while [ ! -d "$support" ]; do
        sleep 1
        waited=$((waited + 1))
        [ "$waited" -lt 60 ] || { say "the application made no data directory"; return 2; }
    done
    xcrun simctl terminate "$udid" "$app_id" >/dev/null 2>&1
    mkdir -p "$support/kr-probe"
    write_request "$support/kr-probe/push-request.json" "$run" \
        "$(python3 -c 'import json,sys; print(json.dumps({"invitation": open(sys.argv[1]).read().strip(), "enable": True}))' "$harness/invitation.txt")"
    say "driving the application, run $run"
    local out="$raw/xcodebuild.log" test_status=0 result_bundle="$raw/driving-test.xcresult"
    # xcodebuild refuses a result bundle that is already there.
    /bin/rm -rf "${result_bundle:?}"
    # The artefacts folder keeps no bundle of an earlier run: after a pass there is none, and after a
    # failure the scan writes this run's bundle into an empty place, never into the earlier one.
    /bin/rm -rf "${artefacts:?}/driving-test.xcresult"
    ( TEST_RUNNER_KR_PUSH_DIR="$harness" xcodebuild test-without-building -xctestrun "$plan" \
        -destination "platform=iOS Simulator,id=$udid" -only-testing:KalaReachUITests/PushDeviceTests \
        -resultBundlePath "$result_bundle" \
        >"$out" 2>&1; echo $? >"$harness/test-status.tmp"; mv "$harness/test-status.tmp" "$harness/test-status" ) &
    xcode_pid=$!
    : >"$harness/go-app"

    local text="" until=$((SECONDS + 600))
    while :; do
        text="$(cat "$support/kr-probe/push-result-$run.txt" 2>/dev/null)"
        case "$text" in *done=1*) break ;; esac
        sleep 2
        [ "$SECONDS" -lt "$until" ] || break
    done
    printf '%s\n' "$text" >"$raw/phone-register.txt"
    wait_for_report || return 2
    cp "$support/../push-pending.json" "$raw/phone-pending.json" 2>/dev/null
    cp "$support/push/push.json" "$raw/phone-push.json" 2>/dev/null
    : >"$raw/phone-limited.txt"
    cp "$harness/test-notes.txt" "$raw/test-notes.txt" 2>/dev/null
    touch "$harness/finish"
    cp "$harness/report.json" "$raw/report.json"
    # The test ends when the script says finish; its own verdict is part of the run.
    waited=0
    while [ ! -e "$harness/test-status" ] && [ "$waited" -lt 60 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    grep -E "Test Case .* (passed|failed)|error:|XCTAssert|KR-" "$out" | /usr/bin/awk '{print "    " $0}' >"$raw/xcodebuild-lines.txt"
    [ "$(cat "$harness/test-status" 2>/dev/null)" = 0 ] || { say "check=the driving test passed ok=0"; test_status=2; }
    cp "$harness/ios.log" "$raw/application.log" 2>/dev/null
    search_ios_log "$udid" || test_status=2
    local status=$test_status line judge_status
    record_injections
    # The judge's lines, its errors and the driving test's lines are raw output: they are said after
    # the scan has read them.
    judge >"$judged_file" 2>"$raw/judge-errors.txt"
    judge_status=$?
    while IFS= read -r line; do
        case "$line" in *" ok=0"*) status=2 ;; esac
    done <"$judged_file"
    [ "$judge_status" = 0 ] || { say "the judge ended with status $judge_status"; status=2; }
    cat "$raw/xcodebuild-lines.txt" >>"$judged_file" 2>/dev/null
    # A pass has said all it has to in the log, and the test has ended: its status is written when
    # xcodebuild exits, and a pass needs that status to be 0.
    if [ "$status" = 0 ] && [ "${KR_KEEP_XCRESULT:-}" != 1 ]; then
        /bin/rm -rf "${result_bundle:?}"
    fi
    [ "$status" = 0 ] || return 2
}

# What the simulator's log says of the run. No part of it reaches a Google host: the application's
# log, read whole, names none. And the notification service extension ran for a delivery.
search_ios_log() { # <udid>
    local bad=0
    xcrun simctl spawn "$1" log show --last 40m --style compact --predicate 'process == "KalaReach"' \
        >"$raw/application-log-whole.txt" 2>/dev/null
    if [ ! -s "$raw/application-log-whole.txt" ]; then
        say "check=no Google host is named in the application's log ok=0 detail=the log could not be read"
        bad=2
    elif grep -q -i -E 'googleapis|firebaseinstallations|firebase\.google' "$raw/application-log-whole.txt"; then
        say "check=no Google host is named in the application's log ok=0"
        bad=2
    else
        say "check=no Google host is named in the application's log ok=1"
    fi
    # The notification service extension is its own process: a debug build says that it ran, and
    # why it showed what it showed, and nothing of the notification. The simulator's own way of
    # delivering a push has not run it on the system versions this was tried on (the extension is
    # installed and registered, and the system never starts it), so its running is a check when it
    # did and a note when it did not, and a device is what shows it. What the system says of the
    # extension is kept for whoever reads the run.
    xcrun simctl spawn "$1" log show --last 40m --style compact \
        --predicate 'process == "KalaReachNotificationService"' \
        >"$raw/extension-log.txt" 2>/dev/null
    if grep -v 'log run noninteractively' "$raw/extension-log.txt" | grep -q 'KalaReachExtension: ran'; then
        say "check=the notification service extension ran for a delivery (16.02) ok=1"
    else
        say "note=the simulator did not start the notification service extension for a delivery: only a device shows that it runs (16.02)"
    fi
    return $bad
}

case "$platform" in
    ios) run_ios ;;
    android) run_android ;;
esac
