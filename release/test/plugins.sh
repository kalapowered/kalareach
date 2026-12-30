#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# A newer plugin reaches an installed kr through the signed list, without a new kr, and starts the
# shell of the next window. Lists that must change nothing: signed by another key, with a damaged
# module, with a lower number, with a module for a newer kr. And a module that fails gives way to the
# one in kr.
#
#   release/test/plugins.sh [<commit> [<plugins folder>]]
#
# Builds the commit (HEAD by default) and three sets of plugins on $BUILD_HOST, and runs them in a
# container there. The plugins are those that the commit names, or a folder with their sources. All
# of it trusts only a key that is made for this run. It needs $KR_RELEASE_CONFIG, see release.sh.

set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
commit=${1:-HEAD} plugins=${2:-}
# shellcheck source=release/linux.sh
. "$repo/release/linux.sh"
# shellcheck source=/dev/null
. "${KR_RELEASE_CONFIG:-$HOME/.config/kalareach-release.env}"
: "${BUILD_HOST:?}" "${BUILD_DIR:?}" "${ZIG:?}" "${WORK:?}"

remote=$BUILD_DIR/plugins-test
# The names are of this computer, so they are filled in here.
# shellcheck disable=SC2029
git -C "$repo" archive "$commit" |
    ssh "$BUILD_HOST" "rm -rf '${remote:?}' && mkdir -p '$remote/src' '$remote/plugins' && tar -xm -C '$remote/src'"
if [ -n "$plugins" ]; then
    COPYFILE_DISABLE=1 tar --no-xattrs --exclude ./target -C "$plugins" -cf - .
else
    # shellcheck source=release/plugins-pinned.sh
    . "$repo/release/plugins-pinned.sh"
    git -C "$plugins" archive "$plugins_commit"
    # shellcheck disable=SC2029
fi | ssh "$BUILD_HOST" "tar -xm -C '$remote/plugins'"
scp -q "$repo/release/test/serve.py" "$BUILD_HOST:$remote/"

# shellcheck disable=SC2087
ssh "$BUILD_HOST" bash -s <<EOF
set -euo pipefail
${BUILD_SETUP:-}
cd '$remote'
say() { printf '\n== %s\n' "\$*"; }

