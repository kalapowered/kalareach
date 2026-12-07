#!/bin/sh
# Self-test of scripts/install.sh.
#
#   sh scripts/install-selftest.sh [--shell SHELL] [--script FILE] [--list | --exact CASE]
#
# Each case runs a copy of the script, piped to SHELL as the install command pipes it, against a
# stand-in for the site and for GitHub: a local HTTPS server on 127.0.0.1 that redirects the archive
# as GitHub does. The copy differs from the script in four constant lines, which name the stand-in;
# the test proves that, and that no address in the copy is anything but the stand-in, before any
# case runs, and stops if the proof fails. A case's HOME, store and temporary folder lie inside its
# own folder under one temporary folder that the test removes at its end. The programs that the
# script asks the system (id, uname, getconf, sw_vers, sysctl, file, codesign) and kr itself are
# stand-ins on PATH; the test starts no other program than the stand-in server and the script's own
# children, and sends no signal. The signature check on macOS is the real one only on a Mac, where
# it is run by hand on the archive of a cut.

# The stand-in programs are written from single-quoted text on purpose: their variables are read
# when they run, not when they are written.
# shellcheck disable=SC2016

set -u

shell_name='sh'
script=
only=
list=no
while [ $# -gt 0 ]; do
    case $1 in
        --shell) shell_name=${2:?}; shift 2 ;;
        --script) script=${2:?}; shift 2 ;;
        --exact) only=${2:?}; shift 2 ;;
        --list) list=yes; shift ;;
        *) printf 'unknown argument: %s\n' "$1" >&2; exit 2 ;;
    esac
done

here=$(cd "$(dirname "$0")" && pwd -P)
repo=$(dirname "$here")
[ -n "$script" ] || script=$here/install.sh
tool=$here/make-tester-latest.py

all_cases="installs_fresh installs_on_mac rosetta_takes_arm64 updates_through_the_store starts_setup_with_a_terminal
requirement_is_the_release_check committed_root_digest script_text malformed_pointer
wrong_archive_hash url_outside_base root_refused unsupported_system missing_prerequisite signature_failure
cut_script temp_removed root_digest_mismatch archive_longer_than_pointer second_redirect_refused
redirect_to_http_refused"

if [ "$list" = yes ]; then
    # shellcheck disable=SC2086 # one case name to a word
    printf '%s\n' $all_cases
    exit 0
fi

shell_path=$(command -v "$shell_name") || { printf 'no shell %s\n' "$shell_name" >&2; exit 2; }
for need in python3 openssl awk grep diff head tar gzip curl mktemp; do
    command -v "$need" >/dev/null 2>&1 || { printf 'the self-test needs %s\n' "$need" >&2; exit 2; }
done
real_tar=$(command -v tar)

work=$(mktemp -d "${TMPDIR:-/tmp}/kr-install-selftest.XXXXXXXX") || exit 2
work=$(cd "$work" && pwd -P)
trap 'rm -rf "${work:?}"' EXIT

mkdir "$work/tls"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -keyout "$work/tls/key.pem" \
    -out "$work/tls/cert.pem" -days 2 -subj /CN=127.0.0.1 -addext subjectAltName=IP:127.0.0.1 >/dev/null 2>&1 \
    || { printf 'cannot make the stand-in certificate\n' >&2; exit 2; }

cat > "$work/server.py" <<'EOF'
import http.server, os, ssl, sys, time, urllib.parse
serve, out, cert, key = sys.argv[1:5]
# An https listener, which is the stand-in for the site and for GitHub, and a plain listener that
# only a redirect to http could reach. The case's folder names the redirect to make: a file
# two_hops, or a file redirect_http. Every request and every file's bytes sent are noted.
def note(text):
    with open(os.path.join(out, "requests.log"), "a") as log:
        log.write(text + "\n")
class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass
    def head(self, status, length, extra=()):
        self.send_response(status)
        for name, value in extra:
            self.send_header(name, value)
        self.send_header("Content-Length", str(length))
        self.end_headers()
    def do_GET(self):
        note(("PLAINTEXT " if self.server.plain else "GET ") + self.path)
        path = urllib.parse.unquote(self.path.split("?")[0])
        name = urllib.parse.quote(os.path.basename(path), safe="")
        if path.startswith("/dl/") and path.endswith(".tar.gz"):
            if os.path.exists(os.path.join(out, "redirect_http")):
                where = "http://127.0.0.1:%d/blob/%s" % (self.server.plain_port, name)
            elif os.path.exists(os.path.join(out, "two_hops")):
                where = "/hop/" + name
            else:
                where = "/blob/" + name
            return self.head(302, 0, [("Location", where)])
        if path.startswith("/hop/"):
            return self.head(302, 0, [("Location", "/blob/" + name)])
        target = os.path.normpath(os.path.join(serve, path.lstrip("/")))
        if not target.startswith(serve + os.sep) or not os.path.isfile(target):
            return self.head(404, 0)
        sent = 0
        try:
            self.head(200, os.path.getsize(target))
            with open(target, "rb") as handle:
                for block in iter(lambda: handle.read(65536), b""):
                    self.wfile.write(block)
                    sent += len(block)
        except OSError:
            pass
        finally:
            note("SENT %s %d" % (path, sent))
