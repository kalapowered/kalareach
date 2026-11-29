#!/usr/bin/env bash
#
# Runs a whole voice call on the iOS Simulator or the Android emulator, with the real application,
# the real platform plugin and a real host.
#
# The machine side is `kr-controller`'s ignored `voice_device` suite: the real daemon on the
# loopback interface and a stand-in for the managed voice service on one loopback port. This script
# builds the debug application and that suite, starts one device, starts the suite, has it issue a
# direct invitation, and hands the application a request (the stand-in's origin, the token its
# control accepts and the invitation). The application pairs with the host, allows voice, starts a
# call through the commands the page uses and reads the call to its end (companion-tauri's `probe`
# harness), writing one line per check beside the request. The script reads those lines back and
# the report the suite wrote of what the stand-in saw, and fails the run on any check that is not
# `ok=1`, any result that never says `done=1`, and any host-side figure that is not what a call
# that ran and ended once leaves.
#
# The first mode, `native-failure`, is the default. The stand-in's answer is built from the offer's
# sections and leads nowhere, so the connection never carries media and fails after about half a
# minute; native code then ends the call. What this proves is the call from the pairing to its end
# through the real daemon and the real native code, not a provider and not audio.
#
# The second mode, `outage`, runs the call against a peer inside the same application (a debug
# build starts one when `kr-probe/peer.json` names a loopback port and a token). The stand-in asks
# the peer for each call's answer, so the call connects and carries audio, and the machine reads
# what the peer received once a second. The checks read the audio each end carried from the
# connection's counters, never from an elapsed time; this script takes the voice service away when
# the application has read its figure of the first audio, and the application then shows the
# control unreachable, exercises the local mute and silence, stops the call without the service
# and finds the closure not confirmed. The peer is a full ICE agent and not the provider's lite
# one, sends nothing to a speaker of this machine (the Android peer mutes its speaker and the iOS
# peer's synthetic device only drains what it is played), and stands in for no provider: what is
# proved is that the call connects to an answer marked as the provider's and carries audio, not that
# the provider's own does.
#
# The third mode, `delegating`, runs the call with the gate on that hands spoken requests to the
# host. In the shipped configuration a delegation the provider announces is answered to the model
# that nothing was done and the host is sent nothing; a debug build's probe turns the acceptance on
# for its own call, and the same call is then run through the legs of the gate. A leg is one call,
# against a host that holds one real session (so that a status can be read), a stand-in service and
# a fresh install. The application plays the person and the provider: it writes the provider's
# events to the call's own `oai-events` channel through the peer, has the stand-in announce each
# delegation on the control socket as the service does, and reads what became of each one from the
# call's own state, so no leg decides by a time it does not control. Each negative leg is read
# beside its control, a request the same call handed over before the break the leg makes:
#
#   production        the shipped configuration: "nothing was done", nothing at the host
#   positive          no break, not the first utterance: the host performs a status
#   first_utterance   the first thing said in the call never acts
#   mute              a mute and an unmute between two parts of a command
#   gap               the debug build's drop hook takes audio out of the recorder
#   dtx               the peer's answer turns discontinuous transmission on
#   malformed         a required event on the data channel that fails its schema
#   late_fragment     a fragment of a request arrives after the request was read
#   broker_disagrees  the service announces a delegation at another offset than the provider's
#
# A leg counts only on a call whose own recorder did not break before the leg's subject: the leg reads
# native code's record of capture before it says anything, and a break it did not make (the gate's
# gap between two recorder buffers fires when a loaded machine stalls the emulator at the call's
# start) ends that attempt, which the script keeps under its own name and plays again on a new call,
# up to `KR_LEG_ATTEMPTS` (three attempts in all), when that break is the only thing that failed in
# it. A leg that breaks by itself on every attempt fails, and a leg that passed only on a replay ends
# with exit 4, partial, naming each attempt's failure: a rerun is not a pass.
#
# On the emulator the wait for the result also watches the application's process. When the system
# ends it (the emulator's Play Store updating the WebView does, for every application that shows
# one) the wait stops at the second look that finds it gone, says so with the system's record of why,
# and the attempt is played again like a break of the recorder when that record names the install of a
# package and no check of the application had failed. A process that ended for another reason fails
# the leg. The simulator's wait does not look at its process: it waits out its limit.
#
# The fourth mode, `lock-screen` (Android only), runs a call against the peer and, while it is up, first
# reads the call's own screen and presses its microphone control (the screen says the microphone is
# on and offers to mute it; muted, it says so and offers to unmute it; unmuted, it says it is on
# again), swipes the call's notification away in the shade and reads that it is posted again, and
# then locks the emulator's screen and reads the lock screen: the notification manager's record of the call's
# notification, the keyguard's state and a still of the screen (under the run's evidence folder). It
# presses the notification's controls there: Mute acts with no unlock, Unmute asks for the unlock and
# leaves the call muted until it is given, and Stop ends the call with no unlock. The emulator's
# notification settings stay as they are. Its lock credential is set for the run and cleared, and its
# lock setting put back, whatever the run finds (`scripts/lib/voice-call-lock-screen.sh`).
#
# The fifth mode, `capture-silenced` (Android only), runs a call against the peer and, while it is up,
# reads the call's own screen (it says the microphone is on), makes the system silence the call's
# recording (the application operation of the recording permission set to `ignore`, which the
# application reads as a silenced recording), reads the screen again (it says the system paused the
# microphone and that nothing spoken can authorise an action), gives the recording back by putting the
# operation back, reads the screen a third time, and ends the call from its notification. The
# application's probe reads what native code holds of capture at every look, and the script judges that
# record against the times of its own action (`scripts/lib/voice-call-capture-silenced.sh`).
# `KR_SILENCE_ACTION=none` leaves the action out: the control, in which the checks for the changed state
# fail by their own names. `KR_SILENCE_ACTION=hold` makes the action and keeps it through the looks at
# the recovery, which fail by their own names. The operation is changed only where its first mode can be
# read and put back, and it is put back once, at the recovery step. The mode runs on an emulator instance
# that it starts itself in the emulator's read-only mode, behind an adb server of its own that it starts,
# holds and ends with the instance (`scripts/lib/leg-adb.py`, `scripts/lib/leg-server.py`): what the run
# changes inside the virtual device lives in the instance's disks and goes when the instance ends. What
# this shows is what a recording the system silenced does to the application and to its screen; another
# application's capture, Siri, a call, a headset or a phone's privacy switch need a phone.
#
# `delegating` with no leg runs them all, one after another, with one build and one device. The
# simulator has no recorder, so a run with the peer's file naming a synthetic recorder gives the call
# a recording device of its own that makes a tone, opens no microphone of this machine and is the
# one the drop hook acts on; the emulator records silence at the pace of real audio. Neither proves
# anything of what a phone's system does to a recording (the Android rule that a silenced recording
# is a break, a route change, a call or Siri): that needs a phone, and this run claims no production
# stop point.
#
# The native-failure mode takes `guarded` as its third argument. The host's voice service is then the
# one the live case puts in front of a real account: the host reads the stand-in's rate through a
# guard that stops any start whose seconds, rate version, price, hold or reasoning budget are not the
# run's, and the phone asks for the 60 seconds the run allows. The stand-in keeps a ledger, and once
# the phone has ended the call the host judges the hold, the rate version and the settled balance of
# that call with the live case's own assertions, as a check of the report, which must hold the
# guard's verdict: a guarded run whose report holds none fails.
#
# The emulator's audio: the outage and delegating modes start it with `-audio none` unless
# `KR_EMULATOR_AUDIO_ARGS` says otherwise (it may be set to an empty string); a run may also pass
# `QEMU_AUDIO_OUT_DRV`, `QEMU_WAV_PATH` and `QEMU_AUDIO_IN_DRV` through the environment. The input
# driver should be `none` wherever it works, so that no microphone of this machine is opened.
#
# The Android application is the debug build, which is not minified. `KR_MINIFY_DEBUG=1` runs the
# minifier on it, with the release build's rules, and keeps the debug build's test hooks: the call
# then starts in an application whose unreached classes the minifier has removed and renamed, as it
# does the store's (in R8's debug mode, which does not optimise across the classes that are left).
# A native library that finds a class by name aborts the first call there when the rules do not
# keep the class. The variable is 1 or not set (the debug build is then not minified); any other
# value stops the run.
#
# A simulator or an emulator only inside the Mac's device lease, and the builds inside a build
# slot:
#
#   bash lead-scripts/with-slot.sh <label> bash lead-scripts/with-device.sh <label> \
#     scripts/e2e-voice-call-device.sh ios
#
# Usage:
#   scripts/e2e-voice-call-device.sh ios [native-failure|outage]
#   scripts/e2e-voice-call-device.sh ios|android native-failure guarded
#   scripts/e2e-voice-call-device.sh android [native-failure|outage|lock-screen|capture-silenced]
#   scripts/e2e-voice-call-device.sh ios|android delegating [<leg>]
#
# Exit codes: 0 every check passed, 2 bad usage or a failed check, 3 the device is not available,
# 4 every check that measured passed and some check could not measure (a direction of audio that
# nothing counted, a lock screen the peer heard no call to have published), or a leg passed only on a
# replay; the run says which, and is partial evidence. A run of several legs exits with the worst of
# theirs, so exit 0 of `delegating` says that every leg passed on its first attempt.
set -uo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
companion="$here/apps/companion"
platform="${1:-}"
mode="${2:-native-failure}"
usage() {
    printf 'usage: %s ios|android [native-failure|outage]\n       %s ios|android native-failure guarded\n       %s android lock-screen|capture-silenced\n       %s ios|android delegating [production|positive|first_utterance|mute|gap|dtx|malformed|late_fragment|broker_disagrees]\n' "$0" "$0" "$0" "$0" >&2
    exit 2
}
case "$platform" in
    ios | android) ;;
    *) usage ;;
