#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Plays the rounds with this kr and with agents that need no account: `test-agents` of the plugins.
# usage: ci-rounds.sh <kr>
set -eu
kr=$(realpath "$1")
cd "$(dirname "$0")/.."

work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT
all=$(cargo metadata --format-version 1 --locked | jq -r '.packages[] | select(.name == "kr-plugins").manifest_path')
target=${CARGO_TARGET_DIR:-$PWD/target}/agents
cargo build --locked --manifest-path "${all%/all/*}/Cargo.toml" --target-dir "$target" -p kr-test-agents
mkdir -p "$work/bin" "$work/home/.local/bin"
cp "$target/debug/codex" "$work/bin/"
cp "$target/debug/claude" "$work/home/.local/bin/"
# The round then copies no account. The agent doesn't read what stands here.
echo 'model_provider = "none"' >"$work/provider.toml"

PATH="$work/bin:$PATH" KR_ROUND_CODEX_PROVIDER="$work/provider.toml" \
    python3 scripts/codex-round.py "$kr" --only \
    talk,phone_allows,phone_denies,desk_allows,desk_denies,question,queue,stop,held,edit,long_output,compact_and_review,restart_while_asked,new_and_resume,quit,resume_last,phone_quits,plain,server_dies,killed

# This one works in the home folder, so it gets one of its own.
HOME="$work/home" KR_ROUND_DISPOSABLE=1 python3 scripts/claude-round.py "$kr" \
    talk allow deny deny_say desk_yes desk_no question edits no_main interrupt queue \
    queue_while_asked queue_after no_pushary attach restart plan resume stream pickers compact \
    own_command printed init new_and_back suspend print_mode quit
