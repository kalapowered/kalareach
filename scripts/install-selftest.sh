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
# own folder under one temporary folder that the test removes at its end. The certificate of the
# stand-in server reaches curl through CURL_CA_BUNDLE in the environment of a run, never through a
# configuration file. The programs that the
# script asks the system (id, uname, getconf, sw_vers, sysctl, codesign) and kr itself are
# stand-ins on PATH; od is the real one, since the script finds a Mach-O file by its first bytes. The
# test starts no other program than the stand-in server and the script's own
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

all_cases="installs_fresh installs_on_mac rosetta_takes_arm64 intel_mac_takes_intel updates_through_the_store
starts_setup_with_a_terminal requirement_is_the_release_check committed_root_digest script_text page_command
malformed_pointer wrong_archive_hash url_outside_base root_refused refused_before_download unsupported_system
missing_prerequisite signature_failure second_program_fails_the_requirement scan_failure_refuses
newline_name_refused unreadable_folder_refused unreadable_program_refused fat_header_checked short_files_pass
kr_must_be_macho missing_od_refuses links_in_archive_refused cut_script temp_removed
readonly_dir_removed removal_failure_names_the_path root_digest_mismatch archive_longer_than_pointer pointer_cut_without_length
checksums_cut_without_length archive_cut_without_length second_redirect_refused redirect_to_http_refused
curlrc_ignored relative_xdg_refused failure_words"

if [ "$list" = yes ]; then
    # shellcheck disable=SC2086 # one case name to a word
    printf '%s\n' $all_cases
    exit 0
fi

shell_path=$(command -v "$shell_name") || { printf 'no shell %s\n' "$shell_name" >&2; exit 2; }
for need in python3 openssl awk grep diff head tar gzip curl mktemp od; do
    command -v "$need" >/dev/null 2>&1 || { printf 'the self-test needs %s\n' "$need" >&2; exit 2; }
done
real_tar=$(command -v tar)

work=$(mktemp -d "${TMPDIR:-/tmp}/kr-install-selftest.XXXXXXXX") || exit 2
work=$(cd "$work" && pwd -P)
# A case can leave a folder that forbids writing (an archive's, or a cleanup that fails): make every
# entry of the test's own folder writable before it is removed.
trap 'chmod -R u+rwX "${work:?}" 2>/dev/null; rm -rf "${work:?}"' EXIT

mkdir "$work/tls"
# The certificate that the stand-in server holds, and a second one that nothing trusts.
for cert_name in cert other; do
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -keyout "$work/tls/$cert_name-key.pem" \
        -out "$work/tls/$cert_name.pem" -days 2 -subj /CN=127.0.0.1 -addext subjectAltName=IP:127.0.0.1 >/dev/null 2>&1 \
        || { printf 'cannot make the stand-in certificate\n' >&2; exit 2; }
done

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
        if length is not None:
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
        # A file nolength in the case's folder holds a text; a path that holds it is answered with no
        # declared length, as a server does that streams its body. The file served is at most 65 MiB.
        needle = ""
        if os.path.exists(os.path.join(out, "nolength")):
            with open(os.path.join(out, "nolength")) as handle:
                needle = handle.read().strip()
        sent = 0
        try:
            self.head(200, None if needle and needle in path else os.path.getsize(target))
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
tool, out, release, target, url, length, sha, schema, base, sequence = sys.argv[1:11]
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
document = {"schema": json.loads(schema), "release": release, "sequence": json.loads(sequence), "targets": targets}
with open(out, "w") as handle:
    handle.write(module.render(document))
EOF

# The feeding tool's own reader of a pointer, with the stand-in's release base; exit 0 accepts.
cat > "$work/check.py" <<'EOF'
import importlib.util, sys
sys.dont_write_bytecode = True
tool, path, base = sys.argv[1:4]
spec = importlib.util.spec_from_file_location("latest_tool", tool)
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
module.RELEASE_BASE = base
try:
    module.check_file(path)
except module.Refused as refusal:
    print(refusal)
    sys.exit(1)
EOF

# An archive of a stage folder with the modes that the case names (relative path, then octal mode).
cat > "$work/mkarchive.py" <<'EOF'
import os, sys, tarfile
out, stage, top = sys.argv[1:4]
modes = {sys.argv[i]: int(sys.argv[i + 1], 8) for i in range(4, len(sys.argv), 2)}
def keep(info):
    if info.name in modes:
        info.mode = modes[info.name]
    return info
with tarfile.open(out, "w:gz") as handle:
    handle.add(os.path.join(stage, top), arcname=top, filter=keep)
EOF

# The curl that stands on PATH: it notes each call's words, may drop the size option as a curl
# before 8.4.0 does for a body of unknown length, and runs the real curl (its path is added below).
cat > "$work/standin-curl-head" <<'EOF'
#!/bin/sh
printf 'CALL\n' >> "$KR_TEST_OUT/curl.log"
for arg in "$@"; do printf '%s\n' "$arg" >> "$KR_TEST_OUT/curl.log"; done
if [ -e "$KR_TEST_OUT/ignore_size" ]; then
    count=$#
    while [ "$count" -gt 0 ]; do
        arg=$1
        shift
        count=$((count - 1))
        if [ "$arg" = --max-filesize ]; then
            shift
            count=$((count - 1))
            continue
        fi
        set -- "$@" "$arg"
    done
fi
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
    "host install" | "host update")
        [ -z "$KR_TEST_KR_RC" ] || exit "$KR_TEST_KR_RC"
        ;;