esac
case "$mode" in
    native-failure | outage | delegating) ;;
    lock-screen | capture-silenced) [ "$platform" = android ] || usage ;;
    *) usage ;;
esac
# The capture-silenced mode runs behind an adb server of its own, through the one client that names that
# server and the one connection it holds to the emulator (`scripts/lib/leg-adb.py` and
# `scripts/lib/leg-server.py`); every other mode runs as it always has.
kr_guarded=0
[ "$mode" != capture-silenced ] || kr_guarded=1
guard_call=""
all_legs=(production positive first_utterance mute gap dtx malformed late_fragment broker_disagrees)
legs=("")
if [ "$mode" = delegating ]; then
    wanted="${3:-all}"
    if [ "$wanted" = all ]; then
        legs=("${all_legs[@]}")
    else
        known=0
        for each in "${all_legs[@]}"; do
            [ "$each" != "$wanted" ] || known=1
        done
        [ "$known" = 1 ] || usage
        legs=("$wanted")
    fi
elif [ "${3:-}" = guarded ] && [ "$mode" = native-failure ]; then
    guard_call=1
elif [ -n "${3:-}" ]; then
    usage
fi

# shellcheck source=scripts/lib/android-avd.sh
. "$here/scripts/lib/android-avd.sh"

# shellcheck source=scripts/lib/artifacts-dir.sh
. "$here/scripts/lib/artifacts-dir.sh"
# shellcheck source=scripts/lib/host-program.sh
. "$here/scripts/lib/host-program.sh"
kr_artifacts_dir
artefacts_base="$kr_artifacts/voice-call-device-$platform-$mode${guard_call:+-guarded}${KR_RUN_TAG:+-$KR_RUN_TAG}"
app_id=to.kala.reach
# What belongs to one run (one call): set by `begin_run`, ended by `end_run`.
leg=""
artefacts=""
run=""
result_name=""
log=""
harness=""
harness_pid=""
peer_port=""
peer_token=""
# The loopback port of the stand-in the run forwarded into the emulator, set once it has, so that
# only that forward is removed.
service_forward=""
# The emulator this script started, by its pid and its serial, and the adb that reaches it.
emulator_pid=""
emulator_serial=""
emulator_adb=""
# Whether the device on the serial was shown to be KalaReach's virtual device. Until it is, nothing is
# installed into it, changed in it or stopped through it, and only this script's own emulator process
# is ended, by its pid.
emulator_checked=0
# The capture-silenced mode's own adb server (`android_own_start`): the folder the client and the holder
# share, the holder's pid and whether it was started (the end waits for it only then), the emulator's start
# time and console port as the start logged them, and how long the end waits for the emulator.
leg_dir=""
hold_pid=""
hold_started=0
emulator_start=""
emulator_port=""
kr_end_wait=30
# Set once this run has made its adb forward of the peer's port, so that only that forward is removed.
peer_forward=""
# The simulator application's directory for the run's request, set when the run has made it, so that its
# request and peer files are removed however the run ends.
app_data_directory=""

say() { printf '== [voice-call-device] %s\n' "$*" | tee -a "${log:-/dev/null}"; }

# One adb command on the emulator. In the capture-silenced mode it is held to <seconds> (a call to a
# transport that has gone would otherwise wait for ever); in every other mode it runs as it always has.
adbd() { # <seconds> <adb words after the serial...>
    local seconds="$1"
    shift
    if [ "$kr_guarded" = 1 ]; then
        kr_android_bounded "$seconds" "$emulator_adb" -s "$emulator_serial" "$@"
    else
        "$emulator_adb" -s "$emulator_serial" "$@"
    fi
}

# shellcheck source=scripts/lib/voice-call-judge.sh
. "$here/scripts/lib/voice-call-judge.sh"
# shellcheck source=scripts/lib/voice-call-lock-screen.sh
. "$here/scripts/lib/voice-call-lock-screen.sh"
# shellcheck source=scripts/lib/voice-call-capture-silenced.sh
. "$here/scripts/lib/voice-call-capture-silenced.sh"

# Whether the run's call is answered by the application's own peer, so that it connects and carries
# audio and stays up until something ends it.
with_peer() { [ "$mode" = outage ] || [ "$mode" = delegating ] || [ "$mode" = lock-screen ] || [ "$mode" = capture-silenced ]; }

# Starts one run: a name, a directory for its evidence, a directory on the internal disk for the
# harness's files (they hold an invitation's secret), and a loopback port and a token for the
# application's peer. The port is free on this machine when it is chosen; on the emulator the same
# number is the peer's port inside the guest, reached through an adb forward.
begin_run() { # <leg>
    leg="$1"
    run="$(uuidgen)"
    result_name="result-$run.txt"
    artefacts="$artefacts_base${leg:+-$leg}"
    mkdir -p "${artefacts:?}"
    log="$artefacts/run.log"
    : >"${log:?}"
    harness="$(mktemp -d "${TMPDIR:-/tmp}/kr-voice-device.XXXXXX")"
    harness_pid=""
    peer_port="$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()')"
    peer_token="$(uuidgen)"
    peer_forward=""
    service_forward=""
    app_data_directory=""
    set_required_checks
}

