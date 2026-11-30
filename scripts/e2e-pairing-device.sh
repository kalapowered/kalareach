#!/usr/bin/env bash
#
# Pairs a phone with a real host through the application's own screens, on the iOS Simulator or the
# Android emulator.
#
# The machine side is `kr-controller`'s ignored `pairing_device` suite: the real daemons on the
# loopback interface. It issues the invitations as pictures of their QR codes. This script puts each
# picture where a phone finds it (the simulator's photo library, or the wall of the emulator's
# virtual camera scene), and the installed application is driven through its own screens by the
# platform's UI automation: XCUITest on the simulator, `uiautomator` on the emulator. The
# application is the shipped build, with no debug probe in it. Every prompt of the system is answered
# by the button a person would press, from outside the application.
#
# What the run shows, per platform:
#   a changed secret       a QR code whose secret has one bit changed opens nothing: the host locks no
#                          candidate (KR-REQ-10.36, 10.38)
#   a scanned invitation   the phone reads the host's QR code, shows the value the host shows, and is
#                          paired once the host approves it (KR-REQ-10.36, 10.37, 10.38)
#   another service        a code QR that names another service raises the system's alert with that
#                          service's name before anything is contacted: Cancel contacts nothing, and
#                          accepting contacts it once (KR-REQ-10.17); screenshots under the artefact directory
#   owner confirmations    the paired phone is an owner device: the host's own request appears on the
#                          phone's Attention tab, and the phone's ceremony (Face ID on the simulator;
#                          the screen lock's PIN on the emulator) confirms it. A cancelled prompt
#                          confirms nothing and leaves the request listed; the same request is then
#                          confirmed, and the host spends that confirmation (KR-REQ-10.52). A second
#                          device the host asks the phone to confirm is confirmed against the value
#                          it shows (KR-REQ-10.37)
#   the paired host       the host is given an approval, a failed command, finished work and a question
#                          from a program whose name imitates the one the host verified: the inbox tells
#                          the four apart, and the question's sheet names the verified program as the
#                          asker and the name it gave itself as its own and not verified (KR-REQ-13.01,
#                          11.61); the tabs list the host and its session and the settings open over it
#                          and close to it (13.09); a draft is the same text in the conversation and the
#                          terminal and is kept when the host is switched off, the inbox says the host is
#                          out of contact, and the host switched on again at its address is sent the
#                          draft once (13.03, 13.13, 13.01); the host asks the phone to confirm the
#                          hand-over of a session to another device, which the phone shows by the role
#                          and each kind of action and confirms with its ceremony (18.15)
#   a host that refuses    a second host, a daemon of its own, issues the phone a guest invitation that
#                          the phone scans as it did the first; the host in use stays the first. The
#                          second host's owner then bounds how long personal remote access stands
#                          without its authority feed, with none reached, so the bound has lapsed as it
#                          is chosen: the inbox says that host refused to show it, in the host's words
#                          and not as lost contact, beside what the host in use holds (KR-REQ-13.01).
#                          The host keeps only a count of the phone's connections, no request of the
#                          phone's, so which request it refused is not recorded: the phone's screen with
#                          the host's words is the evidence of the refusal, and the application gives a
#                          refusal of any request of its visit as the same row. A device under a lapsed
#                          bound is still admitted and the host refuses its requests alike, so the run
#                          also records, as a control, what the host answers another guest of its, paired
#                          as the phone is: the inbox before the bound, empty, and after it who the host
#                          is, the opening of the connection and the inbox read, each refused
#
# A simulator or an emulator only inside the Mac's device lease, and the builds inside a build slot:
#
#   bash lead-scripts/with-slot.sh <label> bash lead-scripts/with-device.sh <label> \
#     scripts/e2e-pairing-device.sh ios
#
# Usage:
#   scripts/e2e-pairing-device.sh ios
#   scripts/e2e-pairing-device.sh android
#
# KR_PAIRING_IOS_APP and KR_PAIRING_ANDROID_APK name a build to install instead of making one.
# KR_PAIRING_LEG=sessions runs the sessions leg instead of the cases above (the default leg): the host holds
# two sessions, a second host holds one, and the phone is paired with both as an owner device. The phone
# lists the first host's sessions, opens the second of them and sends it a message and a typed line,
# chooses the second host and sends a message in its session, and chooses the first again and sends a message
# in its first session. Every step is read against what the host it concerns recorded: the sessions it lists,
# what each agent was sent, what each session's program wrote back, and how many connections of the phone each
# host is serving. The phone keeps a connection to each host it is paired with, so that count shows contact
# with a host, not the choice of it: a message sent in a host's session shows that. No case of the default leg
# runs in it.
# KR_PAIRING_LEG=files runs the files leg: the phone is paired with the first of the same two hosts, opens its second
# session, and picks one picture from the system's photo picker and one file from the system's file picker. The leg
# makes both (scripts/lib/pairing-files.py: fixed bytes, so that the size and the SHA-256 are known), puts them on
# the device (the emulator's library and documents folder; the simulator's photo library and the Files app's local
# storage), and reads each against the first host's own transfer journal: that the host verified the bytes, that the
# upload and the draft that holds it are in the session the phone was in, and that the page shows it as added to the
# draft. The Android emulator is started read-only for this leg, so that the media rows the leg clears and the
# files it puts on do not outlive the run. No case of the default leg runs in it.
# KR_PAIRING_LEG=reconnect runs the reconnection leg: a phone that goes away or loses its host and comes back,
# against the host the sessions leg uses (the phone is paired with the first host alone). The host's second session
# is sent a message, so that its agents' record shows the first session's agent was sent nothing, and a draft is
# written in the first session. The draft is kept, with Send enabled and nothing sent, when the application goes to
# the background and comes back, and when the backgrounded process is ended and the application starts afresh
# (`XCUIDevice.shared.press(.home)`, a terminate and a launch on the simulator; the Home key and the activity
# manager's `am kill` on the emulator). On the emulator the phone then changes from its Wi-Fi network (it joins the
# emulator's Wi-Fi a few seconds after it boots) to the cellular path, when the Wi-Fi radio is switched off, and the
# host is sent a message through the cellular path; the Wi-Fi radio is switched on again and the phone changes back.
# Then the phone's path to the host is dropped: on the emulator the phone's networks are taken away through the
# system's airplane mode, which the emulator's phone really loses and gets back as a new default network (the leg
# reads the network's number and kind before and after); the simulator shares this machine's network and has none
# to switch, so the host is switched off and on while the application is suspended. The phone says the host is out
# of contact, keeps the draft, shows Send disabled and no "Applied"; with the path back, the draft is bound again
# within 180 s and sent once, and "Applied" comes only after the host answered. The Wi-Fi radio and the airplane
# mode the leg switches are put back in this script's exit trap, whatever the result.
# KR_PAIRING_FAULT=path-stays-down (emulator) or host-stays-down (simulator) leaves the path or the host away at
# the return step, to show the leg stopping on a phone that never gets its host back.
# KR_PAIRING_LEG=images (the iOS Simulator only) runs the images leg: the host holds the first session's five
# files and its agent says a message with a link, and the phone, paired with that host as an owner device, lists
# the session's pictures. The host's journal gives one file a thumbnail the phone can verify and four others a
# thumbnail it cannot (not a picture, a header that names another size than the host claims, a picture over a
# thumbnail's byte limit, and a picture whose last half is missing): the phone draws the first as a picture named
# by its file and shows each of the others as a chip of its file's name and the reason it is not drawn. The link
# opens nothing until it is tapped; tapped, it opens the browser, which
# reaches the host's other service on the loopback interface. What the host lists for the session and how many
# connections that service has taken are read beside what the phone shows.
# KR_PAIRING_SHOTS is where the screenshots go (default screenshots/pairing-phone in the artefact directory); KR_PAIRING_GRPC_PORT is the
# port of the Android emulator's controller (default 8754), which must be free: the camera is moved
# through it, so a port that already answers would move another emulator's.
# KR_IOS_PACKAGES names an absolute folder that the iOS test build keeps the Swift packages in, so
# that builds share one copy instead of fetching one each (see scripts/lib/xcode.sh).
# The driving test's result bundle is written to driving-test.xcresult in the artefacts folder,
# which has to stay on the internal disk. A run that passes removes it; a run that fails keeps it,
# and the next run that drives the test replaces it. KR_KEEP_XCRESULT=1 keeps it after a pass too.
#
# The phone's logs are searched for every form of an invitation's text and secret. The folders this run
# writes into (the output folder and the screenshots) are for the account that runs it alone, made before
# anything is captured, and so is every file in them. A log in which the search finds a secret is kept
# there, for that person to read, and the judge's text says which; it is for them to remove.
#
# Exit codes: 0 every check passed, 2 bad usage or a failed check, 3 the device is not available.
set -uo pipefail
# Nothing this run writes is readable by another account.
umask 077

