#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# kr must not grow while a program prints. Which malloc the static Linux program gets depends on what
# linked it: with the one that Zig 0.16 and later bring, the main process and the windows grew
# without end.
#
#   release/test/memory.sh <kr for Linux x86_64>
#
# It runs on $BUILD_HOST in a container, set up as a person would have it, with a window in which a
# program prints without end, and takes three minutes. Both processors are linked alike, and an
# emulated one prints too slowly to tell, so only x86_64 is tried. It needs $KR_RELEASE_CONFIG for
# the build machine, see release.sh.

set -euo pipefail

[ $# -eq 1 ] || { sed -n 's/^# \{3\}//p' "$0"; exit 2; }
# shellcheck source=/dev/null
. "${KR_RELEASE_CONFIG:-$HOME/.config/kalareach-release.env}"
: "${BUILD_HOST:?}" "${BUILD_DIR:?}"

# Of this run alone: two releases may be checked at once.
box=kr-memory-test-$$
remote=$BUILD_DIR/memory-test-$$
# The names are of this computer, so they are filled in here.
# shellcheck disable=SC2029
ssh "$BUILD_HOST" "rm -rf '${remote:?}' && mkdir -p '$remote'"
scp -q "$1" "$BUILD_HOST:$remote/kr"

# shellcheck disable=SC2029
ssh "$BUILD_HOST" "bash -s -- '$remote' '$box'" <<'EOF'
set -euo pipefail
remote=$1
box=$2
engine=$(command -v podman || command -v docker) || { echo "no podman or docker here"; exit 1; }
trap '"$engine" rm -f $box >/dev/null 2>&1 || true; rm -rf "${remote:?}"' EXIT

# A line for each process of kr: what it is, its number, its memory in kB, and its processor time.
cat >"$remote/sample.sh" <<'SH'
for p in /proc/[0-9]*; do
    line=$(tr '\0' ' ' 2>/dev/null <$p/cmdline) || continue
    case $line in
        *"kr main " | *"kr main --watched ") what=main ;;
        *"kr hold ") what=holder ;;
        "kr " | *"/kr ") what=window ;;
        *) continue ;;
    esac
    stat=$(cat $p/stat 2>/dev/null) || continue
    set -- ${stat##*) }
    kb=$(sed -n 's/^VmRSS:[^0-9]*\([0-9]*\).*/\1/p' $p/status 2>/dev/null)
    # One that is just ending has no memory to tell of.
    if [ -n "$kb" ]; then echo "$what ${p#/proc/} $kb $((${12} + ${13}))"; fi
done
SH

"$engine" rm -f $box >/dev/null 2>&1 || true
"$engine" run -d --init --name $box --platform linux/amd64 --network none -v "$remote:/test:ro" \
    docker.io/library/debian:trixie sleep 600 >/dev/null
inside() { "$engine" exec -w /root -e HOME=/root -e SHELL=/bin/bash -e TERM=xterm-256color "$@"; }
# Setup writes the lines that tell kr where a command begins, which is part of what runs while one
# prints. It then waits for a server, which there is none of here.
inside $box sh -c 'cp /test/kr /tmp/kr && timeout 20 /tmp/kr setup </dev/null >/dev/null 2>&1; grep -q kalareach .bashrc' ||
    { echo "FAILED: kr setup wrote no lines into .bashrc"; exit 1; }
inside -d $box sh -c \
    "(sleep 5; printf 'while :; do seq 1 1000000; done\r'; sleep 600) | script -qfc 'stty cols 100 rows 32; exec .kalareach/bin/kr' /dev/null >/dev/null 2>&1"
sleep 60
# The main process must have seen the command begin, or what it does with the output isn't tried.
inside $box .kalareach/bin/kr status | grep -q 'do seq 1' ||
    { echo "FAILED: the main process does not see the command"; inside $box .kalareach/bin/kr status; exit 1; }
early=$(inside $box sh /test/sample.sh)
sleep 120
late=$(inside $box sh /test/sample.sh)

# What a process holds settles within the first minute, and a leak shows as megabytes after that:
# the one that this is here for added 15 MB to the main process in these two.
printf '%s\n--\n%s\n' "$early" "$late" | awk '
    $1 == "--" { late = 1; next }
    !late { pid[$1] = $2; early[$1] = $3; ticks[$1] = $4; next }
    { same[$1] = pid[$1] == $2; after[$1] = $3; used[$1] = $4 - ticks[$1] }
    END {
        split("main window holder", all)
        for (n = 1; n <= 3; n++) {
            what = all[n]
            if (!same[what]) { print what ": FAILED, it did not run all along"; failed = 1; continue }
            printf "%s: %.1f MB after one minute, %.1f after three, %.0f s of processor time between\n",
                what, early[what] / 1024, after[what] / 1024, used[what] / 100
            if (after[what] - early[what] > 8192) { print what ": FAILED, it grew"; failed = 1 }
        }
        # The holder passes on all that is printed. It takes more than a whole processor for this: with
        # less than a third, too little was printed to see a leak.
        if (used["holder"] < 4000) { print "FAILED: too little was printed to tell"; failed = 1 }
        if (!failed) print "ok"
        exit failed
    }'
EOF
