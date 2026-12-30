#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Installs a published version of kr in a container, then updates it to one that isn't out yet.
#
#   release/test/update-from-published.sh <published version> <new version> <folder> [<channel>]
#
# <folder> holds the new version as the download server would, on that channel (test by default: a
# stable version can be older than the one there). The published version comes from
# $KR_DOWNLOADS. It runs on $BUILD_HOST over ssh, in $BUILD_DIR/gate, or here if BUILD_HOST is
# empty. It needs podman or docker, and python3.

set -euo pipefail

published=$1 new=$2 folder=$3 flag=--test
[ "${4:-test}" = test ] || flag=''
downloads=${KR_DOWNLOADS:-https://reach.kala.to/dl}
host=${BUILD_HOST:-}
gate=${BUILD_DIR:-$(mktemp -d)}/gate

# The names are of this computer, so they are filled in here.
# shellcheck disable=SC2029,SC2087
on_host() { if [ -n "$host" ]; then ssh "$host" "$1"; else bash -c "$1"; fi; }

# What runs on the build machine is what a release key signed.
signed=$(mktemp -d)
curl -sS -f "$downloads/$published/manifest" -o "$signed/manifest"
head -n 1 "$signed/manifest" | openssl base64 -d -A >"$signed/signature"
tail -n +2 "$signed/manifest" >"$signed/body"
ok=
while read -r key; do
    printf '302a300506032b6570032100%s' "$key" | xxd -r -p >"$signed/key"
    ! openssl pkeyutl -verify -pubin -keyform DER -inkey "$signed/key" -rawin -in "$signed/body" \
        -sigfile "$signed/signature" >/dev/null 2>&1 || ok=1
done < <(sed -n '/RELEASE_KEYS/,/];/s/^ *"\([0-9a-f]\{64\}\)",$/\1/p' "$(dirname "$0")/../../brand/src/lib.rs")
[ -n "$ok" ] || { echo "the list of $published isn't signed by a release key" >&2; exit 1; }
sum=$(jq -r --arg v "$published" 'select(.version == $v) | .files["linux-x86_64"].sha256' "$signed/body")
rm -rf "${signed:?}"

on_host "rm -rf '${gate:?}' && mkdir -p '$gate/dl'"
COPYFILE_DISABLE=1 tar --no-xattrs -C "$folder" -cf - . | on_host "tar -C '$gate/dl' -xf -"

# shellcheck disable=SC2087
on_host "bash -s" <<EOF
set -euo pipefail
cd '$gate'
curl -sS -f '$downloads/$published/kr-linux-x86_64.gz' -o old.gz
echo '$sum  old.gz' | sha256sum -c --quiet -
python3 - <<'PY' >port 2>server.log &
import functools, http.server
handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory="dl")
server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
print(server.server_address[1], flush=True)
server.serve_forever()
PY
server=\$!
trap 'kill \$server' EXIT
for _ in 1 2 3 4 5 6 7 8 9 10; do [ -s port ] && break; sleep 0.3; done
engine=\$(command -v podman || command -v docker)
"\$engine" run --rm --platform linux/amd64 --network host -v "\$PWD:/gate:ro" \
    -e KR_DOWNLOADS="http://127.0.0.1:\$(cat port)" docker.io/library/alpine:3.22 sh -euc '
        mkdir -p /root && cd /root
        gzip -dc /gate/old.gz >kr && chmod 755 kr
        ./kr setup $flag >/dev/null
        .kalareach/bin/kr --version | grep -qx "kr $published"
        .kalareach/bin/kr update
        # The main process that setup started may be the one that does it.
        for _ in \$(seq 60); do
            .kalareach/bin/kr --version | grep -qx "kr $new" && break
            sleep 1
        done
        .kalareach/bin/kr --version | grep -qx "kr $new"
        # The new main process runs, answers and has proven itself: its trial is over.
        .kalareach/bin/kr status >/dev/null
        for _ in \$(seq 90); do
            grep -q "\"trial\": null" .kalareach/update.json && break
            sleep 1
        done
        grep -q "\"trial\": null" .kalareach/update.json
        .kalareach/bin/kr --version | grep -qx "kr $new"
        .kalareach/bin/kr status >/dev/null
    '
EOF
echo "  $published updated itself to $new"
on_host "rm -rf '${gate:?}'"
