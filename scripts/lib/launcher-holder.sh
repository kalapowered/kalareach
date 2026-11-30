# shellcheck shell=bash
# shellcheck disable=SC2034
# How a script runs the web repository's local deployment driver (`local-restore.mjs`) for the
# deployments it starts, and how it ends them and removes the folder they lived in.
#
# A `start` or a `prepare` is a launcher: with the driver's holding form it stays in the foreground for
# as long as its deployment serves, prints one line with `origin` when the deployment answers (the
# line carries `"holder":true`), and prints a last line, `ended`, once everything of the deployment
# is ended. The driver's earlier form prints one line with `origin`, no `holder`, and exits 0. These
# functions work with both, and never pass `--held` and never ask the driver to remove anything.
#
# Source this file, then, in the script's own shell (never inside `$(...)`, a pipeline or a
# subshell: the launcher is a job of that shell and `jobs` has to see it):
#
#   launcher_start NAME OUTPUT ERRORS COMMAND...
#       runs the launcher in the background with its standard output in the file OUTPUT and its
#       standard error appended to the file ERRORS, and waits for the first line of OUTPUT. Succeeds
#       when that line holds `origin` (it is then in launcher_answer). Fails, and says why in
#       launcher_why, when the first line holds `error` or anything else but `origin`, when the
#       launcher is gone and the file, read once more after that, still has no line, and when
#       KR_LAUNCHER_READY_SECONDS (300) pass first. The launcher stays registered whatever happens.
#   launcher_end NAME
#       after the caller's own `stop`: within ONE deadline of KR_LAUNCHER_END_SECONDS (120) the launcher
#       has printed its last line (`ended`, an `error`, or any line without `holder`), and then its job
#       is gone. Only then `wait`. Fails, and says why in launcher_why, when the deadline passes (the
#       reason names the launcher's output file) and when the launcher is gone after a last line that
#       says it still held. A launcher that is gone and never printed a line did not hold anything.
#   launcher_end_all, launcher_all_gone
#       the same for every launcher this shell started, and whether every one is gone. When one fails,
#       launcher_why keeps its reason, and every later one adds its own.
#   launcher_identity FOLDER, launcher_remove_own_folder FOLDER IDENTITY
#       the device and inode of a folder (`dev:ino`), and its removal: only the folder whose identity
#       is the one recorded right after the script made it with `mktemp -d`.
#
# The launcher's number, `$!`, is used for `wait` and to find the job in `jobs -r -p`, and for nothing
# else: no signal is ever sent to it. A launcher's output is read only by its complete JSON lines, and
# is never printed by these functions.

launcher_names=()
launcher_pids=()
launcher_logs=()
launcher_gone=()
launcher_first=""
launcher_last=""
launcher_answer=""
launcher_why=""

# The device and the inode of a folder, as `dev:ino`, or nothing when they cannot be read.
launcher_identity() { # <folder>
    local identity
    identity="$(stat -c '%d:%i' "$1" 2>/dev/null)" || identity="$(stat -f '%d:%i' "$1" 2>/dev/null)" || identity=""
    case "$identity" in
        '' | *[!0-9:]* | :* | *: | *:*:*) identity="" ;;
    esac
    printf '%s' "$identity"
}

# Removes a folder that this script made, and only that folder: it is a folder and not a link, and its
# device and inode are the ones recorded right after `mktemp -d` made it. The removal reads no holder
# of a file in the folder: a process outside the launcher's group that holds one (a `setsid`
# descendant, a person's `sqlite3`) loses it.
launcher_remove_own_folder() { # <folder> <identity>
    local folder="$1" identity="$2"
    [ -n "$identity" ] && [ -d "$folder" ] && [ ! -L "$folder" ] || return 1
    [ "$(launcher_identity "$folder")" = "$identity" ] || return 1
    /bin/rm -rf "${folder:?}"
}

# Whether this shell's table of jobs lists the job with this number as running.
launcher_alive() { # <number>
    local each
    while IFS= read -r each; do
        [ "$each" != "$1" ] || return 0
    done <<<"$(jobs -r -p)"
    return 1
}

# The first and the last complete line of the file that is a JSON object. A line without its newline
# is still being written and is not read.
launcher_read() { # <file>
    local line
    launcher_first=""
    launcher_last=""
    [ -r "$1" ] || return 0
    while IFS= read -r line; do
        case "$line" in
            '{'*) ;;
            *) continue ;;
        esac
        [ -n "$launcher_first" ] || launcher_first="$line"
        launcher_last="$line"
    done <"$1"
    return 0
}

