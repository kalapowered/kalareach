#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Signs the plugins repository as the list that machines fetch between releases, and publishes it,
# with the modules of those that are code. It runs on a Mac that has the keys, with the settings of
# release.sh.
#
#   release/plugins.sh [--channel test|stable] [--dry-run] <plugins repository>
#
# Only a commit that is on the main branch of the plugins repository is published, and only modules
# that GitHub built from it too. A stable list is also the test list. --dry-run makes and signs the
# lists, and publishes nothing.

set -euo pipefail

die() { printf 'plugins: %s\n' "$*" >&2; exit 1; }

usage="usage: release/plugins.sh [--channel test|stable] [--dry-run] <plugins repository>"
channel=test dry_run='' from=''
while [ $# -gt 0 ]; do
    case $1 in
        --channel) channel=${2:?"$usage"}; shift ;;
        --dry-run) dry_run=1 ;;
        -*) die "$usage" ;;
        *) from=$1 ;;
    esac
    shift
done
case $channel in test | stable) ;; *) die "the channel is test or stable" ;; esac
[ -n "$from" ] || die "$usage"
from=$(cd "$from" && pwd)

repo=$(cd "$(dirname "$0")/.." && pwd)
config=${KR_RELEASE_CONFIG:-$HOME/.config/kalareach-release.env}
[ -r "$config" ] || die "no settings at $config"
# shellcheck source=/dev/null
. "$config"
: "${WORK:?}" "${SIGNING_KEY:?}" "${BUCKET:?}" "${WRANGLER:?}" "${BUILD_HOST:?}" "${BUILD_DIR:?}"
export BUILD_HOST BUILD_DIR BUILD_SETUP
downloads=$(sed -n 's/^pub const DOWNLOADS: &str = "\(.*\)";$/\1/p' "$repo/brand/src/lib.rs")
[ -n "$downloads" ] || die "no downloads address in brand/"

public_key() { openssl pkey -in "$SIGNING_KEY" -pubout -outform DER | tail -c 32 | od -An -v -tx1 | tr -d ' \n'; }
grep -q "\"$(public_key)\"" "$repo/brand/src/lib.rs" ||
    die "the signing key isn't one of the keys built into kr, so machines would refuse the list"

[ -z "$(git -C "$from" status --porcelain)" ] || die "$from has changes that aren't committed"
commit=$(git -C "$from" rev-parse HEAD)
# Its number counts the commits before it, so all of them have to be here.
[ "$(git -C "$from" rev-parse --is-shallow-repository)" = false ] || die "$from is a shallow clone"
on_github=kalapowered/kalareach-plugins
if [ -z "$dry_run" ]; then
    case $(git -C "$from" remote get-url origin) in
        *[:/]"$on_github" | *[:/]"$on_github".git) ;;
        *) die "publish from a clone of github.com/$on_github" ;;
    esac
    git -C "$from" fetch -q origin main
    git -C "$from" rev-list --first-parent origin/main | grep -x "$commit" >/dev/null ||
        die "only commits on main are published"
fi
# Its number is the number of commits up to it, as for the copy inside kr.
serial=$(git -C "$from" rev-list --count "$commit")

exec 9>"$WORK/plugins.lock"
lockf -s -t 0 9 || die "another list of plugins is being made"
out=$WORK/plugins
rm -rf "${out:?}"
mkdir -p "$out/files"
"$repo/release/plugin-modules.sh" "$from" "$commit" "$out/files"
# Two computers that got the same from the same sources.
run=$(gh run list -R "$on_github" --commit "$commit" --workflow check.yml --status success --json databaseId --jq '.[0].databaseId // empty')
if [ -n "$run" ]; then
    gh run download "$run" -R "$on_github" -n plugins -D "$out/github"
    diff -r "$out/github" "$out/files" || die "GitHub got other modules from this commit"
elif [ -z "$dry_run" ]; then
    die "GitHub hasn't checked $commit"
fi
# Those that need no code. Only what is committed, and nothing that git ignores.
git -C "$from" archive "$commit" programs | tar -x -C "$out"
# A link would be read as whatever it points at on this Mac.
[ -z "$(find "$out/programs" -type l)" ] || die "the plugins have to be ordinary files"
cp "$out"/programs/*.toml "$out/files/"
kr() { CARGO_TARGET_DIR="${RELEASE_TARGET:-$WORK/target}" ${BUILD_WRAPPER:-} cargo run --locked --quiet -p kr -- "$@"; }
# As strictly as a person's kr reads it.
(cd "$repo" && kr plugins check "$out/files") || die "the plugins aren't ready"
(cd "$repo" && kr plugins pack "$out/files" "$out") >"$out/contents" || die "the plugins aren't ready"

# The signature is the first line, the signed bytes are the rest.
sign() { # body out
    { openssl pkeyutl -sign -inkey "$SIGNING_KEY" -rawin -in "$1" | base64 | tr -d '\n'; printf '\n'; cat "$1"; } >"$2"
}
put() { # name type
    $WRANGLER r2 object put "$BUCKET/$1" --file "$out/$1" --content-type "$2" --remote >"$out/put.log" 2>&1 ||
        { tail -20 "$out/put.log" >&2; die "couldn't upload $1"; }
    echo "  $1"
}

channels=$channel
[ "$channel" != stable ] || channels='test stable'
publish=''
for name in $channels; do
    jq -c --arg channel "$name" --argjson serial "$serial" \
        '{channel: $channel, serial: $serial, plugins: .plugins, modules: .modules}' "$out/contents" >"$out/$name.body"
    sign "$out/$name.body" "$out/$name.plugins"
    [ "$(wc -c <"$out/$name.plugins")" -lt 1000000 ] || die "the list is over 1 MB"
    # A list that isn't newer than the one out changes nothing on any machine.
    code=$(curl -sS -o "$out/published" -w '%{http_code}' "$downloads/$name.plugins") ||
        die "couldn't reach $downloads"
    if [ "$code" = 200 ]; then
        published=$(tail -n +2 "$out/published" | jq -r .serial)
        case $published in
            '' | *[!0-9]*) die "the $name list that is out has no number" ;;
        esac
        if [ "$serial" -le "$published" ]; then
            [ "$name" != "$channel" ] || die "$name has set $published already"
            # Test machines have this one or a newer one, and keep it.
            continue
        fi
    elif [ "$code" != 404 ]; then
        die "$downloads/$name.plugins answers $code"
    fi
    publish="$publish $name"
done
if [ -n "$dry_run" ]; then
    echo "Dry run: nothing is published. The lists are in $out"
    exit 0
fi
# The modules first, so the list only ever names files that are there. Their names are their hashes, so
# one that is out already is the same.
for path in $(jq -r '.modules[].path' "$out/contents"); do
    code=$(curl -sS -o /dev/null -w '%{http_code}' "$downloads/$path") || die "couldn't reach $downloads"
    [ "$code" = 200 ] || put "$path" application/gzip
    curl -sS -f "$downloads/$path" | cmp - "$out/$path" || die "$path differs"
done
for name in $publish; do
    put "$name.plugins" text/plain
    curl -sS -f "$downloads/$name.plugins" | cmp - "$out/$name.plugins" || die "the list differs"
done
echo "Set $serial is out."
