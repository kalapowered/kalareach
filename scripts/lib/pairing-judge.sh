# shellcheck shell=bash
# shellcheck disable=SC2154 # the caller sets harness, platform and the log search's result, as said below
# The judge of the pairing script's files leg: whether the phone's pick of a picture and a file passed.
#
# Sourced by `scripts/e2e-pairing-device.sh`. The caller defines `say`, which prints a line to its log, and
# sets `harness` (the run's folder, holding `pick/test-files.txt` and the host's `uploaded-1.txt`), `platform`
# (`ios` or `android`) and the log search's result (`logs_searched`, `logs_found`, `log_problem`, `logs_kept`).
# It calls `judge_files <driver output>`, which prints a line `check=<name> ok=<1|0|not-run> ...` for each
# check and returns 0 only when every check passed.
#
# The record of what the leg made (`pairing-files.py`) says, for each file, its name, size and SHA-256. The
# host's own record (`uploaded-1.txt`, read from its transfer journal) says what the host verified and which
# session each upload and each draft that holds it are in, and the draft's and the binding's states. A check
# holds only when the host's record shows it: what the phone's screen shows is read beside it. A draft that
# holds a file says the file is kept with the draft; it does not say that an agent took it.

# What the host wrote in one of its files, on one line, or nothing when it wrote none.
host_file() { # <name>
    [ -f "$harness/$1" ] && tr -d '\n' <"$harness/$1"
}

# The value of one `key=value` word of a record line, or nothing.
record_value() { # <key> <record line>
    printf '%s\n' "$2" | /usr/bin/awk -v key="$1" '{ for (i = 2; i <= NF; i++) if (index($i, key "=") == 1) { print substr($i, length(key) + 2); exit } }'
}

pick_field() { # <kind: picture|file> <column: 2 name, 3 size, 4 SHA-256>
    /usr/bin/awk -v kind="$1" -v column="$2" '$1 == kind { print $column }' "$harness/pick/test-files.txt"
}

judge_picked() { # <kind: picture|file> <what to call it> <1 when the host keeps the name the leg gave the file> <session number>
    local kind="$1" what="$2" named="$3" session="$4" name size digest lines recorded id draft
    local records="$harness/uploaded-1.txt"
    name="$(pick_field "$kind" 2)"
    size="$(pick_field "$kind" 3)"
    digest="$(pick_field "$kind" 4)"
    lines="$(/usr/bin/awk -v digest="$digest" '$1 == "upload" && index($0, " verified=" digest " ") { print }' "$records" 2>/dev/null)"
    recorded="$(/usr/bin/awk '$1 == "upload" { printf "%s; ", $0 }' "$records" 2>/dev/null)"
    if [ "$(printf '%s' "$lines" | /usr/bin/grep -c .)" = 1 ] \
        && printf '%s\n' "$lines" | /usr/bin/grep -q -F " bytes=$size verified=$digest declared=$digest "; then
        say "check=the host verified $what whole: $size bytes and the SHA-256 of the one the leg made, as the phone declared it ok=1 detail=$lines"
    else
        say "check=the host verified $what whole: $size bytes and the SHA-256 of the one the leg made, as the phone declared it ok=0 detail=the host's uploads: ${recorded:-none}; expected $size bytes and $digest"
        bad=1
    fi
    if [ "$named" = 1 ]; then
        if printf '%s\n' "$lines" | /usr/bin/grep -q -F "upload name=$name "; then
            say "check=the host holds $what under the name the leg gave it ok=1 detail=$name"
        else
            say "check=the host holds $what under the name the leg gave it ok=0 detail=the host's uploads: ${recorded:-none}; expected $name"
            bad=1
        fi
    fi
    # The session of an upload is the one the host set when the file was bound to a draft, if the upload began
    # with none: it says which session's draft the file went to, not where the phone began it.
    if printf '%s\n' "$lines" | /usr/bin/grep -q -E " state=published session=$session( |\$)"; then
        say "check=the upload of $what is published and is recorded in the first host's session $session ok=1"
    else
        say "check=the upload of $what is published and is recorded in the first host's session $session ok=0 detail=${lines:-no upload of it}"
        bad=1
    fi
    # The draft that holds the file is found by the upload's own identifier, not by the file's name.
    id="$(record_value id "$lines")"
    draft=""
    [ -z "$id" ] || draft="$(/usr/bin/awk -v want="id=$id" '$1 == "draft" && $NF == want { print }' "$records" 2>/dev/null)"
    if [ -n "$draft" ] && [ "$(printf '%s\n' "$draft" | /usr/bin/grep -c .)" = 1 ] \
        && printf '%s\n' "$draft" | /usr/bin/grep -q -F "draft session=$session "; then
        say "check=the draft of the first host's session $session holds $what ok=1 detail=$draft"
    else
        say "check=the draft of the first host's session $session holds $what ok=0 detail=${draft:-no draft holds it}"
        bad=1
    fi
    # Open, and a binding that is recorded: the draft holds the file. A conflicted or orphaned draft is kept for
    # a retarget and is not the person's draft; a binding that is failed, unknown, or being offered
    # (`inserting`, `accepted_by_agent`) is a step this leg does not take, since it sends no prompt and no
    # agent is asked for the file.
    if [ -n "$draft" ] && [ "$(record_value state "$draft")" = open ] && [ "$(record_value binding "$draft")" = recorded ]; then
        say "check=the draft that holds $what is open and its binding is recorded (the file is kept with the draft; no agent has taken it) ok=1"
    else
        say "check=the draft that holds $what is open and its binding is recorded (the file is kept with the draft; no agent has taken it) ok=0 detail=${draft:-no draft holds it}"
        bad=1
    fi
}

