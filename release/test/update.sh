#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# A long job survives a closed window, a killed main process and two updates, with all of its
# output. Then a version whose main process dies a moment after its start is installed, and left
# behind again.
#
#   release/test/update.sh [<commit>]
#
# Builds four versions of the commit (HEAD by default) on $BUILD_HOST, the last one broken on
# purpose, and runs them in a container there. They trust only a key that is made for this run, so
# nothing signed here means anything to an installed kr. It needs $KR_RELEASE_CONFIG for the build
# machine, see release.sh.

set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
# shellcheck source=release/linux.sh
. "$repo/release/linux.sh"
# shellcheck source=/dev/null
. "${KR_RELEASE_CONFIG:-$HOME/.config/kalareach-release.env}"
: "${BUILD_HOST:?}" "${BUILD_DIR:?}" "${ZIG:?}"

remote=$BUILD_DIR/update-test
work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT
v1=0.1.90001 v2=0.1.90002 v3=0.1.90003 broken=0.1.90004
openssl genpkey -algorithm ed25519 -out "$work/key.pem"
key=$(openssl pkey -in "$work/key.pem" -pubout -outform DER | tail -c 32 | od -An -v -tx1 | tr -d ' \n')

echo "== Building four versions"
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
build $v1
build $v2
build $v3
# Its self-test passes, which runs with a KR_HOME. Its real main process dies three seconds after
# it said that it was healthy.
sed -i 's/^\( *\)update::healthy(.*);/&\n\1if std::env::var_os("KR_HOME").is_none() { tokio::spawn(async { tokio::time::sleep(std::time::Duration::from_secs(3)).await; std::process::abort() }); }/' crates/kr/src/hub/run.rs
grep -q 'process::abort' crates/kr/src/hub/run.rs
build $broken
EOF

mkdir -p "$work/signed"
for version in $v1 $v2 $v3 $broken; do
    scp -q "$BUILD_HOST:$remote/body/$version" "$work/body"
    { openssl pkeyutl -sign -inkey "$work/key.pem" -rawin -in "$work/body" | base64 | tr -d '\n'; printf '\n'; cat "$work/body"; } >"$work/signed/$version"
done
scp -q -r "$work/signed" "$repo/release/test/serve.py" "$BUILD_HOST:$remote/"

echo "== Updating"
# shellcheck disable=SC2087
ssh "$BUILD_HOST" bash -s <<EOF
set -euo pipefail
cd '$remote'
engine=\$(command -v podman || command -v docker)
# Somebody else may run this at the same time.
box=kr-update-test-\$\$
python3 serve.py dl >port & server=\$!
trap 'kill \$server; "\$engine" rm -f -t 0 \$box >/dev/null 2>&1' EXIT
for _ in 1 2 3 4 5 6 7 8 9 10; do [ -s port ] && break; sleep 0.3; done
offer() { cp "signed/\$1" dl/test.manifest; }
offer $v1
"\$engine" rm -f -t 0 \$box >/dev/null 2>&1 || true
"\$engine" run -d --init --name \$box --platform linux/amd64 --network host \
    -e TERM=xterm -e KR_DOWNLOADS="http://127.0.0.1:\$(cat port)" -v "\$PWD/dl/$v1/kr-linux-x86_64.gz:/old.gz:ro" \
    docker.io/library/debian:trixie sleep 900 >/dev/null
in_box() { "\$engine" exec \$box sh -c "\$1"; }
kr=/root/.kalareach/bin/kr
fail() { echo "FAILED: \$*"; in_box 'cat /root/.kalareach/update.json; tail -20 /root/.kalareach/kr.log' || true; exit 1; }
installed() { in_box "\$kr --version"; }
# The version of the main process that runs now.
main_runs() { in_box 'readlink /proc/\$(cat /root/.kalareach/run/update.pid)/exe' 2>/dev/null | sed -n 's|.*/versions/\([^/]*\)/kr.*|\1|p'; }
wait_main() { for _ in \$(seq 30); do [ "\$(main_runs)" = "\$1" ] && return 0; sleep 0.5; done; fail "the main process runs \$(main_runs), not \$1"; }
# What a new window of the session shows, after it was open for this many seconds.
look() { in_box "sleep \$((\$1 + 2)) | timeout \$1 script -qfec '\$kr window \$id' /tmp/seen >/dev/null 2>&1; tr -d '\r' </tmp/seen"; }

