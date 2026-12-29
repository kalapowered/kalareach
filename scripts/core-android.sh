#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Builds crates/kr-core for the Android app, into apps/android/core/src/main: the libraries for
# arm64 and x86_64 in jniLibs/, the Kotlin files that UniFFI makes, and Android.kt, in kotlin/.
# The app's module needs net.java.dev.jna:jna (as aar, 5.17 or later) and
# kotlinx-coroutines-android. Needs ANDROID_NDK_HOME, version 28 or later for 16 KB pages.
# With CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true the library obeys KR_TEST_RELAY and KR_TEST_API,
# which the app sets (setenv) before it makes the Core. Never ship a library built that way.
# With `check` as the argument, only what shows that the app compiles and starts: x86_64, which an
# emulator runs, in debug.
set -eu
cd "$(dirname "$0")/.."

out=apps/android/core/src/main
target=${CARGO_TARGET_DIR:-$PWD/target}
: "${ANDROID_NDK_HOME:?set ANDROID_NDK_HOME to an Android NDK}"
ndk=$(sed -n 's/^Pkg.Revision *= *\([0-9]*\).*/\1/p' "$ANDROID_NDK_HOME/source.properties")
[ "${ndk:-0}" -ge 28 ] || { echo "An NDK of version 28 or later is needed, for 16 KB pages." >&2; exit 1; }
tools=$(echo "$ANDROID_NDK_HOME"/toolchains/llvm/prebuilt/*/bin)
api=31

# The Kotlin files are read from the library's symbols. The copies for the app are stripped.
export CARGO_PROFILE_RELEASE_STRIP=false

profile=release
built=release
pairs="aarch64-linux-android:arm64-v8a x86_64-linux-android:x86_64"
if [ "${1:-}" = check ]; then
    profile=dev
    built=debug
    pairs=x86_64-linux-android:x86_64
fi

rm -rf "${out:?}/jniLibs" "${out:?}/kotlin/uniffi" "${out:?}/kotlin/to/kala/reach/core"
for pair in $pairs; do
    triple=${pair%:*}
    abi=${pair#*:}
    upper=$(echo "$triple" | tr 'a-z-' 'A-Z_')
    lower=$(echo "$triple" | tr - _)
    env "CARGO_TARGET_${upper}_LINKER=$tools/$triple$api-clang" \
        "CC_$lower=$tools/$triple$api-clang" \
        "AR_$lower=$tools/llvm-ar" \
        cargo rustc --locked -p kr-core --lib --profile "$profile" --target "$triple" \
        --crate-type cdylib
    mkdir -p "$out/jniLibs/$abi"
    "$tools/llvm-strip" --strip-all -o "$out/jniLibs/$abi/libkr_core.so" \
        "$target/$triple/$built/libkr_core.so"
done

cargo run --locked -q -p kr-bindgen -- generate --no-format --language kotlin \
    --out-dir "$out/kotlin" --library "$target/${pairs%%:*}/$built/libkr_core.so"
mkdir -p "$out/kotlin/to/kala/reach/core"
cp crates/kr-core/android/Android.kt "$out/kotlin/to/kala/reach/core/"
ls -l "$out"/jniLibs/*/libkr_core.so
