# shellcheck shell=bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Sourced by the release scripts. Reads who signs and where builds go from $KR_IOS_CONFIG
# (default ~/.config/kalareach-ios-release.env), a bash file outside the repository with:
#   KR_TEAM                          the Apple team
#   APP_ID, TESTFLIGHT_GROUP         the app in App Store Connect and its group of testers
#   ASC_KEY, ASC_KEY_ID, ASC_ISSUER  the App Store Connect API key (.p8)
#   KEYCHAIN, KEYCHAIN_PASSWORD_FILE a keychain that holds the Apple Distribution identity

config=${KR_IOS_CONFIG:-$HOME/.config/kalareach-ios-release.env}
[ -r "$config" ] || { echo "no settings at $config" >&2; exit 1; }
set -a
# shellcheck source=/dev/null
. "$config"
set +a
: "${KR_TEAM:?}" "${APP_ID:?}" "${TESTFLIGHT_GROUP:?}" "${ASC_KEY:?}" "${ASC_KEY_ID:?}" "${ASC_ISSUER:?}"
: "${KEYCHAIN:?}" "${KEYCHAIN_PASSWORD_FILE:?}"

# Runs one of the Python scripts here with what it needs. It reads the App Store Connect key, so all
# that gets installed for it is pinned.
py() {
  uv run --quiet --no-project --with cryptography==51.0.1 --with cffi==2.1.1 --with pycparser==3.12 \
    python -I -B "$@"
}
