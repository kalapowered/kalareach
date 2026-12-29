#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Builds crates/kr-core for the iPhone app, into apps/ios/Core: KrCore.xcframework (devices and
# Apple silicon simulators) and the Swift files that UniFFI makes, in Swift/.
# With CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true the library obeys KR_TEST_RELAY and KR_TEST_API,
# which the app sets (setenv) before it makes the Core. Never ship a library built that way.
# With `check` as the argument, only what shows that the app compiles: the simulator, in debug.
set -eu
cd "$(dirname "$0")/.."

out=apps/ios/Core
target=${CARGO_TARGET_DIR:-$PWD/target}
work=$target/core-ios
export IPHONEOS_DEPLOYMENT_TARGET=26.0

profile=release
built=release
triples="aarch64-apple-ios aarch64-apple-ios-sim"
if [ "${1:-}" = check ]; then
    profile=dev
    built=debug
    triples=aarch64-apple-ios-sim
    # On an Intel Mac, what its own simulator runs.
    [ "$(uname -m)" != x86_64 ] || triples=x86_64-apple-ios
fi
# `rustc --crate-type`, because cargo leaves link time optimisation out when `lib` is built too.
set --
for triple in $triples; do
    cargo rustc --locked -p kr-core --lib --profile "$profile" --target "$triple" \
        --crate-type staticlib
    set -- "$@" -library "$target/$triple/$built/libkr_core.a" -headers "$work/headers"
done

rm -rf "${work:?}" "${out:?}/KrCore.xcframework" "${out:?}/Swift"
cargo run --locked -q -p kr-bindgen -- generate --no-format --language swift --out-dir "$work/gen" \
    --library "$target/${triples%% *}/$built/libkr_core.a"

# One folder with a module map for each crate that has types in the interface.
for header in "$work"/gen/*FFI.h; do
    name=$(basename "$header" .h)
    mkdir -p "$work/headers/$name"
    cp "$header" "$work/headers/$name/"
    cp "$work/gen/$name.modulemap" "$work/headers/$name/module.modulemap"
done
# What the library needs from iOS, so that the app has no linker settings of its own for it.
sed -i '' 's/^}$/    link "resolv"\
    link framework "Network"\
    link framework "SystemConfiguration"\
}/' "$work/headers/kr_coreFFI/module.modulemap"

mkdir -p "$out/Swift"
cp "$work"/gen/*.swift "$out/Swift/"
xcodebuild -create-xcframework "$@" -output "$out/KrCore.xcframework"
