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

# The host's proof that the instance behind a leg's own adb server is the one the leg started. It reads
# only: `ps` and `lsof`, nothing sent to the instance. Prints the number of the first test that fails and
# why, and returns 3; returns 0 when every test asked for holds.
#
#   kr_android_proof <tests> <emulator pid> <start> <port> <avd> <server pid> <server port> <holder pid>
#
# <tests> is a list of the numbers 1 2 3 5 6 7: (1) the pid's start is the one logged at the start (the
# first 24 characters of `ps -o lstart=`); (2) its words hold `-port <port>` and `-read-only`; (3) it is the
# only process that listens on <port> and on <port>+1; (5) every file it holds under the virtual device's
# own folder is held for reading only, and at least one is held; (6) the processes that listen on
# <server port> are the holder and the server, and the server's words hold `-L acceptfd:` and `server
# nodaemon`; (7) the connection to the instance's adb port <port>+1 is one connection, with the instance
# at one end and the server at the other, as two mirrored records of those two processes and no third.
kr_android_proof() { # <tests> <pid> <start> <port> <avd> <server pid> <server port> <holder pid>
    local tests="$1" pid="$2" start="$3" port="$4" avd="$5" server="$6" server_port="$7" holder="$8"
    local test line words listening home dir
    for test in $tests; do
        case "$test" in
            1)
                line="$(ps -ww -o lstart=,command= -p "$pid" 2>/dev/null)"
                if [ -z "$line" ] || [ "${line:0:24}" != "$start" ]; then
                    printf 'test (1): process %s does not show the start %s\n' "$pid" "$start"
                    return 3
                fi
                ;;
            2)
                words=" $(ps -ww -o command= -p "$pid" 2>/dev/null) "
                case "$words" in
                    *" -port $port "*) ;;
                    *)
                        printf 'test (2): the words of process %s do not hold -port %s\n' "$pid" "$port"
                        return 3
                        ;;
                esac
                case "$words" in
                    *" -read-only "*) ;;
                    *)
                        printf 'test (2): the words of process %s do not hold -read-only\n' "$pid"
                        return 3
                        ;;
                esac
                ;;
            3)
                for listening in "$port" "$((port + 1))"; do
                    if [ "$(lsof -nP -iTCP:"$listening" -sTCP:LISTEN -t 2>/dev/null | sort -u)" != "$pid" ]; then
                        printf 'test (3): process %s is not the only one that listens on port %s\n' "$pid" "$listening"
                        return 3
                    fi
                done
                ;;
            5)
                home="${ANDROID_AVD_HOME:-${ANDROID_USER_HOME:-$HOME/.android}/avd}"
                dir="$(cd -P "$home/$avd.avd" 2>/dev/null && pwd -P)"
                if [ -z "$dir" ] || ! lsof -nP -p "$pid" -Ffan 2>/dev/null | awk -v dir="$dir" '
                    /^f/ { fd = substr($0, 2) }
                    /^a/ { access = substr($0, 2) }
                    /^n/ { name = substr($0, 2); if (index(name, dir "/") == 1) { held++; if (access != "r" || fd !~ /^[0-9]+$/) bad++ } }
                    END { exit !(held > 0 && bad == 0) }'; then
                    printf 'test (5): process %s holds no file of %s for reading only, or holds one for writing\n' "$pid" "${dir:-the virtual device}"
                    return 3
                fi
                ;;
            6)
                listening="$(lsof -nP -iTCP:"$server_port" -sTCP:LISTEN -t 2>/dev/null | sort -u | tr '\n' ' ')"
                if [ "$listening" != "$(printf '%s\n%s\n' "$holder" "$server" | sort -u | tr '\n' ' ')" ]; then
                    printf 'test (6): the processes that listen on port %s are [%s], not the holder %s and the server %s\n' "$server_port" "$listening" "$holder" "$server"
                    return 3
                fi
                words=" $(ps -ww -o command= -p "$server" 2>/dev/null) "
                case "$words" in
                    *" -L acceptfd:"*" server nodaemon "*) ;;
                    *)
                        printf 'test (6): the words of process %s are not an adb server on a socket it was given\n' "$server"
                        return 3
                        ;;
                esac
                ;;
            7)
                if ! lsof -nP -iTCP:"$((port + 1))" -sTCP:ESTABLISHED -Fpn 2>/dev/null | awk -v emulator="$pid" -v server="$server" -v adb_port="$((port + 1))" '
                    /^p/ { process = substr($0, 2); processes++; seen[process] = 1 }
                    /^n/ { records[process]++; name[process] = substr($0, 2) }
                    END {
                        if (processes != 2 || !(emulator in seen) || !(server in seen) || emulator == server) exit 1
                        if (records[emulator] != 1 || records[server] != 1) exit 1
                        split(name[emulator], a, "->")
                        split(name[server], b, "->")
                        if (a[1] != "127.0.0.1:" adb_port || b[2] != "127.0.0.1:" adb_port) exit 1
                        if (a[2] != b[1] || a[2] !~ /^127\.0\.0\.1:[0-9]+$/) exit 1
                    }'; then
                    printf 'test (7): the connection to port %s is not one connection between process %s and the server %s\n' "$((port + 1))" "$pid" "$server"
                    return 3
                fi
                ;;
        esac
    done
    return 0
}
