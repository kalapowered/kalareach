#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Runs one test of the package kr over and over, four at once, and shows what each failure says.
#
#   scripts/again.sh <rounds> '--test conversation pico_is_started'
set -uo pipefail

usage="usage: scripts/again.sh <rounds> '<what cargo test wants, the name of the test last>'"
rounds=${1:?$usage}
read -ra words <<<"${2:?$usage}"
name=${words[${#words[@]} - 1]}
where=("${words[@]:0:${#words[@]}-1}")
cd "$(dirname "$0")/.." || exit 1

cargo test -p kr --locked --no-run "${where[@]}" || exit 1
said=$(mktemp -d)
failed=0
for round in $(seq "$rounds"); do
    tries=()
    for try in 1 2 3 4; do
        cargo test -p kr --locked "${where[@]}" -- --nocapture "$name" >"$said/$try" 2>&1 &
        tries+=($!)
    done
    for try in 1 2 3 4; do
        if ! wait "${tries[try - 1]}"; then
            failed=$((failed + 1))
            echo "== round $round, try $try"
            cat "$said/$try"
        fi
    done
done
echo "$failed of $((rounds * 4)) failed"
[ "$failed" = 0 ]
