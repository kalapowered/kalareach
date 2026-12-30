#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# A newer plugin reaches an installed kr through the signed list, without a new kr, and answers for
# its shell from then on. Lists that must change nothing: signed by another key, with a damaged
# module, with a lower number, with a module for a newer kr, or with one that doesn't work. A module
# that fails later, or never ends, or is gone from the disk, gives way to the one in kr. And the list
# goes on under the next kr, until one comes that has newer plugins itself.
#
#   release/test/plugins.sh [<commit> [<plugins folder>]]
#
# Builds the commit (HEAD by default), three times, and five sets of plugins on $BUILD_HOST, and runs
# them in a container there. The plugins are those that the commit names, or a folder with their sources. All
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
# shellcheck disable=SC2029
if [ -n "$plugins" ]; then
    COPYFILE_DISABLE=1 tar --no-xattrs --exclude ./target -C "$plugins" -cf - .
else
    # shellcheck source=release/plugins-pinned.sh
    . "$repo/release/plugins-pinned.sh"
    git -C "$plugins" archive "$plugins_commit"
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
bash_answers 'let again = matches!(call, Call::ReadAgain { .. }); match answer(call) { Answer::Text { text } if again => Answer::Text { text: text + " # newer" }, other => other }'
modules newer
mv lib.rs plugins/bash/src/lib.rs
# Nothing asks this before it is in use.
bash_answers 'assert!(!matches!(call, Call::ReadAgain { .. }), "as this test wants"); answer(call)'
modules failing
mv lib.rs plugins/bash/src/lib.rs
bash_answers 'while matches!(call, Call::ReadAgain { .. }) { std::hint::black_box(()); } answer(call)'
modules hanging
mv lib.rs plugins/bash/src/lib.rs
bash_answers 'assert!(!matches!(call, Call::Launch { .. }), "as this test wants"); answer(call)'
modules broken

sign() { # body out [key]
    { openssl pkeyutl -sign -inkey "\${3:-key.pem}" -rawin -in "\$1" | base64 -w 0; printf '\n'; cat "\$1"; } >"\$2"
}
version() { # version, the number of its set of plugins
    echo "\$2" >ours/SERIAL
    (
        cd src
        export KR_VERSION=\$1 KR_PLUGINS='$remote/ours'
        export CARGO_TARGET_DIR='$BUILD_DIR/target-update-test' CARGO_ZIGBUILD_ZIG_PATH='$ZIG'
        export RUSTFLAGS='$LINUX_RUSTFLAGS' $QUICK_BUILD
        cargo zigbuild --quiet --release --locked -p kr --target x86_64-unknown-linux-musl
        cp "\$CARGO_TARGET_DIR/x86_64-unknown-linux-musl/release/kr" ../kr
    )
    mkdir -p "dl/\$1" home
    gzip -n -c kr >"dl/\$1/kr-linux-x86_64.gz"
    printf '{"channel":"test","version":"%s","files":{"linux-x86_64":{"path":"%s/kr-linux-x86_64.gz","sha256":"%s","size":%s,"unpacked":%s}}}\n' \
        "\$1" "\$1" "\$(sha256sum "dl/\$1/kr-linux-x86_64.gz" | cut -d' ' -f1)" \
        "\$(stat -c %s "dl/\$1/kr-linux-x86_64.gz")" "\$(stat -c %s kr)" >"\$1.body"
}
version 0.1.90003 100
version 0.1.90002 5
version 0.1.90001 5
sign 0.1.90001.body dl/test.manifest
for set in ours newer failing hanging; do
    KR_HOME=\$PWD/home ./kr plugins pack "\$set" dl >"\$set.list"
