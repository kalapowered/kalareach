#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# A computer updates itself hours before a phone does. So the app of the release before must work
# with a new kr, and a new app with the kr of the release before, also while kr updates itself.
#
#   release/test/compat.sh <app commit> <kr commit> [<commit>]
#
# <app commit> is what the published phone apps were built from, <kr commit> what the published kr
# was built from, and <commit> (HEAD by default) is what is about to be published. Each pair runs
# crates/kr/tests/compat.rs, the one of <commit>, with the apps' core of its own tree.
#
# It runs on $BUILD_HOST over ssh, in $BUILD_DIR/compat, or here if BUILD_HOST is empty. Either
# way on Linux, with cargo (after $BUILD_SETUP), python3 and script.

set -euo pipefail

app=$1 before=$2 after=${3:-HEAD}
repo=$(cd "$(dirname "$0")/../.." && pwd)
config=${KR_RELEASE_CONFIG:-$HOME/.config/kalareach-release.env}
# shellcheck source=/dev/null
[ ! -r "$config" ] || . "$config"
host=${BUILD_HOST:-}
work=${BUILD_DIR:-$(mktemp -d)}/compat

# The names are of this computer, so they are filled in here.
# shellcheck disable=SC2029
on_host() { if [ -n "$host" ]; then ssh "$host" "$1"; else bash -c "$1"; fi; }

# The number that a release of a commit would have, as release.sh counts it.
number_of() { git -C "$repo" rev-list --count "$1"; }
series=$(git -C "$repo" show "$after:Cargo.toml" | sed -n 's/^version = "\([0-9]*\.[0-9]*\)\.[0-9]*"$/\1/p' | head -1)
old=$series.$(number_of "$before")
new=$series.$(number_of "$after")
next=$series.$(($(number_of "$after") + 1))
[ "$old" != "$new" ] || { echo "kr before and kr after have the same number, $old" >&2; exit 1; }

# A computer adds a phone of its account only when the two digits that the phone shows are typed.
# The test builds of the apps from before 30 December 2026 06:00 (+02:00) show none, and a kr that
# asks for them turns those away. Every later app must be added: a new kr works with the app of the
# release before.
may_refuse=
if [ "$(git -C "$repo" show -s --format=%ct "$app")" -lt 1798603200 ] &&
    ! git -C "$repo" grep -q CHECK_LABEL "$app" -- crates/kr-wire/src/account.rs; then
    may_refuse=1
fi

echo "== Sources: the app $(git -C "$repo" rev-parse --short "$app"), kr $old $(git -C "$repo" rev-parse --short "$before"), and $(git -C "$repo" rev-parse --short "$after")"
on_host "rm -rf '${work:?}' && mkdir -p '$work/app' '$work/before' '$work/after'"
for tree in "app $app" "before $before" "after $after"; do
    read -r name commit <<<"$tree"
    # With the time of now, or cargo would take what it built of another commit for this one.
    git -C "$repo" archive "$commit" | on_host "tar -xm -C '$work/$name'"
done
# The old tree doesn't have the test, or has an older one.
git -C "$repo" archive "$after" crates/kr/tests/compat.rs crates/kr/tests/machine |
    on_host "tar -xm -C '$work/app'"

echo "== Building"
# shellcheck disable=SC2087
on_host "bash -s" <<SCRIPT
set -euo pipefail
${BUILD_SETUP:-}
# A folder for each tree: cargo gives a crate of the workspace one file name in all of them.
into() { # tree
    cd "$work/\$1"
    export CARGO_TARGET_DIR="${BUILD_DIR:-$work}/target-compat/\$1"
}
build_kr() { # tree version
    into "\$1"
    KR_VERSION=\$2 cargo build --quiet --locked -p kr
    cp "\$CARGO_TARGET_DIR/debug/kr" "$work/kr-\$2"
}
build_test() { # tree
    into "\$1"
    built=\$(cargo test --locked -p kr --test compat --no-run 2>&1) || { echo "\$built"; exit 1; }
    cp "\$(sed -n 's/.*Executable tests\/compat.rs (\(.*\))\$/\1/p' <<<"\$built")" "$work/test-\$1"
}
build_kr before $old
build_kr after $new
build_kr after $next
build_test app
build_test after
SCRIPT

failed=0
run() { # test first then what may_refuse
    echo "== $4: kr $2, then kr $3"
    on_host "cd '$work' && KR_FIRST='$work/kr-$2' KR_THEN='$work/kr-$3' KR_APP_MAY_BE_REFUSED='${5:-}' \
        timeout 600 ./test-$1 --ignored --nocapture" || { failed=1; echo "FAILED: $4"; }
}
run app "$old" "$new" "The app before, on a computer that updates" "$may_refuse"
run app "$new" "$next" "The app before, pairing with the new kr" "$may_refuse"
run after "$old" "$new" "The new app, on a computer that hasn't updated yet"

[ "$failed" = 0 ] || exit 1
on_host "rm -rf '${work:?}'"
echo "== All three pairs work"