# Ends what this run started and removes what it made. The harness is asked to finish; its process is
# ended only when it does not, and only by the pid this script recorded. A forward made into the
# emulator is removed through the serial the script took after it found it free.
end_run() {
    [ -n "$harness" ] || return 0
    touch "$harness/finish" 2>/dev/null
    # In the capture-silenced mode the run sends nothing through adb here: the instance and its disks go
    # when the instance ends.
    if [ "$kr_guarded" != 1 ]; then
        # A leg that stopped between its steps leaves the virtual device's lock as the leg made it.
        [ "$emulator_checked" != 1 ] || lock_screen_restore
    fi
    # A later launch of the installed application must not find this run's request or start its peer.
    [ -z "$app_data_directory" ] || rm -f "${app_data_directory:?}/request.json" "${app_data_directory:?}/peer.json"
    if [ -n "$harness_pid" ]; then
        local waited=0
        while kill -0 "$harness_pid" 2>/dev/null && [ "$waited" -lt 30 ]; do
            sleep 1
            waited=$((waited + 1))
        done
        kill -0 "$harness_pid" 2>/dev/null && kill "$harness_pid" 2>/dev/null
    fi
    if [ "$kr_guarded" != 1 ] && [ "$emulator_checked" = 1 ] && [ -n "$emulator_adb" ]; then
        [ -z "$peer_forward" ] || "$emulator_adb" -s "$emulator_serial" forward --remove "tcp:$peer_port" >/dev/null 2>&1
        [ -z "$service_forward" ] || "$emulator_adb" -s "$emulator_serial" reverse --remove "tcp:$service_forward" >/dev/null 2>&1
    fi
    rm -rf "${harness:?}"
    harness=""
    harness_pid=""
}

# Whether the emulator pid is still the process this run started: its start is the one logged and its
# words hold its console port and the read-only switch. Nothing is signalled on any other showing.
own_emulator_confirmed() {
    local line words
    [ -n "$emulator_start" ] || return 1
    line="$(LC_ALL=C ps -ww -o lstart=,command= -p "$emulator_pid" 2>/dev/null)"
    case "$line" in "$emulator_start"*) ;; *) return 1 ;; esac
    words=" ${line#"$emulator_start"} "
    case "$words" in *" -port $emulator_port "*) ;; *) return 1 ;; esac
    case "$words" in *" -read-only "*) ;; *) return 1 ;; esac
}

# The end of the capture-silenced mode's instance and server. The emulator gets one TERM once it is
# confirmed to be the process the run started, and a second only after the same confirmation, each
# followed by a wait of `kr_end_wait` seconds; it is never ended by its serial, a name or adb. Then
# the holder's input is closed, which has the holder end the adb server, and the end waits for the
# holder's word. Returns 2 when an end was not confirmed.
end_own_instance() {
    local rc=0 tries=0 waited
    if [ -n "$emulator_pid" ] && kill -0 "$emulator_pid" 2>/dev/null; then
        while kill -0 "$emulator_pid" 2>/dev/null && [ "$tries" -lt 2 ] && own_emulator_confirmed; do
            kill "$emulator_pid" 2>/dev/null
            tries=$((tries + 1))
            waited=0
            while kill -0 "$emulator_pid" 2>/dev/null && [ "$waited" -lt "$kr_end_wait" ]; do
                sleep 1
                waited=$((waited + 1))
            done
        done
        if kill -0 "$emulator_pid" 2>/dev/null; then
            say "the emulator pid $emulator_pid start $emulator_start was not confirmed ended"
            rc=2
        fi
    fi
    if [ "$hold_started" = 1 ]; then
        exec 8>&-
        waited=0
        while [ ! -e "$leg_dir/server-gone" ] && [ ! -e "$leg_dir/server-unconfirmed" ] && [ "$waited" -lt 15 ]; do
            sleep 1
            waited=$((waited + 1))
        done
        if [ -e "$leg_dir/server-unconfirmed" ]; then
            say "the run's adb server was not confirmed ended"
            rc=2
        elif [ ! -e "$leg_dir/server-gone" ]; then
            say "the run's adb server did not report its end within 15 seconds"
            rc=2
        fi
    fi
    return "$rc"
}

# The capture-silenced mode's client refuses a call that is not one of the leg's forms and writes the
# refusal in the leg's folder. A refused call is a call the leg did not make, so a run whose client
# refused any call fails. Returns 2 then.
leg_refusals() {
    [ -n "$leg_dir" ] && [ -s "$leg_dir/refused.log" ] || return 0
    say "the run's adb client refused a call: $(head -n 1 "$leg_dir/refused.log"); see $leg_dir/refused.log"
    return 2
}

# Ends the run, then the emulator: once its device was shown to be KalaReach's, it is asked to stop
# through its serial, and is ended by its pid when it does not stop (an emulator not yet shown to be
# is ended by its pid alone).
finish() {
    local status=$?
    if [ "$kr_guarded" = 1 ]; then
        trap '' TERM INT HUP
        end_run
        end_own_instance || status=2
        leg_refusals || status=2
        exit "$status"
    fi
    end_run
    if [ -n "$emulator_pid" ] && kill -0 "$emulator_pid" 2>/dev/null; then
        if [ "$emulator_checked" = 1 ]; then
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
    exit "$status"
}
trap finish EXIT

# Builds the machine side once, and says where its executable is.
build_harness() {
    local out="$artefacts_base"
    mkdir -p "${out:?}"
    say "building the host and the voice service stand-in"
    cargo test --manifest-path "$here/Cargo.toml" -p kr-controller --test voice_device --no-run \
        --message-format=json >"$out/harness-build.json" 2>"$out/harness-build.log" \
        || { say "the harness did not build; see $out/harness-build.log"; return 2; }
    harness_exe="$(python3 - "$out/harness-build.json" <<'PY'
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
        and message["target"]["name"] == "voice_device"
    ):
        found = message["executable"]
print(found)
PY
)"
    [ -n "$harness_exe" ] && [ -x "$harness_exe" ] || { say "the harness left no executable"; return 2; }
    harness_exe="$(host_install "$harness_exe" voice_device)" || { say "the harness could not be installed"; return 2; }
}