esac
case "$1 $2" in
    "host install")
        if [ "$KR_TEST_OS" = Darwin ]; then store="$HOME/Library/Application Support/KalaReach/host"; else store="${XDG_DATA_HOME:-$HOME/.local/share}/kalareach/host"; fi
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
assert_sent_below() { # fragment of the path, limit, what: the server's own count of the bytes it sent
    # The server notes the end of a transfer after the client has gone: wait for it, at most 30 seconds.
    tries=0
    sent=
    while [ -z "$sent" ]; do
        sent=$(awk -v fragment="$1" '$1 == "SENT" && index($2, fragment) > 0 { print $3; exit }' "$c/out/requests.log")
        [ -z "$sent" ] || break
        tries=$((tries + 1))
        [ "$tries" -le 30 ] || fail "the server never noted the end of the transfer of $1"
        sleep 1
    done
    [ "$sent" -lt "$2" ] || fail "the download was not cut: the server sent $sent bytes of $3"
}
assert_no_requests() { [ ! -s "$c/out/requests.log" ] || fail "$1: the script reached the server: $(head -3 "$c/out/requests.log")"; }
assert_refused_at_the_key() { # what, the words that the refusal holds: nothing was asked for and nothing ran
    reset_run
    run_install
    assert_rc_refused "$1"
    assert_no_requests "$1"
    [ ! -s "$c/out/kr.log" ] || fail "a program ran after $1"
    assert_has "$c/out/stderr" 'sysctl' "$1: the refusal does not name sysctl"
    assert_has "$c/out/stderr" "$2" "$1: the refusal does not hold: $2"
}

# The system that the stand-ins say they are.
set_system() {
    KR_TEST_UID=1000
    KR_TEST_CODESIGN_RC=0
    KR_TEST_ARM64=
    KR_TEST_MACOS=14.0
    KR_TEST_KR_RC=
    KR_TEST_SYSCTL=ok
    xdg=
    case $1 in
        linux) KR_TEST_OS=Linux; KR_TEST_MACHINE=x86_64; KR_TEST_LIBC='glibc 2.35'; target=x86_64-unknown-linux-gnu ;;
        mac) KR_TEST_OS=Darwin; KR_TEST_MACHINE=arm64; KR_TEST_LIBC=none; KR_TEST_ARM64=1; target=aarch64-apple-darwin ;;
        rosetta) KR_TEST_OS=Darwin; KR_TEST_MACHINE=x86_64; KR_TEST_LIBC=none; KR_TEST_ARM64=1; target=aarch64-apple-darwin ;;
        intel) KR_TEST_OS=Darwin; KR_TEST_MACHINE=x86_64; KR_TEST_LIBC=none; target=x86_64-apple-darwin ;;
    esac
}

write_stub() { # name, body
    # a name that stands for a real program is a link: take the link away, never write through it
    rm -f "${c:?}/bin/$1"
    printf '#!/bin/sh\n%s\n' "$2" > "$c/bin/$1"
    chmod 755 "$c/bin/$1"
}

start_server() {
    : > "$c/out/requests.log"
    python3 -I "$work/server.py" "$c/serve" "$c/out" "$work/tls/cert.pem" "$work/tls/cert-key.pem" &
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
    mkdir -p "$c/home" "$c/tmp" "$c/bin" "$c/out" "$c/cwd" "$c/serve/tester" "$c/serve/blob" "$c/serve/other" "$c/stage"
    set_system "$1"
    for tool_name in gzip awk grep head mktemp mkdir wc find rm ls tr cp ln chmod cat sh sha256sum shasum od; do
        found=$(command -v "$tool_name") && ln -s "$found" "$c/bin/$tool_name"
    done
    if [ "${2:-}" != nocurl ]; then
        { cat "$work/standin-curl-head"; printf 'exec "%s" "$@"\n' "$(command -v curl)"; } > "$c/bin/curl"
        chmod 755 "$c/bin/curl"
    fi
    ca_bundle=$work/tls/cert.pem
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
    # The processor key: a case that sets KR_TEST_ARM64 gets that value as it stands (1 on an arm64
    # Mac, also for a shell under Rosetta). An Intel Mac has no such key: its sysctl says "unknown
    # oid" and still answers a control query. KR_TEST_SYSCTL is ok, denied (the key fails with other
    # words, the control answers) or broken (the key says unknown and the control fails too).
    write_stub sysctl 'case "$*" in
    "-n hw.optional.arm64")
        [ "$KR_TEST_SYSCTL" != denied ] || { echo "sysctl: cannot read hw.optional.arm64: Operation not permitted" >&2; exit 1; }
        [ "$KR_TEST_SYSCTL" = broken ] || [ -z "$KR_TEST_ARM64" ] || { printf "%s\n" "$KR_TEST_ARM64"; exit 0; }
        echo "sysctl: unknown oid hw.optional.arm64" >&2
        exit 1 ;;
    "-n hw.ncpu") [ "$KR_TEST_SYSCTL" != broken ] || exit 1; printf "8\n"; exit 0 ;;
esac
exit 1'
    # Mach-O files are told by their first bytes, by the real od. The program under bin/ passes with
    # the status the case gives. A *.macho file has an ad hoc signature: it passes a plain
    # verification and fails any requirement (-R).
    write_stub codesign-stub 'printf "%s\n" "$@" >> "$KR_TEST_OUT/codesign.log"
printf -- "--\n" >> "$KR_TEST_OUT/codesign.log"
required=no
for arg in "$@"; do
    last=$arg
    [ "$arg" = -R ] && required=yes
done
case "$last" in
    *.macho) [ "$required" = no ] && exit 0; exit 1 ;;
esac
exit "$KR_TEST_CODESIGN_RC"'
    start_server
    trap stop_server EXIT
    base="https://127.0.0.1:$port/dl"
    P_URL='' P_SHA='' P_ROOT='' S_SHA='' P_PAD='' P_EXTRA='' P_MODES='' P_KR=''
    stage_count=0
    publish
    make_copy
}

