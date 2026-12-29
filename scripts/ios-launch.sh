#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Starts the built app on a simulator made for this, and fails if it isn't running ten seconds
# later. An app that compiles can still stop at its first screen.
#
#   scripts/ios-launch.sh boot               makes the simulator and begins to boot it, which takes
#                                            minutes and can happen while the app is built
#   scripts/ios-launch.sh <KalaReach.app>    starts the app on it, and deletes it afterwards
set -euo pipefail

what=${1:?usage: scripts/ios-launch.sh boot, or scripts/ios-launch.sh <KalaReach.app>}
made() { xcrun simctl list devices | sed -n 's/^ *kr-check (\([0-9A-F-]*\)).*/\1/p' | head -1; }

udid=$(made)
if [ -z "$udid" ]; then
    # The newest plain iPhone. The list goes from new to old, which `tail` would get wrong.
    type=$(xcrun simctl list devicetypes | grep -E '^iPhone [0-9]+ \(' | sort -n -k2 | tail -1 |
        sed 's/ (com\.apple.*//')
    udid=$(xcrun simctl create kr-check "$type")
    xcrun simctl boot "$udid"
fi
[ "$what" != boot ] || exit 0

trap 'xcrun simctl shutdown "$udid" >/dev/null 2>&1; xcrun simctl delete "$udid"' EXIT
xcrun simctl bootstatus "$udid" -b >/dev/null

xcrun simctl install "$udid" "$what"
pid=$(xcrun simctl launch "$udid" to.kala.reach | awk '{print $2}')
sleep 10
# A simulator's programs are this machine's, so the number says whether it still runs.
if ! kill -0 "$pid" 2>/dev/null; then
    echo "The app stopped within ten seconds of starting."
    xcrun simctl spawn "$udid" log show --last 1m --style compact \
        --predicate 'process == "KalaReach" AND messageType >= 16' | tail -40
    exit 1
fi
echo "The app still runs ten seconds after starting."