here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
companion="$here/apps/companion"
platform="${1:-}"
case "$platform" in
    ios | android) ;;
    *) printf 'usage: %s ios|android\n' "$0" >&2; exit 2 ;;
esac
# The leg: the default one, the sessions leg, the files leg, the reconnection leg or the images leg.
leg="${KR_PAIRING_LEG:-}"
case "$leg" in
    "" | sessions | files | reconnect | images) ;;
    *) printf 'KR_PAIRING_LEG names no leg (it is empty, sessions, files, reconnect or images): %s\n' "$leg" >&2; exit 2 ;;
esac
# What KR_PAIRING_FAULT may name: a hook of the reconnection leg, for the platform it names.
fault="${KR_PAIRING_FAULT:-}"
case "$fault" in
    "") ;;
    path-stays-down | networks-stay-up) fault_platform=android ;;
    host-stays-down) fault_platform=ios ;;
    answer-stays-held) fault_platform="$platform" ;;
    *) printf 'KR_PAIRING_FAULT names no hook (path-stays-down, networks-stay-up, answer-stays-held for the emulator; host-stays-down, answer-stays-held for the simulator): %s\n' "$fault" >&2; exit 2 ;;
esac
if [ -n "$fault" ] && { [ "$leg" != reconnect ] || [ "$fault_platform" != "$platform" ]; }; then
    printf 'KR_PAIRING_FAULT=%s is a hook of the %s reconnection leg and this is %s, leg "%s"\n' "$fault" "$fault_platform" "$platform" "$leg" >&2
    exit 2
fi
if [ "$leg" = images ] && [ "$platform" != ios ]; then
    printf 'the images leg runs on the iOS Simulator only\n' >&2
    exit 2
fi

# shellcheck source=scripts/lib/android-avd.sh
. "$here/scripts/lib/android-avd.sh"
# shellcheck source=scripts/lib/xcode.sh
. "$here/scripts/lib/xcode.sh"

# shellcheck source=scripts/lib/artifacts-dir.sh
. "$here/scripts/lib/artifacts-dir.sh"
# shellcheck source=scripts/lib/host-program.sh
. "$here/scripts/lib/host-program.sh"
# shellcheck source=scripts/lib/pairing-judge.sh
. "$here/scripts/lib/pairing-judge.sh"
kr_artifacts_dir
artefacts="$kr_artifacts/pairing-device${leg:+-$leg}-$platform"
kr_artifacts_shots KR_PAIRING_SHOTS pairing-phone
shots="$kr_shots"
cache="${HOME}/Library/Caches/kalareach-tests/pairing-device"
# The output may hold a phone's log with an invitation's secret in it, so its folders are made for this
# account alone (the umask above) before anything is captured, those that were there are brought to it,
# and so is every file in them at the end. The screenshots' folder is the run's own: a shared folder
# (`/tmp` itself) or another account's is refused, and only its pictures and notes are brought to it.
mkdir -p "${artefacts:?}" "${shots:?}" "${cache:?}"
if [ ! -O "$shots" ] || [ -k "$shots" ]; then
    printf 'KR_PAIRING_SHOTS names %s, which is shared or another account'"'"'s: name a folder of its own\n' "$shots" >&2
    exit 2
fi
keep_private() {
    chmod 700 "$artefacts" "$shots" 2>/dev/null
    find "$artefacts" -type d -exec chmod 700 {} + 2>/dev/null
    find "$artefacts" -type f -exec chmod 600 {} + 2>/dev/null
    find "$shots" -maxdepth 1 -type f \( -name '*.png' -o -name '*.txt' \) -exec chmod 600 {} + 2>/dev/null
}
keep_private
app_id=to.kala.reach
log="$artefacts/run.log"
: >"${log:?}"
# The host's files hold an invitation's secret: they live on the internal disk, for this run.
harness="$(mktemp -d "${TMPDIR:-/tmp}/kr-pairing-device.XXXXXX")"
harness_pid=""
feeder_pid=""
presence_pid=""
placer_pid=""
# The PIN the emulator's screen lock is given for the confirmations case, and taken off at the end.
screen_lock_pin=1234
emulator_pid=""
emulator_serial=""
emulator_adb=""
# Whether the device on the serial was shown to be KalaReach's virtual device. Until it is, nothing is
# installed into it, changed in it or stopped through it, and only this script's own emulator process
# is ended, by its pid.
emulator_checked=0
# Set before the reconnection leg switches the emulator's radios, so that the exit trap switches them on again.
radios_touched=0
# What the emulator's radio settings read when the reconnection leg began, which the exit trap puts back.
found_airplane=""
found_wifi=""
found_data=""
# Whether the phone's logs were searched for an invitation's text and secret, whether any held one, and
# the copies of those that did, kept in the output folder for the person to read.
logs_searched=0
log_problem=""
logs_found=0
logs_kept=""
# A line the run puts into the phone's log before the first invitation is scanned, and when the run
# began: a search of the log must find the line, which shows the log reaches back to the first scans.
run_marker="kr-pairing-run-$(uuidgen | tr 'A-F' 'a-f')"
run_started="$(date +%s)"

# What the iOS run makes or changes outside this script's own directories: a simulator of its own,
# whose photo library takes the pictures, and two files of the build that are put back as they were.
simulator_made=""
xcconfig="$companion/src-tauri/gen/apple/Local.xcconfig"
xcconfig_saved=""
xcconfig_made=""
plist="$companion/src-tauri/gen/apple/companion-tauri_iOS/Info.plist"
plist_saved=""

say() { printf '== [pairing-device] %s\n' "$*" | tee -a "$log"; }

# Ends what this script started and removes what it made. The host is asked to finish and ended by
# the pid this script recorded only when it does not; so is the feeder; the emulator, once its device
# was shown to be KalaReach's, is asked to stop through its serial and ended by its pid when it does
# not, after the application and the tunnel it was given are taken away (an emulator not yet shown to
# be is ended by its pid alone); the simulator this script made is shut down and deleted, which takes
# its photo library with it; the two files of the iOS build are put back as they were and their copies
# removed; and the output folders are left for this account alone.
# One of the emulator's radio settings, as it reads now.
radio_setting() { # <setting>
    "$emulator_adb" -s "$emulator_serial" shell settings get global "$1" 2>/dev/null | tr -d '\r' | head -n 1
}

