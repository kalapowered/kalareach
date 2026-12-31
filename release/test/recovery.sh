#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# The way back when a new version fails: with a full disk, with nobody there who types kr, while a
# download is under way, when it runs but no phone could get in, when it hangs, and when
# update.json is damaged.
#
#   release/test/recovery.sh [<commit>]
#
# Builds versions of the commit (HEAD by default) on $BUILD_HOST, some of them broken on purpose,
# and runs them in containers there, as update.sh does: they trust only a key that is made for this
# run. It needs $KR_RELEASE_CONFIG for the build machine, see release.sh.

set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
# shellcheck source=release/linux.sh
. "$repo/release/linux.sh"
# shellcheck source=/dev/null
. "${KR_RELEASE_CONFIG:-$HOME/.config/kalareach-release.env}"
: "${BUILD_HOST:?}" "${BUILD_DIR:?}" "${ZIG:?}"

remote=$BUILD_DIR/recovery-test
work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT
good=0.1.90011 dies=0.1.90012 never=0.1.90013 later=0.1.90014 deaf=0.1.90015 hangs=0.1.90016
openssl genpkey -algorithm ed25519 -out "$work/key.pem"
key=$(openssl pkey -in "$work/key.pem" -pubout -outform DER | tail -c 32 | od -An -v -tx1 | tr -d ' \n')

echo "== Building six versions"
# The names are of this computer, so they are filled in here.
# shellcheck disable=SC2029
git -C "$repo" archive "${1:-HEAD}" |
    ssh "$BUILD_HOST" "rm -rf '${remote:?}' && mkdir -p '$remote/src' && tar -xm -C '$remote/src'"
# shellcheck disable=SC2087
ssh "$BUILD_HOST" bash -s <<EOF
set -euo pipefail
${BUILD_SETUP:-}
cd '$remote/src'
python3 - "$key" <<'PY'
import re, sys
path = "brand/src/lib.rs"
keys = 'pub const RELEASE_KEYS: [&str; 2] = ["%s"; 2];' % sys.argv[1]
text, found = re.subn(r"pub const RELEASE_KEYS: \[&str; 2\] = \[.*?\];", keys, open(path).read(), flags=re.S)
assert found == 1
open(path, "w").write(text)
PY
# One run at a time: cargo gives two copies of the source the same files in the target folder, and
# one run would take the other's program. It goes by the times of the files, and ours were unpacked
# before we waited, so they are made new here.
exec 9>'$BUILD_DIR/test-builds.lock'
flock 9
find . -type f -exec touch {} +
export CARGO_TARGET_DIR='$BUILD_DIR/target-update-test' CARGO_ZIGBUILD_ZIG_PATH='$ZIG'
export RUSTFLAGS='$LINUX_RUSTFLAGS' $QUICK_BUILD
build() {
    KR_VERSION=\$1 cargo zigbuild --quiet --release --locked -p kr --target x86_64-unknown-linux-musl
    program=\$CARGO_TARGET_DIR/x86_64-unknown-linux-musl/release/kr
    mkdir -p "../dl/\$1" ../body
    gzip -n -c "\$program" >"../dl/\$1/kr-linux-x86_64.gz"
    printf '{"channel":"test","version":"%s","files":{"linux-x86_64":{"path":"%s/kr-linux-x86_64.gz","sha256":"%s","size":%s,"unpacked":%s}}}\n' \
        "\$1" "\$1" "\$(sha256sum "../dl/\$1/kr-linux-x86_64.gz" | cut -d' ' -f1)" \
        "\$(stat -c %s "../dl/\$1/kr-linux-x86_64.gz")" "\$(stat -c %s "\$program")" >"../body/\$1"
}
main=crates/kr/src/hub/run.rs
# The broken ones pass their self-test, which runs with a KR_HOME.
broken() { # version file perl-substitution
    cp "\$2" ../kept
    perl -0pi -e "\$3" "\$2"
    ! cmp -s ../kept "\$2"
    build \$1
    cp ../kept "\$2"
}
build $good
build $later
# Its main process dies three seconds after it said that it was healthy.
broken $dies \$main 's/^( *)(update::healthy\(.*\);)/\$1\$2\n\$1if std::env::var_os("KR_HOME").is_none() { tokio::spawn(async { tokio::time::sleep(std::time::Duration::from_secs(3)).await; std::process::abort() }); }/m'
# Its main process stops answering three seconds after it said that it was healthy: both of the
# threads that everything runs on stop for good.
broken $hangs \$main 's/^( *)(update::healthy\(.*\);)/\$1\$2\n\$1if std::env::var_os("KR_HOME").is_none() { for _ in 0..2 { tokio::spawn(async { tokio::time::sleep(std::time::Duration::from_secs(3)).await; std::thread::park() }); } }/m'
# No phone could get in: the connection for them fails to start.
broken $deaf crates/kr/src/link/mod.rs 's/^(pub async fn start\(.*\n)/\$1    anyhow::ensure!(std::env::var_os("KR_HOME").is_some(), "broken on purpose");\n/m'
# Its main process stops before it opens the door for phones, and so never says that it is.
broken $never \$main 's/^( *)(let phones = match link::start)/\$1if std::env::var_os("KR_HOME").is_none() { std::future::pending::<()>().await; }\n\$1\$2/m'
EOF

