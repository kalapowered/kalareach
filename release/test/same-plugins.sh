#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Builds the plugins of the published kr from their sources once more. Each has to be the module that
# the published manifest names, to the byte. Anybody can run this on 64-bit Linux with rustup.
#
#   release/test/same-plugins.sh [test|stable]

set -eu

work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT
cd "$work"
# The first line is the signature.
curl -fsSL "https://reach.kala.to/dl/${1:-test}.manifest" | tail -n +2 >manifest
commit=$(jq -r '.plugins.commit // error("its manifest names no plugins")' manifest)
git clone -q https://github.com/kalapowered/kalareach-plugins sources
git -C sources checkout -q "$commit"
(cd sources && rustup toolchain install)
sources/build.sh modules
jq -r '.plugins.modules | to_entries[] | "\(.value)  \(.key).wasm"' manifest | LC_ALL=C sort -k 2 >published
(cd modules && sha256sum -- *.wasm) | LC_ALL=C sort -k 2 >built
diff published built
echo "The plugins of $(jq -r .version manifest) are those of these sources."
