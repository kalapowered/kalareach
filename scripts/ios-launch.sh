#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Starts the built app on a simulator made for this, and fails if it isn't running ten seconds
# later. An app that compiles can still stop at its first screen.
#
#   scripts/ios-launch.sh <KalaReach.app>
set -euo pipefail

app=${1:?usage: scripts/ios-launch.sh <KalaReach.app>}
# The newest plain iPhone. The list goes from new to old, which `tail` would get wrong.
type=$(xcrun simctl list devicetypes | grep -E '^iPhone [0-9]+ \(' | sort -n -k2 | tail -1 | sed 's/ (com\.apple.*//')
udid=$(xcrun simctl create kr-check "$type")
trap 'xcrun simctl shutdown "$udid" >/dev/null 2>&1; xcrun simctl delete "$udid"' EXIT
xcrun simctl boot "$udid"
xcrun simctl bootstatus "$udid" >/dev/null
xcrun simctl install "$udid" "$app"
# Says "to.kala.reach: <process>", and the process is one of this Mac's.
started=$(xcrun simctl launch "$udid" to.kala.reach)
sleep 10
if ! kill -0 "${started##* }" 2>/dev/null; then
    echo "The app stopped within ten seconds of starting on an $type."
    xcrun simctl spawn "$udid" log show --last 1m --style compact \
        --predicate 'process == "KalaReach" AND (messageType == error OR messageType == fault)' | tail -30
    exit 1
fi
echo "The app still runs ten seconds after starting on an $type."