say "Building"
openssl genpkey -algorithm ed25519 -out key.pem
openssl genpkey -algorithm ed25519 -out other.pem
python3 - "\$(openssl pkey -in key.pem -pubout -outform DER | tail -c 32 | od -An -v -tx1 | tr -d ' \n')" <<'PY'
import re, sys
path = "src/brand/src/lib.rs"
keys = 'pub const RELEASE_KEYS: [&str; 2] = ["%s"; 2];' % sys.argv[1]
text, found = re.subn(r"pub const RELEASE_KEYS: \[&str; 2\] = \[.*?\];", keys, open(path).read(), flags=re.S)
assert found == 1
open(path, "w").write(text)
PY
# One run at a time, see update.sh.
exec 9>'$BUILD_DIR/test-builds.lock'
flock 9
modules() { # set, with its files without code
    CARGO_TARGET_DIR='$BUILD_DIR/target-plugins-test' sh plugins/build.sh "\$PWD/\$1" 2>"\$1.log" || { tail -30 "\$1.log"; exit 1; }
    cp plugins/programs/*.toml "\$1/"
}
# The plugin of bash answers as before, but for this.
bash_answers() { # rust
    cp plugins/bash/src/lib.rs lib.rs
    python3 - "\$1" <<'PY'
import sys
path = "plugins/bash/src/lib.rs"
text = open(path).read()
was = "\nfn call(call: Call) -> Answer {\n"
assert text.count(was) == 1
text = text.replace(was, "\nfn answer(call: Call) -> Answer {\n")
open(path, "w").write(text + "\nfn call(call: Call) -> Answer {\n" + sys.argv[1] + "\n}\n")
PY
}
mkdir -p dl
modules ours
bash_answers 'let mut answer = answer(call); if let Answer::Launch(launch) = &mut answer { launch.env.insert("PLUGIN".to_owned(), "newer".to_owned()); } answer'
modules newer
mv lib.rs plugins/bash/src/lib.rs
bash_answers 'assert!(!matches!(call, Call::Launch { .. }), "as this test wants"); answer(call)'
modules failing

version=0.1.90001
echo 5 >ours/SERIAL
(
    cd src
    export KR_VERSION=\$version KR_PLUGINS='$remote/ours'
    export CARGO_TARGET_DIR='$BUILD_DIR/target-update-test' CARGO_ZIGBUILD_ZIG_PATH='$ZIG'
    export RUSTFLAGS='$LINUX_RUSTFLAGS' $QUICK_BUILD
    cargo zigbuild --quiet --release --locked -p kr --target x86_64-unknown-linux-musl
    cp "\$CARGO_TARGET_DIR/x86_64-unknown-linux-musl/release/kr" ../kr
)
mkdir -p "dl/\$version" home
gzip -n -c kr >"dl/\$version/kr-linux-x86_64.gz"
sign() { # body out [key]
    { openssl pkeyutl -sign -inkey "\${3:-key.pem}" -rawin -in "\$1" | base64 -w 0; printf '\n'; cat "\$1"; } >"\$2"
}
printf '{"channel":"test","version":"%s","files":{"linux-x86_64":{"path":"%s/kr-linux-x86_64.gz","sha256":"%s","size":%s,"unpacked":%s}}}\n' \
    "\$version" "\$version" "\$(sha256sum "dl/\$version/kr-linux-x86_64.gz" | cut -d' ' -f1)" \
    "\$(stat -c %s "dl/\$version/kr-linux-x86_64.gz")" "\$(stat -c %s kr)" >body
sign body dl/test.manifest
for set in ours newer failing; do
    KR_HOME=\$PWD/home ./kr plugins pack "\$set" dl >"\$set.list"
done
# Puts a list there. The last word changes it, as Python on the list.
offer() { # set number [key] [change]
    python3 - "\$1.list" "\$2" "\${4:-pass}" <<'PY'
import json, sys
list = json.load(open(sys.argv[1]))
list["channel"], list["serial"] = "test", int(sys.argv[2])
exec(sys.argv[3])
json.dump(list, open("body", "w"))
PY
    sign body dl/test.plugins "\${3:-key.pem}"
}

engine=\$(command -v podman || command -v docker)
box=kr-plugins-test
python3 serve.py dl >port & server=\$!
trap 'kill \$server; "\$engine" rm -f -t 0 \$box >/dev/null 2>&1' EXIT
for _ in 1 2 3 4 5 6 7 8 9 10; do [ -s port ] && break; sleep 0.3; done
"\$engine" rm -f -t 0 \$box >/dev/null 2>&1 || true
"\$engine" run -d --init --name \$box --platform linux/amd64 --network host \
    -e TERM=xterm -e KR_DOWNLOADS="http://127.0.0.1:\$(cat port)" -v "\$PWD/kr:/kr:ro" \
    docker.io/library/debian:trixie sleep 1800 >/dev/null
in_box() { "\$engine" exec \$box sh -c "\$1"; }
kr=/root/.kalareach/bin/kr
fail() { echo "FAILED: \$*"; in_box 'ls -l /root/.kalareach/modules; cat /root/.kalareach/modules/left-out; tail -20 /root/.kalareach/kr.log' || true; exit 1; }
hash_in() { sha256sum "\$1/bash.wasm" | cut -d' ' -f1; }
in_use() { in_box "\$kr plugins --hashes" | sed -n 's/  bash.wasm\$//p'; }
uses() { [ "\$(in_use)" = "\$(hash_in "\$1")" ] || fail "\$2: bash's plugin isn't the one of \$1"; }
# What the plugin told the shell of a new window. The main process looks for a new list once a minute.
told() {
    id=\$(in_box "cd /root && \$kr new --shell /bin/bash")
    in_box "(sleep 2; printf 'echo told-\"[\\\$PLUGIN]\"\r'; sleep 2) | timeout 5 script -qfec '\$kr window \$id' /tmp/seen >/dev/null 2>&1; tr -d '\r' </tmp/seen" |
        grep -ao 'told-\[[a-z]*\]' | tail -1
}
starts_with() { # what
    for _ in \$(seq 16); do
        said=\$(told)
        [ "\$said" != "told-[\$1]" ] || return 0
        sleep 1
    done
    fail "a new window was told \${said:-nothing}, not [\$1]"
}

say "Installing"
in_box "cd /root && cp /kr kr && ./kr setup --test >/dev/null && rm kr"
uses ours "after setup"
starts_with ''
echo "  bash is started by the plugin in kr"

say "A newer plugin"
offer newer 10
in_box "\$kr update --details" >said || { cat said; fail "kr update"; }
uses newer "after kr update"
[ "\$(in_box 'ls /root/.kalareach/modules | wc -l')" = 1 ] || fail "it fetched more than the one that changed"
starts_with newer
echo "  bash is started by the newer one, without a new kr"

say "Lists that change nothing"
unchanged() { in_box "\$kr update" >said 2>&1 || true; uses newer "\$1"; echo "  \$1"; }
offer failing 20 other.pem
unchanged "signed by another key"
offer ours 9
unchanged "a lower number"
offer failing 21
file=dl/\$(python3 -c 'import json; print(json.load(open("failing.list"))["modules"]["bash"]["path"])')
mv "\$file" whole
head -c 50000 whole >"\$file"
unchanged "a module cut in half"
cp "dl/\$(python3 -c 'import json; print(json.load(open("ours.list"))["modules"]["zsh"]["path"])')" "\$file"
unchanged "another module in its place"
rm "\$file"
unchanged "no module there"
mv whole "\$file"
offer newer 22 key.pem 'list["modules"]["bash"]["interface"] = 1000'
in_box "\$kr update" >/dev/null
uses ours "a module for a newer kr"
echo "  a module for a newer kr: the one in kr"

say "A plugin that fails"
offer failing 23
in_box "\$kr update" >/dev/null
uses failing "after kr update"
starts_with ''
uses ours "after it failed"
in_box "timeout 70 sh -c 'until grep -q \"a newer plugin is left out, bash: .*as this test wants\" /root/.kalareach/kr.log; do sleep 1; done'" ||
    fail "the log doesn't say it"
echo "  the shell starts all the same, by the one in kr"
offer newer 24
in_box "\$kr update" >/dev/null
starts_with newer
uses newer "after a better one came"
echo "  and the next one on the list counts again"

in_box "\$kr uninstall --yes >/dev/null && ! test -e /root/.kalareach" || fail "uninstall left something"
echo ok
EOF
# shellcheck disable=SC2029
ssh "$BUILD_HOST" "rm -rf '${remote:?}'"