# The pointer, written by the feeding tool's own writer.
pointer() { # release, address ("" for the release's own), length, digest, schema, sequence (7)
    python3 -I "$work/render.py" "$tool" "$c/serve/tester/latest.json" "$1" "$target" "$2" "$3" "$4" "$5" "$base" "${6:-7}" \
        || stop "cannot write the pointer"
}
# An edit of the pointer file by an awk program, in place.
edit_pointer() {
    awk "$1" "$c/serve/tester/latest.json" > "$c/serve/tester/latest.edit" || stop "cannot edit the pointer"
    mv "$c/serve/tester/latest.edit" "$c/serve/tester/latest.json"
}
# The feeding tool's own reader of the pointer file; sets tool_rc and tool_words.
check_pointer() {
    tool_words=$(python3 -I "$work/check.py" "$tool" "$c/serve/tester/latest.json" "$base" 2>&1)
    tool_rc=$?
}
pad_file() { # file, megabytes of zeros after it
    dd if=/dev/zero bs=1048576 count="$2" >> "$1" 2>/dev/null
}

# The archive, the checksum file and the pointer, as the site and GitHub serve them.
publish() {
    release=0.1.0+0123456789ab
    asset="kalareach-$target-$release.tar.gz"
    top="kalareach-$target-$release"
    stage_count=$((stage_count + 1))
    stage="$c/stage/$stage_count"
    mkdir -p "$stage/$top/bin" "$stage/$top/share"
    if [ "$KR_TEST_OS" = Darwin ] && [ "$P_KR" != plain ]; then
        # On a Mac the program is a Mach-O file, which the script finds by its first four bytes: the
        # stand-in starts with the magic number of a thin 64-bit file and a line feed. The kernel
        # refuses it, and the shell that runs it then reads it as a script (its first line is a
        # command that is not found, which does no harm). P_KR=plain: a program without the magic.
        { printf '\317\372\355\376\n'; cat "$work/standin-kr"; } > "$stage/$top/bin/kr"
    else
        cp "$work/standin-kr" "$stage/$top/bin/kr"
    fi
    chmod 755 "$stage/$top/bin/kr"
    printf '%s\n' "${P_ROOT:-$default_root}" > "$stage/$top/share/update-root.json"
    # P_EXTRA: more of what an archive can hold. macho: a second Mach-O file (the magic number, then
    # text); fat31: a fat header that names 31 slices; noread: a Mach-O file that nobody may read;
    # short: three bytes, the start of the magic number; empty: no byte; newline: a Mach-O file whose
    # name holds a line feed; readonly: a folder that forbids writing; locked: a folder that nothing
    # can read; link: a share/ that is a link to another folder of the archive. The *.macho files fail
    # the requirement where they are checked.
    for extra in $P_EXTRA; do
        case $extra in
            macho) printf '\317\372\355\376x\n' > "$stage/$top/share/helper.macho" ;;
            fat31) { printf '\312\376\272\276\000\000\000\037'; dd if=/dev/zero bs=620 count=1 2>/dev/null; } > "$stage/$top/share/fat31.macho" ;;
            noread) printf '\317\372\355\376x\n' > "$stage/$top/share/noread.macho"; P_MODES="$P_MODES $top/share/noread.macho 000" ;;
            short) printf '\376\355\372' > "$stage/$top/share/short.macho" ;;
            empty) : > "$stage/$top/share/empty.macho" ;;
            newline) printf 'x\n' > "$stage/$top/share/odd
name.macho" ;;
            newlinegood) printf 'x\n' > "$stage/$top/bin/odd
name" ;;
            readonly) mkdir "$stage/$top/share/readonly"; printf 'x\n' > "$stage/$top/share/readonly/file"; P_MODES="$P_MODES $top/share/readonly 555" ;;
            locked) mkdir "$stage/$top/share/locked"; printf 'x\n' > "$stage/$top/share/locked/file"; P_MODES="$P_MODES $top/share/locked 000" ;;
            link) mv "$stage/$top/share" "$stage/$top/realshare" && ln -s realshare "$stage/$top/share" ;;
        esac
    done
    if [ -n "$P_MODES" ]; then
        # shellcheck disable=SC2086 # the modes are pairs of words
        python3 -I "$work/mkarchive.py" "$c/serve/blob/$asset" "$stage" "$top" $P_MODES || stop "cannot make the archive"
    else
        "$real_tar" -czf "$c/serve/blob/$asset" -C "$stage" "$top"
    fi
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
        "KR_TEST_CODESIGN_RC=$KR_TEST_CODESIGN_RC" "KR_TEST_KR_RC=$KR_TEST_KR_RC" "KR_TEST_SYSCTL=$KR_TEST_SYSCTL" \
        "CURL_CA_BUNDLE=$ca_bundle" ${xdg:+"XDG_DATA_HOME=$xdg"} "$@"
}
# The install, piped to the shell as the install command pipes it, from a working folder of its own.
run_install() {
    ( cd "$c/cwd" && cat "$c/install.sh" | run_env "$shell_path" > "$c/out/stdout" 2> "$c/out/stderr" )
    rc=$?
}
reset_run() {
    : > "$c/out/requests.log"
    for log in kr.log tar.log codesign.log curl.log stub.log; do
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
    assert_has "$c/out/stdout" "run kr setup in a terminal: \"$(store_of)/current/bin/kr\" setup" "the last message does not quote the path of kr"
}

case_rosetta_takes_arm64() {
    start_case rosetta
    run_install
    assert_eq "$rc" 0 "the install ends with status 0"
    assert_has "$c/out/stdout" 'Rosetta' "no word about Rosetta"
    assert_lacks "$c/out/requests.log" "x86_64-apple-darwin" "the Intel archive was asked for"
    assert_has "$c/out/requests.log" "kalareach-aarch64-apple-darwin-" "the arm64 archive was not asked for"
}

