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
# that GitHub built from it too. The newest kr that is out reads and packs them, so what it refuses
# isn't published. A stable list is also the test list. --dry-run makes and signs the lists, and
# publishes nothing.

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
# shellcheck source=release/github.sh
. "$repo/release/github.sh"
config=${KR_RELEASE_CONFIG:-$HOME/.config/kalareach-release.env}
[ -r "$config" ] || die "no settings at $config"
# shellcheck source=/dev/null
. "$config"
: "${WORK:?}" "${SIGNING_KEY:?}" "${BUCKET:?}" "${WRANGLER:?}" "${BUILD_HOST:?}" "${BUILD_DIR:?}"
export BUILD_HOST BUILD_DIR BUILD_SETUP
# The settings may move XDG_CONFIG_HOME for another tool. gh keeps its own where it is.
export GH_CONFIG_DIR="${GH_CONFIG_DIR:-$HOME/.config/gh}"
downloads=${DOWNLOADS_URL:-$(sed -n 's/^pub const DOWNLOADS: &str = "\(.*\)";$/\1/p' "$repo/brand/src/lib.rs")}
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
run=$(checked_on_github "$on_github" "$commit")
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

# Fetches a file that may be out. Its $code is 200 or 404: anything else ends this.
get() { # path to
    code=$(curl -sS -o "$2" -w '%{http_code}' "$downloads/$1") || die "couldn't reach $downloads"
    case $code in 200 | 404) ;; *) die "$downloads/$1 answers $code" ;; esac
}
sha256() { shasum -a 256 "$1" | cut -d' ' -f1; }

# The newest kr, as its signed list names it. It runs in a home of its own, with nothing from the shell
# around it, which may be in a session of an installed kr. And from a place that macOS doesn't ask about,
# as it does for a removable volume.
box=$(mktemp -d /private/tmp/kr-plugins.XXXXXX)
trap 'rm -rf "${box:?}"' EXIT
get test.manifest "$box/manifest"
[ "$code" = 200 ] || die "no kr is out"
head -1 "$box/manifest" | base64 -d >"$box/signature"
tail -n +2 "$box/manifest" >"$box/body"
openssl pkey -in "$SIGNING_KEY" -pubout -out "$box/public.pem"
openssl pkeyutl -verify -pubin -inkey "$box/public.pem" -rawin -in "$box/body" -sigfile "$box/signature" >/dev/null ||
    die "the newest kr isn't signed by this key"
system=macos-$(uname -m | sed 's/arm64/aarch64/')
file() { jq -er --arg system "$system" ".files[\$system].$1" "$box/body"; }
get "$(file path)" "$box/kr.gz"
[ "$(sha256 "$box/kr.gz")" = "$(file sha256)" ] || die "the newest kr isn't the one on its list"
gzip -dc "$box/kr.gz" >"$box/kr"
chmod 755 "$box/kr"
cp -R "$out/files" "$box/files"
newest() { env -i HOME="$box" KR_HOME="$box/home" "$box/kr" "$@"; }
newest plugins check "$box/files" || die "the plugins aren't ready"
newest plugins pack "$box/files" "$box/packed" >"$box/contents" || die "the plugins aren't ready"

# A module that is out already stays as it is there: its name is the hash of what it unpacks to, and
# a list says how large it is packed.
mkdir -p "$out/plugins"
new=''
paths=$(jq -er '.modules[].path' "$box/contents") || die "there are no modules in it"
for path in $paths; do
    get "$path" "$out/$path"
    if [ "$code" = 200 ]; then
        [ "plugins/$(gzip -dc "$out/$path" | shasum -a 256 | cut -d' ' -f1).wasm.gz" = "$path" ] ||
            die "$path is out, and isn't what its name says"
        jq -c --arg path "$path" --argjson size "$(wc -c <"$out/$path")" \
            '(.modules[] | select(.path == $path) | .size) = $size' "$box/contents" >"$box/changed"
        mv "$box/changed" "$box/contents"
    else
        cp "$box/packed/$path" "$out/$path"
        new="$new $path"
    fi
done
cp "$box/contents" "$out/contents"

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
    sign "$out/$name.body" "$out/plugins/$name.list"
    [ "$(wc -c <"$out/plugins/$name.list")" -lt 1000000 ] || die "the list is over 1 MB"
    # A list that isn't newer than the one out changes nothing on any machine.
    get "plugins/$name.list" "$out/published"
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
    fi
    publish="$publish $name"
done
if [ -n "$dry_run" ]; then
    echo "Dry run: nothing is published. The lists are in $out/plugins"
    exit 0
fi
# The modules first, so the list only ever names files that are there.
for path in $new; do put "$path" application/gzip; done
for path in $paths; do
    curl -sS -f "$downloads/$path" | cmp - "$out/$path" || die "$path differs"
done
for name in $publish; do
    put "plugins/$name.list" text/plain
    curl -sS -f "$downloads/plugins/$name.list" | cmp - "$out/plugins/$name.list" || die "the list differs"
done
echo "Set $serial is out."
