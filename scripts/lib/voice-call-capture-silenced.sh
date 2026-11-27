# shellcheck shell=bash
# shellcheck disable=SC2154  # the variables below are the calling script's, as the header says
# The capture-silenced leg of `scripts/e2e-voice-call-device.sh android capture-silenced`.
#
# Sourced by that script after `voice-call-lock-screen.sh`, whose helpers it uses. While the
# application holds a call, this reads the call's own screen (the capture line, and the sentence that
# says nothing spoken while the microphone was not carrying the person's voice can authorise an
# action), makes the system silence the call's recording, reads the screen again, gives the recording
# back and reads it a third time. The application's probe reads what native code holds of capture at
# every look and says it in a check of its own; this script judges that record against the times of
# the system's action and of its undoing.
#
# The action is the application operation of the recording permission, `cmd appops set --uid
# <package> RECORD_AUDIO ignore` (the mode that counts for a recording permission is the one the
# application's user id holds, which `Uid mode:` shows; a package-level set leaves it as it was): the
# system answers it by silencing the application's recording instead of failing it, which is the state
# a phone shows when another application holds the microphone and which the application reads as
# `isClientSilenced`. It is a run-time setting of the installed application, put back to the mode the
# leg read first before the leg ends and again at the run's end if the leg did not get there
# (`silence_restore`); no setting of the virtual device itself is changed. What this
# shows is the application's reading of a recording the system silenced and what the call's screen
# then says. It does not show another application's capture, Siri, a phone call, a headset or a
# privacy switch of a phone: those need a phone.
#
# `KR_SILENCE_ACTION=none` leaves the action out. That is the control: the checks for the changed
# state then fail, each by its own name.
#
# The caller defines `say`, and sets `emulator_adb`, `emulator_serial`, `harness`, `artefacts` and
# `app_id`. The leg's checks are written to `$harness/script-checks.txt` in the lines the
# application's own checks have, and the caller adds them to the result.

# The application operation the action sets.
silence_op=RECORD_AUDIO
# What the call's screen says while the microphone carries the person's voice.
silence_on_words="Microphone on|Mute microphone"
# What it says while the system has silenced the recording.
silence_paused_words="Microphone paused by the system|Nothing spoken while the microphone was not carrying your voice can authorise an action"

silence_still() { # <name>
    lock_device exec-out screencap -p >"$artefacts/capture-silenced/$1.png" 2>/dev/null
}

# The mode word of the operation for the application's user id, from the application operations
# service (`Uid mode: RECORD_AUDIO: foreground`), or the package-level mode where it shows no user id's.
silence_mode_word() {
    lock_device shell cmd appops get "$app_id" "$silence_op" 2>/dev/null | tr -d '\r' \
        | awk '/^Uid mode: RECORD_AUDIO:/ { print $4; found = 1; exit } /^RECORD_AUDIO:/ { sub(/;.*/, "", $2); package = $2 } END { if (!found) print package }'
}

# What the system itself reports of the call's recording: the audio service's record of each
# recording names its package and says `silenced:true` or `silenced:false`. Prints `true` when any
# recording of the application is silenced, `false` when some is and none is silenced, and nothing
# when the system reports no recording of the application.
silence_record_word() {
    lock_device shell dumpsys audio 2>/dev/null | tr -d '\r' \
        | awk -v app="$app_id" 'index($0, "-- pack:" app " --") > 0 { if ($0 ~ /silenced:true/) t = 1; else if ($0 ~ /silenced:false/) f = 1 } END { if (t) print "true"; else if (f) print "false" }'
}

# The word for a message: the system's word, or `none` where it lists no recording of the application.
silence_record_text() {
    local word
    word="$(silence_record_word)"
    printf '%s' "${word:-none}"
}

silence_record_is() { # <true|false>
    [ "$(silence_record_word)" = "$1" ]
}