def make(plain):
    server = http.server.HTTPServer(("127.0.0.1", 0), Handler)
    server.plain = plain
    server.timeout = 0.1
    server.handle_error = lambda *args: None
    return server
plain_server = make(True)
httpd = make(False)
httpd.plain_port = plain_server.server_address[1]
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(cert, key)
httpd.socket = context.wrap_socket(httpd.socket, server_side=True)
with open(os.path.join(out, "port.tmp"), "w") as handle:
    handle.write(str(httpd.server_address[1]))
os.rename(os.path.join(out, "port.tmp"), os.path.join(out, "port"))
deadline = time.time() + 300
while not os.path.exists(os.path.join(out, "stop")) and time.time() < deadline:
    httpd.handle_request()
    plain_server.handle_request()
EOF

cat > "$work/render.py" <<'EOF'
import importlib.util, json, sys
sys.dont_write_bytecode = True
tool, out, release, target, url, length, sha, schema, base = sys.argv[1:10]
spec = importlib.util.spec_from_file_location("latest_tool", tool)
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
module.RELEASE_BASE = base
targets = {}
for name in module.TARGETS:
    if name == target:
        targets[name] = {"url": url or module.archive_url(name, release), "length": json.loads(length), "sha256": sha}
    else:
        targets[name] = {"url": module.archive_url(name, release), "length": 1000, "sha256": "2" * 64}
document = {"schema": json.loads(schema), "release": release, "sequence": 7, "targets": targets}
with open(out, "w") as handle:
    handle.write(module.render(document))
EOF

cat > "$work/pty_run.py" <<'EOF'
import os, pty, select, sys, time
shell, script, out_path, rc_path, env_path = sys.argv[1:6]
with open(env_path) as handle:
    env = dict(line.rstrip("\n").split("=", 1) for line in handle if "=" in line)
pid, fd = pty.fork()
if pid == 0:
    os.execve(shell, [shell, script], env)
data, status, end = b"", None, time.time() + 240
while status is None and time.time() < end:
    ready, _, _ = select.select([fd], [], [], 1)
    if ready:
        try:
            chunk = os.read(fd, 4096)
        except OSError:
            chunk = b""
        if chunk:
            data += chunk
            continue
    done, state = os.waitpid(pid, os.WNOHANG)
    if done:
        status = state
with open(out_path, "wb") as handle:
    handle.write(data)
with open(rc_path, "w") as handle:
    handle.write(str(os.waitstatus_to_exitcode(status)) if status is not None else "timeout")
EOF

cat > "$work/standin-kr" <<'EOF'
#!/bin/sh
here=$(ls -A "$TMPDIR" | tr '\n' ' ')
tty=no
[ -t 0 ] && tty=yes
printf '%s|tmp=%s|tty=%s\n' "$*" "$here" "$tty" >> "$KR_TEST_OUT/kr.log"
case "$1 $2" in
    "host install")
        if [ "$KR_TEST_OS" = Darwin ]; then store="$HOME/Library/Application Support/KalaReach/host"; else store="$HOME/.local/share/kalareach/host"; fi
        mkdir -p "$store/versions/stand-in/bin"
        cp "$0" "$store/versions/stand-in/bin/kr"
        chmod 755 "$store/versions/stand-in/bin/kr"
        ln -s versions/stand-in "$store/current"
        ;;
    "host update")
        [ -f "$4" ] && printf 'archive-present\n' >> "$KR_TEST_OUT/kr.log"
        ;;
esac
exit 0
EOF

default_root='{"signed":{"_type":"root","version":1}}'
printf '%s\n' "$default_root" > "$work/default-root.json"

hash_of() {
    if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1"; else shasum -a 256 "$1"; fi | awk '{ print $1 }'
}
root_digest=$(hash_of "$work/default-root.json")
repeat64() { awk -v c="$1" 'BEGIN { for (i = 0; i < 64; i++) printf "%s", c; print "" }'; }
digest_one=$(repeat64 1)
digest_two=$(repeat64 2)
digest_four=$(repeat64 4)

