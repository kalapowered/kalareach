#!/usr/bin/env bash
# shellcheck shell=bash disable=SC1090,SC1091,SC2154
# The runner's facts, read-only, in the log; and the start check on the two variables that would let
# the product reach the runner's own service manager or replace it.
set -u
DP_DIR=$(cd "$(dirname "$0")" && pwd)
export DP_DIR
. "$DP_DIR/programs.sh"
. "$DP_DIR/leg-guards.sh"
guard_start_env || exit 4
echo "== system: $(sw_vers -productName) $(sw_vers -productVersion) $(uname -m)"
echo "== developer folder: $(xcode-select -p)"
xcodebuild -version
echo "== console user: $(stat -f %Su /dev/console), this user number: $(id -u)"