mkdir -p "$work/signed"
for version in $good $dies $never $later $deaf $hangs; do
    scp -q "$BUILD_HOST:$remote/body/$version" "$work/body"
    { openssl pkeyutl -sign -inkey "$work/key.pem" -rawin -in "$work/body" | base64 | tr -d '\n'; printf '\n'; cat "$work/body"; } >"$work/signed/$version"
done
scp -q -r "$work/signed" "$repo/release/test/serve.py" "$BUILD_HOST:$remote/"

# shellcheck disable=SC2087
ssh "$BUILD_HOST" bash -s <<EOF
set -euo pipefail
cd '$remote'
engine=\$(command -v podman || command -v docker)
# Somebody else may run this at the same time.
box=kr-recovery-test-\$\$
python3 serve.py dl >port & server=\$!
trap 'kill \$server; "\$engine" rm -f -t 0 \$box >/dev/null 2>&1' EXIT
for _ in 1 2 3 4 5 6 7 8 9 10; do [ -s port ] && break; sleep 0.3; done
offer() { cp "signed/\$1" dl/test.manifest; }
in_box() { "\$engine" exec \$box sh -c "\$1"; }
kr=/root/.kalareach/bin/kr
fail() { echo "FAILED: \$*"; in_box 'cat /root/.kalareach/update.json; tail -20 /root/.kalareach/kr.log; df /root' || true; exit 1; }
installed() { in_box "\$kr --version" | cut -d' ' -f2; }
main_runs() { in_box 'readlink /proc/\$(cat /root/.kalareach/run/update.pid)/exe' 2>/dev/null | sed -n 's|.*/versions/\([^/]*\)/kr.*|\1|p'; }
wait_main() { for _ in \$(seq 60); do [ "\$(main_runs)" = "\$1" ] && return 0; sleep 0.5; done; fail "the main process runs \$(main_runs), not \$1"; }
# A computer with the good version, in a home folder on a disk of its own. These quick builds are twice
# as big as a release, and three of them have to fit, with one still packed.
start() {
    rm -f dl/slow dl/cut
    offer $good
    "\$engine" rm -f -t 0 \$box >/dev/null 2>&1 || true
    "\$engine" run -d --init --name \$box --platform linux/amd64 --network host --tmpfs /root:rw,exec,size=192m \
        -e KR_DOWNLOADS="http://127.0.0.1:\$(cat port)" -v "\$PWD/dl/$good/kr-linux-x86_64.gz:/old.gz:ro" \
        docker.io/library/debian:trixie sleep 900 >/dev/null
    in_box "cd /root && gzip -dc /old.gz >kr && chmod 755 kr && ./kr setup --test >/dev/null && rm kr"
    [ "\$(installed)" = $good ] || fail "setup installed \$(installed)"
    wait_main $good
}
take() {
    offer \$1
    out=\$(in_box "\$kr update") || fail "kr update: \$out"
    [ "\$(installed)" = \$1 ] || fail "\$1 wasn't installed: \$out"
}

echo "== A full disk"
start
take $dies
wait_main $dies
in_box 'dd if=/dev/zero of=/root/fill bs=64k 2>/dev/null; dd if=/dev/zero of=/root/fill2 bs=512 2>/dev/null; true'
echo "  $dies is installed, its main process dies soon, and the disk is full: \$(in_box 'df /root | tail -1')"
# Each command that needs the main process starts it.
for attempt in 1 2 3 4 5 6; do
    sleep 4
    in_box "\$kr status >/dev/null 2>&1" || true
    [ "\$(installed)" = $good ] && break
