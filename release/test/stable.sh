#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# The first stable version, rehearsed: which computers move to it and which stay on the test
# versions. It builds four versions of the commit, publishes them to a server of its own, makes the
# stable list with `release.sh --promote`, and installs with the real install script. Twice it takes
# a version back with `release.sh --back`.
#
#   release/test/stable.sh [<commit>]
#
# The server is on this computer and the containers on $BUILD_HOST reach it through ssh. The
# versions trust only a key that is made for this run, so nothing signed here means anything to an
# installed kr. It needs $KR_RELEASE_CONFIG for the build machine, see release.sh.

set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
# shellcheck source=release/linux.sh
. "$repo/release/linux.sh"
# shellcheck source=/dev/null
. "${KR_RELEASE_CONFIG:-$HOME/.config/kalareach-release.env}"
: "${BUILD_HOST:?}" "${BUILD_DIR:?}" "${ZIG:?}"

remote=$BUILD_DIR/stable-test
# Somebody else may run this at the same time.
boxes=kr-stable-$$
# Not on a removable volume: the server reads from here, and macOS would ask about that.
work=$(mktemp -d /private/tmp/kr-stable.XXXXXX)
server='' tunnel=''
cleanup() {
    [ -z "$tunnel" ] || kill "$tunnel" 2>/dev/null || :
    [ -z "$server" ] || kill "$server" 2>/dev/null || :
    # Quietly: the shell would report the server it just ended.
    wait 2>/dev/null || :
    # shellcheck disable=SC2029
    ssh "$BUILD_HOST" "docker=\$(command -v podman || command -v docker); \$docker rm -f -t 0 $boxes-asked $boxes-installed $boxes-later $boxes-ahead >/dev/null 2>&1; rm -rf '${remote:?}'" || :
    rm -rf "${work:?}"
}
trap cleanup EXIT
a=0.1.90001 b=0.1.90002 c=0.1.90003 d=0.1.90004
openssl genpkey -algorithm ed25519 -out "$work/key.pem"
key=$(openssl pkey -in "$work/key.pem" -pubout -outform DER | tail -c 32 | od -An -v -tx1 | tr -d ' \n')

echo "== Building four versions"
# The scripts run from this copy too: they trust the keys that they find in it.
src=$work/src
mkdir "$src"
git -C "$repo" archive "${1:-HEAD}" | tar -x -C "$src"
python3 - "$src/brand/src/lib.rs" "$key" <<'PY'
import re, sys
path = sys.argv[1]
# One on a line, as update-from-published.sh reads them.
keys = 'pub const RELEASE_KEYS: [&str; 2] = [\n%s];' % ('    "%s",\n' % sys.argv[2] * 2)
text, found = re.subn(r"pub const RELEASE_KEYS: \[&str; 2\] = \[.*?\];", keys, open(path).read(), flags=re.S)
assert found == 1
open(path, "w").write(text)
PY
# The names are of this computer, so they are filled in here.
# shellcheck disable=SC2029
COPYFILE_DISABLE=1 tar --no-xattrs -C "$src" -cf - . |
    ssh "$BUILD_HOST" "rm -rf '${remote:?}' && mkdir -p '$remote/src' && tar -xm -C '$remote/src'"
# shellcheck disable=SC2087
ssh "$BUILD_HOST" bash -s <<EOF
set -euo pipefail
${BUILD_SETUP:-}
cd '$remote/src'
# One run at a time: cargo gives two copies of the source the same files in the target folder, and
# one run would take the other's program. It goes by the times of the files, and ours were unpacked
# before we waited, so they are made new here.
exec 9>'$BUILD_DIR/test-builds.lock'
flock 9
find . -type f -exec touch {} +
export CARGO_TARGET_DIR='$BUILD_DIR/target-update-test' CARGO_ZIGBUILD_ZIG_PATH='$ZIG'
export RUSTFLAGS='$LINUX_RUSTFLAGS' $QUICK_BUILD
for version in $a $b $c $d; do
    KR_VERSION=\$version cargo zigbuild --quiet --release --locked -p kr --target x86_64-unknown-linux-musl
    program=\$CARGO_TARGET_DIR/x86_64-unknown-linux-musl/release/kr
    mkdir -p "../dl/\$version"
    gzip -n -c "\$program" >"../dl/\$version/kr-linux-x86_64.gz"
    printf '{"channel":"test","version":"%s","files":{"linux-x86_64":{"path":"%s/kr-linux-x86_64.gz","sha256":"%s","size":%s,"unpacked":%s}}}\n' \
        "\$version" "\$version" "\$(sha256sum "../dl/\$version/kr-linux-x86_64.gz" | cut -d' ' -f1)" \
        "\$(stat -c %s "../dl/\$version/kr-linux-x86_64.gz")" "\$(stat -c %s "\$program")" >"../dl/\$version/body"
done
EOF

scp -q -r "$BUILD_HOST:$remote/dl" "$work/dl"
cp "$src/install/install.sh" "$work/dl/"
sign() { # body out
    { openssl pkeyutl -sign -inkey "$work/key.pem" -rawin -in "$1" | base64 | tr -d '\n'; printf '\n'; cat "$1"; } >"$2"
}
for version in $a $b $c $d; do
    sign "$work/dl/$version/body" "$work/dl/$version/manifest"
done
# Publishes a version on the test channel, as release.sh does.
offer() { # version
    cp "$work/dl/$1/manifest" "$work/dl/test.manifest"
    jq -r '.version, (.files | to_entries[] | "kr-\(.key).gz \(.value.sha256) \(.value.path)")' "$work/dl/$1/body" >"$work/dl/test.txt"
}