finish() {
    touch "$harness/finish" 2>/dev/null
    for pid in "$feeder_pid" "$presence_pid" "$placer_pid" "$harness_pid"; do
        [ -n "$pid" ] || continue
        local waited=0
        while kill -0 "$pid" 2>/dev/null && [ "$waited" -lt 20 ]; do
            sleep 1
            waited=$((waited + 1))
        done
        kill -0 "$pid" 2>/dev/null && kill "$pid" 2>/dev/null
    done
    if [ -n "$emulator_pid" ] && kill -0 "$emulator_pid" 2>/dev/null; then
        if [ "$emulator_checked" = 1 ]; then
            # The screen lock the confirmations case set, taken off again.
            "$emulator_adb" -s "$emulator_serial" shell locksettings clear --old "$screen_lock_pin" >/dev/null 2>&1
            # The Wi-Fi radio and the airplane mode the reconnection leg switched, put back whatever the result: the
            # emulator's settings outlive the run.
            if [ "$radios_touched" = 1 ]; then
                # Back to what the run found at its start, airplane mode off first: a radio switched on while airplane mode is on
                # is a setting that the image keeps, and it then keeps its Wi-Fi network up in a later run's airplane mode.
                "$emulator_adb" -s "$emulator_serial" shell cmd connectivity airplane-mode disable >/dev/null 2>&1
                if [ "$found_wifi" = 0 ]; then radio_state=disable; else radio_state=enable; fi
                "$emulator_adb" -s "$emulator_serial" shell svc wifi "$radio_state" >/dev/null 2>&1
                if [ "$found_data" = 0 ]; then radio_state=disable; else radio_state=enable; fi
                "$emulator_adb" -s "$emulator_serial" shell svc data "$radio_state" >/dev/null 2>&1
                [ "$found_airplane" = 1 ] && "$emulator_adb" -s "$emulator_serial" shell cmd connectivity airplane-mode enable >/dev/null 2>&1
                # What the settings read after the restore, so that the log shows whether it took.
                say "radios after the restore: airplane mode $(radio_setting airplane_mode_on), Wi-Fi $(radio_setting wifi_on), mobile data $(radio_setting mobile_data)"
            fi
            "$emulator_adb" -s "$emulator_serial" reverse --remove-all >/dev/null 2>&1
            "$emulator_adb" -s "$emulator_serial" uninstall "$app_id" >/dev/null 2>&1
            "$emulator_adb" -s "$emulator_serial" emu kill >/dev/null 2>&1
        else
            kill "$emulator_pid" 2>/dev/null
        fi
        local stopped=0
        while kill -0 "$emulator_pid" 2>/dev/null && [ "$stopped" -lt 30 ]; do
            sleep 1
            stopped=$((stopped + 1))
        done
        kill -0 "$emulator_pid" 2>/dev/null && kill "$emulator_pid" 2>/dev/null
    fi
    if [ -n "$simulator_made" ]; then
        xcrun simctl shutdown "$simulator_made" >/dev/null 2>&1
        xcrun simctl delete "$simulator_made" >/dev/null 2>&1
    fi
    if [ -n "$xcconfig_saved" ]; then
        cp "$xcconfig_saved" "$xcconfig" 2>/dev/null
    elif [ -n "$xcconfig_made" ]; then
        rm -f "${xcconfig:?}"
    fi
    [ -z "$plist_saved" ] || cp "$plist_saved" "$plist" 2>/dev/null
    [ -z "$xcconfig_saved" ] || rm -f "${xcconfig_saved:?}"
    [ -z "$plist_saved" ] || rm -f "${plist_saved:?}"
    # What the host read of the phone's connections while the run lasted (the sessions legs' host writes it), kept
    # with the run so that a failed run can say whether the phone's connection ended and came back.
    if [ -f "$harness/host-connections.log" ]; then
        cp "$harness/host-connections.log" "$artefacts/host-connections.log" 2>/dev/null
    fi
    rm -rf "${harness:?}"
    keep_private
}
trap finish EXIT

# ---- The host --------------------------------------------------------------------------------

build_harness() {
    say "building the host"
    cargo test --manifest-path "$here/Cargo.toml" -p kr-controller --test pairing_device --no-run \
        --message-format=json >"$artefacts/harness-build.json" 2>"$artefacts/harness-build.log" \
        || { say "the host did not build; see $artefacts/harness-build.log"; return 2; }
    harness_exe="$(python3 - "$artefacts/harness-build.json" <<'PY'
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
        and message["target"]["name"] == "pairing_device"
    ):
        found = message["executable"]
print(found)
PY
)"
    [ -n "$harness_exe" ] && [ -x "$harness_exe" ] || { say "the host left no executable"; return 2; }
    harness_exe="$(host_install "$harness_exe" pairing_device)" || { say "the host could not be installed"; return 2; }
}

# Starts the host, which reaches the phone as `peer`, and waits until it is up.
start_harness() { # <peer> [<peer of the other service>]
    # The host's case is one long function: in a debug build its state is polled on the test thread, and
    # that thread's default stack (2 MiB) is less than it takes. Every thread of the host that has no size
    # of its own, the test thread and the runtime's workers, is given a larger stack.
    RUST_MIN_STACK=67108864 \
        KR_HARNESS_DIR="$harness" KR_HARNESS_PEER="$1" KR_HARNESS_SERVICE_PEER="${2:-$1}" KR_HARNESS_SECONDS=2400 \
        KR_PAIRING_LEG="$leg" \
        host_start "$harness_exe" --ignored --exact a_phone_scans_pairs_and_confirms_against_a_real_host --nocapture \
        >"$artefacts/harness.log" 2>&1 &
    harness_pid=$!
    local waited=0
    while [ ! -s "$harness/ready.json" ]; do
        kill -0 "$harness_pid" 2>/dev/null || { say "the host ended before it was ready; see $artefacts/harness.log"; return 2; }
        sleep 1
        waited=$((waited + 1))
        [ "$waited" -lt 180 ] || { say "the host was not ready in time"; return 2; }
    done
    say "the host is up, reached as $1"
}

# ---- What the run must have shown ------------------------------------------------------------

required_checks=(
    "a changed secret locked nothing"
    "the phone shows the host's value"
    "the phone is paired"
    "cancelled: no connection"
    "accepted: one connection"
    "the inbox tells an approval, a failure, finished work and a question apart"
    "the question names the verified program and shows the name it gave itself as unverified"
    "the tabs list the host and its session, and the settings open over a session and close to it"
    "the draft is the same text in both views"
    "the inbox shows the host as out of contact above what it last read from it"
    "the draft was kept across the views and the host being out of contact, and sent once"
    "the hand-over is shown with the role and each kind of action it allows"
    "the second host is paired by the same scan and listed beside the first, which stays in use"
    "the inbox shows a host that refused it, in the host's words, above what the host in use holds"
)
# What only one platform's run shows: the scanner has a camera on the emulator and none on the
# simulator, and the phone's ceremony is Face ID on one and the screen lock on the other.
platform_checks=()
if [ "$platform" = android ]; then
    platform_checks=(
        "the scanner is kept out of screenshots"
        "the scanner closes on Cancel"
        "the scanner fits the largest text size"
        "the attachment picker on a paired phone offers the photo library and Files, and says why it offers no camera"
        "a phone with no screen lock offers no way to confirm, and still lists the request"
        "the host's request is cancelled at the prompt"
        "the host's request is confirmed with the screen lock"
        "a new device is confirmed against its value"
        "the hand-over is confirmed with the screen lock and the session changes hands"
    )
else
    platform_checks=(
        "the host's request is cancelled at the alert"
        "Face ID was asked, and a face that did not match confirmed nothing"
        "the host's request is confirmed with Face ID"
        "a new device is confirmed against its value"
        "a pasted invitation was held through the system's paste question"
        "the hand-over is confirmed with Face ID and the session changes hands"
    )
fi