done
[ "\$(installed)" = $good ] || fail "still on \$(installed)"
wait_main $good
in_box "\$kr status" >status || fail "kr status after going back"
grep -q 'KalaReach is' status || fail "kr status says nothing"
echo "  back on $good after \$attempt commands, and it runs with the disk still full"

echo "== A version that dies at start, and nobody types kr"
start
take $dies
since=\$SECONDS
# Read from the link, because any kr command could start a main process.
linked() { in_box 'readlink /root/.kalareach/bin/kr'; }
for _ in \$(seq 120); do linked | grep -q $good && break; sleep 1; done
linked | grep -q $good || fail "still on \$(linked)"
wait_main $good
echo "  after \$((SECONDS - since))s $good is back"

echo "== Uninstalled while its main process keeps dying"
start
take $dies
sleep 5
in_box "\$kr uninstall --yes >/dev/null" || fail "kr uninstall"
# Longer than its watcher waits between two tries.
sleep 8
left=\$(in_box 'ls -d /root/.kalareach 2>/dev/null; ls -l /proc/[0-9]*/exe 2>/dev/null | grep kalareach' || true)
[ -z "\$left" ] || fail "it left \$left"
echo "  nothing of it is left, and nothing of it runs"

echo "== A version that no phone could reach"
start
take $deaf
wait_main $deaf
since=\$SECONDS
echo "  $deaf runs, and its connection for phones fails to start"
for _ in \$(seq 100); do [ "\$(installed)" = $good ] && break; sleep 1; done
[ "\$(installed)" = $good ] || fail "still on \$(installed)"
wait_main $good
echo "  after \$((SECONDS - since))s $good is back"

echo "== A version whose main process hangs"
start
take $hangs
wait_main $hangs
since=\$SECONDS
echo "  $hangs runs, and its main process stops answering"
for _ in \$(seq 300); do [ "\$(installed)" = $good ] && break; sleep 1; done
[ "\$(installed)" = $good ] || fail "still on \$(installed)"
wait_main $good
hung=\$(in_box 'grep -c "stopped answering" /root/.kalareach/kr.log')
[ "\$hung" -ge 3 ] || fail "it noticed \$hung times"
in_box "\$kr status >/dev/null" || fail "kr status"
echo "  noticed \$hung times; after \$((SECONDS - since))s $good is back"

echo "== A damaged update.json"
start
take $never
wait_main $never
in_box 'echo "{\\"trial\\":" >/root/.kalareach/update.json'
# The next command that writes the file, and the clean-up that goes with it.
in_box "\$kr update >/dev/null 2>&1; \$kr update >/dev/null 2>&1; true"
in_box "test -x /root/.kalareach/versions/$good/kr" || fail "the version to go back to is gone"
in_box 'test -s /root/.kalareach/update.json.damaged' || fail "the damaged file is gone"
since=\$SECONDS
echo "  $never never gets healthy, and update.json was damaged; $good is still on disk"
for _ in \$(seq 100); do [ "\$(installed)" = $good ] && break; sleep 1; done
[ "\$(installed)" = $good ] || fail "still on \$(installed)"
wait_main $good
echo "  after \$((SECONDS - since))s $good is back"

# For each of the two ends of the download that the way back has to wait for.
for end in cut whole; do
    echo "== A download during the way back (\$end)"
    start
    take $never
    wait_main $never
    echo 100 >dl/slow
    [ \$end = whole ] || touch dl/cut
    offer $later
    "\$engine" exec -d \$box sh -c "\$kr update >/root/update.log 2>&1"
    since=\$SECONDS
    echo "  $never is installed and never gets healthy; a slow download of $later has begun"
    sleep 80
    [ "\$(installed)" = $never ] || fail "it went back during the download: \$(installed)"
    echo "  after \$((SECONDS - since))s the way back still waits for the download"
    want=$good
    [ \$end = cut ] || want=$later
    for _ in \$(seq 100); do [ "\$(installed)" = \$want ] && break; sleep 1; done
    [ "\$(installed)" = \$want ] || fail "on \$(installed), not \$want: \$(in_box 'cat /root/update.log')"
    wait_main \$want
    in_box "\$kr status >/dev/null" || fail "kr status"
    echo "  after \$((SECONDS - since))s it runs \$want: \$(in_box 'cat /root/update.log' | tail -1)"
done
echo "ok"
EOF
# shellcheck disable=SC2029
ssh "$BUILD_HOST" "rm -rf '${remote:?}'"