judge_files() { # <driver output>
    local bad=0 check not_run="" uploads expected_uploads picture_named=0
    # A pick that could not be driven is said so by the driver, with its reason. It is not a pass: the leg
    # fails, and the line of its check says why.
    not_run="$(grep -F 'PAIRING-NOT-RUN' "$1" | head -n 1)"
    local checks=(
        "the phone is paired with the first host as an owner device"
        "the phone opened the first host's second session"
        "the page shows the picture as added to this draft"
    )
    if [ "$platform" = android ]; then
        checks=(
            "the library holds the leg's own picture and file and no other row that a picker lists"
            "${checks[@]}"
            "the system's photo picker listed one picture, the leg's own"
            "the system's file picker listed the leg's own picture and file and no other"
            "the page shows the file as added to this draft"
            "the host wrote what its transfer journal holds of the phone's two files"
        )
    else
        # Android's photo picker names a picture by its media id; the iOS picker keeps the file's own name.
        picture_named=1
        checks+=(
            "the phone chose the newest picture of the system's photo picker, the one the leg added last"
            "the host wrote what its transfer journal holds of the phone's files"
        )
        [ -n "$not_run" ] || checks+=(
            "the system's file picker listed the leg's own file, and the phone chose it"
            "the page shows the file as added to this draft"
        )
    fi
    for check in "${checks[@]}"; do
        if grep -q -F "PAIRING $check" "$1"; then
            say "check=$check ok=1"
        else
            say "check=$check ok=0 detail=$(grep -F "PAIRING-FAILED $check" "$1" | head -n 1 | cut -c 1-400 | grep . || echo "the driver did not report it")"
            bad=1
        fi
    done
    if [ -s "$harness/host-value.txt" ] && [ -s "$harness/paired.txt" ]; then
        say "check=the host showed its value and approved the phone as an owner device ok=1 detail=value $(host_file host-value.txt)"
    else
        say "check=the host showed its value and approved the phone as an owner device ok=0 detail=no record"
        bad=1
    fi
    if [ ! -e "$harness/uploaded-1.txt" ]; then
        say "check=the host's transfer journal holds the phone's uploads ok=0 detail=the host wrote no record of them"
        bad=1
    else
        judge_picked picture "the picture" "$picture_named" 2
        if [ -n "$not_run" ]; then
            say "check=the file chosen in Files arrived whole in the first host's second session ok=not-run detail=$not_run"
            bad=1
        else
            judge_picked file "the file" 1 2
        fi
        uploads="$(/usr/bin/awk '$1 == "upload"' "$harness/uploaded-1.txt" | /usr/bin/grep -c .)"
        if [ -n "$not_run" ]; then expected_uploads=1; else expected_uploads=2; fi
        if [ "$uploads" = "$expected_uploads" ]; then
            say "check=the host holds no upload of the phone but the leg's own ok=1 detail=$uploads uploads"
        else
            say "check=the host holds no upload of the phone but the leg's own ok=0 detail=$uploads uploads, expected $expected_uploads: $(/usr/bin/awk '$1 == "upload" { printf "%s; ", $0 }' "$harness/uploaded-1.txt")"
            bad=1
        fi
        # The record lists the drafts that hold a file: a draft with no file in it is not in it.
        if /usr/bin/awk '$1 == "draft" && $2 != "session=2" { found = 1 } END { exit found }' "$harness/uploaded-1.txt"; then
            say "check=no draft attachment of the phone in the host's record belongs to a draft in another session ok=1"
        else
            say "check=no draft attachment of the phone in the host's record belongs to a draft in another session ok=0 detail=$(/usr/bin/awk '$1 == "draft" && $2 != "session=2" { printf "%s; ", $0 }' "$harness/uploaded-1.txt")"
            bad=1
        fi
    fi
    if [ "$logs_searched" -ge 1 ] && [ "$logs_found" = 0 ] && [ -z "$log_problem" ]; then
        say "check=no log holds an invitation's text or secret ok=1 detail=$logs_searched log read whole"
    else
        say "check=no log holds an invitation's text or secret ok=0 detail=searched $logs_searched, found $logs_found${log_problem:+, $log_problem}${logs_kept:+; the log that held one is kept whole, for the person to read, at${logs_kept} (the folder and its files are for the account that ran this alone): remove it when read}"
        bad=1
    fi
    return "$bad"
}
