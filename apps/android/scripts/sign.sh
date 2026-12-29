#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Signs app bundles (.aab) and APKs with the upload key, in place.
#
#   apps/android/scripts/sign.sh <file.aab|file.apk> ...
#
# KR_ANDROID_KEYSTORE is a PKCS12 file, KR_ANDROID_KEYSTORE_PASSWORD_FILE holds its password, and
# KR_ANDROID_KEY_ALIAS names the key (default "upload"). The password is never on a command line.
# APKs need apksigner from the build tools in ANDROID_HOME; bundles need jarsigner from a JDK.
set -euo pipefail

: "${KR_ANDROID_KEYSTORE:?set KR_ANDROID_KEYSTORE to the keystore file}"
: "${KR_ANDROID_KEYSTORE_PASSWORD_FILE:?set KR_ANDROID_KEYSTORE_PASSWORD_FILE}"
alias=${KR_ANDROID_KEY_ALIAS:-upload}
jarsigner=${JAVA_HOME:+$JAVA_HOME/bin/}jarsigner

for file in "$@"; do
    case $file in
        *.aab)
            "$jarsigner" -keystore "$KR_ANDROID_KEYSTORE" -storetype PKCS12 \
                -storepass:file "$KR_ANDROID_KEYSTORE_PASSWORD_FILE" -sigalg SHA256withRSA \
                -digestalg SHA-256 "$file" "$alias" >/dev/null
            "$jarsigner" -verify "$file" >/dev/null
            ;;
        *.apk)
            apksigner=$(ls -d "${ANDROID_HOME:?set ANDROID_HOME}"/build-tools/*/apksigner | sort -V | tail -1)
            # Aligned for 16 KB pages before signing, as the store asks.
            "$(dirname "$apksigner")/zipalign" -f -P 16 4 "$file" "$file.aligned"
            mv "$file.aligned" "$file"
            "$apksigner" sign --ks "$KR_ANDROID_KEYSTORE" --ks-type PKCS12 --ks-key-alias "$alias" \
                --ks-pass "file:$KR_ANDROID_KEYSTORE_PASSWORD_FILE" "$file"
            "$apksigner" verify "$file"
            ;;
        *) echo "sign: not an app bundle or an APK: $file" >&2; exit 2 ;;
    esac
    echo "signed $file"
done
