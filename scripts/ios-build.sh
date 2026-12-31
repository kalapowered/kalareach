#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Builds the iPhone app for a simulator of this Mac's own kind, as the checks do.
#
#   scripts/ios-build.sh <folder for what Xcode makes>
set -euo pipefail

mkdir -p "${1:?usage: scripts/ios-build.sh <folder for what Xcode makes>}"
derived=$(cd "$1" && pwd)
cd "$(dirname "$0")/.."

if ! command -v xcodegen >/dev/null; then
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

# Before it builds, Xcode fetches the app's packages and compiles what they say of themselves. On a
# slow Mac that takes a minute, so it does it now, beside the core. The project is written anew once
# the core's Swift files are there. If a package doesn't come now, the build asks for it again.
(
    mkdir -p apps/ios/Core/Swift
    cd apps/ios
    xcodegen generate
    xcodebuild -resolvePackageDependencies -project KalaReach.xcodeproj -scheme KalaReach \
        -derivedDataPath "$derived" -skipPackagePluginValidation
) >"$derived/packages.log" 2>&1 &
packages=$!

scripts/core-ios.sh check
[ -z "$metal" ] || wait "$metal"
wait "$packages" || tail -5 "$derived/packages.log"
cd apps/ios
xcodegen generate
# The project builds for Apple silicon only, so an Intel Mac has to say that it is one. A build
# from nothing is quickest with whole modules and no index, which only an editor would use. Without
# Swift names for the assets, which the app doesn't use, its code doesn't wait for them. What Xcode
# compiles it also keeps by its content, in `CompilationCache.noindex`: where that is there from
# another build, the terminal library and Apple's own modules needn't be compiled again.
app() {
    xcodebuild -project KalaReach.xcodeproj -scheme KalaReach -destination 'generic/platform=iOS Simulator' \
        -derivedDataPath "$derived" -skipPackagePluginValidation ARCHS="$(uname -m)" \
        COMPILER_INDEX_STORE_ENABLE=NO SWIFT_COMPILATION_MODE=wholemodule \
        ASSETCATALOG_COMPILER_GENERATE_ASSET_SYMBOLS=NO COMPILATION_CACHE_ENABLE_CACHING=YES \
        -showBuildTimingSummary build
}
# Xcode ends with 74 when it could not fetch a package, and the next try often can.
app && exit
code=$?
[ "$code" = 74 ] || exit "$code"
sleep 20
app