in_box "cd /root && gzip -dc /old.gz >kr && chmod 755 kr && ./kr setup --test >/dev/null && rm kr"
[ "\$(installed)" = "kr $v1" ] || fail "setup installed \$(installed)"
wait_main $v1

id=\$(in_box "cd /root && \$kr new --shell /bin/sh")
job='for i in \$(seq 1200); do echo line-\$i; sleep 0.1; done; echo job-is-"over"\r'
in_box "(sleep 1; printf '\$job'; sleep 3) | timeout 3 script -qfec '\$kr window \$id' /dev/null >/dev/null 2>&1" || true
started=\$SECONDS
echo "  a job of two minutes runs in session \$id, and its window is closed"

in_box 'kill -9 \$(cat /root/.kalareach/run/update.pid)'
echo "  the main process is killed"

# A code for a phone is showing: the new version is installed and waits for it to be done with.
offer $v2
in_box "sleep 60 | script -qfec '\$kr pair' /tmp/pair >/dev/null 2>&1 & echo \\\$! >/tmp/pair.pid; sleep 1"
out=\$(in_box "\$kr update") || fail "kr update: \$out"
sleep 5
[ "\$(main_runs)" = "$v1" ] || fail "while a code showed the main process runs \$(main_runs), not $v1"
in_box 'kill -0 \$(cat /tmp/pair.pid)' || fail "kr pair ended by itself: \$(in_box 'cat /tmp/pair')"
in_box 'kill \$(cat /tmp/pair.pid)'
wait_main $v2
echo "  $v2 waited for kr pair to be closed"

for version in $v3; do
    offer \$version
    out=\$(in_box "\$kr update") || fail "kr update: \$out"
    [ "\$(installed)" = "kr \$version" ] || fail "after kr update: \$(installed). \$out"
    in_box "\$kr status >/dev/null" || fail "kr status"
    wait_main \$version
    echo "  updated to \$version: \$out"
done

in_box "test -x /root/.kalareach/versions/$v1/kr" || fail "the version that the job's session runs from is gone"
screen=\$(look 2)
grep -q 'line-[0-9]' <<<"\$screen" || fail "the window shows no output"
grep -q 'job-is-over' <<<"\$screen" && fail "the job ended before the updates did"
echo "  the job still runs after \$((SECONDS - started)) seconds"
sleep \$((135 - (SECONDS - started)))
screen=\$(look 3)
missing=\$(grep -ao 'line-[0-9][0-9]*' <<<"\$screen" | cut -d- -f2 | awk '\$1 != NR {print NR; exit} END {if (NR != 1200) print NR " lines"}')
[ -z "\$missing" ] || fail "output is missing at \$missing"
grep -q 'job-is-over' <<<"\$screen" || fail "the job didn't finish"
echo "  the job finished and all 1200 lines are there"

offer $broken
out=\$(in_box "\$kr update") || fail "kr update: \$out"
[ "\$(installed)" = "kr $broken" ] || fail "the broken version wasn't installed: \$out"
echo "  installed $broken, whose main process dies soon after its start"
# Each command that needs the main process starts it. After three failures the old one is back.
for attempt in 1 2 3 4 5 6; do
    sleep 4
    in_box "\$kr status >/dev/null 2>&1" || true
    [ "\$(installed)" = "kr $v3" ] && break
done
[ "\$(installed)" = "kr $v3" ] || fail "still on \$(installed)"
wait_main $v3
in_box "\$kr status" >status || fail "kr status after going back"
grep -q . status || fail "kr status shows nothing"
out=\$(in_box "\$kr update") || fail "kr update: \$out"
[ "\$(installed)" = "kr $v3" ] || fail "the broken version came back"
echo "  back on $v3 after \$attempt commands, and it stays: \$out"
screen=\$(look 3)
grep -q 'job-is-over' <<<"\$screen" || fail "the session is gone"
echo "  the session is still there"
echo "ok"
EOF
# shellcheck disable=SC2029
ssh "$BUILD_HOST" "rm -rf '${remote:?}'"