# Puts the application operation back as the leg found it. The leg writes `changed` into its state
# file before its first change and `put back` once the mode reads as it did, so that the run's end
# tries again after a failure here. Returns 1 when the mode could not be put back.
silence_restore() {
    [ "$(cat "$harness/silence-state" 2>/dev/null)" = changed ] || return 0
    local before
    before="$(cat "$harness/silence-mode-before" 2>/dev/null)"
    lock_device shell cmd appops set --uid "$app_id" "$silence_op" "$before" >/dev/null 2>&1
    if [ -n "$before" ] && [ "$(silence_mode_word)" = "$before" ]; then
        printf 'put back\n' >"$harness/silence-state"
        say "the application operation $silence_op is put back to $before"
        return 0
    fi
    say "the application operation $silence_op could not be put back to ${before:-its first mode}"
    return 1
}

# Ends the call through the shade, where the call's notification offers Stop, so that a run which
# found no other way does not wait out the application's patience. Returns 1 when Stop was not found.
silence_stop_through_the_shade() {
    local dump="$artefacts/capture-silenced/shade-stop.xml"
    lock_device shell cmd statusbar expand-notifications
    sleep 2
    lock_control Stop "$dump"
}

# The leg. Returns 0 whatever it finds: what it finds is in its checks.
capture_silenced_leg() {
    local dir="$artefacts/capture-silenced" ok found action before_mode
    local dump="$dir/screen.xml"
    mkdir -p "$dir"
    : >"$harness/script-checks.txt"
    printf 'untouched\n' >"$harness/silence-state"
    action="${KR_SILENCE_ACTION:-appops}"
    case "$action" in
        appops | none) ;;
        *)
            lock_check "the system action is applied" 0 "KR_SILENCE_ACTION is $action, and the leg reads appops or none"
            silence_stop_through_the_shade
            return 0
            ;;
    esac

    # The call's own screen is under Sessions, behind "Talk to your host"; a screen that is opened
    # while a call runs finds the call.
    if screen_says 30 "Sessions" "$dump"; then lock_press "$dump" Sessions; fi
    if screen_says 30 "Talk to your host" "$dump"; then lock_press "$dump" "Talk to your host"; fi
    if screen_says 40 "$silence_on_words" "$dump"; then
        ok=1
        found="the screen says the microphone is on and offers to mute it"
    else
        ok=0
        found="the screen did not say so"
    fi
    silence_still 0-on
    lock_check "the call's own screen says the microphone is on before the system acts" "$ok" "$found"
    lock_device shell dumpsys audio >"$dir/audio-0-before.txt" 2>/dev/null
    if silence_record_is false; then
        lock_check "the system reports the call's recording carried before the action" 1 "the audio service lists a recording of $app_id and it is not silenced"
    else
        lock_check "the system reports the call's recording carried before the action" 0 "the audio service's record of the recording of $app_id reads silenced:$(silence_record_text)"
    fi
    if [ "$ok" != 1 ]; then
        silence_stop_through_the_shade
        return 0
    fi

    # The action. The device's own clock is read right before it, the earliest instant it can
    # take effect.
    before_mode="$(silence_mode_word)"
    printf '%s\n' "$before_mode" >"$harness/silence-mode-before"
    lock_device shell date +%s%N >"$harness/silence-at.txt"
    if [ "$action" = appops ]; then
        printf 'changed\n' >"$harness/silence-state"
        lock_device shell cmd appops set --uid "$app_id" "$silence_op" ignore >/dev/null 2>&1
        if [ "$(silence_mode_word)" = ignore ]; then
            lock_check "the system action is applied" 1 "the user id's mode of $silence_op for $app_id reads ignore (it read ${before_mode:-no mode} before)"
        else
            lock_check "the system action is applied" 0 "the user id's mode of $silence_op for $app_id reads $(silence_mode_word)"
        fi
    else
        lock_check "the system action is applied" 1 "the control: no action is made, the application operation stays $before_mode"
    fi

    # What the person sees once the system has silenced the recording.
    if screen_says 25 "$silence_paused_words" "$dump"; then
        ok=1
        found="the screen says the system paused the microphone and that nothing spoken can authorise an action"
    else
        ok=0
        found="the screen did not say so within 25 seconds"
    fi
    silence_still 1-silenced
    lock_device shell dumpsys audio >"$dir/audio-1-after-action.txt" 2>/dev/null
    lock_check "the call's own screen says the system paused the microphone and that nothing spoken can authorise an action" "$ok" "$found"
    if lock_wait 25 silence_record_is true; then
        lock_check "the system reports the call's recording silenced after the action" 1 "the audio service lists the recording of $app_id as silenced"
    else
        lock_check "the system reports the call's recording silenced after the action" 0 "the audio service's record of the recording of $app_id reads silenced:$(silence_record_text)"
    fi

    # The system gives the recording back.
    lock_device shell date +%s%N >"$harness/restore-at.txt"
    if silence_restore; then
        lock_check "the application operation is put back as the leg found it" 1 "$silence_op reads ${before_mode:-its first mode} again"
    else
        lock_check "the application operation is put back as the leg found it" 0 "$silence_op could not be put back; the run's end tries again"
    fi
    if screen_says 25 "$silence_on_words" "$dump"; then
        ok=1
        found="the screen says the microphone is on and offers to mute it"
    else
        ok=0
        found="the screen did not say so within 25 seconds"
    fi
    silence_still 2-given-back
    lock_check "the call's own screen says the microphone is on again once the system gives the recording back" "$ok" "$found"
    lock_device shell dumpsys audio >"$dir/audio-2-given-back.txt" 2>/dev/null
    if lock_wait 25 silence_record_is false; then
        lock_check "the system reports the call's recording carried again after the action is undone" 1 "the audio service lists the recording of $app_id and it is not silenced"
    else
        lock_check "the system reports the call's recording carried again after the action is undone" 0 "the audio service's record of the recording of $app_id reads silenced:$(silence_record_text)"
    fi

    # The person ends the call from its notification, as the probe's end reads it.
    if silence_stop_through_the_shade; then
        lock_check "Stop in the shade ends the call after the capture change" 1 "the call's notification offered Stop and it was pressed"
    else
        lock_check "Stop in the shade ends the call after the capture change" 0 "the call's notification offered no Stop in the shade"
    fi
    return 0
}

