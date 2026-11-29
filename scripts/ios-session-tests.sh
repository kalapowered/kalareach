#!/usr/bin/env bash
# Runs the unit tests of the iOS application's Swift package, `apps/companion/native/platform/ios/
# Session`, on the Mac that runs this script: `xcodebuild test` of the package's own scheme with the
# macOS destination. There is no simulator, no application and no signing identity.
#
#   scripts/ios-session-tests.sh [--results=<file>] [-- <xcodebuild arguments>]
#
#   --results=<file>   Where the tests' result tree is written, as `xcrun xcresulttool get
#                      test-results tests` prints it, whatever xcodebuild's exit status. The result
#                      bundle itself is kept beside it, with `.xcresult` for `.json`, also when
#                      xcresulttool cannot read it: then there is no file, and the exit status is
#                      not 0. The conformance report reads the file. Neither path may exist yet: the
#                      script refuses an existing one, and removes nothing that it did not make.
#   --                 What follows goes to xcodebuild after the scheme, for example
#                      `-only-testing:CompanionScanTests/QrReaderTests/<method>`. The macOS
#                      destination is this script's choice, so a `-destination` among them is refused.
#
# The exit status is xcodebuild's, or 1 when xcodebuild succeeded and its result bundle could not be
# read. The package has no dependency, so nothing is fetched. The build's files go to a folder this
# script makes and removes when it ends; that folder is the only thing it removes. The tests read the
# repository's pairing fixtures by the path of their own source file, so they need the repository's
# tree beside the package.
#
# The tests are built with the newest Xcode that is installed under a versioned name
# (`/Applications/Xcode_<version>.app`, as a hosted runner has them) or is the one selected, by its
# own version and build number. DEVELOPER_DIR names another.

set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
package_directory="$root/apps/companion/native/platform/ios/Session"
scheme="companion-session-Package"

results=""
xcode_arguments=()
while [ $# -gt 0 ]; do
    case "$1" in
        --results=*) results="${1#--results=}" ;;
        --)
            shift
            xcode_arguments=("$@")
            break
            ;;
        -h|--help)
            /usr/bin/awk 'NR == 1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "${BASH_SOURCE[0]}"
            exit 2
            ;;
        *)
            echo "ios-session-tests: unknown argument $1" >&2
            exit 2
            ;;
    esac
    shift
done

for argument in ${xcode_arguments[@]+"${xcode_arguments[@]}"}; do
    if [ "$argument" = "-destination" ]; then
        echo "ios-session-tests: the destination is this script's choice, so -destination is refused" >&2
        exit 2
    fi
done

# The path stays the same when the script changes directory.
case "$results" in
    "" | /*) ;;
    *) results="$PWD/$results" ;;
esac

# shellcheck source=scripts/lib/xcode.sh
. "$root/scripts/lib/xcode.sh"

for tool in xcodebuild xcrun python3 sw_vers; do
    command -v "$tool" > /dev/null 2>&1 || { echo "ios-session-tests: $tool is needed and is not on the path" >&2; exit 2; }
done

bundle_kept="${results%.json}.xcresult"
if [ -n "$results" ]; then
    for path in "$results" "$bundle_kept"; do
        if [ -e "$path" ] || [ -L "$path" ]; then
            echo "ios-session-tests: $path exists already, and this script removes nothing that it did not make" >&2
            exit 2
        fi
    done
fi

kr_select_xcode

work="$(mktemp -d "${TMPDIR:-/tmp}/kr-session-tests.XXXXXX")"
# shellcheck disable=SC2329 # run by the trap below
cleanup() {
    rm -rf "${work:?}"
}
trap cleanup EXIT

echo "kr-tool: xcode: $(xcodebuild -version | paste -sd' ' -)"
echo "kr-tool: macos: $(sw_vers -productVersion) ($(sw_vers -buildVersion))"

cd "$package_directory"
status=0
xcodebuild test -scheme "$scheme" -destination "platform=macOS,arch=$(uname -m)" \
    -derivedDataPath "$work/DerivedData" -resultBundlePath "$work/session.xcresult" \
    -disableAutomaticPackageResolution \
    ${xcode_arguments[@]+"${xcode_arguments[@]}"} || status=$?

if [ -n "$results" ] && [ -d "$work/session.xcresult" ]; then
    # The bundle is kept whether or not xcresulttool can read it, so that a failure to read it can
    # be diagnosed from the bundle.
    mkdir -p "$(dirname "$results")"
    cp -R "$work/session.xcresult" "$bundle_kept"
    if xcrun xcresulttool get test-results tests --path "$work/session.xcresult" --compact > "$work/tests.json"; then
        cp "$work/tests.json" "$results"
    else
        echo "ios-session-tests: xcresulttool could not read the result bundle, which is kept at $bundle_kept" >&2
        [ "$status" -ne 0 ] || status=1
    fi
fi
exit "$status"