# Which Mac this is, when uname says x86_64. The processor key answers 1 on an arm64 Mac (a shell
# under Rosetta: the case above), 0 on an Intel Mac, and any other value is refused. An Intel Mac
# has no such key: a failure whose own words say that the key is unknown, while a control query
# answers, is an Intel Mac. Every other failure, and an unknown key where no control query answers,
# is refused with a line that names it, before any download.
case_intel_mac_takes_intel() {
    start_case intel
    run_install
    assert_eq "$rc" 0 "the install ends with status 0"
    assert_has "$c/out/requests.log" "kalareach-x86_64-apple-darwin-" "the Intel archive was not asked for"
    assert_lacks "$c/out/stdout" 'Rosetta' "an Intel Mac was taken for a Rosetta shell"
    # the key answers 0
    rm -rf "${c:?}/home/Library"
    KR_TEST_ARM64=0
    reset_run
    run_install
    assert_eq "$rc" 0 "a processor key that answers 0 does not install the Intel archive"
    assert_has "$c/out/requests.log" "kalareach-x86_64-apple-darwin-" "the key answers 0: the Intel archive was not asked for"
    assert_lacks "$c/out/stdout" 'Rosetta' "the key answers 0: an Intel Mac was taken for a Rosetta shell"
    # any other value, and every other failure, is refused
    KR_TEST_ARM64=2
    assert_refused_at_the_key "a processor key that answers 2" 'neither 1'
    KR_TEST_ARM64=
    KR_TEST_SYSCTL=denied
    assert_refused_at_the_key "a processor key that fails with other words" 'Operation not permitted'
    KR_TEST_SYSCTL=broken
    assert_refused_at_the_key "an unknown key where no control query answers" 'answers no query'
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
        printf 'KR_TEST_KR_RC=%s\nKR_TEST_SYSCTL=%s\nCURL_CA_BUNDLE=%s\n' "$KR_TEST_KR_RC" "$KR_TEST_SYSCTL" "$ca_bundle"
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
    printf '%s\n' "$curl_commands" | grep -Eq '^[[:space:]]*curl -q ' || fail "the curl command does not start with -q"
    for flag in "--proto '=https'" "--proto-redir '=https'" "--tlsv1.2" "--max-redirs 1 " "--max-filesize" "--max-time"; do
        printf '%s\n' "$curl_commands" | grep -Fq -- "$flag" || fail "the curl command does not carry $flag"
    done
    ! grep -Ev '^[[:space:]]*#' "$script" | grep -Eq -- '--insecure|--proxy-insecure|--doh-insecure|[[:space:]]-[a-zA-Z]*k[a-zA-Z]*[[:space:]]|--cacert|CURL_CA_BUNDLE' || fail "an option that changes a certificate check"
    assert_has "$script" "KR_RELEASE_BASE='https://github.com/kalapowered/kalareach/releases/download'" "the release base is not the fixed GitHub base"
    assert_has "$script" "KR_SITE_URL='https://reach.kala.to/tester/latest.json'" "the pointer address is not the fixed site address"
}

# The command that the document gives a person is one line, and it carries the same limits as the
# script's own curl: no configuration file first, then the protocols, the redirects and the time.
case_page_command() {
    commands=$(grep -E '^curl .*\| sh$' "$repo/docs/host/install-script.md")
    [ "$(printf '%s\n' "$commands" | grep -c .)" = 1 ] || fail "the document does not give exactly one install command"
    printf '%s\n' "$commands" | grep -Eq '^curl -q ' || fail "the command does not start with -q"
    for flag in "--proto '=https'" "--proto-redir '=https'" "--tlsv1.2" "--max-redirs " "--max-time "; do
        printf '%s\n' "$commands" | grep -Fq -- "$flag" || fail "the command does not carry $flag"
    done
    ! printf '%s\n' "$commands" | grep -Eq -- '--insecure|[[:space:]]-[a-zA-Z]*k[a-zA-Z]*[[:space:]]|--cacert' || fail "the command changes a certificate check"
}

