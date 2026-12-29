#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Builds crates/kr-core for the iPhone app, into apps/ios/Core: KrCore.xcframework (devices and
# Apple silicon simulators) and the Swift files that UniFFI makes, in Swift/.
# With CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true the library obeys KR_TEST_RELAY and KR_TEST_API,
# which the app sets (setenv) before it makes the Core. Never ship a library built that way.
set -eu
cd "$(dirname "$0")/.."

out=apps/ios/Core
target=${CARGO_TARGET_DIR:-$PWD/target}
work=$target/core-ios
export IPHONEOS_DEPLOYMENT_TARGET=26.0

# `rustc --crate-type`, because cargo leaves link time optimisation out when `lib` is built too.
for triple in aarch64-apple-ios aarch64-apple-ios-sim; do
    cargo rustc --locked -p kr-core --lib --release --target "$triple" --crate-type staticlib
done

rm -rf "${work:?}" "${out:?}/KrCore.xcframework" "${out:?}/Swift"
cargo run --locked -q -p kr-bindgen -- generate --no-format --language swift --out-dir "$work/gen" \
    --library "$target/aarch64-apple-ios/release/libkr_core.a"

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
xcodebuild -create-xcframework \
    -library "$target/aarch64-apple-ios/release/libkr_core.a" -headers "$work/headers" \
    -library "$target/aarch64-apple-ios-sim/release/libkr_core.a" -headers "$work/headers" \
    -output "$out/KrCore.xcframework"
