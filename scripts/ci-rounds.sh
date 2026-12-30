#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Plays the rounds with this kr and with agents that need no account: plugins/test-agents.
# usage: ci-rounds.sh <kr>
set -eu
kr=$(realpath "$1")
cd "$(dirname "$0")/.."

work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/plugins/target}"
cargo build --locked --manifest-path plugins/Cargo.toml -p kr-test-agents
mkdir "$work/bin"
cp "$CARGO_TARGET_DIR/debug/codex" "$work/bin/"
# The round then copies no account. The agent doesn't read what stands here.
echo 'model_provider = "none"' >"$work/provider.toml"

PATH="$work/bin:$PATH" KR_ROUND_CODEX_PROVIDER="$work/provider.toml" \
    python3 scripts/codex-round.py "$kr" --only \
    talk,phone_allows,phone_denies,desk_allows,desk_denies,question,queue,stop,held,edit,long_output,compact_and_review,restart_while_asked,new_and_resume,quit,resume_last,phone_quits,plain,server_dies,killed
