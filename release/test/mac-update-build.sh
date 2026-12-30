#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Three versions of kr for this kind of Mac, for scripts/mac-check.py to update between.
#
#   release/test/mac-update-build.sh <folder> [<commit>]
#
# They trust only a key that is made for this run, so nothing signed here means anything to an
# installed kr. $KR_SIGN is a command that signs programs for macOS: it gets an identifier and the
# files. The folder gets dl/<version>/ to serve, and signed/<version>, the list of each version.
# Build output goes to $CARGO_TARGET_DIR, as for any build.

set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
out=${1:?"a folder for the versions"}
: "${KR_SIGN:?}"
openssl=${OPENSSL:-openssl}
if [ -n "$(ls -A "$out" 2>/dev/null)" ]; then
    echo "$out isn't empty" >&2
    exit 1
fi
mkdir -p "$out/src" "$out/signed" "$out/body"
out=$(cd "$out" && pwd)
# cargo runs in another folder, so the path has to be whole.
mkdir -p "${CARGO_TARGET_DIR:-$out/target}"
target=$(cd "${CARGO_TARGET_DIR:-$out/target}" && pwd)
# The key that signs these versions is gone when this is.
secret=$(mktemp -d)
trap 'rm -rf "${secret:?}"' EXIT
case $(uname -m) in
arm64) name=macos-aarch64 ;;
x86_64) name=macos-x86_64 ;;
*) echo "no Mac program for $(uname -m)" >&2 && exit 1 ;;
esac

git -C "$repo" archive "${2:-HEAD}" | tar -xm -C "$out/src"
"$openssl" genpkey -algorithm ed25519 -out "$secret/key.pem"
key=$("$openssl" pkey -in "$secret/key.pem" -pubout -outform DER | tail -c 32 | od -An -v -tx1 | tr -d ' \n')
python3 - "$out/src/brand/src/lib.rs" "$key" <<'PY'
import re, sys
path, key = sys.argv[1:]
keys = 'pub const RELEASE_KEYS: [&str; 2] = ["%s"; 2];' % key
text, found = re.subn(r"pub const RELEASE_KEYS: \[&str; 2\] = \[.*?\];", keys, open(path).read(), flags=re.S)
assert found == 1
open(path, "w").write(text)
PY

for version in 0.1.90001 0.1.90002 0.1.90003; do
    (cd "$out/src" && KR_VERSION=$version MACOSX_DEPLOYMENT_TARGET=13.0 CARGO_TARGET_DIR=$target \
        cargo build --quiet --release --locked -p kr)
    mkdir -p "$out/dl/$version"
    cp "$target/release/kr" "$out/dl/$version/kr"
    $KR_SIGN to.kala.reach.kr "$out/dl/$version/kr"
    gzip -n -c "$out/dl/$version/kr" >"$out/dl/$version/kr-$name.gz"
    printf '{"channel":"test","version":"%s","files":{"%s":{"path":"%s/kr-%s.gz","sha256":"%s","size":%s,"unpacked":%s}}}\n' \
        "$version" "$name" "$version" "$name" "$(shasum -a 256 "$out/dl/$version/kr-$name.gz" | cut -d' ' -f1)" \
        "$(stat -f %z "$out/dl/$version/kr-$name.gz")" "$(stat -f %z "$out/dl/$version/kr")" >"$out/body/$version"
    { "$openssl" pkeyutl -sign -inkey "$secret/key.pem" -rawin -in "$out/body/$version" | base64 | tr -d '\n'
        printf '\n'
        cat "$out/body/$version"; } >"$out/signed/$version"
    echo "built $version"
done