# Starts the host and the stand-in for a phone that reaches this machine as `peer`, and waits
# until they are up. Sets `origin`, `port` and `token`. A run with a peer (the outage and the
# delegating modes) has the stand-in ask the peer for each call's answer; a delegating run also has
# the host hold one real session, and names its leg, which the answer may depend on.
start_harness() { # <peer>
    local audio_port="" audio_token="" sessions="" harness_leg=""
    if with_peer; then
        audio_port="$peer_port"
        audio_token="$peer_token"
    fi
    if [ "$mode" = delegating ]; then
        sessions=1
        harness_leg="$leg"
    fi
    KR_HARNESS_DIR="$harness" KR_HARNESS_PEER="$1" KR_HARNESS_SECONDS=900 \
        KR_HARNESS_AUDIO_PORT="$audio_port" KR_HARNESS_AUDIO_TOKEN="$audio_token" \
        KR_HARNESS_SESSIONS="$sessions" KR_HARNESS_LEG="$harness_leg" KR_HARNESS_GUARD="$guard_call" \
        KR_HARNESS_PLATFORM="$platform" KR_TEST_ARTIFACTS_DIR="$artefacts" \
        host_start "$harness_exe" --ignored --exact a_phone_is_paired_and_runs_a_call_against_a_real_host --nocapture \
        >"$artefacts/harness.log" 2>&1 8>&- &
    harness_pid=$!
    local waited=0
    while [ ! -s "$harness/ready.json" ]; do
        kill -0 "$harness_pid" 2>/dev/null || { say "the harness ended before it was ready; see $artefacts/harness.log"; return 2; }
        sleep 1
        waited=$((waited + 1))
        [ "$waited" -lt 180 ] || { say "the harness was not ready in time"; return 2; }
    done
    origin="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["origin"])' "$harness/ready.json")"
    token="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["token"])' "$harness/ready.json")"
    port="${origin##*:}"
    say "the host and the voice service are up, the service at $origin"
}

# Has the harness issue the invitation, and writes the request the application reads into
# `request_file`.
write_request() { # <request file>
    touch "$harness/go"
    local waited=0
    while [ ! -s "$harness/invitation.txt" ]; do
        kill -0 "$harness_pid" 2>/dev/null || { say "the harness ended before it issued the invitation; see $artefacts/harness.log"; return 2; }
        sleep 1
        waited=$((waited + 1))
        [ "$waited" -lt 60 ] || { say "no invitation was issued in time"; return 2; }
    done
    ( umask 077; python3 - "$run" "$origin" "$token" "$harness/invitation.txt" "$mode" "$leg" "$harness/ready.json" >"$1" <<'PY'
import json
import sys

run, origin, token, invitation, mode, leg, ready = sys.argv[1:8]
harness = {
    "origin": origin,
    "token": token,
    "invitation": open(invitation, encoding="utf-8").read().strip(),
    "mode": mode.replace("-", "_"),
}
if mode == "delegating":
    harness["leg"] = leg
    harness["session_ids"] = json.load(open(ready, encoding="utf-8")).get("session_ids", [])
seconds = json.load(open(ready, encoding="utf-8")).get("call_seconds")
if seconds is not None:
    harness["call_seconds"] = seconds
print(json.dumps({"run": run, "harness": harness}))
PY
    )
}

# The checks a whole call must have made and passed, by the names the application gives them. A
# result with fewer is a run that stopped short, whatever it says at its end. A name that ends in
# "?" may be reported as not measured; the run is then partial evidence.
set_required_checks() {
    case "$mode" in
        outage)
            required_checks=(
                "paired"
                "connected to the host"
                "voice is allowed"
                "a call is prepared"
                "the host started the call"
                "the call runs with its control attached"
                "native code holds the call"
                "audio reaches the call from the peer?"
                "audio leaves the call for the peer?"
                "the call takes audio to the speaker side?"
                "the first audio played out?"
                "the control reads unreachable when the service is gone"
                "the microphone mutes with the service gone"
                "the speaker is silenced with the service gone"
                "the media stays connected with the service gone?"
                "a stop with the service gone returns"
                "the media stopped on this device"
                "the host revoked the grant"
                "the closure of the call at the service is not confirmed"
                "nothing held after the end"
            )
            ;;
        lock-screen)
            required_checks=(
                "paired"
                "connected to the host"
                "voice is allowed"
                "a call is prepared"
                "the host started the call"
                "the call runs with its control attached"
                "native code holds the call"
                "the call waits for the lock screen"
                "the call's own screen says the microphone is on and offers to mute it"
                "the call's own screen says the microphone is muted and offers to unmute it"
                "the call's own screen unmutes the microphone"
                "a notification dismissed in the shade while the call runs is posted again"
                "the screen is locked"
                "the call's notification is on the lock screen with Mute and Stop"
                "the call's notification makes no sound and no vibration"
                "Mute from the lock screen mutes the call with no unlock"
                "Unmute from the lock screen asks for the unlock and leaves the call muted"
                "Unmute goes through once the screen is unlocked"
                "the microphone stayed muted until the unlock"
                "Stop from the lock screen ends the call with no unlock"
                "the emulator's lock is put back as the leg found it"
                "the call ends from its notification on the lock screen"
                "the microphone followed the taps on the lock screen"
                "the media stopped on this device"
                "the host revoked the grant"
                "the voice service was told the call is over"
                "nothing held after the end"
            )
            ;;
        capture-silenced)
            required_checks=(
                "paired"
                "connected to the host"
                "voice is allowed"
                "a call is prepared"
                "the host started the call"
                "the call runs with its control attached"
                "native code holds the call"
                "the call waits for the capture change"
                "the call's own screen says the microphone is on before the system acts"
                "the system reports the call's recording carried before the action"
                "the system action is applied"
                "the call's own screen says the system paused the microphone and that nothing spoken can authorise an action"
                "the system reports the call's recording silenced after the action"
                "the application operation is put back as the leg found it"
                "the call's own screen says the microphone is on again once the system gives the recording back"
                "the system reports the call's recording carried again after the action is undone"
                "Stop in the shade ends the call after the capture change"
                "the call ends from its notification after the capture change"
                "native code held the capture the system silenced"
                "native code's record of capture changed only after the system's action and came back after it was undone"
                "the media stopped on this device"
                "the host revoked the grant"
                "the voice service was told the call is over"
                "nothing held after the end"
            )
            ;;
        delegating)
            required_checks=(
                "the host named a session to read"
                "paired"
                "connected to the host"
                "voice is allowed"
                "a call is prepared"
                "the host started the call"
                "the call runs with its control attached"
                "native code holds the call"
                "native code's capture is on"
                "the provider's events channel is open"
                "the call carries audio before the leg begins"
                "the recorder delivered without a break before the leg began"
            )
            case "$leg" in
                production)
                    required_checks+=(
                        "a delegation the service announces is answered that nothing was done"
                        "what the data channel says changes nothing the call shows"
                    )
                    ;;
                positive)
                    required_checks+=(
                        "the first utterance is refused"
                        "a status said after it is performed"
                    )
                    ;;
                first_utterance)
                    required_checks+=(
                        "the first utterance is refused"
                        "the same command said after it is performed"
                    )
                    ;;
                mute)
                    required_checks+=(
                        "the first utterance is refused"
                        "a status said before the break is performed"
                        "the person mutes between two parts of a command"
                        "the microphone is back to capturing after the unmute"
                        "a mute between two parts of a command refuses it"
                        "the call stays refused after the microphone is back"
                    )
                    ;;
                gap)
                    required_checks+=(
                        "the first utterance is refused"
                        "a status said before the break is performed"
                        "the drop hook took audio out of the recorder"
                        "a gap in the recorder refuses the command"
                    )
                    ;;
                dtx)
                    required_checks+=("a command in a call whose answer turns DTX on is refused")
                    ;;
                malformed)
                    required_checks+=(
                        "the first utterance is refused"
                        "a status said before the break is performed"
                        "a required event that fails its schema refuses the next command"
                    )
                    ;;
                late_fragment)
                    required_checks+=(
                        "the first utterance is refused"
                        "a status said before the late fragment is performed"
                        "a fragment after the read taints the call and the earlier outcome stands"
                        "the next command is refused"
                    )
                    ;;
                broker_disagrees)
                    required_checks+=(
                        "the first utterance is refused"
                        "a status said before the break is performed"
                        "a delegation the voice service does not announce as the provider did is refused"
                        "the refusal leaves the call as it was"
                    )
                    ;;
            esac
            required_checks+=(
                "what the call showed of each delegation"
                "native code held the call to the leg's end"
                "the person ends the call"
                "the media stopped on this device"
                "the host revoked the grant"
                "the voice service was told the call is over"
                "the end names no request that may have been carried out"
                "nothing held after the end"
            )
            ;;
        *)
            required_checks=(
                "paired"
                "connected to the host"
                "voice is allowed"
                "a call is prepared"
                "the host started the call"
                "the call runs with its control attached"
                "native code holds the call"
                "native code ends a call whose connection fails"
                "the media stopped on this device"
                "the host revoked the grant"
                "the voice service was told the call is over"
                "nothing held after the end"
            )
            ;;
    esac
}