# The judgement of native code's record of capture, in a function of its own (a here-document inside
# a command substitution does not parse under the 3.2 shell that macOS ships, so the document is
# not given inside one).
silence_trail_verdict() { # <the application's result line> <the action's time in ns> <the undoing's time in ns>
    python3 -I - "$1" "$2" "$3" <<'PY'
import re
import sys

line, action_ns, restore_ns = sys.argv[1:4]
detail = line.split("detail=", 1)[-1]
# Each change is `<state>@<first look at the new state>/<last look at the earlier one>`.
steps = re.findall(r"([a-z_]+)@(\d+)/(\d+)", detail)
# The call's recorder is looked at from the call's start: what came before the first look at
# capturing (a recorder that was still starting) is not part of the judgement.
while steps and steps[0][0] != "capturing":
    steps = steps[1:]
order = [word for word, _, _ in steps[:3]]
if order != ["capturing", "suspended_by_system", "capturing"] or not (action_ns.isdigit() and restore_ns.isdigit()):
    print("0 %s" % (detail or "no record"))
else:
    acted = int(action_ns) // 1_000_000
    restored = int(restore_ns) // 1_000_000
    silenced_at = int(steps[1][1])
    back_at = int(steps[2][1])
    ok = silenced_at >= acted and back_at >= restored
    print(
        "%d capturing, then suspended_by_system first seen %d ms after the action, then capturing first seen %d ms after the action was undone"
        % (ok, silenced_at - acted, back_at - restored)
    )
PY
}

# Reads native code's record of capture against the times of the action and of its undoing: the
# recording was carried, was silenced only after the system acted, and was carried again only after
# the system gave it back.
silence_judge_trail() { # <result file>
    local line action restore verdict
    line="$(grep '^check=native code held the capture the system silenced ok=' "$1" | head -1)"
    action=""
    restore=""
    [ ! -s "$harness/silence-at.txt" ] || action="$(tr -d '\r\n' <"$harness/silence-at.txt")"
    [ ! -s "$harness/restore-at.txt" ] || restore="$(tr -d '\r\n' <"$harness/restore-at.txt")"
    verdict="$(silence_trail_verdict "$line" "$action" "$restore")"
    lock_check "native code's record of capture changed only after the system's action and came back after it was undone" "${verdict%% *}" "${verdict#* }"
}