python3 -I "$repo/release/test/serve.py" "$work/dl" >"$work/port" &
server=$!
for _ in 1 2 3 4 5 6 7 8 9 10; do [ -s "$work/port" ] && break; sleep 0.3; done
port=$(cat "$work/port")
downloads=http://127.0.0.1:$port
ssh -o ControlPath=none -o ExitOnForwardFailure=yes -N -R "$port:127.0.0.1:$port" "$BUILD_HOST" &
tunnel=$!

# `release.sh --promote` with a folder where the storage is.
cat >"$work/put" <<'PUT'
#!/bin/sh
# Called as: put r2 object put <bucket>/<key> --file <file> ...
mkdir -p "$(dirname "$FOLDER/${4#*/}")" && cp "$6" "$FOLDER/${4#*/}"
PUT
chmod 755 "$work/put"
printf '%s\n' "WORK='$work/release'" "SIGNING_KEY='$work/key.pem'" "BUCKET=rehearsal" \
    "export FOLDER='$work/dl'" "WRANGLER='$work/put'" "DOWNLOADS_URL=$downloads" \
    "BUILD_HOST='$BUILD_HOST'" "BUILD_DIR='$remote'" >"$work/config"
promote() { KR_RELEASE_CONFIG=$work/config "$src/release/release.sh" --promote "$1" | sed 's/^/  /'; }
back() { KR_RELEASE_CONFIG=$work/config "$src/release/release.sh" --back "$1" | sed 's/^/  /'; }
# A list of plugins with this number and nothing on it.
plugins() { # channel number
    mkdir -p "$work/dl/plugins"
    printf '{"channel":"%s","serial":%s,"plugins":{},"modules":{}}\n' "$1" "$2" >"$work/list"
    sign "$work/list" "$work/dl/plugins/$1.list"
}

engine=$(ssh "$BUILD_HOST" 'command -v podman || command -v docker')
# shellcheck disable=SC2029
in_box() { ssh "$BUILD_HOST" "$engine exec $boxes-$1 sh -c '$2'"; }
kr=/root/.kalareach/bin/kr
fail() { echo "FAILED: $*"; exit 1; }
install() { # box what-the-person-sets
    in_box "$1" "wget -qO- $downloads/install.sh | $2 sh >/tmp/install.log 2>&1" || fail "the install in $1 didn't work"
}
start() { # box
    # shellcheck disable=SC2029
    ssh "$BUILD_HOST" "$engine rm -f -t 0 $boxes-$1 >/dev/null 2>&1; $engine run -d --init --name $boxes-$1 --platform linux/amd64 --network host -e KR_DOWNLOADS=$downloads docker.io/library/alpine:3.22 sleep 900 >/dev/null"
}
# Has it look for a newer version now, as the main process does by itself every few hours.
look() { in_box "$1" "$kr update >/dev/null" || fail "kr update in $1 didn't work"; }
# What is on the disk, without having it look.
is_at() { # box version channel
    local now takes
    now=$(in_box "$1" "$kr --version")
    takes=$(in_box "$1" "cat /root/.kalareach/update.json" | jq -r 'if .test then "test" else "stable" end')
    [ "$now, $takes" = "kr $2, $3" ] || fail "$1 has $now and takes $takes versions, not $2 and $3"
    echo "  $1: $2, takes $3 versions"
}

# The tunnel stands a moment after ssh starts, and on a busy box many seconds after.
# shellcheck disable=SC2029
reaches_us() { ssh "$BUILD_HOST" "curl -sf -o /dev/null $downloads/install.sh"; }
for _ in $(seq 60); do
    ! reaches_us || break
    sleep 1
done
reaches_us || fail "$BUILD_HOST can't reach the downloads on this computer"

echo "== Before there is a stable version"
offer $a
for box in installed asked; do start $box; done
install installed ''
install asked KR_CHANNEL=test
is_at installed $a test
is_at asked $a test
offer $b
look installed
look asked
is_at installed $b test
is_at asked $b test
offer $c
look installed
is_at installed $c test
echo "  $c does harm, so nobody gets it any more. Who has it keeps it until there is a newer one."
back $b
start ahead
install ahead ''
look installed
is_at ahead $b test
is_at installed $c test
offer $d
look ahead
is_at ahead $d test
# A list that is signed, but as the test list, says nothing about stable versions.
cp "$work/dl/test.manifest" "$work/dl/stable.manifest"
look ahead
is_at ahead $d test

echo "== The first stable version is $c, and the test channel is at $d"
# Those that move read the plugins of the stable channel from then on.
plugins test 5
plugins stable 4
if promote $c >/dev/null 2>&1; then fail "it was promoted while its plugins were older"; fi
plugins stable 5
promote $c
rm -r "$work/dl/plugins"
look installed
look ahead
look asked
start later
install later ''
is_at installed $c stable
is_at ahead $d stable
is_at asked $d test
is_at later $c stable

echo "== Installed again by somebody who asked for test versions once"
install asked ''
look asked
is_at asked $d test

echo "== $d becomes stable"
promote $d
look installed
look later
is_at installed $d stable
is_at later $d stable
echo "== $d does harm, so both channels go back to $c"
back $c
[ "$(head -1 "$work/dl/stable.txt") $(head -1 "$work/dl/test.txt")" = "$c $c" ] || fail "a channel isn't at $c"
look installed
start later
install later ''
is_at installed $d stable
is_at later $c stable
if back $c >/dev/null 2>&1; then fail "it went back to the same version twice"; fi
echo "== And asked for again"
in_box installed "$kr update --test >/dev/null" || fail "kr update --test didn't work"
look installed
is_at installed $d test
echo "ok"
