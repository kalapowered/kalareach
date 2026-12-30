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

# The settings are of this computer, so they are filled in here. A folder for each run: one for a new kr
# and one for a new list can come at the same time.
# shellcheck disable=SC2029
there=$(git -C "$repository" archive "$commit" |
    ssh "$BUILD_HOST" "set -e; cd '$BUILD_DIR'; there=\$(mktemp -d plugins-build.XXXXXX); mkdir \$there/src; tar -xm -C \$there/src; echo \$there")
case $there in plugins-build.*) there=$BUILD_DIR/$there ;; *) echo "no folder on $BUILD_HOST" >&2; exit 1 ;; esac
# shellcheck disable=SC2029
trap 'ssh "$BUILD_HOST" "rm -rf '"'${there:?}'"'"' EXIT
# shellcheck disable=SC2087
ssh "$BUILD_HOST" bash -s <<EOF
set -euo pipefail
${BUILD_SETUP:-}
exec 9>'$BUILD_DIR/plugins-build.lock'
flock 9
CARGO_TARGET_DIR='$BUILD_DIR/plugins-target' sh '$there/src/build.sh' '$there/out'
EOF
mkdir -p "$folder"
# shellcheck disable=SC2029
ssh "$BUILD_HOST" "tar -C '$there/out' -cf - ." | tar -C "$folder" -xf -
