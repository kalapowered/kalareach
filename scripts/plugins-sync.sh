#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Takes the plugins of another commit of kalareach-plugins: writes it into every Cargo.toml that names
# that repository, brings the lock files and the lists of licences up to it, and writes the hash of each
# module into crates/kr/plugins.sums.
#
#   scripts/plugins-sync.sh [<commit>]            # without one, the newest that passed its check
#   scripts/plugins-sync.sh <commit> <folder>     # with modules that its build.sh made on 64-bit Linux
#
# Without a folder it takes the modules that GitHub built, which needs `gh` and a login. The gate
# builds them again and compares.
set -eu
cd "$(dirname "$0")/.."
name=kalapowered/kalareach-plugins
die() {
    echo "plugins-sync: $*" >&2
    exit 1
}

work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT
git clone -q --bare "https://github.com/$name" "$work/plugins"
whole() { git -C "$work/plugins" rev-parse --verify --quiet "$1^{commit}" || die "there is no commit $1"; }
commit=${1:+$(whole "$1")}
modules=${2:-$work/modules}
if [ $# -lt 2 ]; then
    passed=$(gh run list -R "$name" --workflow check.yml --event push --branch main --status success \
        ${commit:+--commit "$commit"} --limit 1 --json databaseId,headSha --jq '.[] | "\(.databaseId) \(.headSha)"')
    [ -n "$passed" ] || die "no check has passed${commit:+ at $commit}"
    commit=${passed#* }
    gh run download "${passed% *}" -R "$name" --name plugins --dir "$modules"
fi
git -C "$work/plugins" merge-base --is-ancestor "$commit" main || die "$commit isn't on its main"

# Each plugin that is code, and nothing else: a build that stopped half way leaves some out.
files=$(git -C "$work/plugins" ls-tree -r --name-only "$commit")
for id in $(echo "$files" | sed -n 's|^\([^/]*\)/Cargo\.toml$|\1|p'); do
    ! echo "$files" | grep -qxF "$id/$id.toml" || echo "$id.wasm"
done | sort >"$work/wanted"
(cd "$modules" && ls -- *.wasm) | sort | diff "$work/wanted" - >&2 || die "these aren't the modules of $commit"
sums=$(cd "$modules" && sha256sum ./*.wasm)
echo "$sums" | sed 's|\./||' >crates/kr/plugins.sums

for file in $(git grep -l "$name\", rev = " -- Cargo.toml '*/Cargo.toml'); do
    sed "s|\($name\", rev = \"\)[^\"]*|\1$commit|" "$file" >"$work/toml"
    cat "$work/toml" >"$file"
    # Changes no more of its lock file than it has to.
    cargo metadata --format-version 1 --manifest-path "$file" >/dev/null
done
now=$(scripts/plugins-rev.sh)
[ "$now" = "$commit" ] || die "everything names $now now, instead of $commit"
# What the plugins are built from is in these lists too.
scripts/kr-licences.py
apps/ios/licences.py
# And the demo of the apps shows their buttons.
scripts/demo-rows.py
git status --short
