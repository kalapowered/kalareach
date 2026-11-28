#!/usr/bin/env bash
# shellcheck shell=bash disable=SC1090,SC1091,SC2154
# Installs Playwright 1.63.0 for Node into DP_PW with its pinned browsers in
# PLAYWRIGHT_BROWSERS_PATH, then checks the browser revisions the package names.
set -eu
DP_DIR=$(cd "$(dirname "$0")" && pwd)
export DP_DIR
. "$DP_DIR/programs.sh"
. "$DP_DIR/leg-guards.sh"
mkdir "${DP_PW:?}" "${PLAYWRIGHT_BROWSERS_PATH:?}"
npm install --prefix "$DP_PW" --no-audit --no-fund --no-package-lock playwright@1.63.0
"$DP_PW/node_modules/.bin/playwright" install chromium firefox
json=$DP_PW/node_modules/playwright-core/browsers.json
revision() {
    "$PY" -I -c 'import json, sys
d = json.load(open(sys.argv[1]))
print([b["revision"] for b in d["browsers"] if b["name"] == sys.argv[2]][0])' "$json" "$1"
}
chromium=$(revision chromium)
firefox=$(revision firefox)
echo "== browser revisions: chromium $chromium, firefox $firefox"
guard_revisions "$chromium" "$firefox"