# Takes the voice service away once the application has read its figure of the first audio: the
# outage mode's cue, read from the lines the application has written so far.
take_the_service_away_when_cued() { # <the result text so far>
    [ "$mode" = outage ] || return 0
    [ ! -e "$harness/down" ] || return 0
    case "$1" in
        *"check=the first audio played out ok="*) touch "$harness/down"; say "the voice service is taken away" ;;
    esac
}

# Runs the lock-screen leg once the application says its call is up and waits for it.
lock_the_screen_when_cued() { # <the result text so far>
    [ "$mode" = lock-screen ] || return 0
    [ ! -e "$harness/lock-screen-run" ] || return 0
    case "$1" in
        *"check=the call waits for the lock screen ok=1"*)
            touch "$harness/lock-screen-run"
            say "the call is up: the leg locks the screen"
            lock_screen_leg
            ;;
    esac
}

# Runs the capture-silenced leg once the application says its call is up and waits for it.
silence_the_recording_when_cued() { # <the result text so far>
    [ "$mode" = capture-silenced ] || return 0
    [ ! -e "$harness/capture-silenced-run" ] || return 0
    case "$1" in
        *"check=the call waits for the capture change ok=1"*)
            touch "$harness/capture-silenced-run"
            say "the call is up: the leg reads the screen and makes the system silence the recording"
            capture_silenced_leg
            ;;
    esac
}

# Reads the lines the application wrote, and decides the run.
judge() { # <result file>
    judge_voice_call_result "$1" "$run" "${required_checks[@]}"
}

# Reads what the stand-in and the host saw, and decides whether it is what the run leaves.
judge_host() {
    # The judge's own exit status is kept beside the report, so that a run which never got a verdict
    # from it (no report, or a judge that stopped) is never taken for one that failed only on the
    # recorder's break.
    rm -f "${artefacts:?}/host-judge.rc"
    # The application's lines go to the machine side first, which reads the figure of the first
    # audio from them when it finishes.
    [ ! -s "$artefacts/$result_name" ] || cp "$artefacts/$result_name" "$harness/figures.txt"
    touch "$harness/finish"
    local waited=0
    while [ ! -s "$harness/report.json" ] && [ "$waited" -lt 60 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    [ -s "$harness/report.json" ] || { say "the host wrote no report; see $artefacts/harness.log"; return 2; }
    cp "$harness/report.json" "$artefacts/host-report.json"
    # A direction the application could not measure is no evidence against the peer's side of it.
    local flags=()
    if grep -q '^check=audio leaves the call for the peer ok=2 ' "$artefacts/$result_name" 2>/dev/null; then
        flags=(--send-unmeasured)
    fi
    # A guarded run is judged on the guard's verdict: a report that holds none is a run the guard did
    # not stand in front of.
    [ -z "$guard_call" ] || flags+=(--guarded)
    python3 "$here/scripts/lib/voice-call-host-judge.py" "$artefacts/host-report.json" "$mode" "$platform" \
        ${leg:+"$leg"} ${flags[@]+"${flags[@]}"} | tee -a "$log"
    local rc=${PIPESTATUS[0]}
    printf '%s\n' "$rc" >"$artefacts/host-judge.rc"
    case "$rc" in
        0) say "every host check passed" ;;
        4) say "every host check that measured passed, and some could not measure" ;;
        *) say "a host check did not pass"; return 2 ;;
    esac
    return "$rc"
}

# Decides the run from the two verdicts: a failure in either fails it, and a part that could not
# measure in either leaves it partial.
conclude() { # <application status> <host status>
    if [ "$1" = 2 ] || [ "$2" = 2 ]; then
        say "the run failed"
        return 2
    fi
    if [ "$1" = 4 ] || [ "$2" = 4 ]; then
        say "the run is partial: every check that measured passed, and some could not measure"
        return 4
    fi
    say "the run passed"
    return 0
}

# Decides every run of a script from the verdict of each: the worst of them, where a failure is
# worse than a run that could not measure.
worst=0
note_verdict() { # <leg> <status> [<attempts>]
    say "== leg ${1:-the call} exit $2${3:+ after $3 attempts}"
    case "$2" in
        0) ;;
        4) [ "$worst" != 0 ] || worst=4 ;;
        *) worst=2 ;;
    esac
}

# Plays one run of a leg, and plays it again on a new call, up to `KR_LEG_ATTEMPTS` (three attempts in
# all), when the only thing that failed in it is the call's own recorder having broken by itself (see
# `leg_is_replayable`): a break the leg did not make, which a phone's recorder can make when the device
# is busy with its own start (the emulator on a loaded machine does). The attempt counts for nothing,
# is kept under its own name with the failed checks it lists, and the leg's verdict is its last
# attempt's. An attempt whose application the system ended for the install of a package is played
# again the same way (`system_ended_the_application`). An attempt in which anything else failed (the
# revocation of the grant, the end of the call, a wrong or doubled reply to a delegation, a host that
# gave no verdict, a result that never says done for any other reason) fails the leg at once, so that
# a later clean attempt never hides it. A leg whose recorder
# breaks by itself on every attempt fails, and says so. A rerun is not a pass: a leg that passed only
# on a later attempt ends with exit 4, "partial", naming the leg and what failed in each attempt, so
# that exit 0 of the script says every leg passed on its first attempt.
play_leg() { # <leg> <runner> <runner arguments...>
    local each=$1 runner=$2 rc attempt=1 attempts="${KR_LEG_ATTEMPTS:-3}" kept history="" reason
    shift 2
    while :; do
        begin_run "$each"
        rc=0
        "$runner" "$@" || rc=$?
        end_run
        [ "$rc" != 0 ] || break
        leg_is_replayable "$artefacts/$result_name" "$log" "$artefacts/host-judge.rc" || break
        if grep -q '^done=1$' "$artefacts/$result_name" 2>/dev/null; then
            reason="the recorder broke by itself"
        else
            reason="the system ended the application's process"
        fi
        history="$history attempt $attempt: $(grep -h ' ok=0 detail=' "$artefacts/$result_name" | cut -c1-200 | tr '\n' ' ')$(grep -h "the application's process ended" "$log" | cut -c1-200)"
        say "== leg ${each:-the call} attempt $attempt of $attempts: $reason"
        if [ "$attempt" -ge "$attempts" ]; then
            say "== leg ${each:-the call}: $reason on all $attempts attempts, so the leg fails"
            break
        fi
        kept="$artefacts-attempt-$attempt"
        [ ! -e "$kept" ] || kept="$kept-$run"
        mv "$artefacts" "$kept" || break
        attempt=$((attempt + 1))
    done
    if [ "$rc" = 0 ] && [ "$attempt" -gt 1 ]; then
        say "== leg ${each:-the call} passed only on attempt $attempt, so the run is partial; what failed before:$history"
        rc=4
    fi
    note_verdict "$each" "$rc" "$attempt"
}

