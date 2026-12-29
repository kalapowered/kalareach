#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# The plugins that come inside kr are a copy of the plugins repository at one commit, in
# crates/kr/plugins. The number of the set is the number of commits up to there, the same as the
# signed list gets.
#
#   scripts/plugins-sync.sh <plugins repository>   copies it as it stands
#   scripts/plugins-sync.sh --check                fetches that commit and compares, for CI
set -eu
repository=https://github.com/kalapowered/kalareach-plugins
into=$(cd "$(dirname "$0")/.." && pwd)/crates/kr/plugins

copy() { # from into
    mkdir -p "$2"
    cp "$1"/*.toml "$2/"
    git -C "$1" rev-list --count HEAD >"$2/SERIAL"
    git -C "$1" rev-parse HEAD >"$2/COMMIT"
}

case ${1:-} in
--check)
    there=$(mktemp -d)
    trap 'rm -rf "${there:?}"' EXIT
    git clone --quiet "$repository" "$there/repository"
    git -C "$there/repository" checkout --quiet "$(cat "$into/COMMIT")"
    git -C "$there/repository" merge-base --is-ancestor HEAD origin/main || {
        echo "the commit in crates/kr/plugins/COMMIT isn't on the main branch" >&2
        exit 1
    }
    copy "$there/repository" "$there/copy"
    diff -r "$there/copy" "$into" || {
        echo "crates/kr/plugins differs from the plugins repository. Change the files there." >&2
        exit 1
    }
    ;;
'' | -*)
    echo "usage: scripts/plugins-sync.sh <plugins repository> | --check" >&2
    exit 2
    ;;
*)
    from=$(cd "$1" && pwd)
    [ -z "$(git -C "$from" status --porcelain)" ] || {
        echo "$from has changes that aren't committed" >&2
        exit 1
    }
    rm -rf "${into:?}"
    copy "$from" "$into"
    echo "set $(cat "$into/SERIAL")"
    ;;
esac
