#!/usr/bin/env bash
# The Android virtual device that KalaReach's device scripts start.
#
# Source this file and call `kr_android_avd <the emulator program>`. The device is KalaReach's own,
# KalaReach_API_36_Play: API 36 with Google Play, 16 KB pages and a 16 GB data partition, and it is
# the only one. KR_ANDROID_AVD may repeat its name; naming another is refused. Every other virtual
# device on a machine belongs to other work, so no script takes the first one listed, a default that
# is someone else's or a name from the environment, and none starts, installs into, wipes or changes
# one.
#
# On success the function prints the device's name and returns 0. When KR_ANDROID_AVD names another
# device, when the emulator does not list the device, or there is no emulator, it prints the reason,
# which names the device, and returns 3, the scripts' status for "nothing to run on". A caller takes
# either text with `avd="$(kr_android_avd "$emulator")"` and tells them apart by the status.
#
# A script that starts the device on a serial of its own then reads `kr_android_device_name <adb>
# <serial>`, the name the device that answers on the serial reports, and goes on only when it is the
# one it started, before it installs into the device, changes a setting of it or stops it: a device
# that took the serial between the script's check that it was free and the boot is someone else's.

kr_android_avd() {
    local emulator=$1 avd=KalaReach_API_36_Play listed line
    if [ -n "${KR_ANDROID_AVD:-}" ] && [ "$KR_ANDROID_AVD" != "$avd" ]; then
        printf 'KR_ANDROID_AVD names %s, which is not KalaReach'\''s virtual device: only %s is started, and no other virtual device is started, installed into or changed\n' "$KR_ANDROID_AVD" "$avd"
        return 3
    fi
    if [ ! -x "$emulator" ]; then
        printf 'there is no Android emulator at %s\n' "$emulator"
        return 3
    fi
    # Read whole and then searched: a pipe into a search that stops at the first match would end
    # the emulator's output early, which a script that sets pipefail takes for a failure.
    listed="$("$emulator" -list-avds 2>/dev/null)" || true
    while IFS= read -r line; do
        if [ "${line%$'\r'}" = "$avd" ]; then
            printf '%s\n' "$avd"
            return 0
        fi
    done <<<"$listed"
    printf 'the Android virtual device %s is not available here (the emulator lists the ones under ANDROID_AVD_HOME): create it with avdmanager (API 36 with Google Play, 16 KB pages, a 16 GB data partition); no other virtual device is started\n' "$avd"
    return 3
}

# Prints the name of the virtual device that answers on `serial`, or nothing when it says none.
kr_android_device_name() { # <adb> <serial>
    "$1" -s "$2" emu avd name 2>/dev/null | tr -d '\r' | sed -n 1p || true
}

# A setting that a leg changes on the virtual device, and the record of what it found.
#
# A leg that changes a setting of the virtual device keeps a record of what the setting read before the
# change, in one file beside the device's own files (`kr-appop-restore` in the device's folder; nothing
# else of KalaReach's is written there). The record is made before the change and is removed only after
# the setting has been put back and read back as it was, so that a run which ends without putting the
# setting back (the machine loses power, the shell is killed, the device does not answer) leaves the
# record, and the next start of any leg that checks the device's name puts the setting back before it
# installs or starts anything (`kr_android_restore_leftover`). So far one leg changes a setting: the
# application operation of the recording permission, for the application's user id
# (`scripts/lib/voice-call-capture-silenced.sh`). A device command is held to `kr_android_bound` seconds
# (30 unless the caller sets another).

# Runs a command and ends it if it has not returned in `$1` seconds, with status 124 (a call of adb on a
# transport that stopped answering would otherwise hold the run for ever).
kr_android_bounded() { # <seconds> <command...>
    python3 -I -c '
import subprocess
import sys

try:
    status = subprocess.run(sys.argv[2:], timeout=float(sys.argv[1])).returncode
except subprocess.TimeoutExpired:
    print("a device command did not return in " + sys.argv[1] + " seconds", file=sys.stderr)
    sys.exit(124)
sys.exit(status if status >= 0 else 128 - status)
' "$@"
}

# The service's own text for an application operation of a package (`cmd appops get`), without carriage
# returns.
kr_android_appop_get() { # <adb> <serial> <package> <operation>
    kr_android_bounded "${kr_android_bound:-30}" "$1" -s "$2" shell cmd appops get "$3" "$4" 2>/dev/null | tr -d '\r'
}

