#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Starts the built app on an emulator made for this, and fails if it isn't running ten seconds
# later. An app that compiles can still stop at its first screen. Needs $ANDROID_HOME and KVM.
#
#   scripts/android-launch.sh <app.apk>
set -euo pipefail

apk=${1:?usage: scripts/android-launch.sh <app.apk>}
sdk=${ANDROID_HOME:?}
image='system-images;android-36;google_apis;x86_64'
adb=$sdk/platform-tools/adb
port=5584
export ANDROID_SERIAL=emulator-$port ANDROID_AVD_HOME
ANDROID_AVD_HOME=$(mktemp -d)

if [ ! -d "$sdk/system-images/android-36/google_apis/x86_64" ] || [ ! -x "$sdk/emulator/emulator" ]; then
    # A download now and then arrives broken. Fetching it again is no retry of a check.
    for attempt in 1 2 3; do
        if { yes || true; } | "$sdk/cmdline-tools/latest/bin/sdkmanager" --install "$image" emulator platform-tools \
            >/dev/null; then
            break
        fi
        [ "$attempt" != 3 ] || exit 1
        sleep 30
    done
fi
echo no | "$sdk/cmdline-tools/latest/bin/avdmanager" create avd -n kr-check -k "$image" >/dev/null
"$sdk/emulator/emulator" -avd kr-check -port $port -no-window -no-audio -no-boot-anim -no-snapshot \
    -gpu swiftshader_indirect >"$ANDROID_AVD_HOME/emulator.log" 2>&1 &
emulator=$!
trap 'kill $emulator 2>/dev/null; wait $emulator 2>/dev/null; rm -rf "${ANDROID_AVD_HOME:?}"' EXIT

for _ in $(seq 150); do
    [ "$(timeout 5 "$adb" shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" != 1 ] || break
    kill -0 $emulator 2>/dev/null || break
    sleep 2
done
[ "$("$adb" shell getprop sys.boot_completed | tr -d '\r')" = 1 ] ||
    { echo "The emulator didn't start:"; tail -20 "$ANDROID_AVD_HOME/emulator.log"; exit 1; }

"$adb" install "$apk" >/dev/null
"$adb" shell am start -W -n to.kala.reach/.MainActivity
sleep 10
crashed=$("$adb" logcat -d -b crash | grep -F to.kala.reach || true)
if [ -n "$crashed" ] || ! "$adb" shell pidof to.kala.reach >/dev/null; then
    echo "The app stopped within ten seconds of starting."
    "$adb" logcat -d -b crash | tail -40
    exit 1
fi
echo "The app still runs ten seconds after starting."
