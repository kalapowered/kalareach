#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Puts the OpenCode of the rounds into a folder, if it isn't there: one version, by its hash.
# usage: ci-opencode.sh <folder>
set -eu
version=2.7.0
sha256=da3079ad0a80fa2c4c751ac5a14e1d6f7877f2529cbc417a039fe563e7171c60

[ ! -x "$1/opencode" ] || exit 0
mkdir -p "$1"
file=$(mktemp)
trap 'rm -f "${file:?}"' EXIT
curl -fsSL --retry 5 -o "$file" "https://github.com/anomalyco/opencode/releases/download/v$version/opencode-linux-x64.tar.gz"
echo "$sha256  $file" | sha256sum -c >/dev/null
tar -xzf "$file" -C "$1" opencode
