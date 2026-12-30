#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Says which commit of kalareach-plugins everything here is built from. Fails unless each Cargo.toml that
# names that repository has a lock file with that one commit, by its whole number, and unless nothing
# comes from any other repository. Cargo builds what the lock files say, and with --locked it refuses a
# Cargo.toml that says something else.
# usage: plugins-rev.sh [<commit of this repository>]
set -eu
cd "$(dirname "$0")/.."
at=${1:-}
from=https://github.com/kalapowered/kalareach-plugins
die() {
    echo "plugins-rev: $*" >&2
    exit 1
}
if [ -n "$at" ]; then all=$(git ls-tree -r --name-only "$at"); else all=$(git ls-files); fi
named() { echo "$all" | grep -E "(^|/)$1\$" || true; }
show() { if [ -n "$at" ]; then git show "$at:$1"; else cat "$1"; fi; }

# Each text is read on its own, because a failure inside a pipe or a test would go unseen.
rev=
for lock in $(named 'Cargo\.lock'); do
    text=$(show "$lock")
    for source in $(echo "$text" | sed -n 's/^source = "git+\(.*\)"$/\1/p' | sort -u); do
        one=${source##*#}
        [ "$source" = "$from?rev=$one#$one" ] || die "$lock takes something from $source"
        [ "${#one}" = 40 ] || die "$lock names a commit by half: $one"
        [ "${rev:=$one}" = "$one" ] || die "$lock has $one, and another one has $rev"
    done
done
[ -n "$rev" ] || die "no lock file names a commit of the plugins"
for toml in $(named 'Cargo\.toml'); do
    text=$(show "$toml")
    case $text in *"$from\""*) ;; *) continue ;; esac
    lock=${toml%toml}lock
    text=$(show "$lock") || die "$toml names the plugins and has no $lock"
    case $text in *"$from?rev=$rev#$rev\""*) ;; *) die "$toml names the plugins, and $lock doesn't" ;; esac
done
echo "$rev"
