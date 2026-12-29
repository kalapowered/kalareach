#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Updates that must be refused, each leaving the installed version working: a signature by another
# key, an older version, a program that doesn't run, a connection that breaks off and a full disk.
#
#   release/test/refusals.sh <old folder> <new folder>
#
# Each folder holds one version as the download server would (the dl folder of a dry run of
# release.sh, or two published ones). It signs test manifests with the release key, so it needs
# $KR_RELEASE_CONFIG. The containers run on $BUILD_HOST.

set -euo pipefail

old=$1 new=$2
here=$(cd "$(dirname "$0")" && pwd)
# shellcheck source=/dev/null
. "${KR_RELEASE_CONFIG:-$HOME/.config/kalareach-release.env}"
: "${BUILD_HOST:?}" "${BUILD_DIR:?}" "${SIGNING_KEY:?}"

work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT

sign() { # body out
    { openssl pkeyutl -sign -inkey "$SIGNING_KEY" -rawin -in "$1" | base64 | tr -d '\n'; printf '\n'; cat "$1"; } >"$2"
}

body_of() { tail -n +2 "$1"; }
old_version=$(body_of "$old/test.manifest" | jq -r .version)
new_version=$(body_of "$new/test.manifest" | jq -r .version)

# A copy of the new version with a changed test.manifest.
variant() { # name jq-program [key]
    mkdir -p "$work/$1"
    cp -R "$new/$new_version" "$work/$1/"
    body_of "$new/test.manifest" | jq -c "$2" >"$work/$1/body"
    if [ -n "${3:-}" ]; then
        { openssl pkeyutl -sign -inkey "$3" -rawin -in "$work/$1/body" | base64 | tr -d '\n'; printf '\n'; cat "$work/$1/body"; } >"$work/$1/test.manifest"
    else
        sign "$work/$1/body" "$work/$1/test.manifest"
    fi
}

openssl genpkey -algorithm ed25519 -out "$work/other.pem" 2>/dev/null
variant wrong-key . "$work/other.pem"
variant older '.version = "0.0.1"'
variant cut-off .
variant full-disk .
variant broken .
# A program that can't run, with the right size and checksum.
head -c 100000 /dev/urandom >"$work/garbage"
gzip -n -c "$work/garbage" >"$work/broken/$new_version/kr-linux-x86_64.gz"
body_of "$new/test.manifest" | jq -c --arg sha "$(shasum -a 256 "$work/broken/$new_version/kr-linux-x86_64.gz" | cut -d' ' -f1)" \
    --argjson size "$(wc -c <"$work/broken/$new_version/kr-linux-x86_64.gz")" \
    '.files["linux-x86_64"] |= (.sha256 = $sha | .size = $size | .unpacked = 100000)' >"$work/broken/body"
sign "$work/broken/body" "$work/broken/test.manifest"

mkdir -p "$work/old"
cp "$old/$old_version/kr-linux-x86_64.gz" "$work/old/"
cp "$here/serve.py" "$work/"
/bin/rm -f "$work/other.pem"

# Room for the old version, the download and half of the new one.
unpacked=$(body_of "$new/test.manifest" | jq '.files["linux-x86_64"].unpacked')
size=$(body_of "$new/test.manifest" | jq '.files["linux-x86_64"].size')
disk=$(($(gzip -dc "$work/old/kr-linux-x86_64.gz" | wc -c) + size + unpacked / 2))

remote=$BUILD_DIR/refusals
# The names are of this computer, so they are filled in here.
# shellcheck disable=SC2029
ssh "$BUILD_HOST" "rm -rf '${remote:?}' && mkdir -p '$remote'"
# shellcheck disable=SC2029
COPYFILE_DISABLE=1 tar --no-xattrs -C "$work" -cf - . | ssh "$BUILD_HOST" "tar -C '$remote' -xf -"

# shellcheck disable=SC2087
ssh "$BUILD_HOST" bash -s <<EOF
set -euo pipefail
cd '$remote'
engine=\$(command -v podman || command -v docker)
run() { # case expected-text [podman options]
    local name=\$1 expected=\$2 cut=
    shift 2
    [ "\$name" = cut-off ] && cut=--cut
    python3 serve.py "\$name" \$cut >port & server=\$!
    for _ in 1 2 3 4 5 6 7 8 9 10; do [ -s port ] && break; sleep 0.3; done
    out=\$("\$engine" run --rm --platform linux/amd64 --network host "\$@" -v "\$PWD/old:/old:ro" \
        -e KR_DOWNLOADS="http://127.0.0.1:\$(cat port)" docker.io/library/alpine:3.22 sh -uc '
            cd /root
            mkdir -p .kalareach/versions/$old_version .kalareach/bin
            gzip -dc /old/kr-linux-x86_64.gz >.kalareach/versions/$old_version/kr
            chmod 755 .kalareach/versions/$old_version/kr
            ln -s ../versions/$old_version/kr .kalareach/bin/kr
            echo "{\"test\":true}" >.kalareach/update.json
            .kalareach/bin/kr update --details
            echo "exit \$?"
            .kalareach/bin/kr --version
            ls -a .kalareach/versions | grep -v "^\.\.*$" | tr "\n" " "
        ' 2>&1)
    kill \$server; rm -f port
    if grep -q "\$expected" <<<"\$out" && grep -qx "kr $old_version" <<<"\$out" && ! grep -q '\.new-' <<<"\$out"; then
        printf 'ok       %-10s %s\n' "\$name" "\$(grep -m1 "\$expected" <<<"\$out")"
    else
        printf 'FAILED   %s\n%s\n' "\$name" "\$out"
        return 1
    fi
}
failed=0
run wrong-key "signature isn't ours" || failed=1
run older "You have the newest version" || failed=1
run broken "failed its own check\|doesn't run on this computer" || failed=1
run cut-off "broke off\|connection" || failed=1
run full-disk "disk is full" --tmpfs /root/.kalareach:size=$disk,exec,mode=700 || failed=1
exit \$failed
EOF
# shellcheck disable=SC2029
ssh "$BUILD_HOST" "rm -rf '${remote:?}'"