# Each malformed pointer is refused by the shell reader (no archive is asked for) AND by the tool's
# own reader. The last two variants hold more than the shell reader reads: it takes the fields that
# it uses and installs; the tool refuses them.
case_malformed_pointer() {
    start_case linux
    check_pointer
    assert_eq "$tool_rc" 0 "the tool refused the good pointer: $tool_words"
    long_release=1111111111111111111111111111111111111111111111111111111.0.0+0123456789ab
    for variant in schema_two schema_float schema_text release_short release_trailing release_upper release_long \
        sequence_large sequence_negative length_zero length_text length_float length_large length_negative \
        sha_upper sha_short url_http url_elsewhere field_twice field_missing other_indentation carriage_return \
        carriage_return_unread too_large; do
        case $variant in
            schema_two) pointer "$release" '' "$archive_length" "$archive_hash" 2 ;;
            schema_float) pointer "$release" '' "$archive_length" "$archive_hash" 1.0 ;;
            schema_text) pointer "$release" '' "$archive_length" "$archive_hash" '"1"' ;;
            release_short) pointer 1.0 '' "$archive_length" "$archive_hash" 1 ;;
            release_trailing) pointer "${release}X" '' "$archive_length" "$archive_hash" 1 ;;
            release_upper) pointer 0.1.0+0123456789AB '' "$archive_length" "$archive_hash" 1 ;;
            release_long) pointer "$long_release" '' "$archive_length" "$archive_hash" 1 ;;
            sequence_large) pointer "$release" '' "$archive_length" "$archive_hash" 1 1000000000000000000 ;;
            sequence_negative) pointer "$release" '' "$archive_length" "$archive_hash" 1 -1 ;;
            length_zero) pointer "$release" '' 0 "$archive_hash" 1 ;;
            length_text) pointer "$release" '' '"12"' "$archive_hash" 1 ;;
            length_float) pointer "$release" '' 1.5 "$archive_hash" 1 ;;
            length_large) pointer "$release" '' 1073741825 "$archive_hash" 1 ;;
            length_negative) pointer "$release" '' -5 "$archive_hash" 1 ;;
            sha_upper) pointer "$release" '' "$archive_length" "$(printf '%s' "$archive_hash" | tr a-f A-F)" 1 ;;
            sha_short) pointer "$release" '' "$archive_length" "$(printf '%s' "$archive_hash" | cut -c1-63)" 1 ;;
            url_http) pointer "$release" "http://127.0.0.1:$port/dl/x.tar.gz" "$archive_length" "$archive_hash" 1 ;;
            url_elsewhere) pointer "$release" "https://127.0.0.1:$port/other/x.tar.gz" "$archive_length" "$archive_hash" 1 ;;
            field_twice) pointer "$release" '' "$archive_length" "$archive_hash" 1
                edit_pointer '/"sha256"/ { print $0 ","; print; next } { print }' ;;
            field_missing) pointer "$release" '' "$archive_length" "$archive_hash" 1
                edit_pointer '!/"length"/ { print }' ;;
            other_indentation) pointer "$release" '' "$archive_length" "$archive_hash" 1
                edit_pointer '{ match($0, /^ */); print substr($0, 1, RLENGTH) $0 }' ;;
            carriage_return) pointer "$release" '' "$archive_length" "$archive_hash" 1
                edit_pointer '{ printf "%s\r\n", $0 }' ;;
            carriage_return_unread) pointer "$release" '' "$archive_length" "$archive_hash" 1
                # one carriage return, on the opening brace, a line that the shell reader does not read
                edit_pointer 'NR == 1 { printf "%s\r\n", $0; next } { print }' ;;
            too_large) pointer "$release" '' "$archive_length" "$archive_hash" 1
                printf '%70000s\n' '' >> "$c/serve/tester/latest.json" ;;
        esac
        check_pointer
        [ "$tool_rc" != 0 ] || fail "pointer $variant: the tool accepted it"
        reset_run
        run_install
        assert_rc_refused "pointer $variant"
        assert_lacks "$c/out/requests.log" ".tar.gz" "pointer $variant: an archive was asked for"
        assert_missing "$c/out/kr.log" "pointer $variant: a program ran"
        assert_tmp_empty "pointer $variant"
    done
    for variant in extra_member other_target_missing; do
        case $variant in
            extra_member) pointer "$release" '' "$archive_length" "$archive_hash" 1
                edit_pointer '{ print } /"schema"/ { print "  \"note\": \"x\"," }' ;;
            other_target_missing) pointer "$release" '' "$archive_length" "$archive_hash" 1
                edit_pointer '/^    "aarch64-apple-darwin": \{$/ { skip = 1 } !skip { print } skip && /^    \},$/ { skip = 0 }' ;;
        esac
        check_pointer
        [ "$tool_rc" != 0 ] || fail "pointer $variant: the tool accepted it"
        reset_run
        run_install
        assert_eq "$rc" 0 "pointer $variant: the shell reader refused a pointer whose used fields are right"
        rm -rf "${c:?}/home/.local"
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
        P_URL=$address
        publish
        cp "$c/serve/blob/$top.tar.gz" "$c/serve/other/$top.tar.gz"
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
    # the bytes first: the download is cut near the pointer's length (the words come after)
    assert_sent_below "/blob/" 33554432 "an archive that latest.json gives as $honest_length bytes"
    assert_has "$c/out/stderr" 'is longer than' "the refusal does not say that the archive is longer"
    assert_missing "$c/out/tar.log" "a longer archive was unpacked"
    assert_missing "$c/out/kr.log" "a program ran after a longer archive"
    assert_tmp_empty "after a longer archive"
}

# The three downloads each have a cut of the script's own: a server that declares no length, and a
# curl that ignores its size option (as one before 8.4.0 does for such a body), still get only the
# limit and one byte. The server's stream is 65 MiB at most; the kill of a missing cut is the count
# of bytes the server sent, before any check of words.
cut_without_length() { # what is padded: pointer, checksums or archive
    start_case linux
    : > "$c/out/ignore_size"
    case $1 in
        pointer) pad_file "$c/serve/tester/latest.json" 64; printf '%s\n' 'latest.json' > "$c/out/nolength"; path=/tester/ ;;
        checksums) pad_file "$c/serve/dl/host/v$release/SHA256SUMS" 64; printf '%s\n' 'SHA256SUMS' > "$c/out/nolength"; path=/SHA256SUMS ;;
        archive) P_PAD=64; publish; printf '%s\n' '.tar.gz' > "$c/out/nolength"; path=/blob/ ;;
    esac
    run_install
    assert_rc_refused "a $1 with no declared length"
    assert_sent_below "$path" 33554432 "a $1 that declares no length"
    assert_has "$c/out/stderr" 'is longer than' "the refusal does not say that the $1 is longer"
    assert_missing "$c/out/kr.log" "a program ran after a $1 with no declared length"
    assert_missing "$c/out/tar.log" "a $1 with no declared length was unpacked"
    assert_tmp_empty "after a $1 with no declared length"
}
case_pointer_cut_without_length() { cut_without_length pointer; }
case_checksums_cut_without_length() { cut_without_length checksums; }
case_archive_cut_without_length() { cut_without_length archive; }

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
    assert_has "$c/out/stderr" 'without sudo' "no word to run it again without sudo"
    assert_has "$c/out/stderr" 'useradd' "no command that makes a user"
    assert_has "$c/out/stderr" 'machinectl shell' "no login that gives the user a session of its own"
    assert_has "$c/out/stderr" 'ssh ' "no ssh login"
    # the first word is the cure that most people need: run it again without sudo
    first=$(awk '/without sudo/ { print NR; exit }' "$c/out/stderr")
    second=$(awk '/useradd/ { print NR; exit }' "$c/out/stderr")
    [ "$first" -le "$second" ] || fail "the words about useradd come before the words about sudo"
    assert_no_requests "root"
    assert_tmp_empty "root"
    # on a Mac there is no useradd
    set_system mac
    KR_TEST_UID=0
    run_install
    assert_rc_refused "root on a Mac"
    assert_has "$c/out/stderr" 'without sudo' "a Mac: no word to run it again without sudo"
    assert_lacks "$c/out/stderr" 'useradd' "a Mac: the words name a command that macOS does not have"
    assert_no_requests "root on a Mac"
}