# The text the iOS simulator's application peer file holds: a port and a token, and for the
# delegating mode the synthetic recorder the call needs on a simulator.
peer_file_text() {
    if [ "$mode" = delegating ]; then
        printf '{"port":%s,"token":"%s","recorder":"synthetic"}\n' "$peer_port" "$peer_token"
    else
        printf '{"port":%s,"token":"%s"}\n' "$peer_port" "$peer_token"
    fi
}

# One call on the simulator: a fresh install, the host and the stand-in, the request, the
# application, and the verdicts.
ios_run() { # <simulator udid> <application>
    local udid="$1" app="$2"
    xcrun simctl uninstall "$udid" "$app_id" >/dev/null 2>&1
    xcrun simctl install "$udid" "$app" || { say "the application did not install"; return 2; }
    # The microphone is allowed up front, so no dialog stands between the call and its check.
    xcrun simctl privacy "$udid" grant microphone "$app_id"

    # A simulator shares this machine's network: the host is where the invitation says.
    start_harness 127.0.0.1 || return 2
    local data directory
    data="$(xcrun simctl get_app_container "$udid" "$app_id" data)"
    directory="$data/Library/Application Support/$app_id/kr-probe"
    mkdir -p "$directory"
    app_data_directory="$directory"
    write_request "$directory/request.json" || return 2
    # The peer the application starts at launch, which the outage and delegating modes ask for. A
    # simulator shares this machine's loopback interface, so the peer's port is reached as it is.
    if [ "$mode" = outage ] || [ "$mode" = delegating ]; then
        ( umask 077; peer_file_text >"$directory/peer.json" )
    fi
    say "starting the application, run $run"
    xcrun simctl launch "$udid" "$app_id" >/dev/null || { say "the application did not start"; return 2; }

    local waited=0
    while [ ! -s "$directory/$result_name" ] || ! grep -q '^done=1$' "$directory/$result_name"; do
        take_the_service_away_when_cued "$(cat "$directory/$result_name" 2>/dev/null)"
        sleep 2
        waited=$((waited + 2))
        [ "$waited" -lt 420 ] || break
    done
    cp "$directory/$result_name" "$artefacts/$result_name" 2>/dev/null
    # What the application said while it ran, kept for a run that wrote no result.
    xcrun simctl spawn "$udid" log show --last 15m --style compact \
        --predicate 'process == "KalaReach"' 2>/dev/null | tail -300 >"$artefacts/application.log"
    xcrun simctl terminate "$udid" "$app_id" >/dev/null 2>&1
    local app_rc=0 host_rc=0
    judge "$artefacts/$result_name" || app_rc=$?
    judge_host || host_rc=$?
    conclude "$app_rc" "$host_rc"
}

run_ios() {
    local device="${KR_IOS_DEVICE:-iPhone 17 Pro}" udid
    udid="$(xcrun simctl list devices available -j | python3 "$here/scripts/simulator-identity.py" udid "$device")"
    [ -n "$udid" ] || { say "no iOS simulator named $device"; return 3; }

    say "building the debug application for the simulator"
    # No push: the build names no Firebase configuration.
    printf 'KR_GOOGLE_SERVICE_INFO =\n' >"$companion/src-tauri/gen/apple/Local.xcconfig"
    rm -rf "${companion:?}/src-tauri/gen/apple/build"
    mkdir -p "${artefacts_base:?}"
    ( cd "$companion" && pnpm ios build --debug --ci --target aarch64-sim ) >"$artefacts_base/build.log" 2>&1 \
        || { say "the build failed; see $artefacts_base/build.log"; return 2; }
    local app="$companion/src-tauri/gen/apple/build/arm64-sim/KalaReach.app"
    [ -d "$app" ] || { say "the build left no application"; return 2; }
    build_harness || return 2

    # A simulator that is already running is someone else's: it is neither used nor shut down.
    if xcrun simctl list devices booted | grep -q "$udid"; then
        say "the simulator $device is already running, which is left alone"
        return 3
    fi
    say "starting the simulator $device"
    xcrun simctl boot "$udid" >/dev/null 2>&1
    xcrun simctl bootstatus "$udid" -b >/dev/null 2>&1

    local each
    for each in "${legs[@]}"; do
        play_leg "$each" ios_run "$udid" "$app"
    done
    return "$worst"
}

# The wait for the application's result on the emulator looks at it three ways: the lines it has
# written, whether its process runs, and the system's record of why that process ended (the
# `am_kill` line of the events log, which names the reason). They read the emulator's device and the
# process of the run that `android_run` has set; each device call is held to 15 seconds in the
# capture-silenced mode, so that a transport that stops answering does not hold the 420 second wait.
android_written() { adbd 15 shell run-as "$app_id" cat "kr-probe/$result_name" 2>/dev/null | tr -d '\r'; }
android_runs() { [ -n "$(adbd 15 shell pidof "$app_id" 2>/dev/null | tr -d '\r')" ]; }
android_end_record() {
    adbd 15 logcat -b events -d 2>/dev/null | tr -d '\r' \
        | grep -F "am_kill" | grep -F ",$app_pid,$app_id," | tail -1 | cut -c1-300
}
android_cues() { # <the result text so far>
    take_the_service_away_when_cued "$1"
    lock_the_screen_when_cued "$1"
    silence_the_recording_when_cued "$1"
}

