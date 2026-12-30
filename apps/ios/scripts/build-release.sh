#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# build-release.sh [output folder, default apps/ios/build]: a signed App Store .ipa from the command line,
# checked and then validated by Apple. Settings: see settings.sh.
#   BUILD_NUMBER=n   use this build number (default: one above the highest that App Store Connect has)
#   VALIDATE=0       leave out Apple's validation
# Signing happens with a temporary HOME and a copy of the keychain, so your keychain search list, your
# Xcode folders and the keychain itself stay as they are.
set -euo pipefail
HERE=$(cd "$(dirname "$0")/.." && pwd)
# shellcheck source=settings.sh
. "$HERE/scripts/settings.sh"
OUT=${1:-$HERE/build}
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)

# Never ship a core that obeys the test settings.
CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=false "$HERE/../../scripts/core-ios.sh"
py "$HERE/scripts/setup-apple.py" "$OUT/profiles"
BUILD=${BUILD_NUMBER:-$(py "$HERE/scripts/asc.py" next-build)}
echo "building 0.1.0 ($BUILD)"
(cd "$HERE" && xcodegen generate >/dev/null)

SIGN_HOME=$(mktemp -d /private/tmp/kr-sign.XXXXXX)
trap '/bin/rm -rf "${SIGN_HOME:?}"' EXIT
mkdir -p "$SIGN_HOME/Library/Preferences" "$SIGN_HOME/Library/Developer/Xcode/UserData/Provisioning Profiles"
for p in "$OUT"/profiles/*.mobileprovision; do
  uuid=$(security cms -D -i "$p" 2>/dev/null | plutil -extract UUID raw -o - -)
  cp "$p" "$SIGN_HOME/Library/Developer/Xcode/UserData/Provisioning Profiles/$uuid.mobileprovision"
done
cp "$KEYCHAIN" "$SIGN_HOME/sign.keychain-db"
# The password reaches `security` on stdin (printf is part of the shell), never on a command line.
printf 'list-keychains -d user -s "%s"\nunlock-keychain -p "%s" "%s"\n' "$SIGN_HOME/sign.keychain-db" \
  "$(cat "$KEYCHAIN_PASSWORD_FILE")" "$SIGN_HOME/sign.keychain-db" | HOME=$SIGN_HOME security -i >/dev/null

xc() { HOME=$SIGN_HOME CFFIXED_USER_HOME=$SIGN_HOME xcodebuild "$@"; }
/bin/rm -rf "${OUT:?}/KalaReach.xcarchive" "${OUT:?}/export"
(cd "$HERE" && xc archive -project KalaReach.xcodeproj -scheme KalaReach -destination generic/platform=iOS \
  -archivePath "$OUT/KalaReach.xcarchive" -derivedDataPath "$OUT/derived" -skipPackagePluginValidation \
  CURRENT_PROJECT_VERSION="$BUILD" >"$OUT/archive.log" 2>&1) ||
  { grep -a -E "error:|ARCHIVE" "$OUT/archive.log" | sort -u | head; exit 1; }

cat >"$OUT/export.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>method</key><string>app-store-connect</string>
  <key>teamID</key><string>$KR_TEAM</string>
  <key>signingStyle</key><string>manual</string>
  <key>signingCertificate</key><string>Apple Distribution</string>
  <key>provisioningProfiles</key><dict>
    <key>to.kala.reach</key><string>KalaReach App Store</string>
    <key>to.kala.reach.push</key><string>KalaReach Push App Store</string>
    <key>to.kala.reach.card</key><string>KalaReach Card App Store</string>
  </dict>
  <key>manageAppVersionAndBuildNumber</key><false/>
  <key>uploadSymbols</key><true/>
</dict></plist>
PLIST
xc -exportArchive -archivePath "$OUT/KalaReach.xcarchive" -exportPath "$OUT/export" \
  -exportOptionsPlist "$OUT/export.plist" >"$OUT/export.log" 2>&1 ||
  { grep -a -E "error|EXPORT" "$OUT/export.log" | head; exit 1; }
IPA=$OUT/export/KalaReach.ipa

# What was really signed.
LOOK=$(mktemp -d /private/tmp/kr-ipa.XXXXXX)
unzip -q "$IPA" -d "$LOOK"
for bundle in "$LOOK"/Payload/KalaReach.app "$LOOK"/Payload/KalaReach.app/PlugIns/*.appex; do
  codesign --verify --strict "$bundle"
  echo "== ${bundle##*/}"
  codesign -dvv "$bundle" 2>&1 | grep -E "^(Identifier|Authority=Apple Distribution|TeamIdentifier)"
  codesign -d --entitlements - --xml "$bundle" 2>/dev/null | plutil -convert json -o - -
  echo
done
/bin/rm -rf "${LOOK:?}"
echo "ipa: $IPA ($(stat -f %z "$IPA") bytes, build $BUILD)"

[ "${VALIDATE:-1}" = 1 ] || exit 0
"$HERE/scripts/testflight.sh" validate "$IPA"
