#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Runs the tests that these options of `cargo test` choose. If a few fail, they run once more, one after
# the other: many follow a real shell or program by the clock, and a machine that a service lends can
# stand still for seconds. What passes only then is named in a warning, so that somebody finds out why.
# usage: ci-tests.sh --test 'con*'
set -uo pipefail
log=$(mktemp)
trap 'rm -f "${log:?}"' EXIT
# The conversations' tests have a program of their own, whose plugin the first test that needs it builds.
# All others wait for that, on a slow Mac for a minute. Begun now, it is there before they come.
if [[ " $* " == *" con"* ]]; then
    cargo build -q --release --locked --manifest-path crates/kr/tests/plugin/small/Cargo.toml \
        --target wasm32-unknown-unknown --target-dir "${CARGO_TARGET_DIR:-target}/tmp/plugins" &
fi
tests=(cargo test --workspace --locked --no-fail-fast "$@")
"${tests[@]}" 2>&1 | tee "$log" && exit

read -ra names <<<"$(sed -nE 's/^test ([^ ]+)( - .*)? \.\.\. FAILED$/\1/p' "$log" | sort -u | tr '\n' ' ')"
count=$(sed -nE 's/^test result: FAILED\..* ([0-9]+) failed;.*/\1/p' "$log" | awk '{ all += $1 } END { print all + 0 }')
# Many at once don't fail by chance. And a program that crashes names no test: it only counts as failed.
programs=$(sed -nE 's/^error: ([0-9]+) targets? failed:$/\1/p' "$log")
if [ "$count" = 0 ] || [ "$count" -gt 5 ] || [ "${#names[@]}" != "$count" ] ||
    [ "$programs" != "$(grep -c '^test result: FAILED' "$log")" ]; then
    exit 1
fi

echo
echo "Once more, one after the other: ${names[*]}"
"${tests[@]}" -- --exact --test-threads 1 "${names[@]}" || exit
echo "::warning title=Failed at first and passed alone::${names[*]}"