# One call on the emulator: a fresh install, the host and the stand-in, the request, the
# application, and the verdicts. Every device call goes through `adbd`, which holds it to the seconds
# it names in the capture-silenced mode.
android_run() { # <package>
    local apk="$1"
    app_pid=""
    adbd 60 uninstall "$app_id" >/dev/null 2>&1
    adbd 300 install -r "$apk" >/dev/null || { say "the package did not install"; return 2; }
    adbd 30 shell pm grant "$app_id" android.permission.RECORD_AUDIO
    adbd 30 shell pm grant "$app_id" android.permission.POST_NOTIFICATIONS 2>/dev/null

    # The emulator reaches this machine's loopback interface as 10.0.2.2, so the invitation names
    # the host there; the voice service is on this machine's loopback TCP port, which the emulator
    # reaches as its own through a reverse forward.
    start_harness 10.0.2.2 || return 2
    if [ "$kr_guarded" = 1 ]; then
        # Without a rebind, as the forward below: a port that something else reversed is not taken over.
        adbd 30 reverse --no-rebind "tcp:$port" "tcp:$port" >/dev/null \
            || { say "the voice service could not be forwarded to the emulator"; return 2; }
    else
        adbd 30 reverse "tcp:$port" "tcp:$port" >/dev/null \
            || { say "the voice service could not be forwarded to the emulator"; return 2; }
    fi
    service_forward="$port"
    # The other way: the application's peer listens on the emulator's loopback interface, and this
    # machine reaches it on the same port number.
    if with_peer; then
        # Without a rebind, so that a port someone else forwarded since it was chosen is not taken over.
        adbd 30 forward --no-rebind "tcp:$peer_port" "tcp:$peer_port" >/dev/null \
            || { say "the application's peer could not be forwarded to this machine"; return 2; }
        peer_forward=1
    fi

    local request="$harness/request.json" remote="/data/local/tmp/kr-request-$run.json"
    write_request "$request" || return 2
    # The application reads its data directory, which is the application's own directory on
    # Android (`activity.dataDir`), and `run-as` starts there.
    adbd 30 shell run-as "$app_id" mkdir -p kr-probe
    adbd 60 push "$request" "$remote" >/dev/null
    adbd 30 shell run-as "$app_id" cp "$remote" kr-probe/request.json
    adbd 30 shell rm -f "$remote"
    if with_peer; then
        local peer_remote="/data/local/tmp/kr-peer-$run.json" peer_local="$harness/peer.json"
        ( umask 077; printf '{"port":%s,"token":"%s"}\n' "$peer_port" "$peer_token" >"$peer_local" )
        adbd 60 push "$peer_local" "$peer_remote" >/dev/null
        adbd 30 shell run-as "$app_id" cp "$peer_remote" kr-probe/peer.json
        adbd 30 shell rm -f "$peer_remote"
    fi
    say "starting the application, run $run"
    adbd 30 shell am start -n "$app_id/.MainActivity" >/dev/null
    # The process is named while it runs: a log read by pid after the application has ended has
    # no pid to read.
    local tries=0
    while [ -z "$app_pid" ] && [ "$tries" -lt 20 ]; do
        app_pid="$(adbd 15 shell pidof "$app_id" 2>/dev/null | tr -d '\r')"
        [ -n "$app_pid" ] || { sleep 1; tries=$((tries + 1)); }
    done

    # The result stays readable after the application's process has ended, so the wait asks the
    # process too: the system ends it, for the install of a package among other reasons, and it then
    # writes nothing more.
    wait_for_result 420 2 android_written android_runs android_cues android_end_record
    printf '%s\n' "$waited_text" >"$artefacts/$result_name"
    # What the lock-screen leg found, in the lines the application's own checks have.
    if [ "$mode" = lock-screen ] && [ -s "$harness/script-checks.txt" ]; then
        lock_judge_trail "$artefacts/$result_name"
        cat "$harness/script-checks.txt" >>"$artefacts/$result_name"
    fi
    # What the capture-silenced leg found, in the lines the application's own checks have.
    if [ "$mode" = capture-silenced ] && [ -s "$harness/script-checks.txt" ]; then
        silence_judge_trail "$artefacts/$result_name"
        cat "$harness/script-checks.txt" >>"$artefacts/$result_name"
    fi
    # What the application said while it ran, kept for a run that wrote no result.
    if [ -n "$app_pid" ]; then
        adbd 60 logcat -d --pid="$app_pid" 2>/dev/null \
            | grep -v -E 'avc: |AssetManager|HWUI|vulkan|glBind|Tauri/Plugin' | tail -1500 >"$artefacts/logcat.log"
    else
        adbd 60 logcat -d 2>/dev/null | tail -300 >"$artefacts/logcat.log"
    fi
    # The next run installs afresh: this application is stopped, by its own package name.
    adbd 30 shell am force-stop "$app_id" >/dev/null 2>&1
    local app_rc=0 host_rc=0
    judge "$artefacts/$result_name" || app_rc=$?
    judge_host || host_rc=$?
    conclude "$app_rc" "$host_rc"
}

# The start of every mode but capture-silenced: the emulator on a serial of its own, on the shared adb
# server. It reads `sdk`, `adb`, `avd`, `serial` and `serial_port` from `run_android`, which calls it.
android_plain_start() {
    # A device already on the serial is someone else's: it is neither used nor stopped.
    if "$adb" devices 2>/dev/null | awk '{print $1}' | grep -qx "$serial"; then
        say "a device is already on $serial, which is left alone"
        return 3
    fi
    # The call's audio needs the guest to have an audio device, so the outage and delegating modes
    # do not disable audio support; `-audio none` is the first thing tried (see the header).
    local audio=(-no-audio)
    if with_peer; then
        read -r -a audio <<<"${KR_EMULATOR_AUDIO_ARGS--audio none}"
    fi
    say "starting the emulator $avd, audio arguments: ${audio[*]-none}"
    "$sdk/emulator/emulator" -avd "$avd" -port "$serial_port" -no-snapshot-save -no-boot-anim -no-window \
        ${audio[@]+"${audio[@]}"} \
        -no-metrics -gpu swiftshader_indirect -netdelay none -netspeed full >"$artefacts_base/emulator.log" 2>&1 &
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
    # check that it was free would have answered the boot wait too. Before anything is installed,
    # set or stopped on it.
    local reported
    reported="$(kr_android_device_name "$adb" "$serial")"
    if [ "$reported" != "$avd" ]; then
        say "the device on $serial reports ${reported:-no name}, not $avd, so it is left alone: nothing is installed into it, changed in it or stopped through it"
        return 3
    fi
    emulator_checked=1
}