# The mode word that the package's user id holds for an operation (`Uid mode: RECORD_AUDIO: foreground`),
# read from the service's text on stdin. A package's own mode line is not the user id's and is not taken:
# the line is printed only where the service shows the user id's.
kr_android_appop_word() { # <operation>
    awk -v op="$1" '$1 == "Uid" && $2 == "mode:" && $3 == op ":" && !found { print $4; found = 1 }'
}

# Where the record stands: in the virtual device's own folder, found as the emulator finds it
# (ANDROID_AVD_HOME, else ANDROID_USER_HOME/avd, else ~/.android/avd). Prints the path, or prints nothing
# and returns 1 where the device's folder is not there.
kr_android_record_file() { # <avd>
    local home="${ANDROID_AVD_HOME:-${ANDROID_USER_HOME:-$HOME/.android}/avd}"
    { [ -n "$1" ] && [ -d "$home/$1.avd" ]; } || return 1
    printf '%s/%s.avd/kr-appop-restore\n' "$home" "$1"
}

# Keeps the record of what an operation read before a leg changes it: `<package> <operation> <mode>`, made
# whole and then read back. Returns 1 when it could not be kept (the leg then makes no change).
kr_android_keep_record() { # <avd> <package> <operation> <mode>
    local file
    file="$(kr_android_record_file "$1")" || return 1
    if ! { printf '%s %s %s\n' "$2" "$3" "$4" >"$file.new" && mv -f "$file.new" "$file"; } 2>/dev/null; then
        rm -f "${file:?}.new"
        return 1
    fi
    [ "$(cat "$file" 2>/dev/null)" = "$2 $3 $4" ]
}

# Puts back what a record names, when there is one, and removes the record only once the setting reads as
# the record says (or the application is not installed, which on this image clears the user id's mode: an
# uninstall that left the package without a user id was read to leave `Uid mode: foreground` after the
# next install). Prints one line of what it did; returns 0 when there is no record or the setting is
# confirmed, and 1, with the record kept, when the record cannot be read or the setting cannot be
# confirmed. A leg calls it right after it has checked the device's name, before anything is installed,
# and a leg that changed a setting calls it to put the setting back.
kr_android_restore_leftover() { # <adb> <serial> <avd>
    local file package operation mode extra text word
    file="$(kr_android_record_file "$3")" || return 0
    [ -e "$file" ] || return 0
    read -r package operation mode extra <"$file" 2>/dev/null || true
    case "$package" in '' | *[!A-Za-z0-9._]*) package="" ;; esac
    case "$operation" in '' | *[!A-Z_]*) operation="" ;; esac
    case "$mode" in allow | foreground) ;; *) mode="" ;; esac
    if [ -z "$package" ] || [ -z "$operation" ] || [ -z "$mode" ] || [ -n "$extra" ]; then
        printf 'the record %s of a change to the virtual device cannot be read (it holds a package, an operation and the mode allow or foreground), so it is kept and nothing is changed\n' "$file"
        return 1
    fi
    text="$(kr_android_appop_get "$1" "$2" "$package" "$operation")"
    word="$(printf '%s\n' "$text" | kr_android_appop_word "$operation")"
    if [ -z "$word" ]; then
        case "$text" in
            *"No UID for $package"*)
                rm -f -- "${file:?}"
                if [ -e "$file" ]; then
                    printf 'the application %s is not installed, but the record %s could not be removed\n' "$package" "$file"
                    return 1
                fi
                printf 'the application %s is not installed, so its user id holds no %s mode and the record of an earlier change is removed\n' "$package" "$operation"
                return 0
                ;;
        esac
        printf 'the %s mode of %s cannot be read, so the record %s is kept and the mode stays as the system holds it\n' "$operation" "$package" "$file"
        return 1
    fi
    if [ "$word" != "$mode" ]; then
        kr_android_bounded "${kr_android_bound:-30}" "$1" -s "$2" shell cmd appops set --uid "$package" "$operation" "$mode" >/dev/null 2>&1
        word="$(kr_android_appop_get "$1" "$2" "$package" "$operation" | kr_android_appop_word "$operation")"
        if [ "$word" != "$mode" ]; then
            printf 'the %s mode of %s reads %s and could not be confirmed back to %s, so the record %s is kept\n' "$operation" "$package" "${word:-no mode}" "$mode" "$file"
            return 1
        fi
    fi
    rm -f -- "${file:?}"
    if [ -e "$file" ]; then
        printf 'the %s mode of %s reads %s, but the record %s could not be removed\n' "$operation" "$package" "$mode" "$file"
        return 1
    fi
    printf 'the %s mode of %s reads %s again and the record of the change is removed\n' "$operation" "$package" "$mode"
}
