#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Builds the plugins that are code, from one commit of their repository: <folder>/<id>.wasm for each.
# Linux on x86_64 gives the same bytes everywhere, so anybody can check them, and $BUILD_HOST is one.
#
#   release/plugin-modules.sh <plugins repository> <commit> <folder>
#
# From the environment: BUILD_HOST, BUILD_DIR and BUILD_SETUP, as release.sh has them.

set -euo pipefail

repository=$1 commit=$2 folder=$3
: "${BUILD_HOST:?}" "${BUILD_DIR:?}"
there=$BUILD_DIR/plugins-build

# The settings are of this computer, so they are filled in here.
# shellcheck disable=SC2029
git -C "$repository" archive "$commit" |
    ssh "$BUILD_HOST" "rm -rf '${there:?}/src' '${there:?}/out' && mkdir -p '$there/src' && tar -xm -C '$there/src'"
# shellcheck disable=SC2087
ssh "$BUILD_HOST" bash -s <<EOF
set -euo pipefail
${BUILD_SETUP:-}
CARGO_TARGET_DIR='$there/target' sh '$there/src/build.sh' '$there/out'
EOF
mkdir -p "$folder"
# shellcheck disable=SC2029
ssh "$BUILD_HOST" "tar -C '$there/out' -cf - ." | tar -C "$folder" -xf -