fail() {
    printf 'FAIL %s: %s\n' "$case_name" "$*" >&2
    exit 1
}
stop() {
    printf 'STOP %s: %s\n' "$case_name" "$*" >&2
    exit 2
}
assert_eq() { [ "$1" = "$2" ] || fail "$3 (got '$1', want '$2')"; }
assert_rc_refused() { [ "$rc" != 0 ] || fail "$1: the script ended with status 0"; }
assert_has() { grep -Fq -- "$2" "$1" 2>/dev/null || fail "$3"; }
assert_lacks() { ! grep -Fq -- "$2" "$1" 2>/dev/null || fail "$3"; }
assert_missing() { [ ! -e "$1" ] || fail "$2"; }
assert_tmp_empty() { [ -z "$(ls -A "$c/tmp")" ] || fail "$1: the temporary folder is not gone: $(ls -A "$c/tmp")"; }
wait_for_line() { # file, text, what: the server notes the end of a transfer after the client has gone
    tries=0
    until grep -Fq -- "$2" "$1" 2>/dev/null; do
        tries=$((tries + 1))
        [ "$tries" -le 30 ] || fail "$3"
        sleep 1
    done
}
assert_no_requests() { [ ! -s "$c/out/requests.log" ] || fail "$1: the script reached the server: $(head -3 "$c/out/requests.log")"; }

# The system that the stand-ins say they are.
set_system() {
    KR_TEST_UID=1000
    KR_TEST_CODESIGN_RC=0
    KR_TEST_ARM64=
    KR_TEST_MACOS=14.0
    case $1 in
        linux) KR_TEST_OS=Linux; KR_TEST_MACHINE=x86_64; KR_TEST_LIBC='glibc 2.35'; target=x86_64-unknown-linux-gnu ;;
        mac) KR_TEST_OS=Darwin; KR_TEST_MACHINE=arm64; KR_TEST_LIBC=none; KR_TEST_ARM64=1; target=aarch64-apple-darwin ;;
        rosetta) KR_TEST_OS=Darwin; KR_TEST_MACHINE=x86_64; KR_TEST_LIBC=none; KR_TEST_ARM64=1; target=aarch64-apple-darwin ;;
    esac
}

write_stub() { # name, body
    printf '#!/bin/sh\n%s\n' "$2" > "$c/bin/$1"
    chmod 755 "$c/bin/$1"
}

start_server() {
    : > "$c/out/requests.log"
    python3 -I "$work/server.py" "$c/serve" "$c/out" "$work/tls/cert.pem" "$work/tls/key.pem" &
    server_pid=$!
    tries=0
    while [ ! -s "$c/out/port" ]; do
        tries=$((tries + 1))
        [ "$tries" -le 30 ] || stop "the stand-in server did not start"
        sleep 1
    done
    port=$(cat "$c/out/port")
}
stop_server() {
    : > "$c/out/stop"
    wait "$server_pid" 2>/dev/null
}

