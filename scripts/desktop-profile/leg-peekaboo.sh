#!/usr/bin/env bash
# shellcheck shell=bash disable=SC1090,SC1091,SC2154
# Installs the pinned screen-reading program from its release archive (version and hash below) and
# applies the grant gate. Needs DP_TOOLS (an existing folder) and GITHUB_ENV. With no grant the leg
# stops with named words and takes no picture by any other route.
set -u
DP_DIR=$(cd "$(dirname "$0")" && pwd)
export DP_DIR
VERSION=4.3.0
ARCHIVE_SHA256=fec965e4bd6371b8fb017fb582e8d31c6a59628f77e266878f45cf1d4844836f
URL=https://github.com/steipete/Peekaboo/releases/download/v$VERSION/peekaboo-macos-universal.tar.gz
DP_PEEKABOO=${DP_TOOLS:?}/peekaboo-macos-universal/peekaboo
export DP_PEEKABOO
. "$DP_DIR/programs.sh"
. "$DP_DIR/leg-guards.sh"
"$CURL" -fsSL --max-time 180 -o "$DP_TOOLS/peekaboo.tar.gz" "$URL" || { echo "STOP PEEKABOO DOWNLOAD FAILED"; exit 4; }
sum=$("$SHASUM" -a 256 "$DP_TOOLS/peekaboo.tar.gz" | awk '{print $1}')
[ "$sum" = "$ARCHIVE_SHA256" ] || { echo "STOP PEEKABOO ARCHIVE HASH IS $sum"; exit 4; }
"$TAR" -xzf "$DP_TOOLS/peekaboo.tar.gz" -C "$DP_TOOLS" || { echo "STOP PEEKABOO ARCHIVE DID NOT UNPACK"; exit 4; }
version=$(dp_run 30 "$PEEKABOO" --version 2>&1 | head -1)
case "$version" in "Peekaboo $VERSION "*) echo "== $version" ;; *) echo "STOP PEEKABOO VERSION IS: $version"; exit 4 ;; esac
guard_peekaboo || { echo "STOP PEEKABOO GRANT MISSING: the leg stops, and no other way to take a picture is tried"; exit 4; }
echo "DP_PEEKABOO=$DP_PEEKABOO" >>"${GITHUB_ENV:?}"