# Searches one of the phone's logs for every form of an invitation's text and secret that the host
# recorded: the log is read whole, and a match in it fails the run. A log that could not be read, that
# does not show the application's own process at work, or that does not hold the line the run put in it
# before the first scan (so that it may begin after the first secrets were handled) is a failed check and
# never an empty one: a reader that fails prints nothing, and nothing holds no secret. A log in which a
# secret is found is kept whole in the output folder, for the person to read.
search_log() { # <extended pattern only the application's own process's lines match> <command that prints the log...>
    local application="$1"
    shift
    cat "$harness"/secrets-*.txt >"$harness/secrets.all" 2>/dev/null
    [ -s "$harness/secrets.all" ] || { log_problem="the host recorded no invitation text to search for"; return 0; }
    # The control: the same search finds a line that holds one, so a search that finds nothing is
    # one that looked.
    head -n 1 "$harness/secrets.all" >"$harness/log-control.txt"
    if ! grep -q -i -F -f "$harness/secrets.all" "$harness/log-control.txt"; then
        log_problem="the search did not find a line that holds an invitation's text"
        return 0
    fi
    if ! "$@" >"$harness/log-searched.txt" 2>"$harness/log-searched.err"; then
        log_problem="the log could not be read: $(head -c 200 "$harness/log-searched.err" | tr '\n' ' ')"
        return 0
    fi
    if ! grep -q -E "$application" "$harness/log-searched.txt"; then
        log_problem="the log holds no line of the application's own process, so it does not cover the run ($(wc -l <"$harness/log-searched.txt" | tr -d ' ') lines)"
        return 0
    fi
    if ! grep -q -F "$run_marker" "$harness/log-searched.txt"; then
        log_problem="the log does not hold the line the run put in it at its start, so it may begin after the first scans ($(wc -l <"$harness/log-searched.txt" | tr -d ' ') lines)"
        return 0
    fi
    local searched=0
    grep -q -i -F -f "$harness/secrets.all" "$harness/log-searched.txt" || searched=$?
    case "$searched" in
        0)
            logs_found=1
            # Kept whole, for this account alone (the folder is, and so is the file), since the other
            # logs of the run are cut to the end of a buffer or to the application's own tag.
            cp "$harness/log-searched.txt" "$artefacts/log-with-a-secret-$((logs_searched + 1)).txt"
            logs_kept="$logs_kept $artefacts/log-with-a-secret-$((logs_searched + 1)).txt"
            ;;
        1) ;;
        *) log_problem="the search of the log failed"; return 0 ;;
    esac
    logs_searched=$((logs_searched + 1))
}

# Decides the run from the lines the driver reported and the files the host wrote.
judge() { # <driver output>
    local bad=0 check
    for check in "${required_checks[@]}" ${platform_checks[@]+"${platform_checks[@]}"}; do
        if grep -q -F "PAIRING $check" "$1"; then
            say "check=$check ok=1"
        else
            say "check=$check ok=0 detail=the driver did not report it"
            bad=1
        fi
    done
    local result
    result="$(host_file control-result.txt)"
    if [ "$result" = "candidate_locked=0" ]; then
        say "check=the host locked no candidate on a changed secret ok=1"
    else
        say "check=the host locked no candidate on a changed secret ok=0 detail=${result:-no record}"
        bad=1
    fi
    if [ -s "$harness/host-value.txt" ] && [ -s "$harness/paired.txt" ]; then
        say "check=the host showed its value and approved the phone ok=1 detail=value $(host_file host-value.txt) invitation $(host_file direct-length.txt) characters"
    else
        say "check=the host showed its value and approved the phone ok=0 detail=no record"
        bad=1
    fi
    if [ "$logs_searched" -ge 1 ] && [ "$logs_found" = 0 ] && [ -z "$log_problem" ]; then
        say "check=no log holds an invitation's text or secret ok=1 detail=$logs_searched log read whole"
    else
        say "check=no log holds an invitation's text or secret ok=0 detail=searched $logs_searched, found $logs_found${log_problem:+, $log_problem}${logs_kept:+; the log that held one is kept whole, for the person to read, at${logs_kept} (the folder and its files are for the account that ran this alone): remove it when read}"
        bad=1
    fi
    result="$(host_file challenge-open.txt)"
    case "$result" in
        "unanswered=1 refused=OwnerConfirmationRequired") say "check=the host kept the cancelled request and refused the invitation behind it ok=1 detail=$result" ;;
        *) say "check=the host kept the cancelled request and refused the invitation behind it ok=0 detail=${result:-no record}"; bad=1 ;;
    esac
    result="$(host_file confirm-result.txt)"
    case "$result" in
        *"channel=owner_device_presence consumed=false"*"channel=owner_device_presence consumed=true"*)
            say "check=the host took the phone's presence once and spent it on the invitation ok=1" ;;
        *) say "check=the host took the phone's presence once and spent it on the invitation ok=0 detail=${result:-no record}"; bad=1 ;;
    esac
    result="$(host_file device-result.txt)"
    case "$result" in
        "answered channel=owner_device_presence"*) say "check=the host took the phone's presence for the new device ok=1" ;;
        *) say "check=the host took the phone's presence for the new device ok=0 detail=${result:-no record}"; bad=1 ;;
    esac
    result="$(host_file seed-result.txt)"
    case "$result" in
        "session="*"question="*) say "check=the host held an approval, a failed command, finished work and a question ok=1" ;;
        *) say "check=the host held an approval, a failed command, finished work and a question ok=0 detail=${result:-no record}"; bad=1 ;;
    esac
    result="$(host_file sent-result.txt)"
    if [ "$result" = "prompts=1 text=Check the release notes before tagging" ]; then
        say "check=the agent was sent the draft once, after the host came back ok=1"
    else
        say "check=the agent was sent the draft once, after the host came back ok=0 detail=${result:-no record}"
        bad=1
    fi
    result="$(host_file handover-result.txt)"
    case "$result" in
        "answered channel=owner_device_presence"*"receiver_holds=1 giver_holds=0")
            say "check=the host took the phone's presence for the hand-over and the session changed hands ok=1" ;;
        *) say "check=the host took the phone's presence for the hand-over and the session changed hands ok=0 detail=${result:-no record}"; bad=1 ;;
    esac
    if [ -s "$harness/second-value.txt" ] && [ -s "$harness/second-paired.txt" ]; then
        say "check=the second host showed its value and approved the phone ok=1 detail=value $(host_file second-value.txt)"
    else
        say "check=the second host showed its value and approved the phone ok=0 detail=no record"
        bad=1
    fi
    result="$(host_file bound-result.txt)"
    case "$result" in
        "phone connections served at the choice: "[1-9]*"control before read: served items=0control after host.info: refused PermissionDenied: "*"offline-validity policy has lapsed"*"control after session.open: refused PermissionDenied: "*"offline-validity policy has lapsed"*"control after read: refused PermissionDenied: "*"offline-validity policy has lapsed"*)
            say "check=the second host was serving a connection of the phone when its owner chose a bounded offline validity, and then refused three requests of one control guest (host identity, connection opening, inbox read) alike ok=1 detail=$result" ;;
        *)
            say "check=the second host was serving a connection of the phone when its owner chose a bounded offline validity, and then refused three requests of one control guest (host identity, connection opening, inbox read) alike ok=0 detail=${result:-no record}"
            bad=1 ;;
    esac
    result="$(host_file connections.txt)"
    if [ "$result" = "1" ]; then
        say "check=the other service took one connection in all ok=1"
    else
        say "check=the other service took one connection in all ok=0 detail=${result:-no record}"
        bad=1
    fi
    return "$bad"
}

# The checks of the sessions leg: what the phone's driver reported, and what each host recorded. A host's
# record is read beside the driver's line, so a step that the phone shows and the host did not record fails.
host_equals() { # <what the record shows> <file> <expected text>
    local got
    got="$(host_file "$2")"
    if [ "$got" = "$3" ]; then
        say "check=$1 ok=1 detail=$got"
    else
        say "check=$1 ok=0 detail=${got:-no record}, expected $3"
        bad=1
    fi
}
host_matches() { # <what the record shows> <file> <extended regular expression>
    local got
    got="$(host_file "$2")"
    if printf '%s' "$got" | grep -q -E "$3"; then
        say "check=$1 ok=1 detail=$got"
    else
        say "check=$1 ok=0 detail=${got:-no record}, expected $3"
        bad=1
    fi
}

