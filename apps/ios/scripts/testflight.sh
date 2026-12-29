#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# testflight.sh check                           read-only: the testers' group, the latest build, the next number
# testflight.sh validate <ipa>                  Apple checks the .ipa; nothing is uploaded
# testflight.sh upload <ipa> "<what to test>"   upload, wait, add to the testers' group, send to beta review,
#                                               wait until testers can install it
# testflight.sh after-upload <version> <build> "<text>"   only the steps after the upload (safe to repeat)
# Settings: see settings.sh.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
# shellcheck source=settings.sh
. "$HERE/settings.sh"

# altool finds the key file by its name, AuthKey_<id>.p8, in this folder.
altool() {
  API_PRIVATE_KEYS_DIR=$(dirname "$ASC_KEY") xcrun altool "$@" --apiKey "$ASC_KEY_ID" --apiIssuer "$ASC_ISSUER" 2>&1 |
    sed -E 's/[[:alnum:]._+-]+@[[:alnum:].-]+\.[a-z]+/<account>/g'
}

case "${1:-}" in
  check) py "$HERE/testflight.py" check ;;
  validate) altool --validate-app --type ios --file "${2:?ipa}" ;;
  upload)
    IPA=${2:?ipa}
    TEXT=${3:?what to test}
    plist() { unzip -p "$IPA" 'Payload/KalaReach.app/Info.plist' | plutil -extract "$1" raw -o - -; }
    BUILD=$(plist CFBundleVersion)
    VERSION=$(plist CFBundleShortVersionString)
    echo "uploading $VERSION ($BUILD); altool can say nothing for 15 minutes"
    altool --upload-app --type ios --file "$IPA"
    py "$HERE/testflight.py" after-upload "$VERSION" "$BUILD" "$TEXT"
    ;;
  after-upload) py "$HERE/testflight.py" after-upload "${2:?version}" "${3:?build number}" "${4:?what to test}" ;;
  *)
    sed -n '3,9p' "$0"
    exit 2
    ;;
esac