# The start of the capture-silenced mode: the emulator's instance, read-only, behind an adb server of its
# own that the run starts, holds and ends with the instance. Called as
#
#   android_own_start <sdk> <real adb> <avd> <serial port>
#
# It binds nothing the run does not hold: a console or adb port in use stops the start before anything is
# started. The server is started by `scripts/lib/leg-server.py`, first, as a job of this shell with its
# input from a pipe whose write end this shell holds on descriptor 8 until `end_own_instance` closes it,
# so that the holder keeps the server's port while any command of the run lives. The emulator's own adb
# clients are the real adb, pointed at that server by their environment, and every adb command of the run
# goes through `scripts/lib/leg-adb.py`, which names only that server and the one connection it adopted.
# The run goes on only when the instance is shown to be the one this run started, before and after the
# adoption (`kr_android_proof`, `scripts/lib/android-avd.sh`). Returns 0, 2 where the run's own words are
# wrong, or 3 where there is nothing to run on; sets the emulator's variables as the other modes do.
android_own_start() {
    local sdk="$1" real="$2" avd="$3" serial_port="$4"
    local serial="emulator-$serial_port" wrap="$here/scripts/lib/leg-adb.py"
    local audio=() scrub=() each busy port server_pid waited listed=0 proof adopted booted=0 reported
    # The call's audio needs the guest to have an audio device: exactly `-audio <word>`.
    read -r -a audio <<<"${KR_EMULATOR_AUDIO_ARGS--audio none}"
    if [ "${#audio[@]}" != 2 ] || [ "${audio[0]}" != -audio ] || ! printf '%s' "${audio[1]}" | grep -q -E '^[a-z0-9_-]+$'; then
        say "KR_EMULATOR_AUDIO_ARGS is not -audio and one word of lower case letters, digits, _ and -, so the emulator is not started"
        return 2
    fi
    # The console port and the adb port next to it are free on this machine (bound and closed, nothing sent).
    for busy in "$serial_port" "$((serial_port + 1))"; do
        if ! python3 -I -c 'import socket, sys
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind(("127.0.0.1", int(sys.argv[1])))' "$busy" 2>/dev/null; then
            say "port $busy is in use on this machine, so the emulator is not started"
            return 3
        fi
    done
    leg_dir="$(mktemp -d "$kr_artifacts/voice-call-device-android-capture-silenced-leg.XXXXXX")" \
        || { say "no folder could be made for the run's adb server"; return 2; }
    printf '%s\n' "$real" >"$leg_dir/real"
    printf '%s\n' "$serial" >"$leg_dir/serial"
    mkfifo "$leg_dir/hold" || { say "the pipe of the run's adb server could not be made"; return 2; }
    "$here/scripts/lib/leg-server.py" "$leg_dir" <"$leg_dir/hold" >>"$leg_dir/hold.log" 2>&1 &
    hold_pid=$!
    hold_started=1
    kill -0 "$hold_pid" 2>/dev/null || { say "the holder of the run's adb server did not start; see $leg_dir/hold.log"; return 3; }
    exec 8<>"$leg_dir/hold"
    waited=0
    while { [ ! -s "$leg_dir/port" ] || [ ! -s "$leg_dir/server-pid" ]; } && [ ! -e "$leg_dir/server-gone" ] && [ "$waited" -lt 10 ]; do
        sleep 1
        waited=$((waited + 1))
    done
    port="$(cat "$leg_dir/port" 2>/dev/null)"
    server_pid="$(cat "$leg_dir/server-pid" 2>/dev/null)"
    if [ -z "$port" ] || [ -z "$server_pid" ] || [ -z "$(ps -ww -o lstart= -p "$server_pid" 2>/dev/null)" ]; then
        say "the run's adb server did not start; see $leg_dir/server.log and $leg_dir/hold.log"
        return 3
    fi
    export KR_LEG_DIR="$leg_dir"
    say "the run's adb server: pid $server_pid, port $port, held by pid $hold_pid"
    # The emulator's environment: no adb name of the caller, and the run's own server by address and port.
    while IFS= read -r each; do
        case "$each" in ADB* | ANDROID_ADB* | ANDROID_SERIAL) scrub+=(-u "$each") ;; esac
    done < <(compgen -e)
    say "starting the emulator $avd, audio arguments: ${audio[*]}"
    env ${scrub[@]+"${scrub[@]}"} ANDROID_ADB_SERVER_PORT="$port" ANDROID_ADB_SERVER_ADDRESS=127.0.0.1 \
        ADB_USB=0 ADB_EMU=0 ADB_MDNS=0 \
        "$sdk/emulator/emulator" -avd "$avd" -port "$serial_port" -read-only -no-snapshot-load -no-snapshot-save \
        -adb-path "$real" -no-boot-anim -no-window "${audio[@]}" \
        -no-metrics -gpu swiftshader_indirect -netdelay none -netspeed full >"$artefacts_base/emulator.log" 2>&1 8>&- &
    emulator_pid=$!
    emulator_serial=$serial
    emulator_adb=$wrap
    emulator_port=$serial_port
    emulator_start="$(LC_ALL=C ps -ww -o lstart= -p "$emulator_pid" 2>/dev/null)"
    [ -n "$emulator_start" ] || { say "the emulator did not start"; return 3; }
    say "started emulator pid $emulator_pid start $emulator_start serial $serial read-only"
    # The server lists the emulator as its one device.
    for _ in $(seq 1 120); do
        kill -0 "$emulator_pid" 2>/dev/null || break
        if [ -e "$leg_dir/server-gone" ] || [ -e "$leg_dir/server-unconfirmed" ]; then break; fi
        if kr_android_bounded 10 "$wrap" --list 2>/dev/null | grep -q -E "^${serial}[[:space:]]+device([[:space:]]|\$)"; then
            listed=1
            break
        fi
        sleep 2
    done
    [ "$listed" = 1 ] || { say "the emulator did not come up on the run's adb server"; return 3; }
    # The instance is the one this run started, before the adoption of its connection.
    proof="$(kr_android_proof "1 2 3 5 6 7" "$emulator_pid" "$emulator_start" "$serial_port" "$avd" "$server_pid" "$port" "$hold_pid")" \
        || { say "$proof, so the device is left alone: nothing is installed into it, changed in it or stopped through it"; return 3; }
    adopted="$(kr_android_bounded 20 "$wrap" --adopt 2>&1)" || { say "the connection was not adopted: $adopted"; return 3; }
    say "$adopted"
    proof="$(kr_android_proof "1 3 7" "$emulator_pid" "$emulator_start" "$serial_port" "$avd" "$server_pid" "$port" "$hold_pid")" \
        || { say "$proof after the adoption, so the device is left alone: nothing is installed into it, changed in it or stopped through it"; return 3; }
    for _ in $(seq 1 180); do
        kill -0 "$emulator_pid" 2>/dev/null || break
        if [ "$(adbd 10 shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ]; then
            booted=1
            break
        fi
        sleep 2
    done
    { [ "$booted" = 1 ] && kill -0 "$emulator_pid" 2>/dev/null; } || { say "the emulator did not come up"; return 3; }
    reported="$(adbd 10 shell getprop ro.boot.qemu.avd_name 2>/dev/null | tr -d '\r')"
    if [ "$reported" != "$avd" ]; then
        say "the device on $serial reports ${reported:-no name}, not $avd, so it is left alone: nothing is installed into it, changed in it or stopped through it"
        return 3
    fi
    emulator_checked=1
}


run_android() {
    local sdk="${ANDROID_HOME:-$HOME/Library/Android/sdk}" avd
    local adb="${KR_ADB:-$sdk/platform-tools/adb}" serial_port=5586
    local serial="emulator-$serial_port"
    [ -x "$adb" ] || { say "no adb at $adb"; return 3; }
    # Before the builds, so a machine without KalaReach's virtual device does not wait for one.
    if ! avd="$(kr_android_avd "$sdk/emulator/emulator")"; then
        say "$avd"
        return 3
    fi

    case "${KR_MINIFY_DEBUG:-}" in
        "" | 1) ;;
        *) say "KR_MINIFY_DEBUG is $KR_MINIFY_DEBUG, and the build reads only 1"; return 2 ;;
    esac
    say "building the debug application for the emulator${KR_MINIFY_DEBUG:+ (KR_MINIFY_DEBUG=$KR_MINIFY_DEBUG)}"
    mkdir -p "${artefacts_base:?}"
    ( cd "$companion" && pnpm android --debug --target aarch64 ) >"$artefacts_base/build.log" 2>&1 \
        || { say "the build failed; see $artefacts_base/build.log"; return 2; }
    local apk="$companion/src-tauri/gen/android/app/build/outputs/apk/universal/debug/app-universal-debug.apk"
    [ -f "$apk" ] || { say "the build left no package"; return 2; }
    build_harness || return 2

    if [ "$kr_guarded" = 1 ]; then
        android_own_start "$sdk" "$adb" "$avd" "$serial_port" || return $?
    else
        android_plain_start || return $?
    fi

    # Only Wi-Fi carries the run. The emulator's simulated mobile network drops and returns every
    # minute or so, and a loss the run did not make would be read as part of what it measures.
    # KR_EMULATOR_MOBILE_DATA=on leaves it as the emulator starts it.
    if [ "${KR_EMULATOR_MOBILE_DATA:-off}" != on ]; then
        adbd 30 shell svc data disable >/dev/null 2>&1
        say "mobile data is off on the emulator"
    fi

    local each
    for each in "${legs[@]}"; do
        play_leg "$each" android_run "$apk"
    done
    return "$worst"
}

case "$platform" in
    ios) run_ios ;;
    android) run_android ;;
esac