judge_sessions() { # <driver output>
    local bad=0 check
    local first="Summarise the open changes on the first host" second="Summarise the open changes on the second host"
    local third="Summarise the open changes in the first session of the first host"
    local line="hello from the phone on the first host"
    for check in \
        "the phone is paired with two hosts as an owner device of each, and the first stays in use" \
        "the phone lists the first host's two sessions and none of the second host's, as the host lists them" \
        "a message written in the first host's second session reached the agent of that session once and no other agent" \
        "a line typed into the first host's second session's terminal view reached that session's program and no other" \
        "the phone chose the second host and lists its one session in place of the first host's two, as that host lists it" \
        "a message written in the second host's session reached that host's agent once and none of the first host's" \
        "the phone chose the first host again and lists its two sessions, and choosing a host sent no agent anything" \
        "a message written in the first host's first session, once that host was chosen again, reached the agent of that session once and no other agent"; do
        if grep -q -F "PAIRING $check" "$1"; then
            say "check=$check ok=1"
        else
            say "check=$check ok=0 detail=the driver did not report it"
            bad=1
        fi
    done
    if [ -s "$harness/host-value.txt" ] && [ -s "$harness/paired.txt" ] && [ -s "$harness/second-value.txt" ] && [ -s "$harness/second-paired.txt" ]; then
        say "check=each host showed its value and approved the phone as an owner device ok=1 detail=values $(host_file host-value.txt) and $(host_file second-value.txt)"
    else
        say "check=each host showed its value and approved the phone as an owner device ok=0 detail=no record"
        bad=1
    fi
    host_equals "the first host lists sessions 1 and 2 to its owner" listed-1.txt "host=1 sessions=1,2"
    host_equals "the first host's agent in its second session was sent the message, and no other agent was sent anything" received-1-2-first.txt \
        "h1s1=0 h1s2=1 h2s1=0 target=h1s2 text=$first"
    host_matches "the first host's second session's program read the typed line and wrote it back, and no other session's screen shows it" screen-1-2.txt \
        "^h1s1=0 h1s2=[2-9] h2s1=0 text=$line\$"
    host_matches "the second host was serving a connection of the phone once it was chosen" chosen-2.txt "^host=2 h1=[0-9]+ h2=[1-9][0-9]*\$"
    host_equals "the second host lists its one session to its owner" listed-2.txt "host=2 sessions=1"
    host_equals "the second host's agent was sent the message, and the first host's agents were sent nothing more" received-2-1.txt \
        "h1s1=0 h1s2=1 h2s1=1 target=h2s1 text=$second"
    host_matches "the first host was serving a connection of the phone once it was chosen again" chosen-1.txt "^host=1 h1=[1-9][0-9]* h2=[0-9]+\$"
    host_equals "after the first host was chosen again no agent had been sent anything more" received-1-2.txt \
        "h1s1=0 h1s2=1 h2s1=1 target=h1s2 text=$first"
    host_equals "the first host's agent in its first session was sent the message written there after the choice back, and the others nothing more" received-1-1.txt \
        "h1s1=1 h1s2=1 h2s1=1 target=h1s1 text=$third"
    if [ "$logs_searched" -ge 1 ] && [ "$logs_found" = 0 ] && [ -z "$log_problem" ]; then
        say "check=no log holds an invitation's text or secret ok=1 detail=$logs_searched log read whole"
    else
        say "check=no log holds an invitation's text or secret ok=0 detail=searched $logs_searched, found $logs_found${log_problem:+, $log_problem}${logs_kept:+; the log that held one is kept whole, for the person to read, at${logs_kept} (the folder and its files are for the account that ran this alone): remove it when read}"
        bad=1
    fi
    return "$bad"
}

# The checks of the reconnection leg: what the phone's driver reported, and what the host recorded of what its
# agents were sent. The first host's second session was sent one message before the draft was written in its
# first, so each answer of the host names the first session's agent (h1s1) and shows what it was sent.
reconnect_checks=(
    "a draft was kept when the application went to the background and came back, Send was enabled and the host's agent was sent nothing"
    "a draft was kept when the backgrounded process was ended and the application started afresh, and the host's agent was sent nothing"
)
if [ "$platform" = android ]; then
    reconnect_checks+=(
        "the phone changed from its Wi-Fi network to the cellular path, kept the draft with Send enabled, and the host was sent a message through the cellular path"
        "the phone changed back to its Wi-Fi network, kept the draft and Send was still enabled"
        "with the phone's networks gone the phone said the host was out of contact, kept the draft, showed Send disabled and no Applied"
        "the phone's networks came back as a new default network, not the one it lost"
    )
else
    reconnect_checks+=(
        "the phone said the host was out of contact, kept the draft, showed Send disabled and no Applied while the host could not be reached"
    )
fi
reconnect_checks+=(
    "the draft was bound again once the host was reachable, sent once, and Applied came only after the host answered"
)

judge_reconnect() { # <driver output>
    local bad=0 check
    local priming="List the files changed since yesterday"
    local primed="h1s1=0 h1s2=1 h2s1=0 target=h1s2 text=$priming"
    for check in "${reconnect_checks[@]}"; do
        if line="$(grep -F -m 1 "PAIRING $check" "$1")"; then
            # What the driver added after the check's words: how the draft was bound, or what showed the networks gone.
            detail="${line#*"PAIRING $check"}"
            case "$detail" in " detail="*) ;; *) detail="" ;; esac
            say "check=$check ok=1$detail"
        else
            say "check=$check ok=0 detail=the driver did not report it"
            bad=1
        fi
    done
    if [ -s "$harness/host-value.txt" ] && [ -s "$harness/paired.txt" ]; then
        say "check=the host showed its value and approved the phone as an owner device ok=1 detail=value $(host_file host-value.txt)"
    else
        say "check=the host showed its value and approved the phone as an owner device ok=0 detail=no record"
        bad=1
    fi
    host_equals "the host's second session's agent was sent the message written there, and the first session's agent nothing" received-1-2-primed.txt "$primed"
    host_equals "the first session's agent was sent nothing while the application was in the background and after it came back" received-1-2-background.txt "$primed"
    host_equals "the first session's agent was sent nothing after the backgrounded process was ended and the application started afresh" received-1-2-killed.txt "$primed"
    local second="Summarise the open pull requests" after="h1s1=1 h1s2=1 h2s1=0 target=h1s2 text=$priming"
    if [ "$platform" = android ]; then
        host_equals "the second session's agent was sent a second message through the cellular path, and the first session's agent nothing" received-1-2-cellular.txt "h1s1=0 h1s2=2 h2s1=0 target=h1s2 text=$second"
        after="h1s1=1 h1s2=2 h2s1=0 target=h1s2 text=$second"
    fi
    host_equals "the first session's agent was sent the draft once, after the host was reachable again" sent-result.txt "prompts=1 text=Check the release notes before tagging"
    host_equals "at the end the first session's agent had been sent one message, the draft, and no other agent anything more" received-1-2-final.txt "$after"
    if [ "$logs_searched" -ge 1 ] && [ "$logs_found" = 0 ] && [ -z "$log_problem" ]; then
        say "check=no log holds an invitation's text or secret ok=1 detail=$logs_searched log read whole"
    else
        say "check=no log holds an invitation's text or secret ok=0 detail=searched $logs_searched, found $logs_found${log_problem:+, $log_problem}${logs_kept:+; the log that held one is kept whole, for the person to read, at${logs_kept} (the folder and its files are for the account that ran this alone): remove it when read}"
        bad=1
    fi
    return "$bad"
}