# What the script refuses before any download, with the words of the refusal: an id that gives no
# number (also as the root check's input), a missing id, a relative data folder.
case_refused_before_download() {
    start_case linux
    write_stub id 'exit 1'
    run_install
    assert_rc_refused "an id that fails"
    assert_has "$c/out/stderr" 'id -u' "an id that fails: the refusal does not name id"
    assert_no_requests "an id that fails"
    write_stub id 'printf "root\n"'
    run_install
    assert_rc_refused "an id that gives no number"
    assert_no_requests "an id that gives no number"
    rm -f "${c:?}/bin/id"
    run_install
    assert_rc_refused "no id"
    assert_has "$c/out/stderr" ' id' "no id: the refusal does not name it"
    assert_no_requests "no id"
    assert_tmp_empty "refusals before a download"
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

# A download that stops at any byte runs nothing. The script is ONE brace group, so every prefix of
# it is an unfinished command; the case proves it at these cuts: EVERY byte of the first 1,500
# (the header, the constants and the start of the function, where a cut leaves a simple command
# such as a part of a function's name) and of the last 120 bytes (the call and the closing brace),
# the middle and the end of every line, and every 13th byte over the whole length. That is enough
# because a cut leaves a command that can run only where it ends a complete command, and the
# complete commands of the script are all inside the group: the cuts at every byte where the
# text changes its shape (the two ends), at every line, and at a step of 13 over the body reach
# each kind of text that the body holds. A stand-in program stands on PATH for every prefix of
# every word of the first 1,500 and the last 120 bytes and of the first word of every line (among
# them kr and every part of kr_install), and none may run.
case_cut_script() {
    start_case linux
    size=$(wc -c < "$c/install.sh" | awk '{ print $1 }')
    {
        LC_ALL=C awk '{ o += length($0) + 1; print o; print o - int((length($0) + 1) / 2) }' "$c/install.sh"
        LC_ALL=C awk -v size="$size" 'BEGIN {
            for (n = 1; n <= 1500; n++) print n
            for (n = size - 120; n < size; n++) print n
            for (n = 13; n < size; n += 13) print n
        }'
    } | sort -n | uniq > "$c/out/cuts"
    {
        head -c 1500 "$c/install.sh"
        printf '\n'
        tail -c 120 "$c/install.sh"
        printf '\n'
        awk '{ print $1 }' "$c/install.sh"
    } | LC_ALL=C awk '{
        for (i = 1; i <= NF; i++) for (n = 1; n <= length($i); n++) print substr($i, 1, n)
    }' | sort -u > "$c/out/words"
    while IFS= read -r word; do
        case $word in
            *[!A-Za-z0-9_]*) continue ;;
        esac
        # a name that already stands in bin is a link to a real program: never write through it
        if [ -e "$c/bin/$word" ] || [ -L "$c/bin/$word" ]; then continue; fi
        write_stub "$word" 'printf "%s\n" "$0" >> "$KR_TEST_OUT/stub.log"'
    done < "$c/out/words"
    [ -x "$c/bin/kr" ] || fail "no stand-in stands for kr"
    count=0
    while IFS= read -r cut_at; do
        # A cut that drops only the final line feed after the closing brace leaves the whole script,
        # which runs whole: that is no partial run, so the first cut is one byte shorter, which drops
        # the closing brace as well.
        [ "$cut_at" -le $((size - 2)) ] || continue
        count=$((count + 1))
        ( cd "$c/cwd" && head -c "$cut_at" "$c/install.sh" | run_env "$shell_path" > /dev/null 2>&1 )
        [ ! -s "$c/out/requests.log" ] || fail "a script cut at byte $cut_at reached the server"
        [ ! -e "$c/out/stub.log" ] || fail "a script cut at byte $cut_at ran a program: $(head -1 "$c/out/stub.log")"
        [ -z "$(find "$c/tmp" "$c/home" "$c/cwd" -mindepth 1 2>/dev/null | head -1)" ] || fail "a script cut at byte $cut_at made or wrote a file"
        [ ! -e "$c/out/kr.log" ] || fail "a script cut at byte $cut_at ran a program"
    done < "$c/out/cuts"
    [ "$count" -ge 3000 ] || fail "only $count cuts were made"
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

# A second Mach-O file, which alone fails the requirement (it has an ad hoc signature: a plain
# verification passes it, the release's requirement does not), refuses the install. A scan of
# bin/kr only, or a verification that names no requirement, lets it through.
case_second_program_fails_the_requirement() {
    start_case mac
    P_EXTRA=macho
    publish
    run_install
    assert_rc_refused "a second program that fails the requirement"
    assert_has "$c/out/codesign.log" "helper.macho" "the second program was not checked"
    assert_missing "$c/out/kr.log" "a program of the archive ran after a failed signature check"
    assert_tmp_empty "after a failed signature check"
}

