# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# shellcheck shell=bash
#
# Fetches the plugins that a commit of this repository names, for the release scripts. They have a
# repository of their own: Cargo.toml says which commit of it, and crates/kr/plugins.sums has the hash
# of each module that comes of that.
#
# Takes $repo, $commit and $WORK. Leaves $plugins, a bare copy of that repository, and $plugins_commit.

: "${repo:?}" "${commit:?}" "${WORK:?}"
pinned() { git -C "$repo" show "$commit:Cargo.toml" | sed -n "s/^kr-plugins = {.* $1 = \"\([^\"]*\)\".*/\1/p"; }
plugins=$WORK/plugins.git
plugins_from=$(pinned git)
plugins_commit=$(pinned rev)
[ -n "$plugins_from" ] && [ -n "$plugins_commit" ] || { echo "Cargo.toml of $commit names no commit of the plugins" >&2; exit 1; }
[ -d "$plugins" ] || git init -q --bare "$plugins"
git -C "$plugins" fetch -q "$plugins_from" '+main:main'
git -C "$plugins" merge-base --is-ancestor "$plugins_commit" main ||
    { echo "the main branch of $plugins_from doesn't have $plugins_commit" >&2; exit 1; }