# The checks of the images leg: what the phone's driver reported, beside what the host recorded of the files it
# lists and of the link's service.
judge_images() { # <driver output>
    local bad=0 check
    for check in \
        "the phone is paired with the host as an owner device" \
        "the agent's message shows its link, and nothing opened it: the application stays in front and the link's service has taken no connection" \
        "the list of the session's pictures draws the thumbnail it could verify, named by its file and read once" \
        "each thumbnail the page could not verify as a picture is a chip of its file's name and the reason, and is not drawn" \
        "with the pictures listed and the link still untapped, the application is in front and the browser is not, and the link's service has taken no connection" \
        "the link opened the browser once it was tapped, and reached the link's service"; do
        if grep -q -F "PAIRING $check" "$1"; then
            say "check=$check ok=1"
        else
            say "check=$check ok=0 detail=the driver did not report it"
            bad=1
        fi
    done
    if [ -s "$harness/host-value.txt" ] && [ -s "$harness/paired.txt" ]; then
        say "check=the host showed its value and approved the phone as an owner device ok=1 detail=value $(host_file host-value.txt)"
    else
        say "check=the host showed its value and approved the phone as an owner device ok=0 detail=no record"
        bad=1
    fi
    host_matches "the host was given the good file and the four whose thumbnails the phone must not draw, and its agent said the message with the link" pictures-seed.txt \
        '^good=sunrise\.png chips=notpng\.png,wrongsize\.png,toolarge\.png,cut\.png link=https://127\.0\.0\.1:[0-9]+/guide$'
    host_equals "the host lists all five files for the session to its owner, each presented as an image with a thumbnail, so each chip is the phone's decision" pictures-listed.txt \
        "names=cut.png,notpng.png,sunrise.png,toolarge.png,wrongsize.png presented=5 previews=5 next=none"
    host_equals "the link's service had taken no connection before the link was tapped" pictures-link-before.txt "connections=0"
    host_equals "the link's service had taken no connection just before the link was tapped, with the pictures listed" pictures-link-before-tap.txt "connections=0"
    host_matches "the link's service took a connection once the link was tapped" pictures-link.txt '^connections=[1-9][0-9]*$'
    if [ "$logs_searched" -ge 1 ] && [ "$logs_found" = 0 ] && [ -z "$log_problem" ]; then
        say "check=no log holds an invitation's text or secret ok=1 detail=$logs_searched log read whole"
    else
        say "check=no log holds an invitation's text or secret ok=0 detail=searched $logs_searched, found $logs_found${log_problem:+, $log_problem}${logs_kept:+; the log that held one is kept whole, for the person to read, at${logs_kept} (the folder and its files are for the account that ran this alone): remove it when read}"
        bad=1
    fi
    return "$bad"
}

# Judges the run by its leg.
judge_run() { # <driver output>
    case "$leg" in
        sessions) judge_sessions "$1" ;;
        files) judge_files "$1" ;;
        reconnect) judge_reconnect "$1" ;;
        images) judge_images "$1" ;;
        *) judge "$1" ;;
    esac
}

# The files leg's own picture and file, with the record the judge reads them against. They are kept in a folder
# of the harness's own (`pick`), out of reach of the feeders, which read the pictures beside it only.
make_pick_files() {
    python3 -I "$here/scripts/lib/pairing-files.py" "$harness/pick" >>"$log" \
        || { say "the leg's own picture and file could not be made"; return 2; }
}

# ---- The iOS Simulator -----------------------------------------------------------------------

# Puts each picture the host writes into the simulator's photo library, and says so with a file.
feed_ios() { # <udid>
    while [ ! -e "$harness/finish" ]; do
        for picture in "$harness"/*.png; do
            [ -e "$picture" ] || continue
            [ -e "$picture.added" ] && continue
            xcrun simctl addmedia "$1" "$picture" >/dev/null 2>&1 && : >"$picture.added"
        done
        sleep 1
    done
}

# Face ID on the simulator: enrolled once, and a face sent each second from the moment the test says
# the prompt is wanted until it says the prompt is done, since a face sent before the system's prompt
# is up is lost. The face matches unless the test says (`faceid-nomatch`) that it is to be one that
# does not.
enrol_face_id() { # <udid>
    xcrun simctl spawn "$1" notifyutil -s com.apple.BiometricKit.enrollmentChanged 1 >/dev/null 2>&1
    xcrun simctl spawn "$1" notifyutil -p com.apple.BiometricKit.enrollmentChanged >/dev/null 2>&1
}

match_face_id() { # <udid>
    while [ ! -e "$harness/finish" ]; do
        if [ -e "$harness/faceid-wanted" ] && [ ! -e "$harness/faceid-done" ]; then
            if [ -e "$harness/faceid-nomatch" ]; then
                xcrun simctl spawn "$1" notifyutil -p com.apple.BiometricKit_Sim.pearl.nomatch >/dev/null 2>&1
            else
                xcrun simctl spawn "$1" notifyutil -p com.apple.BiometricKit_Sim.pearl.match >/dev/null 2>&1
            fi
        fi
        # Each prompt is its own: the test asks again by removing both files.
        sleep 1
    done
}

# The files leg's own picture and file onto the simulator, once the test says (`go-place`) that the phone is in the
# session: the picture goes into the photo library after the invitation's pictures, so that it is the newest, and
# the file into the Files app's local storage (its group container), where the Files picker lists it under Browse.
# The Files app makes that storage the first time it runs, so it is started first and ended once the file is in.
# `placed` says it was done; `place-failed` says why it could not be.
place_ios() { # <udid>
    local udid="$1" data group="" storage waited=0 each picture file
    picture="$(pick_field picture 2)"
    file="$(pick_field file 2)"
    while [ ! -e "$harness/go-place" ]; do
        [ -e "$harness/finish" ] && return 0
        sleep 1
    done
    # The photo picker lists newest first by the picture's own date, which for a PNG is the file's: a copy made now is newer
    # than the invitation's pictures the host wrote at the pairing, so the leg's picture is the first cell.
    mkdir -p "$harness/pick-now"
    cp "$harness/pick/$picture" "$harness/pick-now/$picture"
    if ! xcrun simctl addmedia "$udid" "$harness/pick-now/$picture" >"$artefacts/place.log" 2>&1; then
        printf 'the picture could not be added to the photo library\n' >"$harness/place-failed"
        return 0
    fi
    xcrun simctl launch "$udid" com.apple.DocumentsApp >>"$artefacts/place.log" 2>&1
    data="$HOME/Library/Developer/CoreSimulator/Devices/$udid/data"
    while [ -z "$group" ] && [ "$waited" -lt 90 ]; do
        for each in "$data"/Containers/Shared/AppGroup/*/; do
            if [ "$(plutil -extract MCMMetadataIdentifier raw -o - "${each}.com.apple.mobile_container_manager.metadata.plist" 2>/dev/null)" = group.com.apple.FileProvider.LocalStorage ]; then
                group="${each%/}"
            fi
        done
        [ -n "$group" ] || { sleep 1; waited=$((waited + 1)); }
    done
    if [ -z "$group" ]; then
        printf 'the Files app made no local storage in 90 seconds\n' >"$harness/place-failed"
        return 0
    fi
    storage="$group/File Provider Storage"
    mkdir -p "$storage"
    if ! cp "$harness/pick/$file" "$storage/$file" >>"$artefacts/place.log" 2>&1; then
        printf 'the file could not be copied into the Files app'"'"'s local storage\n' >"$harness/place-failed"
        return 0
    fi
    ls -la "$storage" >>"$artefacts/place.log" 2>&1
    # The next start of the Files app reads its storage afresh.
    xcrun simctl terminate "$udid" com.apple.DocumentsApp >>"$artefacts/place.log" 2>&1
    : >"$harness/placed"
}

