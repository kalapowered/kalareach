#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# What becomes of the work that a person has open when kr changes under it: 23 sessions with shells,
# editors and agents, each agent once idle, with a permission, with a question and with a message that
# waits, and the phones that are out.
#
#   release/test/open-work.sh <published kr> <commit> <published app>...
#
# All of them are commits: what the published kr was built from, what is about to be published, and
# what the phone apps that are out were built from. $TESTS says what runs, all of it by default:
#
#   stay       the published kr updates itself, and everything goes on and comes to its end
#   back       the same, but the new one fails on trial and the published one returns
#   handover   the new kr is killed over and over, while a phone hands things to every program
#
# and $SYSTEMS on what: ubuntu and fedora by default. It builds everything on $BUILD_HOST and runs it
# in containers there. That kr trusts only a key that is made for this run. Where $SIGNED names a
# folder on $BUILD_HOST with a version that a release key signed, as update-from-published.sh takes it,
# no kr is built, and the published program itself updates to that one. It needs $KR_RELEASE_CONFIG,
# see release.sh.

set -euo pipefail

published=$1 commit=$2
shift 2
tests=${TESTS:-stay back handover} systems=${SYSTEMS:-ubuntu fedora}
repo=$(cd "$(dirname "$0")/../.." && pwd)
# shellcheck source=release/linux.sh
. "$repo/release/linux.sh"
# shellcheck source=/dev/null
. "${KR_RELEASE_CONFIG:-$HOME/.config/kalareach-release.env}"
: "${BUILD_HOST:?}" "${BUILD_DIR:?}" "${ZIG:?}"

remote=$BUILD_DIR/open-work
series=$(git -C "$repo" show "$commit:Cargo.toml" | sed -n 's/^version = "\([0-9]*\.[0-9]*\)\.[0-9]*"$/\1/p' | head -1)
old=$series.$(git -C "$repo" rev-list --count "$published")
new=$series.$(git -C "$repo" rev-list --count "$commit")
downloads=$(sed -n 's/^pub const DOWNLOADS: &str = "\(.*\)";$/\1/p' "$repo/brand/src/lib.rs")

echo "== Sources: kr $old, kr $new, and the phones of $*"
# The names are of this computer, so they are filled in here.
# shellcheck disable=SC2029
ssh "$BUILD_HOST" "rm -rf '${remote:?}/src' '${remote:?}/given' && mkdir -p '$remote/src' '$remote/phones' '$remote/given/agents' '$remote/given/phones' '$remote/given/dl'"
for each in "old $published" "new $commit"; do
    read -r name of <<<"$each"
    # shellcheck disable=SC2029
    git -C "$repo" archive "$of" | ssh "$BUILD_HOST" "mkdir '$remote/src/$name' && tar -xm -C '$remote/src/$name'"
done
apps=
for app in "$@"; do
    app=$(git -C "$repo" rev-parse --short=9 "$app")
    apps="$apps $app"
    # shellcheck disable=SC2029
    git -C "$repo" archive "$app" |
        ssh "$BUILD_HOST" "[ -x '$remote/phones/$app' ] || { mkdir '$remote/src/$app' && tar -xm -C '$remote/src/$app'; }; cat >/dev/null"
done
# shellcheck disable=SC2029
COPYFILE_DISABLE=1 tar --no-xattrs -C "$repo/release/test" -cf - person.py open_work.py handover.py |
    ssh "$BUILD_HOST" "tar -xm -C '$remote/given'"

# shellcheck disable=SC2087
ssh "$BUILD_HOST" bash -s <<SCRIPT
set -euo pipefail
${BUILD_SETUP:-}
cd '$remote'
echo "== Building"
# The plugins are in the tree or in a repository of their own, and cargo knows where. An older version
# may have none.
plugins_of() { # tree
    (cd "src/\$1" && cargo metadata --format-version 1 --locked) | python3 -c '
import json, os, sys
print(next((os.path.dirname(one["manifest_path"]) for one in json.load(sys.stdin)["packages"] if one["name"] == "kr-plugins"), ""))'
}
plugins=\$(plugins_of new)
if [ -n '${SIGNED:-}' ]; then
    curl -sS -f '$downloads/$old/kr-linux-x86_64.gz' -o given/old.gz
    cp '${SIGNED:-}/$new/kr-linux-x86_64.gz' given/new.gz
else
    openssl genpkey -algorithm ed25519 -out key.pem
    key=\$(openssl pkey -in key.pem -pubout -outform DER | tail -c 32 | od -An -v -tx1 | tr -d ' \n')
    for tree in old new; do
        python3 - "src/\$tree/brand/src/lib.rs" "\$key" <<'PY'
