#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Builds and tests everything here with the plugins in a folder of yours, instead of the commit of
# kalareach-plugins that Cargo.toml names.
#
#   scripts/plugins-local.sh ../kalareach-plugins    # from now on
#   scripts/plugins-local.sh                         # no longer
#
# It changes .cargo/config.toml and the lock files. Those changes don't belong in a commit.
set -eu
plugins=
[ $# = 0 ] || plugins=$(cd "$1" && pwd -P)
cd "$(dirname "$0")/.."
config=.cargo/config.toml
own=$(sed '/^# By scripts\/plugins-local\.sh/,$d' "$config")
if [ -n "$plugins" ]; then
    # Cargo's paths there count from the folder above it.
    patch=$(sed "/^#/d; s|path = \"|&$plugins/|" "$plugins/.cargo/kalareach.toml")
    own="$own

# By scripts/plugins-local.sh, which also takes it out again. Not for a commit.
$patch"
fi
printf '%s\n' "$own" >"$config"

# Changes no more of the lock files than it has to.
for file in $(git grep -l 'kalapowered/kalareach-plugins"' -- Cargo.toml '*/Cargo.toml'); do
    cargo metadata --quiet --format-version 1 --manifest-path "$file" >/dev/null
done
git status --short