run_ios() {
    local device="${KR_IOS_DEVICE:-iPhone 17 Pro}" udid app="${KR_PAIRING_IOS_APP:-}"
    # The simulator is one of this run's own, of the model and the runtime of the one named, so that
    # nothing of an earlier run is in its photo library and nothing of this one is left in another's.
    local template
    template="$(xcrun simctl list devices available -j | python3 "$here/scripts/simulator-identity.py" template "$device")"
    [ -n "$template" ] || { say "no iOS simulator named $device"; return 3; }

    if [ -z "$app" ]; then
        say "building the application for the simulator"
        # No push: the build names no Firebase configuration. The file is a developer's own when it
        # exists, and is put back as it was; the build also rewrites the end of one tracked file.
        if [ -f "$xcconfig" ]; then
            xcconfig_saved="$(mktemp "${TMPDIR:-/tmp}/kr-xcconfig.XXXXXX")"
            cp "$xcconfig" "$xcconfig_saved"
        else
            xcconfig_made=1
        fi
        plist_saved="$(mktemp "${TMPDIR:-/tmp}/kr-info-plist.XXXXXX")"
        cp "$plist" "$plist_saved"
        printf 'KR_GOOGLE_SERVICE_INFO =\n' >"$xcconfig"
        rm -rf "${companion:?}/src-tauri/gen/apple/build"
        ( cd "$companion" && pnpm ios build --debug --ci --target aarch64-sim ) >"$artefacts/build.log" 2>&1 \
            || { say "the build failed; see $artefacts/build.log"; return 2; }
        cp "$plist_saved" "$plist"
        app="$companion/src-tauri/gen/apple/build/arm64-sim/KalaReach.app"
    fi
    [ -d "$app" ] || { say "there is no application at $app"; return 2; }

    say "building the tests that drive it"
    local derived="$cache/ios-tests"
    kr_shared_packages || { say "the folder that KR_IOS_PACKAGES names cannot be used"; return 2; }
    ( cd "$companion/src-tauri/gen/apple" && kr_with_packages_lock xcodebuild build-for-testing -project companion-tauri.xcodeproj \
        -scheme KalaReachUITests -sdk iphonesimulator -destination 'generic/platform=iOS Simulator' \
        -derivedDataPath "$derived" ${kr_package_options[@]+"${kr_package_options[@]}"} ) >"$artefacts/build-tests.log" 2>&1 \
        || { tail -20 "$artefacts/build-tests.log"; say "the tests did not build"; return 2; }
    local plan
    plan="$(ls "$derived"/Build/Products/*.xctestrun 2>/dev/null | head -1)"
    [ -f "$plan" ] || { say "the test build left no plan"; return 2; }
    build_harness || return 2

    # The simulator shares the Mac's kernel, and the application names the phone after the kernel's host name,
    # which is the Mac's own name: a picture of the Hosts tab would show it. The application loads a small library
    # that answers that one question with a test name.
    local phone_name="Test phone" name_library="$artefacts/simulator-device-name.dylib"
    xcrun --sdk iphonesimulator clang -arch arm64 -target arm64-apple-ios17.0-simulator -dynamiclib \
        "-DKR_DEVICE_NAME=\"$phone_name\"" -o "$name_library" "$here/scripts/lib/simulator-device-name.c" \
        >"$artefacts/build-name-library.log" 2>&1 \
        || { cat "$artefacts/build-name-library.log"; say "the library that names the phone did not build"; return 2; }

    say "making and starting a simulator like $device"
    # shellcheck disable=SC2086
    udid="$(xcrun simctl create "kr-pairing-device-$$" $template)" \
        || { say "the simulator could not be made"; return 3; }
    simulator_made="$udid"
    xcrun simctl boot "$udid" >/dev/null 2>&1
    xcrun simctl bootstatus "$udid" -b >/dev/null 2>&1
    xcrun simctl install "$udid" "$app" || { say "the application did not install"; return 2; }

    enrol_face_id "$udid"
    # A simulator shares this machine's network: the host is where the invitation says.
    start_harness 127.0.0.1 || return 2
    [ "$leg" != files ] || make_pick_files || return 2
    feed_ios "$udid" &
    feeder_pid=$!
    if [ "$leg" = files ]; then
        place_ios "$udid" &
        placer_pid=$!
    fi
    match_face_id "$udid" &
    presence_pid=$!

    say "driving the application"
    local out="$artefacts/xcodebuild.log" status=0 result_bundle="$artefacts/driving-test.xcresult"
    # xcodebuild refuses a result bundle that is already there.
    /bin/rm -rf "${result_bundle:?}"
    # The sessions leg, the files leg, the reconnection leg and the images leg are one case each of the class, and the default leg does not run them.
    local selection=(-only-testing:KalaReachUITests/PairingTests
        -skip-testing:KalaReachUITests/PairingTests/testZSessionsHostChoiceAndCommands
        -skip-testing:KalaReachUITests/PairingTests/testZZFilesAPictureAndAFileFromTheSystemsPickers
        -skip-testing:KalaReachUITests/PairingTests/testZReconnectionAfterSuspensionAndAHostThatComesBack
        -skip-testing:KalaReachUITests/PairingTests/testZImagesList)
    if [ "$leg" = sessions ]; then
        selection=(-only-testing:KalaReachUITests/PairingTests/testZSessionsHostChoiceAndCommands)
    elif [ "$leg" = files ]; then
        selection=(-only-testing:KalaReachUITests/PairingTests/testZZFilesAPictureAndAFileFromTheSystemsPickers)
    elif [ "$leg" = reconnect ]; then
        selection=(-only-testing:KalaReachUITests/PairingTests/testZReconnectionAfterSuspensionAndAHostThatComesBack)
    elif [ "$leg" = images ]; then
        selection=(-only-testing:KalaReachUITests/PairingTests/testZImagesList)
    fi
    TEST_RUNNER_KR_PAIRING_DIR="$harness" TEST_RUNNER_KR_PAIRING_SHOTS="$shots" TEST_RUNNER_KR_PAIRING_MARKER="$run_marker" \
        TEST_RUNNER_KR_PAIRING_LEG="$leg" TEST_RUNNER_KR_PAIRING_PHONE_NAME="$phone_name" \
        TEST_RUNNER_KR_PAIRING_FAULT="${KR_PAIRING_FAULT:-}" \
        TEST_RUNNER_KR_PAIRING_NAME_LIBRARY="$name_library" \
        xcodebuild test-without-building -xctestrun "$plan" \
        -destination "platform=iOS Simulator,id=$udid" "${selection[@]}" \
        -resultBundlePath "$result_bundle" \
        >"$out" 2>&1 || status=$?
    grep -E "Test Case .* (passed|failed)|error:|XCTAssert|PAIRING" "$out" | sed 's/^/    /' | tee -a "$log"
    xcrun simctl terminate "$udid" "$app_id" >/dev/null 2>&1
    # Every level (the default, info and debug lines), from before the run began: its length and a margin
    # of five minutes, never a fixed window. A line of the application's own process reads
    # `KalaReach[<pid>:<thread>]` in this style; the UI test runner, which writes the marker, is
    # `KalaReachUITests-Runner[...]` and does not match, so the log shows the application at work as well as
    # the marker.
    search_log ' KalaReach\[[0-9]+:' xcrun simctl spawn "$udid" log show --info --debug \
        --last "$((($(date +%s) - run_started) / 60 + 5))m" --style compact
    judge_run "$out" || status=2
    # A pass has said all it has to in the log.
    if [ "$status" = 0 ] && [ "${KR_KEEP_XCRESULT:-}" != 1 ]; then
        /bin/rm -rf "${result_bundle:?}"
    fi
    [ "$status" = 0 ] || return 2
}

# ---- The Android emulator --------------------------------------------------------------------