import re, sys
keys = 'pub const RELEASE_KEYS: [&str; 2] = ["%s"; 2];' % sys.argv[2]
text, found = re.subn(r"pub const RELEASE_KEYS: \[&str; 2\] = \[.*?\];", keys, open(sys.argv[1]).read(), flags=re.S)
assert found == 1
open(sys.argv[1], "w").write(text)
PY
    done
    # Each version has the plugins that it came with, and those of the new one count as newer.
    modules() { # tree serial
        of=\$(plugins_of "\$1")
        [ -n "\$of" ] || return 0
        CARGO_TARGET_DIR=\$PWD/target/modules sh "\$of/build.sh" "\$PWD/modules-\$1" >modules.log 2>&1 || { tail -30 modules.log; exit 1; }
        cp "\$of"/programs/*.toml "modules-\$1/"
        echo "\$2" >"modules-\$1/SERIAL"
    }
    rm -rf modules-old modules-new
    modules old 1
    modules new 2
    # The new one is built as for a release, however long that takes. A target folder for each tree: cargo
    # gives a crate one file name in all of them.
    build() { # tree version settings...
        (
            cd "src/\$1"
            export KR_VERSION=\$2 KR_PLUGINS='$remote/modules-'\$1 CARGO_TARGET_DIR='$remote/target/'\$1
            export CARGO_ZIGBUILD_ZIG_PATH='$ZIG' RUSTFLAGS='$LINUX_RUSTFLAGS' "\${@:3}"
            cargo zigbuild --quiet --release --locked -p kr --target x86_64-unknown-linux-musl
        )
        gzip -n -c "target/\$1/x86_64-unknown-linux-musl/release/kr" >"given/\$1.gz"
    }
    build old $old $QUICK_BUILD
    build new $new
    mkdir -p given/dl/$new
    ln given/new.gz given/dl/$new/kr-linux-x86_64.gz
    printf '{"channel":"test","version":"%s","files":{"linux-x86_64":{"path":"%s/kr-linux-x86_64.gz","sha256":"%s","size":%s,"unpacked":%s}}}\n' \
        $new $new "\$(sha256sum given/new.gz | cut -d' ' -f1)" "\$(stat -c %s given/new.gz)" \
        "\$(stat -c %s target/new/x86_64-unknown-linux-musl/release/kr)" >body
    { openssl pkeyutl -sign -inkey key.pem -rawin -in body | base64 -w 0; printf '\n'; cat body; } >given/dl/test.manifest
    rm key.pem
fi

for app in $apps; do
    if [ ! -x "phones/\$app" ]; then
        (cd "src/\$app" && CARGO_TARGET_DIR='$remote/target/'\$app cargo build --quiet --locked -p kr-core --example phone)
        cp "target/\$app/debug/examples/phone" "phones/\$app"
        rm -r "target/\$app"
    fi
    ln "phones/\$app" "given/phones/\$app"
done
# cargo takes what lies in its own folder for unchanged, whatever commit it is of. The folder has the
# name of the commit there.
agents=\$PWD/target/agents/\$(basename "\$plugins")
CARGO_TARGET_DIR=\$agents cargo build --quiet --locked --manifest-path "\$plugins/Cargo.toml" -p kr-test-agents
cp "\$agents/debug/claude" "\$agents/debug/codex" "\$agents/debug/model" given/agents/
[ -x opencode/opencode ] || bash src/new/scripts/ci-opencode.sh "\$PWD/opencode" >/dev/null
cp opencode/opencode given/agents/

echo "== The computers"
has="zsh bash fish nano less python3 tmux git curl ca-certificates strace"
who='RUN setcap cap_sys_ptrace+ep /usr/bin/strace && useradd -m -s /usr/bin/zsh sam\nUSER sam\nWORKDIR /home/sam\n'
{
    echo "FROM docker.io/library/ubuntu:26.04"
    echo "RUN apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -qq -y \$has vim procps libcap2-bin >/dev/null"
    printf "\$who"
} >ubuntu
{
    echo "FROM registry.fedoraproject.org/fedora:43"
    echo "RUN dnf install -q -y \$has vim-enhanced procps-ng libcap glibc-langpack-en >/dev/null"
    printf "\$who"
} >fedora
engine=\$(command -v podman || command -v docker)
# Two at once would take each other's computers away.
if "\$engine" ps --format '{{.Names}}' | grep '^kr-open-work-'; then
    echo "FAILED: this test runs there already, or these containers of it were left behind" && exit 1
fi
rm -f ./*-*.log
trap 'for box in \$boxes; do "\$engine" rm -f -t 0 "\$box" >/dev/null 2>&1 || :; done' EXIT
boxes=''
run() { # system name program words...
    # Somebody else may run this at the same time.
    system=\$1 box=kr-open-work-\$\$-\$1-\$2
    boxes="\$boxes \$box"
    log=\$1-\$2.log
    shift 2
    "\$engine" rm -f -t 0 "\$box" >/dev/null 2>&1 || :
    # The files of the signed version stay where they are, and only this computer serves them.
    "\$engine" run -d --init --name "\$box" --cap-add SYS_PTRACE --platform linux/amd64 \
        -v "\$PWD/given:/given:ro" -v "${SIGNED:-\$PWD/given/dl}:/given/dl:ro" \
        -e KR_DOWNLOADS=http://127.0.0.1:8099 -e LANG=C.UTF-8 "kr-open-work-\$system" sleep 14400 >/dev/null
    { timeout 14000 "\$engine" exec "\$box" python3 -u "/given/\$@" || echo "FAILED: it ended with \$?"; } >"\$log" 2>&1 &
}
for system in $systems; do
    "\$engine" build -q -t "kr-open-work-\$system" -f "\$system" . >images.txt 2>&1 || { tail images.txt; exit 1; }
done
for test in $tests; do
    # Three share the writes, and they are enough at once.
    [ "\$test" != handover ] || wait
    for system in $systems; do
        case \$test in
            handover) for from in 1 2 3; do run "\$system" "handover-\$from" handover.py "\$from" ${WRITES:-90} 3; done ;;
            *) run "\$system" "\$test" open_work.py "\$test" ;;
        esac
    done
done
wait
wrong=0
for log in ./*-*.log; do
    [ "\$log" != ./modules.log ] || continue
    echo
    echo "== \$(basename "\$log" .log)"
    cat "\$log"
    ! grep -q '^FAILED\|^\[ *[0-9]*\] FAILED' "\$log" || wrong=1
done
exit \$wrong
SCRIPT