# A find that fails in the scan (it has already handed every file to the check) refuses.
case_scan_failure_refuses() {
    start_case mac
    real_find=$(command -v find)
    rm -f "${c:?}/bin/find"
    write_stub find "case \" \$* \" in *\" -exec \"*) '$real_find' \"\$@\"; exit 1 ;; esac
exec '$real_find' \"\$@\""
    run_install
    assert_rc_refused "a find that fails in the scan"
    assert_has "$c/out/codesign.log" '--strict' "the scan did not reach the files"
    assert_missing "$c/out/kr.log" "a program of the archive ran after a failed scan"
    assert_tmp_empty "after a failed scan"
    # an od that fails for any file but bin/kr refuses too
    rm -f "${c:?}/bin/find"
    ln -s "$real_find" "$c/bin/find"
    real_od=$(command -v od)
    write_stub od "for last in \"\$@\"; do :; done
case \"\$last\" in */bin/kr) exec '$real_od' \"\$@\" ;; *) exit 1 ;; esac"
    reset_run
    run_install
    assert_rc_refused "an od that fails in the scan"
    assert_missing "$c/out/kr.log" "a program of the archive ran after a failed file"
    assert_tmp_empty "after a failed file"
}

# A Mach-O file that nobody may read is refused, never skipped: od fails on it, and no program of the
# archive runs. (The real od, as a user who is not root.)
case_unreadable_program_refused() {
    [ "$(id -u)" != 0 ] || stop "the case needs a user that is not root: root reads every file"
    start_case mac
    P_EXTRA=noread
    publish
    run_install
    assert_rc_refused "a Mach-O file that nobody may read"
    assert_missing "$c/out/kr.log" "a program of the archive ran beside a file that could not be read"
    assert_tmp_empty "after a file that could not be read"
}

# A fat header is a Mach-O file whatever the number of its slices: the check of the requirement
# reaches a header that names 31 slices, which the words of file(1) do not call a Mach-O file.
case_fat_header_checked() {
    start_case mac
    P_EXTRA=fat31
    publish
    run_install
    assert_rc_refused "a fat header with 31 slices that fails the requirement"
    assert_has "$c/out/codesign.log" "fat31.macho" "the fat header with 31 slices was not checked"
    assert_missing "$c/out/kr.log" "a program of the archive ran after a failed signature check"
    assert_tmp_empty "after a failed signature check"
}

# A file of fewer than four bytes is no Mach-O file: it matches nothing and refuses nothing. The
# three bytes are the start of the magic number.
case_short_files_pass() {
    start_case mac
    P_EXTRA='short empty'
    publish
    run_install
    assert_eq "$rc" 0 "the install does not end with status 0 beside files of fewer than four bytes"
    assert_lacks "$c/out/codesign.log" "short.macho" "a file of three bytes was checked"
    assert_lacks "$c/out/codesign.log" "empty.macho" "an empty file was checked"
    assert_has "$c/out/kr.log" 'host install|' "kr host install did not run"
}

# bin/kr must be a Mach-O file too: a program without the magic number is refused, and nothing runs.
case_kr_must_be_macho() {
    start_case mac
    P_KR=plain
    publish
    run_install
    assert_rc_refused "a bin/kr that is not a Mach-O file"
    assert_has "$c/out/stderr" 'bin/kr is not a program of the archive' "the refusal does not say that bin/kr is not a program"
    assert_missing "$c/out/kr.log" "a program of the archive ran though bin/kr is not a Mach-O file"
    assert_tmp_empty "after a bin/kr that is not a Mach-O file"
}

# On a Mac the scan reads each file's first bytes with od; without od the script refuses at the start.
case_missing_od_refuses() {
    start_case mac
    rm -f "${c:?}/bin/od"
    run_install
    assert_rc_refused "no od"
    assert_has "$c/out/stderr" 'these programs are missing: od' "no od: the refusal does not name it"
    assert_no_requests "no od"
    assert_tmp_empty "no od"
}

# Where the removal of the temporary folder fails, the script names the folder and keeps it.
case_removal_failure_names_the_path() {
    start_case linux
    write_stub rm 'exit 1'
    run_install
    assert_eq "$rc" 0 "the install does not end with status 0 where the cleanup fails"
    assert_has "$c/out/stderr" 'could not remove the temporary folder' "no word that the folder stays"
    kept=$(ls -A "$c/tmp")
    [ -n "$kept" ] || fail "the folder was removed though rm fails"
    assert_has "$c/out/stderr" "$c/tmp/$kept" "the refusal does not name the path of the folder"
}

# A name with a line feed is refused whatever its signature, before any signature check and before
# any program of the archive runs (no release holds such a name, and line-based tools split it).
case_newline_name_refused() {
    start_case mac
    for extra in newlinegood newline; do
        P_EXTRA=$extra
        publish
        reset_run
        run_install
        assert_rc_refused "an archive with a name that holds a line feed ($extra)"
        assert_has "$c/out/stderr" 'line feed' "$extra: the refusal does not name the line feed"
        [ ! -s "$c/out/codesign.log" ] || fail "$extra: a signature check ran before the refusal"
        [ ! -s "$c/out/kr.log" ] || fail "$extra: a program of the archive ran"
        assert_tmp_empty "after a name with a line feed ($extra)"
    done
}

# A folder that nothing can read is refused before anything is read, and the cleanup can still
# remove it.
case_unreadable_folder_refused() {
    [ "$(id -u)" != 0 ] || stop "the case needs a user that is not root: root reads every folder"
    start_case mac
    P_EXTRA=locked
    publish
    run_install
    assert_rc_refused "an archive with a folder that nothing can read"
    assert_has "$c/out/stderr" 'cannot read' "the refusal does not say that a folder cannot be read"
    [ ! -s "$c/out/codesign.log" ] || fail "a signature check ran after a folder that could not be read"
    assert_missing "$c/out/kr.log" "a program ran after a folder that could not be read"
    assert_tmp_empty "after a folder that could not be read"
}

