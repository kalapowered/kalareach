#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# build-release.sh [<commit>]: a signed app bundle (.aab) for Google Play, and a universal APK that
# bundletool makes from it for phones and emulators. The build runs on a Linux machine reached over
# ssh; the upload key stays on this computer, which signs. <commit> is HEAD by default.
#
# Settings are in $KR_ANDROID_CONFIG (default ~/.config/kalareach-android-release.env), a bash file:
#   OUT                     folder for what comes out
#   BUILD_HOST              a Linux machine reached over ssh, with the Android SDK and NDK, a JDK and Rust
#   BUILD_DIR               a folder of our own on it
#   BUILD_SETUP             a command that makes those available there, or empty
#   GOOGLE_SERVICES         google-services.json of the Firebase project, on this computer
#   KEYSTORE                the upload key (PKCS12)
#   KEYSTORE_PASSWORD_FILE  its password
#   KEY_ALIAS               the key's name in it
#   UPLOAD_SHA256           the SHA-256 fingerprint of the upload certificate, as keytool prints it
#   BUNDLETOOL              bundletool-all-<version>.jar
#   JAVA_HOME               a JDK here, for jarsigner and bundletool
#
# The version code is one above the last one built here, and never below 130000 plus the number of
# commits, so that the store always takes the newer build. BUILD_NUMBER=n sets it instead.
set -euo pipefail

config=${KR_ANDROID_CONFIG:-$HOME/.config/kalareach-android-release.env}
[ -r "$config" ] || { echo "no settings at $config" >&2; exit 1; }
# shellcheck source=/dev/null
. "$config"
: "${OUT:?}" "${BUILD_HOST:?}" "${BUILD_DIR:?}" "${GOOGLE_SERVICES:?}" "${BUNDLETOOL:?}" "${JAVA_HOME:?}"
: "${KEYSTORE:?}" "${KEYSTORE_PASSWORD_FILE:?}" "${KEY_ALIAS:?}" "${UPLOAD_SHA256:?}"
export JAVA_HOME

root=$(cd "$(dirname "$0")/../../.." && pwd)
commit=$(git -C "$root" rev-parse --verify "${1:-HEAD}^{commit}")
floor=$((130000 + $(git -C "$root" rev-list --count "$commit")))
last=$(cat "$config.last-build" 2>/dev/null || echo 0)
code=${BUILD_NUMBER:-$((last + 1 > floor ? last + 1 : floor))}
version=$(git -C "$root" show "$commit:Cargo.toml" | sed -n 's/^version = "\(.*\)"/\1/p' | head -1)
name=kalareach-$version-$code
say() { printf '\n== %s\n' "$*"; }

say "Building $name from $(git -C "$root" rev-parse --short "$commit") on $BUILD_HOST"
git -C "$root" archive "$commit" | ssh "$BUILD_HOST" "mkdir -p '${BUILD_DIR:?}' && cat >'$BUILD_DIR/$name.tar'"
scp -q "$GOOGLE_SERVICES" "$BUILD_HOST:$BUILD_DIR/$name.google-services.json"
# One build at a time in the one source folder, and each leaves what it made in a folder of its own.
ssh "$BUILD_HOST" bash -s <<REMOTE
${BUILD_SETUP:-true}
set -euo pipefail
exec 9>'$BUILD_DIR/lock'
flock 9
rm -rf '${BUILD_DIR:?}/src' && mkdir -p '$BUILD_DIR/src'
# Every file is new: Cargo goes by times, and an older commit's files would pass as built already.
tar xm -C '$BUILD_DIR/src' -f '$BUILD_DIR/$name.tar'
rm '$BUILD_DIR/$name.tar'
cd '$BUILD_DIR/src'
mv '$BUILD_DIR/$name.google-services.json' apps/android/app/google-services.json
export CARGO_TARGET_DIR='$BUILD_DIR/target'
# Never ship a core that obeys the test settings.
export CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=false
export KR_VERSION_CODE=$code KR_VERSION_NAME='$version'
sh scripts/core-android.sh
cd apps/android
# The libraries' licence texts come out of their archives, which this fetches.
./gradlew --no-daemon -q :app:mergeReleaseJavaResource
python3 ../../scripts/android-notices.py
./gradlew --no-daemon -q :app:bundleRelease
mkdir -p '$BUILD_DIR/$name'
cp app/build/outputs/bundle/release/app-release.aab app/build/outputs/mapping/release/mapping.txt '$BUILD_DIR/$name/'
REMOTE

mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
aab=$OUT/$name.aab
scp -q "$BUILD_HOST:$BUILD_DIR/$name/app-release.aab" "$aab"
# For reading crash reports of this build.
scp -q "$BUILD_HOST:$BUILD_DIR/$name/mapping.txt" "$OUT/$name.mapping.txt"
ssh "$BUILD_HOST" "rm -rf '${BUILD_DIR:?}/$name'"
manifest() {
    "$JAVA_HOME/bin/java" -jar "$BUNDLETOOL" dump manifest --bundle="$aab" --xpath="/manifest/@$1"
}
[ "$(manifest android:versionCode)" = "$code" ] && [ "$(manifest android:versionName)" = "$version" ] ||
    { echo "$aab is not version $version ($code)" >&2; exit 1; }

say "Signing with the upload key"
# The password is read from its file; it is never on a command line.
"$JAVA_HOME/bin/jarsigner" -keystore "$KEYSTORE" -storetype PKCS12 -storepass:file "$KEYSTORE_PASSWORD_FILE" \
    -sigalg SHA256withRSA -digestalg SHA-256 "$aab" "$KEY_ALIAS" >/dev/null
"$JAVA_HOME/bin/jarsigner" -verify "$aab" | grep -q "jar verified" || { echo "$aab is not signed" >&2; exit 1; }
signer=$("$JAVA_HOME/bin/keytool" -printcert -jarfile "$aab" | sed -n 's/.*SHA256: *//p')
[ "$signer" = "$UPLOAD_SHA256" ] ||
    { echo "$aab is signed with $signer, not with the upload certificate" >&2; exit 1; }
echo "SHA256: $signer"

apks=$OUT/$name.apks
"$JAVA_HOME/bin/java" -jar "$BUNDLETOOL" build-apks --bundle="$aab" --output="$apks" --mode=universal --overwrite \
    --ks="$KEYSTORE" --ks-key-alias="$KEY_ALIAS" --ks-pass="file:$KEYSTORE_PASSWORD_FILE"
unzip -p "$apks" universal.apk >"$OUT/$name.apk"
/bin/rm -f "$apks"
echo $((code > last ? code : last)) >"$config.last-build"

say "Built"
ls -l "$aab" "$OUT/$name.apk" | awk '{print $5, $NF}'
