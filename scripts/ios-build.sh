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

# Two things need no core and go on while it compiles. An Intel Mac's Xcode can come without the tool
# that compiles the terminal's shaders. And Xcode takes up to a minute to start and to read the
# packages the first time, for which a project without the core will do.
metal=
if [ "$(uname -m)" = x86_64 ]; then
    xcodebuild -downloadComponent MetalToolchain &
    metal=$!
fi
mkdir -p apps/ios/Core/Swift
(cd apps/ios && xcodegen generate -q)
xcodebuild -resolvePackageDependencies -project apps/ios/KalaReach.xcodeproj -scheme KalaReach \
    -derivedDataPath "$derived" >/dev/null &
packages=$!

scripts/core-ios.sh check
[ -z "$metal" ] || wait "$metal"
# Without them the build fetches them itself, and says what is wrong if it can't.
wait "$packages" || true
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
