#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Runs the one-line install in a clean Debian and a clean Alpine against a program built here,
# served from this computer:  scripts/ci-install.sh <static kr for x86_64 Linux>
set -eu
kr=$(realpath "$1")
cd "$(dirname "$0")/.."

served=$(mktemp -d)
server=
trap '[ -z "$server" ] || kill "$server" 2>/dev/null || :; rm -rf "${served:?}"' EXIT
mkdir "$served/build"
gzip -c "$kr" >"$served/build/kr-linux-x86_64.gz"
sum=$(sha256sum "$served/build/kr-linux-x86_64.gz")
cp install/install.sh "$served/install.sh"
printf 'build\nkr-linux-x86_64.gz %s build/kr-linux-x86_64.gz\n' "${sum%% *}" >"$served/test.txt"

python3 release/test/serve.py "$served" >"$served.port" &
server=$!
while [ ! -s "$served.port" ]; do
    kill -0 "$server"
    sleep 0.1
done
address=http://127.0.0.1:$(cat "$served.port")
rm "$served.port"

# KR_OFFLINE, because no code comes without our server.
BUILD_HOST='' KR_OFFLINE=1 KR_INSTALL="$address/install.sh" KR_DOWNLOADS="$address" \
    release/test/install.sh debian alpine snap

# In a container for a user given by number the process has none of the groups that the image names
# for that user. Nobody was added to them, and `kr status` doesn't say so.
said=$(timeout 60 "$(command -v podman || command -v docker)" run --rm --network none \
    --user 1000:1000 -e HOME=/home/ubuntu -v "$kr:/kr:ro" docker.io/library/ubuntu:26.04 sh -c '
        /kr main >/dev/null 2>&1 &
        until /kr status | grep -q "KalaReach is on"; do sleep 1; done
        /kr status')
case $said in *"You were added"*) echo "$said" >&2; exit 1 ;; esac
