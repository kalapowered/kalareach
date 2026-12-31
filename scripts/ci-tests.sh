#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Runs the tests that these options of `cargo test` choose: the unit tests and each --test beside the
# others, because most tests wait for a shell or a program and leave the machine idle meanwhile. Each
# line says which of them it comes from.
# If a few fail, they run once more, one after the other: many follow a real shell or program by the
# clock, and a machine that a service lends can stand still for seconds. What passes only then is named
# in a warning, so that somebody finds out why.
# usage: ci-tests.sh --lib --bins --test 'p*' --test '[!acmp]*'
set -uo pipefail
logs=$(mktemp -d)
trap 'rm -rf "${logs:?}"' EXIT
# The conversations' tests have a program of their own, whose plugin the first test that needs it builds.
# All others wait for that, on a slow Mac for a minute. Begun now, it is there before they come.
if [[ " $* " == *" con"* ]]; then
    cargo build -q --release --locked --manifest-path crates/kr/tests/plugin/small/Cargo.toml \
        --target wasm32-unknown-unknown --target-dir "${CARGO_TARGET_DIR:-target}/tmp/plugins" &
fi
tests=(cargo test --workspace --locked --no-fail-fast)
all=("${tests[@]}" "$@")
parts=() units=
while [ $# -gt 0 ]; do
    case $1 in
    --lib | --bins) units="${units:+$units }$1" ;;
    --test) parts+=("$2") && shift ;;
    *) tests+=("$1") ;;
    esac
    shift
done
run() { # name, options
    local name=$1
    shift
    "${tests[@]}" "$@" 2>&1 | tee "$logs/${#ended[@]}" | while IFS= read -r line; do echo "$name | $line"; done
}
ended=()
# With no part named, all tests are one.
if [ -n "$units" ] || [ ${#parts[@]} = 0 ]; then
    # shellcheck disable=SC2086
    run "${units:-all}" $units &
    ended+=($!)
fi
for part in ${parts[@]+"${parts[@]}"}; do
    run "$part" --test "$part" &
    ended+=($!)
done
red=
for one in "${ended[@]}"; do wait "$one" || red=1; done
[ -n "$red" ] || exit 0

read -ra names <<<"$(sed -nE 's/^test ([^ ]+)( - .*)? \.\.\. FAILED$/\1/p' "$logs"/* | sort -u | tr '\n' ' ')"
sum() { awk '{ all += $1 } END { print all + 0 }'; }
count=$(sed -nE 's/^test result: FAILED\..* ([0-9]+) failed;.*/\1/p' "$logs"/* | sum)
# Many at once don't fail by chance. And a program that crashes names no test: it only counts as failed.
programs=$(sed -nE 's/^error: ([0-9]+) targets? failed:$/\1/p' "$logs"/* | sum)
if [ "$count" = 0 ] || [ "$count" -gt 5 ] || [ "${#names[@]}" != "$count" ] ||
    [ "$programs" != "$(cat "$logs"/* | grep -c '^test result: FAILED')" ]; then
    exit 1
fi

echo
echo "Once more, one after the other: ${names[*]}"
"${all[@]}" -- --exact --test-threads 1 "${names[@]}" || exit
echo "::warning title=Failed at first and passed alone::${names[*]}"
