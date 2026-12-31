#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Plays the rounds with this kr and with agents that need no account: `test-agents` of the plugins.
# usage: ci-rounds.sh <kr> [<opencode>]
# OpenCode is the real one, which is free software and takes any model: 2.7.0 or later.
set -eu
kr=$(realpath "$1")
opencode=${2:-$(command -v opencode || true)}
cd "$(dirname "$0")/.."

work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT
all=$(cargo metadata --format-version 1 --locked | jq -r '.packages[] | select(.name == "kr-plugins").manifest_path')
# cargo takes what lies in its own folder for unchanged, whatever commit it is of. The folder has the name
# of the commit there.
target=${CARGO_TARGET_DIR:-$PWD/target}/agents/$(basename "$(dirname "$all")")
cargo build --locked --manifest-path "$all" --target-dir "$target" -p kr-test-agents
mkdir -p "$work/bin" "$work/home/.local/bin"
cp "$target/debug/codex" "$work/bin/"
cp "$target/debug/claude" "$work/home/.local/bin/"
# The round then copies no account. The agent doesn't read what stands here.
echo 'model_provider = "none"' >"$work/provider.toml"

# One round beside the others: they wait more than they work. Two steps can't be played this way:
# Claude Code's `killed_midway`, which ends any `claude`, and Codex's `stopped_early`, which waits
# until no other Codex runs.
rounds=
play() { # name, command
    name=$1
    shift
    "$@" >"$work/$name.txt" 2>&1 &
    rounds="$rounds $name:$!"
}

if [ -x "$opencode" ]; then
    "$target/debug/model" >"$work/providers.json" &
    model=$!
    trap 'kill "$model" || true; rm -rf "${work:?}"' EXIT
    until [ -s "$work/providers.json" ]; do
        kill -0 "$model"
        sleep 0.1
    done
    play opencode env PATH="$(dirname "$(realpath "$opencode")"):$PATH" \
        KR_ROUND_OPENCODE_PROVIDERS="$work/providers.json" \
        python3 scripts/opencode-round.py "$kr" --model test/asks --only \
        talk,thinks,told,phone_allows,phone_denies,desk_allows,desk_shell,question,own_words,files,made,queue,queue_while_asked,stop,held,interrupt_compact,model,dialog,restart_while_asked,new_and_resume,server_dies,quit,plain,left_from_phone,started_from_phone,killed,long_one,early_words,picks_first,computer_restarts
fi

play codex env PATH="$work/bin:$PATH" KR_ROUND_CODEX_PROVIDER="$work/provider.toml" \
    python3 scripts/codex-round.py "$kr" --only \
    talk,phone_allows,phone_denies,desk_allows,desk_denies,question,queue,stop,held,edit,long_output,compact_and_review,restart_while_asked,new_and_resume,quit,resume_last,phone_quits,plain,server_dies,killed

# This one works in the home folder, so it gets one of its own.
play claude env HOME="$work/home" KR_ROUND_DISPOSABLE=1 python3 scripts/claude-round.py "$kr" \
    talk allow deny deny_say desk_yes desk_no question edits no_main interrupt queue \
    queue_while_asked queue_after no_pushary attach restart plan resume stream pickers compact \
    own_command printed limit init new_and_back suspend print_mode quit

bad=0
for round in $rounds; do
    wait "${round#*:}" || bad=1
    echo "== ${round%:*}"
    cat "$work/${round%:*}.txt"
done
if [ ! -x "$opencode" ]; then
    echo "There is no OpenCode here, so its round is left out."
    [ -z "${CI:-}" ] || bad=1
fi
exit "$bad"
