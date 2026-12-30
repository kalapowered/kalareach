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
mkdir "$work/bin"
cp "$target/debug/codex" "$work/bin/"
# The round then copies no account. The agent doesn't read what stands here.
echo 'model_provider = "none"' >"$work/provider.toml"

PATH="$work/bin:$PATH" KR_ROUND_CODEX_PROVIDER="$work/provider.toml" \
    python3 scripts/codex-round.py "$kr" --only \
    talk,phone_allows,phone_denies,desk_allows,desk_denies,question,queue,stop,held,edit,long_output,compact_and_review,restart_while_asked,new_and_resume,quit,resume_last,phone_quits,plain,server_dies,killed