launcher_has() { # <line> <member as it is printed, such as "origin":>
    case "$1" in
        *"$2"*) return 0 ;;
    esac
    return 1
}

# A bound in seconds from the variable, or the default when it is not a number.
launcher_bound() { # <variable name> <default>
    local value="${!1:-}"
    case "$value" in
        '' | *[!0-9]*) value="$2" ;;
    esac
    printf '%s' "$value"
}

launcher_start() { # <name> <output> <errors> <command...>
    local name="$1" output="$2" errors="$3" index deadline gone
    shift 3
    launcher_answer=""
    launcher_why=""
    index="${#launcher_names[@]}"
    "$@" >"$output" 2>>"$errors" &
    launcher_names[index]="$name"
    launcher_pids[index]="$!"
    launcher_logs[index]="$output"
    launcher_gone[index]=""
    deadline=$((SECONDS + $(launcher_bound KR_LAUNCHER_READY_SECONDS 300)))
    while :; do
        # The launcher is looked at before the file is read: a launcher seen gone, and a file that
        # still holds no line after that, is a launcher that ended without one.
        gone=""
        launcher_alive "${launcher_pids[index]}" || gone=1
        launcher_read "$output"
        if [ -n "$launcher_first" ]; then
            break
        fi
        if [ -n "$gone" ]; then
            launcher_why="the launcher of $name ended before it printed a line"
            return 1
        fi
        if [ "$SECONDS" -ge "$deadline" ]; then
            launcher_why="the launcher of $name printed no line within its time (its output is in $output)"
            return 1
        fi
        sleep 0.2
    done
    if launcher_has "$launcher_first" '"error":'; then
        launcher_why="the launcher of $name failed"
        return 1
    fi
    if ! launcher_has "$launcher_first" '"origin":'; then
        launcher_why="the first line of the launcher of $name does not name an origin"
        return 1
    fi
    launcher_answer="$launcher_first"
    return 0
}

launcher_end() { # <name>
    local name="$1" index found="" deadline gone
    for ((index = 0; index < ${#launcher_names[@]}; index++)); do
        if [ "${launcher_names[index]}" = "$name" ] && [ -z "${launcher_gone[index]}" ]; then
            found=1
            break
        fi
    done
    launcher_why=""
    [ -n "$found" ] || return 0
    deadline=$((SECONDS + $(launcher_bound KR_LAUNCHER_END_SECONDS 120)))
    # Its last line first: `ended`, an `error`, or a line that does not say the launcher holds.
    while :; do
        gone=""
        launcher_alive "${launcher_pids[index]}" || gone=1
        launcher_read "${launcher_logs[index]}"
        if [ -n "$launcher_last" ] && {
            launcher_has "$launcher_last" '"ended":' || launcher_has "$launcher_last" '"error":' ||
                ! launcher_has "$launcher_last" '"holder":true'
        }; then
            break
        fi
        if [ -n "$gone" ]; then
            launcher_gone[index]=1
            if [ -n "$launcher_last" ]; then
                launcher_why="the launcher of $name ended without its last line"
                wait "${launcher_pids[index]}" 2>/dev/null || :
                return 1
            fi
            wait "${launcher_pids[index]}" 2>/dev/null || :
            return 0
        fi
        if [ "$SECONDS" -ge "$deadline" ]; then
            launcher_why="the launcher of $name printed no last line within its time (its output is in ${launcher_logs[index]})"
            return 1
        fi
        sleep 0.2
    done
    # Then its job: gone from the table, and only then `wait`.
    while launcher_alive "${launcher_pids[index]}"; do
        if [ "$SECONDS" -ge "$deadline" ]; then
            launcher_why="the launcher of $name was still running at its deadline (its output is in ${launcher_logs[index]})"
            return 1
        fi
        sleep 0.2
    done
    launcher_gone[index]=1
    wait "${launcher_pids[index]}" 2>/dev/null || :
    return 0
}

# Ends every launcher this shell started, each within its own deadline. Fails when any did not end,
# and then launcher_why holds the reason of each that did not.
launcher_end_all() {
    local index ok=0 why=""
    for ((index = 0; index < ${#launcher_names[@]}; index++)); do
        if ! launcher_end "${launcher_names[index]}"; then
            ok=1
            why="${why:+$why; }$launcher_why"
        fi
    done
    launcher_why="$why"
    return "$ok"
}

# Whether every launcher this shell started has been seen gone.
launcher_all_gone() {
    local index
    for ((index = 0; index < ${#launcher_names[@]}; index++)); do
        [ -n "${launcher_gone[index]}" ] || return 1
    done
    return 0
}