# Gives the emulator's camera the picture each time the host writes one: the wall of its virtual
# scene shows it, and a file says so.
feed_android() { # <adb> <serial>
    while [ ! -e "$harness/finish" ]; do
        for picture in "$harness"/*.png; do
            [ -e "$picture" ] || continue
            [ -e "$picture.added" ] && continue
            "$1" -s "$2" emu virtualscene-image wall "$picture" 2>/dev/null | grep -q '^OK' && : >"$picture.added"
        done
        sleep 1
    done
}

run_android() {
    local sdk="${ANDROID_HOME:-$HOME/Library/Android/sdk}" avd apk="${KR_PAIRING_ANDROID_APK:-}"
    local adb="${KR_ADB:-$sdk/platform-tools/adb}" serial_port=5594 grpc_port="${KR_PAIRING_GRPC_PORT:-8754}"
    local serial="emulator-$serial_port"
    [ -x "$adb" ] || { say "no adb at $adb"; return 3; }
    # Before the builds, so a machine without KalaReach's virtual device does not wait for one.
    if ! avd="$(kr_android_avd "$sdk/emulator/emulator")"; then
        say "$avd"
        return 3
    fi

    if [ -z "$apk" ]; then
        say "building the application for the emulator"
        ( cd "$companion" && pnpm android --debug --target aarch64 ) >"$artefacts/build.log" 2>&1 \
            || { say "the build failed; see $artefacts/build.log"; return 2; }
        apk="$companion/src-tauri/gen/android/app/build/outputs/apk/universal/debug/app-universal-debug.apk"
    fi
    [ -f "$apk" ] || { say "there is no package at $apk"; return 2; }
    # The development build reaches its development server over plain HTTP: the network security
    # configuration the verifier's library brings must not take that away from it.
    python3 "$here/scripts/lib/android-network-config.py" debug "$apk" | tee -a "$log" \
        || { say "the package's network security configuration is not the development build's"; return 2; }
    build_harness || return 2

    # A device already on the serial is someone else's: it is neither used nor stopped.
    if "$adb" devices 2>/dev/null | awk '{print $1}' | grep -qx "$serial"; then
        say "a device is already on $serial, which is left alone"
        return 3
    fi
    # The driver moves the camera through the emulator's controller on this port of the loopback
    # interface. Something that already answers there is another emulator's (or another program's), and
    # the camera the driver moved would be its: nothing is started while the port is taken.
    if (exec 3<>"/dev/tcp/127.0.0.1/$grpc_port") 2>/dev/null; then
        say "the port $grpc_port is already taken, so no emulator is started: the camera would be moved through whatever answers there (KR_PAIRING_GRPC_PORT names another port)"
        return 3
    fi
    say "starting the emulator $avd"
    # The files leg clears the media rows of earlier legs and puts its own picture and file on the device: the
    # emulator runs read-only for it, so that none of that outlives the run.
    local read_only=()
    [ "$leg" != files ] || read_only=(-read-only)
    # The camera is the virtual scene, whose wall shows the host's picture; its pose is moved over the
    # emulator's controller, which listens on the loopback interface only.
    "$sdk/emulator/emulator" -avd "$avd" -port "$serial_port" ${read_only[@]+"${read_only[@]}"} -grpc "$grpc_port" -no-snapshot-save \
        -no-boot-anim -no-window -no-audio -no-metrics -gpu swiftshader_indirect -netdelay none \
        -netspeed full -camera-back virtualscene \
        -virtualscene-poster "wall=$here/fixtures/pairing/qr-direct.png" >"$artefacts/emulator.log" 2>&1 &
    emulator_pid=$!
    emulator_serial=$serial
    emulator_adb=$adb
    local booted=0
    for _ in $(seq 1 180); do
        kill -0 "$emulator_pid" 2>/dev/null || break
        if [ "$("$adb" -s "$serial" shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ]; then booted=1; break; fi
        sleep 2
    done
    # The emulator this script started is the one that answered: its process is still there.
    { [ "$booted" = 1 ] && kill -0 "$emulator_pid" 2>/dev/null; } || { say "the emulator did not come up"; return 3; }
    # And the device on the serial is KalaReach's virtual device: one that took the serial after the
    # check that it was free would have answered the boot wait too. Before anything is installed, set or
    # stopped on it, and before the camera is moved.
    local reported
    reported="$(kr_android_device_name "$adb" "$serial")"
    if [ "$reported" != "$avd" ]; then
        say "the device on $serial reports ${reported:-no name}, not $avd, so it is left alone: nothing is installed into it, changed in it or stopped through it"
        return 3
    fi
    emulator_checked=1
    # The files leg's driver clears the media rows of the device it is given, and does so only on the emulator
    # this script says it started read-only: the serial, in a file of the run's own.
    [ "${#read_only[@]}" -eq 0 ] || printf '%s\n' "$serial" >"$harness/read-only-emulator"
    # The reconnection leg switches the phone's radios; the exit trap switches them on again, even if the driver never runs.
    if [ "$leg" = reconnect ]; then
        found_airplane="$(radio_setting airplane_mode_on)"
        found_wifi="$(radio_setting wifi_on)"
        found_data="$(radio_setting mobile_data)"
        say "radios found at the start: airplane mode $found_airplane, Wi-Fi $found_wifi, mobile data $found_data"
        radios_touched=1
    fi

    # The camera starts at its first view of the wall's picture. The emulator's camera is a frame of
    # 1280 by 960 pixels and a host's direct invitation is a dense code, so the driver moves the
    # camera to another view when a view is not read, as a person moves a phone.
    python3 "$here/scripts/lib/pairing-android.py" aim "$grpc_port" || { say "the camera could not be placed"; return 2; }

    "$adb" -s "$serial" uninstall "$app_id" >/dev/null 2>&1
    "$adb" -s "$serial" install -r "$apk" >/dev/null || { say "the package did not install"; return 2; }
    # The application asks about notifications at its start on this version of Android, which this run
    # is not about: the answer the person would give is given up front. The camera is asked about by the
    # scanner, and answered on its own screen.
    "$adb" -s "$serial" shell pm grant "$app_id" android.permission.POST_NOTIFICATIONS 2>/dev/null

    # The run's line in the phone's log, before the first invitation is made or scanned.
    "$adb" -s "$serial" shell log -p i -t KrPairingRun "$run_marker" || { say "the run's line could not be put in the phone's log"; return 2; }
    # The emulator reaches this machine's loopback interface as 10.0.2.2, which carries the direct
    # invitation's datagrams. The application's connections to the other service of the code case
    # did not arrive at the host through that address (the host saw no connection at all), so that
    # service is reached on the emulator's own loopback interface, which `adb reverse` ties to the
    # host's listener.
    start_harness 10.0.2.2 127.0.0.1 || return 2
    [ "$leg" != files ] || make_pick_files || return 2
    local service_port
    service_port="$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["service_port"])' "$harness/ready.json")"
    "$adb" -s "$serial" reverse "tcp:$service_port" "tcp:$service_port" >/dev/null \
        || { say "the emulator's loopback interface could not be tied to the other service"; return 2; }
    feed_android "$adb" "$serial" &
    feeder_pid=$!

    say "driving the application"
    local out="$artefacts/driver.log" status=0
    local driver_command=drive
    [ "$leg" = sessions ] && driver_command=sessions
    [ "$leg" = files ] && driver_command=files
    [ "$leg" = reconnect ] && driver_command=reconnect
    python3 "$here/scripts/lib/pairing-android.py" "$driver_command" "$adb" "$serial" "$harness" "$shots" "$grpc_port" >"$out" 2>&1 || status=$?
    sed 's/^/    /' "$out" | tee -a "$log"
    # The crash buffer, and the main buffer without the compositor's and the screen reader's polling.
    # The run's marker is in the main buffer, where the application's lines go: that is the ring whose
    # reach back to the start of the run the marker shows.
    search_log 'RustStdoutStderr|to\.kala\.reach' "$adb" -s "$serial" logcat -d -b all
    "$adb" -s "$serial" logcat -d -b crash >"$artefacts/crash.log" 2>&1
    "$adb" -s "$serial" logcat -d 2>/dev/null | grep -v -E 'CompositionEngine|AccessibilityNodeInfoDumper' | tail -2000 >"$artefacts/logcat.log"
    # What the application's native half printed to its standard streams.
    "$adb" -s "$serial" logcat -d -s RustStdoutStderr 2>/dev/null >"$artefacts/application.log"
    judge_run "$out" || status=2
    [ "$status" = 0 ] || return 2
}

case "$platform" in
    ios) run_ios ;;
    android) run_android ;;
esac
