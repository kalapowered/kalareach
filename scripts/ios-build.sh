#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Builds the iPhone app for a simulator of this Mac's own kind, as the checks do.
#
#   scripts/ios-build.sh <folder for what Xcode makes>
set -euo pipefail

derived=${1:?usage: scripts/ios-build.sh <folder for what Xcode makes>}
cd "$(dirname "$0")/.."

if ! command -v xcodegen >/dev/null; then
    mkdir -p "$derived"
    curl -fsSL -o "$derived/xcodegen.zip" \
        https://github.com/yonaskolb/XcodeGen/releases/download/2.49.1/xcodegen.zip
    echo "85a9fc411a8d0c1679093b9cd56f6cc4d6b360758eb8a0819cc730e10730f63b  $derived/xcodegen.zip" |
        shasum -a 256 -c -
    unzip -qo "$derived/xcodegen.zip" -d "$derived"
    PATH=$derived/xcodegen/bin:$PATH
fi

# An Intel Mac's Xcode can come without the tool that compiles the terminal's shaders. It is
# fetched while the core compiles.
metal=
if [ "$(uname -m)" = x86_64 ]; then
    xcodebuild -downloadComponent MetalToolchain &
    metal=$!
fi

scripts/core-ios.sh check
[ -z "$metal" ] || wait "$metal"
cd apps/ios
xcodegen generate
# The project builds for Apple silicon only, so an Intel Mac has to say that it is one. A build
# from nothing is quickest with whole modules and no index, which only an editor would use. Without
# Swift names for the assets, which the app doesn't use, its code doesn't wait for them.
app() {
    xcodebuild -project KalaReach.xcodeproj -scheme KalaReach -destination 'generic/platform=iOS Simulator' \
        -derivedDataPath "$derived" -skipPackagePluginValidation ARCHS="$(uname -m)" \
        COMPILER_INDEX_STORE_ENABLE=NO SWIFT_COMPILATION_MODE=wholemodule \
        ASSETCATALOG_COMPILER_GENERATE_ASSET_SYMBOLS=NO -showBuildTimingSummary build
}
# Xcode ends with 74 when it could not fetch a package, and the next try often can.
app && exit
code=$?
[ "$code" = 74 ] || exit "$code"
sleep 20
app