done
# One that doesn't work can't be packed, so the list with it is made of another one.
if KR_HOME=\$PWD/home ./kr plugins pack broken dl >/dev/null 2>said; then echo "FAILED: it packs a broken plugin"; exit 1; fi
grep -q "^bash.wasm: " said && grep -q "as this test wants" said || { cat said; exit 1; }
python3 - <<'PY'
import gzip, hashlib, json
list, module = json.load(open("failing.list")), open("broken/bash.wasm", "rb").read()
packed, name = gzip.compress(module), hashlib.sha256(module).hexdigest()
path = "plugins/%s.wasm.gz" % name
open("dl/" + path, "wb").write(packed)
list["modules"]["bash"].update(sha256=name, path=path, size=len(packed), unpacked=len(module))
json.dump(list, open("broken.list", "w"))
PY
# Puts a list there. The last word changes it, as Python on the list.
offer() { # set number [key] [change]
    python3 - "\$1.list" "\$2" "\${4:-pass}" <<'PY'
import json, sys
list = json.load(open(sys.argv[1]))
list["channel"], list["serial"] = "test", int(sys.argv[2])
exec(sys.argv[3])
json.dump(list, open("body", "w"))
PY
    sign body dl/plugins/test.list "\${3:-key.pem}"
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
fail() { echo "FAILED: \$*"; in_box 'cd /root/.kalareach; ls -l modules; head modules/*.left-out; tail -20 kr.log' || true; exit 1; }
hash_in() { sha256sum "\$1/bash.wasm" | cut -d' ' -f1; }
in_use() { in_box "\$kr plugins --hashes" | sed -n 's/  bash.wasm\$//p'; }
uses() { [ "\$(in_use)" = "\$(hash_in "\$1")" ] || fail "\$2: bash's plugin isn't the one of \$1"; }
# After a new kr took over, its main process looks through the modules first.
comes_to_use() {
    for _ in \$(seq 30); do [ "\$(in_use)" != "\$(hash_in "\$1")" ] || return 0; sleep 1; done
    uses "\$1" "\$2"
}
# What setup says to type in a bash that was open before: its plugin writes that.
says() { # what stands behind it
    said=\$(in_box "bash -c 'KR_FROM=\\\$\\\$ \$kr setup; true'" | sed -n 's/^ *source //p')
    [ "\$said" = "~/.bashrc\$1" ] || fail "it says to type '\$said', not '~/.bashrc\$1'"
}
a_window_opens() {
    id=\$(in_box "cd /root && \$kr new --shell /bin/bash")
    in_box "(sleep 2; printf 'echo it-\"works\"\r'; sleep 2) | timeout 5 script -qfec '\$kr window \$id' /tmp/seen >/dev/null 2>&1; grep -aq it-works /tmp/seen" ||
        fail "a new window doesn't work"
}

say "Installing"
in_box "cd /root && cp /kr kr && ./kr setup --test >/dev/null && rm kr"
uses ours "after setup"
says ''
a_window_opens
echo "  the plugin in kr answers for bash"

say "A newer plugin"
offer newer 10
in_box "\$kr update --details" >said || { cat said; fail "kr update"; }
uses newer "after kr update"
[ "\$(in_box 'ls /root/.kalareach/modules/*.wasm | wc -l')" = 1 ] || fail "it fetched more than the one that changed"
says ' # newer'
a_window_opens
echo "  the newer one answers for bash, without a new kr"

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
offer broken 23
in_box "\$kr update" >/dev/null
uses ours "a module that doesn't work"
echo "  a module that doesn't work: the one in kr"

say "A plugin that fails"
offer failing 24
in_box "\$kr update" >/dev/null
uses failing "after kr update"
says ''
uses ours "after it failed"
a_window_opens
in_box "timeout 70 sh -c 'until grep -q \"a newer plugin is left out, bash: .*as this test wants\" /root/.kalareach/kr.log; do sleep 1; done'" ||
    fail "the log doesn't say it"
echo "  the one in kr answers in its place"
offer hanging 25
in_box "\$kr update" >/dev/null
uses hanging "after kr update"
SECONDS=0
says ''
uses ours "after one that never ends"
echo "  the same for one that never ends, after \$SECONDS s"
offer newer 26
in_box "\$kr update" >/dev/null
says ' # newer'
uses newer "after a better one came"
echo "  and the next one on the list counts again"
in_box "rm /root/.kalareach/modules/*.wasm"
says ''
in_box "\$kr update" >/dev/null
says ' # newer'
echo "  one whose file is gone: the one in kr, until the next look brings it back"

say "A newer kr"
is_at() { [ "\$(in_box "\$kr --version")" = "kr \$1" ] || fail "it is at \$(in_box "\$kr --version")"; }
sign 0.1.90002.body dl/test.manifest
in_box "\$kr update" >/dev/null
is_at 0.1.90002
comes_to_use newer "after the update of kr"
says ' # newer'
echo "  with older plugins: it goes on with those of the list"
sign 0.1.90003.body dl/test.manifest
in_box "\$kr update" >/dev/null
is_at 0.1.90003
uses ours "after an update to a kr with newer plugins"
says ''
echo "  with newer plugins: they are in use"

in_box "\$kr uninstall --yes >/dev/null && ! test -e /root/.kalareach" || fail "uninstall left something"
echo ok
EOF
# shellcheck disable=SC2029
ssh "$BUILD_HOST" "rm -rf '${remote:?}'"
