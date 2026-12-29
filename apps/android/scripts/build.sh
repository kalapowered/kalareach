#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Builds the Android app: the shared core, the list of licences, a release bundle (.aab) for the
# store and a release APK for phones and emulators.
#
#   apps/android/scripts/build.sh [<output folder>]     default: apps/android/app/build/release-out
#
# Needs ANDROID_HOME, ANDROID_NDK_HOME, a JDK and cargo with the two Android targets.
# apps/android/app/google-services.json, which is not in the repository, turns notifications on.
#
# With KR_ANDROID_KEYSTORE and KR_ANDROID_KEYSTORE_PASSWORD_FILE set, both files are signed with
# that upload key (see sign.sh). Without them they are left unsigned, to be signed where the key is.
#
# The version is the one in Cargo.toml with the number of commits as its last part; the version
# code that the store orders builds by is 130000 plus that number.
set -euo pipefail

root=$(cd "$(dirname "$0")/../../.." && pwd)
out=${1:-$root/apps/android/app/build/release-out}
: "${ANDROID_HOME:?set ANDROID_HOME to an Android SDK}"

[ -f "$root/apps/android/app/google-services.json" ] || {
    echo "build: apps/android/app/google-services.json is missing; this app would get no notifications" >&2
    exit 1
}

count=$(git -C "$root" rev-list --count HEAD 2>/dev/null || echo "${KR_COMMITS:?set KR_COMMITS outside a git checkout}")
base=$(sed -n 's/^version = "\([0-9]*\.[0-9]*\)\.[0-9]*"/\1/p' "$root/Cargo.toml" | head -1)
export KR_VERSION_NAME=$base.$count
export KR_VERSION_CODE=$((130000 + count))

"$root/scripts/core-android.sh"
python3 "$root/scripts/android-notices.py"
(cd "$root/apps/android" && ./gradlew --no-daemon -q :app:bundleRelease :app:assembleRelease)

mkdir -p "$out"
built=$root/apps/android/app/build/outputs
cp "$built/bundle/release/app-release.aab" "$out/kalareach-$KR_VERSION_NAME.aab"
cp "$built/apk/release/app-release-unsigned.apk" "$out/kalareach-$KR_VERSION_NAME.apk"
if [ -n "${KR_ANDROID_KEYSTORE:-}" ]; then
    "$root/apps/android/scripts/sign.sh" "$out/kalareach-$KR_VERSION_NAME.aab" "$out/kalareach-$KR_VERSION_NAME.apk"
fi
echo "version $KR_VERSION_NAME ($KR_VERSION_CODE)"
ls -l "$out"/kalareach-"$KR_VERSION_NAME".*