# A case's folder: its own HOME, temporary folder, stand-in programs and served files.
start_case() { # system, then "nocurl" for a system without curl
    c="$work/$case_name"
    mkdir -p "$c/home" "$c/tmp" "$c/bin" "$c/out" "$c/serve/tester" "$c/serve/blob" "$c/serve/other" "$c/stage"
    set_system "$1"
    for tool_name in curl gzip awk grep head mktemp mkdir wc find rm ls tr cp ln chmod cat sha256sum shasum; do
        [ "$tool_name" != curl ] || [ "${2:-}" != nocurl ] || continue
        found=$(command -v "$tool_name") && ln -s "$found" "$c/bin/$tool_name"
    done
    write_stub tar "printf '%s\\n' \"\$*\" >> \"\$KR_TEST_OUT/tar.log\"
exec '$real_tar' \"\$@\""
    write_stub id '[ "$1" = -u ] && { printf "%s\n" "$KR_TEST_UID"; exit 0; }
exit 1'
    write_stub uname 'case "$1" in -s) printf "%s\n" "$KR_TEST_OS" ;; -m) printf "%s\n" "$KR_TEST_MACHINE" ;; *) exit 1 ;; esac'
    write_stub getconf '[ "$1" = GNU_LIBC_VERSION ] || exit 1
[ "$KR_TEST_LIBC" = none ] && exit 1
printf "%s\n" "$KR_TEST_LIBC"'
    write_stub sw_vers '[ "$1" = -productVersion ] || exit 1
printf "%s\n" "$KR_TEST_MACOS"'
    write_stub sysctl '[ "$1 $2" = "-n hw.optional.arm64" ] && [ -n "$KR_TEST_ARM64" ] && { printf "%s\n" "$KR_TEST_ARM64"; exit 0; }
exit 1'
    write_stub file '[ "$1" = -b ] || exit 1
case "$2" in */bin/*) echo "Mach-O 64-bit executable arm64" ;; *) echo data ;; esac'
    write_stub codesign-stub 'printf "%s\n" "$@" >> "$KR_TEST_OUT/codesign.log"
printf -- "--\n" >> "$KR_TEST_OUT/codesign.log"
exit "$KR_TEST_CODESIGN_RC"'
    start_server
    trap stop_server EXIT
    printf 'cacert = "%s/tls/cert.pem"\n' "$work" > "$c/home/.curlrc"
    base="https://127.0.0.1:$port/dl"
    P_URL='' P_SHA='' P_ROOT='' S_SHA='' P_PAD=''
    stage_count=0
    publish
    make_copy
}

# The pointer, written by the feeding tool's own writer.
pointer() { # release, address ("" for the release's own), length, digest, schema
    python3 -I "$work/render.py" "$tool" "$c/serve/tester/latest.json" "$1" "$target" "$2" "$3" "$4" "$5" "$base" \
        || stop "cannot write the pointer"
}

# The archive, the checksum file and the pointer, as the site and GitHub serve them.
publish() {
    release=0.1.0+0123456789ab
    asset="kalareach-$target-$release.tar.gz"
    top="kalareach-$target-$release"
    stage_count=$((stage_count + 1))
    stage="$c/stage/$stage_count"
    mkdir -p "$stage/$top/bin" "$stage/$top/share"
    cp "$work/standin-kr" "$stage/$top/bin/kr"
    chmod 755 "$stage/$top/bin/kr"
    printf '%s\n' "${P_ROOT:-$default_root}" > "$stage/$top/share/update-root.json"
    "$real_tar" -czf "$c/serve/blob/$asset" -C "$stage" "$top"
    honest_length=$(wc -c < "$c/serve/blob/$asset" | awk '{ print $1 }')
    # P_PAD: megabytes of zeros after the archive, so that the file is longer than the pointer says.
    if [ -n "$P_PAD" ]; then
        dd if=/dev/zero bs=1048576 count="$P_PAD" >> "$c/serve/blob/$asset" 2>/dev/null
    fi
    archive_hash=$(hash_of "$c/serve/blob/$asset")
    archive_length=$(wc -c < "$c/serve/blob/$asset" | awk '{ print $1 }')
    pointer_length=$archive_length
    [ -z "$P_PAD" ] || pointer_length=$honest_length
    mkdir -p "$c/serve/dl/host/v$release"
    {
        printf '%s  %s\n' "${S_SHA:-$archive_hash}" "$asset"
        printf '%s  %s\n' "$digest_two" "kalareach-other-$release.tar.gz"
    } > "$c/serve/dl/host/v$release/SHA256SUMS"
    pointer "$release" "$P_URL" "$pointer_length" "${P_SHA:-$archive_hash}" 1
}

# The copy of the script that names the stand-in, with the proof that it does and nothing else.
make_copy() {
    prove_copy "$script" "$c/install.sh" "$port" "$root_digest" "$c/bin/codesign-stub"
}
prove_copy() { # script, copy, port, root digest, signature tool
    awk -v site="https://127.0.0.1:$3/tester/latest.json" -v base="https://127.0.0.1:$3/dl" -v digest="$4" -v codesign="$5" '
        /^KR_SITE_URL=/ { print "KR_SITE_URL=\047" site "\047"; a++; next }
        /^KR_RELEASE_BASE=/ { print "KR_RELEASE_BASE=\047" base "\047"; b++; next }
        /^KR_ROOT_SHA256=/ { print "KR_ROOT_SHA256=\047" digest "\047"; d++; next }
        /^KR_CODESIGN=/ { print "KR_CODESIGN=\047" codesign "\047"; e++; next }
        { print }
        END { if (a != 1 || b != 1 || d != 1 || e != 1) exit 3 }
    ' "$1" > "$2" || stop "the script does not hold each of the four constants once"
    [ "$(diff "$1" "$2" | grep -c '^< ')" = 4 ] || stop "the copy differs from the script in other lines than the four constants"
    outside=$(grep -Eo "https?://[^ \"'\$)]*" "$2" | grep -v "^https://127\.0\.0\.1:$3/" || true)
    [ -z "$outside" ] || stop "the copy holds an address that is not the stand-in: $outside"
    [ "$(grep -Ec 'github|kala\.to' "$2" || true)" = 0 ] || stop "the copy still names the real site"
    grep -Fq "KR_SITE_URL='https://127.0.0.1:$3/" "$2" || stop "the pointer address is not the stand-in"
    grep -Fq "KR_RELEASE_BASE='https://127.0.0.1:$3/" "$2" || stop "the release base is not the stand-in"
}

# A system with no controlling terminal, as a pipe into sh from a server has none; where setsid
# is missing the cases that read /dev/tty are not made to depend on it.
run_env() {
    if command -v setsid >/dev/null 2>&1; then guard="setsid -w"; else guard=; fi
    # shellcheck disable=SC2086 # the guard is empty or two words
    $guard /usr/bin/env -i "PATH=$c/bin" "HOME=$c/home" "TMPDIR=$c/tmp" LANG=C "KR_TEST_OUT=$c/out" \
        "KR_TEST_OS=$KR_TEST_OS" "KR_TEST_MACHINE=$KR_TEST_MACHINE" "KR_TEST_LIBC=$KR_TEST_LIBC" \
        "KR_TEST_UID=$KR_TEST_UID" "KR_TEST_MACOS=$KR_TEST_MACOS" "KR_TEST_ARM64=$KR_TEST_ARM64" \
        "KR_TEST_CODESIGN_RC=$KR_TEST_CODESIGN_RC" "$@"
}
# The install, piped to the shell as the install command pipes it.
run_install() {
    cat "$c/install.sh" | run_env "$shell_path" > "$c/out/stdout" 2> "$c/out/stderr"
    rc=$?
}
reset_run() {
    : > "$c/out/requests.log"
    for log in kr.log tar.log codesign.log; do
        [ ! -e "$c/out/$log" ] || : > "$c/out/$log"
    done
}

store_of() {
    if [ "$KR_TEST_OS" = Darwin ]; then printf '%s\n' "$c/home/Library/Application Support/KalaReach/host"; else printf '%s\n' "$c/home/.local/share/kalareach/host"; fi
}

case_installs_fresh() {
    start_case linux
    run_install
    assert_eq "$rc" 0 "the install ends with status 0"
    assert_has "$c/out/kr.log" 'host install|' "kr host install did not run"
    [ -x "$(store_of)/current/bin/kr" ] || fail "no program in the store"
    assert_has "$c/out/stdout" 'run kr setup in a terminal' "no terminal: the script does not say to run kr setup in one"
    assert_lacks "$c/out/kr.log" 'setup|' "kr setup ran with no terminal"
    assert_tmp_empty "after an install"
    assert_has "$c/out/requests.log" "GET /tester/latest.json" "no read of the pointer"
    assert_has "$c/out/requests.log" "GET /dl/host/v0.1.0%2B0123456789ab/SHA256SUMS" "no read of the checksum file"
    assert_has "$c/out/requests.log" "/dl/host/v0.1.0%2B0123456789ab/kalareach-x86_64-unknown-linux-gnu-0.1.0%2B0123456789ab.tar.gz" "no read of the archive"
    assert_has "$c/out/requests.log" "GET /blob/kalareach-x86_64-unknown-linux-gnu-0.1.0%2B0123456789ab.tar.gz" "the redirect was not followed"
}

case_installs_on_mac() {
    start_case mac
    run_install
    assert_eq "$rc" 0 "the install ends with status 0"
    assert_has "$c/out/codesign.log" '--strict' "the signature check does not use --strict"
    assert_has "$c/out/codesign.log" '--verify' "the signature check does not verify"
    assert_has "$c/out/kr.log" 'host install|' "kr host install did not run"
    assert_has "$c/out/requests.log" "kalareach-aarch64-apple-darwin-" "the archive is not the arm64 Mac archive"
}

case_rosetta_takes_arm64() {
    start_case rosetta
    run_install
    assert_eq "$rc" 0 "the install ends with status 0"
    assert_has "$c/out/stdout" 'Rosetta' "no word about Rosetta"
    assert_lacks "$c/out/requests.log" "x86_64-apple-darwin" "the Intel archive was asked for"
    assert_has "$c/out/requests.log" "kalareach-aarch64-apple-darwin-" "the arm64 archive was not asked for"
}

case_updates_through_the_store() {
    start_case linux
    store=$(store_of)
    mkdir -p "$store/versions/stand-in/bin"
    cp "$work/standin-kr" "$store/versions/stand-in/bin/kr"
    chmod 755 "$store/versions/stand-in/bin/kr"
    ln -s versions/stand-in "$store/current"
    run_install
    assert_eq "$rc" 0 "the update ends with status 0"
    assert_has "$c/out/kr.log" 'host update --archive' "the archive was not handed to the store's update"
    assert_has "$c/out/kr.log" 'archive-present' "the store's update got no archive"
    assert_lacks "$c/out/kr.log" 'host install' "an install ran over a store"
    assert_missing "$c/out/tar.log" "the archive was unpacked by the script"
    assert_tmp_empty "after an update"
}

case_starts_setup_with_a_terminal() {
    start_case linux
    {
        printf 'PATH=%s\nHOME=%s\nTMPDIR=%s\nLANG=C\nKR_TEST_OUT=%s\n' "$c/bin" "$c/home" "$c/tmp" "$c/out"
        printf 'KR_TEST_OS=%s\nKR_TEST_MACHINE=%s\nKR_TEST_LIBC=%s\nKR_TEST_UID=%s\n' "$KR_TEST_OS" "$KR_TEST_MACHINE" "$KR_TEST_LIBC" "$KR_TEST_UID"
        printf 'KR_TEST_MACOS=%s\nKR_TEST_ARM64=%s\nKR_TEST_CODESIGN_RC=%s\n' "$KR_TEST_MACOS" "$KR_TEST_ARM64" "$KR_TEST_CODESIGN_RC"
    } > "$c/out/env.list"
    python3 -I "$work/pty_run.py" "$shell_path" "$c/install.sh" "$c/out/pty.out" "$c/out/pty.rc" "$c/out/env.list"
    assert_eq "$(cat "$c/out/pty.rc")" 0 "the install under a terminal ends with status 0"
    assert_has "$c/out/kr.log" 'setup|tmp=|tty=yes' "kr setup did not start with the terminal, and the temporary folder gone"
    assert_tmp_empty "after exec"
}

case_requirement_is_the_release_check() {
    start_case mac
    run_install
    assert_eq "$rc" 0 "the install ends with status 0"
    wanted=$(awk '/^requirement\(\) \{/ { on = 1 } on { print } on && /^\}/ { exit }' "$repo/scripts/check-macos-signatures.sh")
    [ -n "$wanted" ] || stop "cannot read the requirement of the release check"
    team=$(awk -F'"' '/^team=/ { print $2 }' "$repo/scripts/check-macos-signatures.sh")
    [ -n "$team" ] || stop "cannot read the team of the release check"
    wanted=$(eval "$wanted; requirement $team")
    assert_has "$c/out/codesign.log" "$wanted" "the requirement differs from the release check's"
    [ "$(grep -Fxc -- "$wanted" "$c/out/codesign.log")" -ge 1 ] || fail "no call carries the requirement as one argument"
    assert_has "$c/out/codesign.log" '-R' "no -R"
}

case_committed_root_digest() {
    committed=$(awk -F"'" '/^KR_ROOT_SHA256=/ { print $2 }' "$script")
    assert_eq "$committed" "$(hash_of "$repo/release/tester-channel/root.json")" "the digest in the script is not the digest of the channel root"
}

case_script_text() {
    # Every curl of the script is one command, with its continuation lines joined: there is one,
    # and it carries each of the protocol and redirect limits.
    curl_commands=$(grep -Ev '^[[:space:]]*#' "$script" \
        | awk '{ if (joined != "") { $0 = joined $0; joined = "" } if (sub(/\\$/, "")) { joined = $0; next } print }' \
        | grep -E '^[[:space:]]*curl ')
    [ "$(printf '%s\n' "$curl_commands" | grep -c .)" = 1 ] || fail "the script does not hold exactly one curl command"
    for flag in "--proto '=https'" "--proto-redir '=https'" "--tlsv1.2" "--max-redirs 1 " "--max-filesize"; do
        printf '%s\n' "$curl_commands" | grep -Fq -- "$flag" || fail "the curl command does not carry $flag"
    done
    ! grep -Ev '^[[:space:]]*#' "$script" | grep -Eq -- '--insecure|--proxy-insecure|--doh-insecure|[[:space:]]-[a-zA-Z]*k[a-zA-Z]*[[:space:]]|--cacert|CURL_CA_BUNDLE' || fail "an option that changes a certificate check"
    assert_has "$script" "KR_RELEASE_BASE='https://github.com/kalapowered/kalareach/releases/download'" "the release base is not the fixed GitHub base"
    assert_has "$script" "KR_SITE_URL='https://reach.kala.to/tester/latest.json'" "the pointer address is not the fixed site address"
}

case_malformed_pointer() {
    start_case linux
    for variant in schema release zero_length text_length upper_digest http_address; do
        case $variant in
            schema) pointer "$release" '' "$archive_length" "$archive_hash" 2 ;;
            release) pointer 1.0 '' "$archive_length" "$archive_hash" 1 ;;
            zero_length) pointer "$release" '' 0 "$archive_hash" 1 ;;
            text_length) pointer "$release" '' '"12"' "$archive_hash" 1 ;;
            upper_digest) pointer "$release" '' "$archive_length" ABC 1 ;;
            http_address) pointer "$release" "http://127.0.0.1:$port/dl/x.tar.gz" "$archive_length" "$archive_hash" 1 ;;
        esac
        reset_run
        run_install
        assert_rc_refused "pointer $variant"
        assert_lacks "$c/out/requests.log" ".tar.gz" "pointer $variant: an archive was asked for"
        assert_missing "$c/out/kr.log" "pointer $variant: a program ran"
        assert_tmp_empty "pointer $variant"
    done
}

case_wrong_archive_hash() {
    start_case linux
    P_SHA=$digest_one
    publish
    run_install
    assert_rc_refused "a pointer with another digest"
    assert_has "$c/out/requests.log" "GET /blob/" "the archive was not even fetched, so the compare was not reached"
    assert_missing "$c/out/tar.log" "an archive with a wrong digest was unpacked"
    assert_missing "$c/out/kr.log" "an archive with a wrong digest ran a program"
    P_SHA=
    S_SHA=$digest_four
    publish
    reset_run
    run_install
    assert_rc_refused "a checksum file with another digest"
    assert_missing "$c/out/tar.log" "an archive that the release does not list was unpacked"
    assert_missing "$c/out/kr.log" "an archive that the release does not list ran a program"
}

case_url_outside_base() {
    start_case linux
    top=kalareach-$target-0.1.0+0123456789ab
    for address in "https://127.0.0.1:$port/other/$top.tar.gz" "http://127.0.0.1:$port/dl/host/v0.1.0%2B0123456789ab/$top.tar.gz" "https://127.0.0.1:$port/dl/../other/$top.tar.gz"; do
        cp "$c/serve/blob/$top.tar.gz" "$c/serve/other/$top.tar.gz"
        P_URL=$address
        publish
        reset_run
        run_install
        assert_rc_refused "the address $address"
        assert_lacks "$c/out/requests.log" "/other/" "the script fetched an address outside the base: $address"
        assert_missing "$c/out/kr.log" "an archive from outside the base ran a program"
    done
}

# A site that lies about the length: the pointer and the release's sums both list the digest of a
# 64 MiB archive, and the pointer gives the length of the archive without its padding. Only the
# length stops it. The download must be cut near that length and nothing unpacked.
case_archive_longer_than_pointer() {
    start_case linux
    P_PAD=64
    publish
    run_install
    assert_rc_refused "an archive longer than the pointer says"
    assert_has "$c/out/stderr" 'longer than latest.json says' "the refusal does not say that the archive is longer"
    assert_missing "$c/out/tar.log" "a longer archive was unpacked"
    assert_missing "$c/out/kr.log" "a program ran after a longer archive"
    assert_tmp_empty "after a longer archive"
    wait_for_line "$c/out/requests.log" 'SENT /blob/' "the server never noted the end of the archive's transfer"
    sent=$(awk '$1 == "SENT" && index($2, "/blob/") == 1 { print $3 }' "$c/out/requests.log")
    [ "$sent" -lt 33554432 ] || fail "the download was not cut: the server sent $sent bytes of an archive that latest.json gives as $honest_length"
}

case_second_redirect_refused() {
    start_case linux
    : > "$c/out/two_hops"
    run_install
    assert_rc_refused "a second redirect"
    assert_has "$c/out/requests.log" "GET /hop/" "the first redirect was not followed"
    assert_lacks "$c/out/requests.log" "GET /blob/" "the second redirect was followed"
    assert_missing "$c/out/tar.log" "an archive behind a second redirect was unpacked"
    assert_missing "$c/out/kr.log" "a program ran after a second redirect"
    assert_tmp_empty "after a second redirect"
}

case_redirect_to_http_refused() {
    start_case linux
    : > "$c/out/redirect_http"
    run_install
    assert_rc_refused "a redirect to http"
    assert_lacks "$c/out/requests.log" "PLAINTEXT" "the script followed a redirect to http"
    assert_missing "$c/out/tar.log" "an archive behind a redirect to http was unpacked"
    assert_missing "$c/out/kr.log" "a program ran after a redirect to http"
    assert_tmp_empty "after a redirect to http"
}

case_root_refused() {
    start_case linux
    KR_TEST_UID=0
    run_install
    assert_rc_refused "root"
    assert_has "$c/out/stderr" 'useradd' "no command that makes a user"
    assert_no_requests "root"
    assert_tmp_empty "root"
}

case_unsupported_system() {
    start_case linux
    for variant in 'KR_TEST_OS=FreeBSD' 'KR_TEST_OS=MINGW64_NT-10.0' 'KR_TEST_MACHINE=armv7l' 'KR_TEST_MACHINE=i686' \
        'KR_TEST_OS=Darwin KR_TEST_MACHINE=arm64 KR_TEST_MACOS=13.6' 'KR_TEST_LIBC=glibc_2.31' 'KR_TEST_LIBC=none' 'KR_TEST_LIBC=glibc_2.9'; do
        set_system linux
        for assignment in $variant; do
            case $assignment in
                KR_TEST_OS=*) KR_TEST_OS=${assignment#KR_TEST_OS=} ;;
                KR_TEST_MACHINE=*) KR_TEST_MACHINE=${assignment#KR_TEST_MACHINE=} ;;
                KR_TEST_MACOS=*) KR_TEST_MACOS=${assignment#KR_TEST_MACOS=} ;;
                KR_TEST_LIBC=*) KR_TEST_LIBC=$(printf '%s' "${assignment#KR_TEST_LIBC=}" | tr _ ' ') ;;
            esac
        done
        run_install
        assert_rc_refused "$variant"
        assert_has "$c/out/stderr" 'kalareach install:' "$variant: no refusal in words"
        assert_no_requests "$variant"
        assert_tmp_empty "$variant"
    done
}

case_missing_prerequisite() {
    start_case linux nocurl
    run_install
    assert_rc_refused "no curl"
    assert_has "$c/out/stderr" 'curl' "no curl: the refusal does not name it"
    assert_no_requests "no curl"
    assert_tmp_empty "no curl"
}

case_signature_failure() {
    start_case mac
    KR_TEST_CODESIGN_RC=1
    run_install
    assert_rc_refused "a signature that fails the requirement"
    assert_has "$c/out/codesign.log" '--strict' "the signature check did not run"
    assert_missing "$c/out/kr.log" "a program of the archive ran after a failed signature check"
    assert_tmp_empty "after a failed signature check"
}

case_cut_script() {
    start_case linux
    size=$(wc -c < "$c/install.sh" | awk '{ print $1 }')
    LC_ALL=C awk '{ o += length($0) + 1; print o; print o - int((length($0) + 1) / 2) }' "$c/install.sh" | sort -n | uniq > "$c/out/cuts"
    count=0
    while IFS= read -r cut_at; do
        # the whole script minus its last newline is the whole script: every shorter cut is cut
        [ "$cut_at" -le $((size - 2)) ] || continue
        count=$((count + 1))
        head -c "$cut_at" "$c/install.sh" | run_env "$shell_path" > /dev/null 2>&1
        [ ! -s "$c/out/requests.log" ] || fail "a script cut at byte $cut_at reached the server"
        [ -z "$(ls -A "$c/tmp")" ] || fail "a script cut at byte $cut_at made a temporary folder"
        [ -z "$(ls -A "$c/home")" ] || [ "$(ls -A "$c/home")" = .curlrc ] || fail "a script cut at byte $cut_at wrote to the home"
        [ ! -e "$c/out/kr.log" ] || fail "a script cut at byte $cut_at ran a program"
    done < "$c/out/cuts"
    [ "$count" -ge 100 ] || fail "only $count cuts were made"
    run_install
    assert_eq "$rc" 0 "the whole script does not install"
}

case_temp_removed() {
    start_case linux
    run_install
    assert_eq "$rc" 0 "the install ends with status 0"
    assert_tmp_empty "after an install"
    P_SHA=$digest_one
    publish
    reset_run
    run_install
    assert_rc_refused "a wrong archive digest"
    assert_tmp_empty "after a failed install"
    mv "$c/serve/tester/latest.json" "$c/serve/tester/latest.moved"
    reset_run
    run_install
    assert_rc_refused "no pointer"
    assert_tmp_empty "after a failed read of the pointer"
}

case_root_digest_mismatch() {
    start_case linux
    P_ROOT='{"signed":{"_type":"root","version":2}}'
    publish
    run_install
    assert_rc_refused "a root file that is not the committed one"
    assert_missing "$c/out/kr.log" "a program of an archive with another root ran"
    assert_tmp_empty "after a refused root file"
}

# Before the first case: the script under test, with its constants swapped, names no address but the
# stand-in's. A script that fails this proof is not run at all.
case_name=preflight
prove_copy "$script" "$work/preflight.sh" 9 "$root_digest" "$work/codesign-stub"

failed=0
ran=0
for name in $all_cases; do
    if [ -n "$only" ] && [ "$name" != "$only" ]; then continue; fi
    ran=$((ran + 1))
    case_name=$name
    ( "case_$name" )
    status=$?
    if [ "$status" = 0 ]; then
        printf 'ok %s\n' "$name"
    elif [ "$status" = 2 ]; then
        exit 2
    else
        failed=$((failed + 1))
    fi
done
if [ "$ran" = 0 ]; then
    printf 'no such case: %s\n' "$only" >&2
    exit 2
fi
[ "$failed" = 0 ]