# No release holds a link: a share/ that links to another folder is refused before anything of the
# tree is read, though the root file reads through it.
case_links_in_archive_refused() {
    start_case linux
    P_EXTRA='link'
    publish
    run_install
    assert_rc_refused "an archive with a linked share/"
    assert_has "$c/out/tar.log" '-xzf' "the archive was not unpacked, so the check was not reached"
    assert_has "$c/out/stderr" 'symbolic link' "the refusal does not name the link"
    assert_missing "$c/out/kr.log" "a program ran from an archive with a link"
    assert_tmp_empty "after an archive with a link"
}

# A folder of the archive that forbids writing is removed with the rest, after a success and after a
# refusal; where it cannot be removed the path is named and kept.
case_readonly_dir_removed() {
    [ "$(id -u)" != 0 ] || stop "the case needs a user that is not root: root removes a read-only folder anyway"
    start_case linux
    P_EXTRA='readonly'
    publish
    run_install
    assert_eq "$rc" 0 "an archive with a read-only folder does not install"
    assert_tmp_empty "after an install of an archive with a read-only folder"
    rm -rf "${c:?}/home/.local"
    P_ROOT='{"signed":{"_type":"root","version":2}}'
    publish
    reset_run
    run_install
    assert_rc_refused "a root file that is not the committed one"
    assert_has "$c/out/tar.log" '-xzf' "the archive was not unpacked, so the read-only folder was not made"
    assert_tmp_empty "after a refusal with a read-only folder"
}

# The certificate check and the output of curl are the script's own: a configuration file of the
# person's (insecure, output) changes nothing, because every call starts with -q.
case_curlrc_ignored() {
    start_case linux
    printf 'insecure\noutput = "%s/out/curlrc-output"\noutput = "curlrc-relative"\n' "$c" > "$c/home/.curlrc"
    run_install
    # first the claim: there is a call, every call starts with -q, and no output file appeared;
    # then the status and the number of calls
    [ "$(grep -c '^CALL$' "$c/out/curl.log")" -ge 1 ] || fail "no curl call was made"
    bad=$(awk '$0 == "CALL" { getline; if ($0 != "-q") n++ } END { print n + 0 }' "$c/out/curl.log")
    assert_eq "$bad" 0 "a curl call does not start with -q"
    assert_missing "$c/out/curlrc-output" "curl wrote the file that the configuration names"
    [ -z "$(ls -A "$c/cwd")" ] || fail "curl wrote into the working folder: $(ls -A "$c/cwd")"
    assert_eq "$rc" 0 "the install does not end with status 0 beside a curl configuration file"
    [ "$(grep -c '^CALL$' "$c/out/curl.log")" -ge 3 ] || fail "fewer than three curl calls"
    # a configuration that turns the certificate check off does not make an untrusted site trusted
    printf 'insecure\n' > "$c/home/.curlrc"
    ca_bundle=$work/tls/other.pem
    reset_run
    run_install
    assert_rc_refused "a certificate that nothing trusts, beside a configuration file that says insecure"
    assert_no_requests "an untrusted certificate"
    [ ! -s "$c/out/kr.log" ] || fail "a program ran after a certificate that nothing trusts"
}

# A data folder that is not absolute is refused before any download: kr takes it as it stands, the
# installer would take the home folder.
case_relative_xdg_refused() {
    start_case linux
    xdg=relative/data
    run_install
    # first the claim: nothing was asked for and no program ran, then the status and the words
    assert_no_requests "a relative XDG_DATA_HOME"
    assert_missing "$c/out/kr.log" "a program ran with a relative XDG_DATA_HOME"
    assert_rc_refused "a relative XDG_DATA_HOME"
    assert_has "$c/out/stderr" 'two different places' "the refusal does not say why"
    assert_tmp_empty "a relative XDG_DATA_HOME"
    xdg=$c/xdg
    reset_run
    run_install
    assert_eq "$rc" 0 "an absolute XDG_DATA_HOME does not install"
    [ -x "$c/xdg/kalareach/host/current/bin/kr" ] || fail "no program in the store under XDG_DATA_HOME"
}

# True words at a failure: a failed update points to the message of kr (no word that the host is
# unchanged); a program that the temporary folder will not run, and one that cannot run here, each
# get their own cause.
case_failure_words() {
    start_case linux
    KR_TEST_KR_RC=126
    run_install
    assert_rc_refused "a program that the temporary folder does not run"
    assert_has "$c/out/stderr" 'TMPDIR' "status 126: the refusal does not name TMPDIR"
    assert_has "$c/out/stderr" 'home directory' "status 126: the refusal does not name a folder in the home"
    assert_tmp_empty "after status 126"
    KR_TEST_KR_RC=127
    reset_run
    run_install
    assert_rc_refused "a program that cannot run here"
    assert_has "$c/out/stderr" 'cannot run on this system' "status 127: the refusal does not say that the program cannot run"
    KR_TEST_KR_RC=1
    reset_run
    run_install
    assert_rc_refused "a program that fails"
    assert_has "$c/out/stderr" 'did not finish' "the refusal does not say that the install did not finish"
    store=$(store_of)
    mkdir -p "$store/versions/stand-in/bin"
    cp "$work/standin-kr" "$store/versions/stand-in/bin/kr"
    chmod 755 "$store/versions/stand-in/bin/kr"
    ln -s versions/stand-in "$store/current"
    reset_run
    run_install
    assert_rc_refused "an update that fails"
    assert_has "$c/out/stderr" 'recovery words' "a failed update does not point to the recovery words of kr"
    assert_lacks "$c/out/stderr" 'as it was' "a failed update says that the host is as it was"
    assert_lacks "$c/out/stderr" 'unchanged' "a failed update says that the host is unchanged"
    assert_tmp_empty "after a failed update"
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
