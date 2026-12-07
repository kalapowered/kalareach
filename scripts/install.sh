#!/bin/sh
# Installs the KalaReach host for the signed-in user: macOS 14 or later, or Linux with glibc 2.35 or
# later, on x86_64 or arm64.
#
# A first install trusts the site that serves this script and its TLS connection. The checks below
# catch a damaged or swapped archive; they do not protect against a hostile site, because the same
# site serves this script and the digest in it. The comparison of the root file vouches for the root
# file only. On Linux the next step runs the archive's own bin/kr, which checks the rest of the
# release itself; on macOS each program is checked against the release's signature requirement
# before any of them runs.
#
# Everything below is ONE brace group, which opens on the next line and closes on the last. The shell
# reads to the closing brace before it runs anything, so a download that stops at any byte is an
# unfinished command and runs nothing: not even a program of the name that a cut leaves. The body
# is one function inside it. Run it as your own user, not as root: it writes only below your home
# directory.
{
KR_SITE_URL='https://reach.kala.to/tester/latest.json'
KR_RELEASE_BASE='https://github.com/kalapowered/kalareach/releases/download'
KR_ROOT_SHA256='a6eb42c12a825ef455b1be3d4494833ba50c219cac30cfdd9712ec5559803438'
KR_CODESIGN='/usr/bin/codesign'
KR_TEAM_ID='L775WGST9V'

kr_install() {
    kr_tmp=

    say() { printf '%s\n' "$*"; }
    refuse() {
        printf 'kalareach install: %s\n' "$*" >&2
        exit 1
    }
    # Removes the folder that mktemp made, and nothing else. An archive can hold folders that forbid
    # writing, so their entries are made writable first; where the removal fails the folder stays
    # and its path is named.
    cleanup() {
        if [ -n "$kr_tmp" ] && [ -d "$kr_tmp" ] && [ ! -L "$kr_tmp" ]; then
            chmod -R u+rwX "$kr_tmp" 2>/dev/null
            if ! rm -rf "${kr_tmp:?}"; then
                printf 'kalareach install: could not remove the temporary folder "%s"; it stays there.\n' "$kr_tmp" >&2
            fi
        fi
        kr_tmp=
    }
    trap cleanup EXIT
    trap 'exit 1' HUP INT TERM

    # The signature requirement of scripts/check-macos-signatures.sh: the Developer ID leaf and its
    # intermediate (Apple's object identifiers) and the team in the leaf's subject.
    requirement() {
        printf '=anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] and certificate leaf[field.1.2.840.113635.100.6.1.13] and certificate leaf[subject.OU] = "%s"' "$1"
    }

    # One field of latest.json, whose lines the feeding tool writes one to a line: a top-level field
    # with an empty target, otherwise a field of that target's entry. It prints nothing unless the
    # field occurs exactly once.
    json_value() {
        awk -v target="$2" -v key="$3" '
            BEGIN { indent = (target == "") ? "  " : "      "; inside = (target == "") }
            target != "" && $0 == "    \"" target "\": {" { inside = 1; next }
            target != "" && inside && substr($0, 1, 4) == "    " && substr($0, 5, 1) != " " { inside = 0 }
            inside && index($0, indent "\"" key "\": ") == 1 {
                value = substr($0, length(indent "\"" key "\": ") + 1)
                sub(/,$/, "", value)
                n++
                found = value
            }
            END { if (n == 1) print found }
        ' "$1"
    }
    unquote() {
        case $1 in
            \"*\") kr_unquoted=${1#\"}; kr_unquoted=${kr_unquoted%\"} ;;
            *) kr_unquoted= ;;
        esac
    }
    expect() {
        printf '%s\n' "$1" | grep -Eq "$2" || refuse "latest.json: $3 is not valid."
    }
    sha256_of() {
        if [ "$kr_sha" = sha256sum ]; then sha256sum "$1"; else shasum -a 256 "$1"; fi | awk '{ print $1 }'
    }
    download() {
        # url, largest size in bytes, longest time in seconds; the body goes to standard output.
        # -q comes first, so that curl reads no configuration file of the person's: such a file can
        # turn the certificate check off or send the body to a file. Only https, and at most one
        # redirect, which is itself only to https.
        curl -q --proto '=https' --proto-redir '=https' --tlsv1.2 --max-redirs 1 --location --fail --silent --show-error \
            --connect-timeout 20 --speed-limit 1000 --speed-time 60 --max-time "$3" --max-filesize "$2" "$1"
    }
    fetch() {
        # url, file, largest size in bytes, longest time in seconds, what it is called in a refusal.
        # The body is cut one byte past the size, whatever the server declares: curl before 8.4.0
        # does not stop a body that declares no length. Sets kr_size, the bytes kept.
        : > "$kr_tmp/status"
        { download "$1" "$3" "$4"; printf '%s\n' "$?" > "$kr_tmp/status"; } | head -c "$(($3 + 1))" > "$2"
        IFS= read -r kr_status < "$kr_tmp/status" || kr_status=
        kr_size=$(wc -c < "$2" | awk '{ print $1 }')
        case $kr_size in
            '' | *[!0-9]*) refuse "cannot read the size of $2." ;;
        esac
        if [ "$kr_status" = 63 ] || [ "$kr_size" -gt "$3" ]; then
            refuse "$5 is longer than $3 bytes. Nothing was unpacked or installed."
        fi
        [ "$kr_status" = 0 ] || refuse "cannot download $1"
    }

    say "A first install trusts $KR_SITE_URL and its TLS connection."

    # Everything that can be refused is refused before the first download.
    kr_system=$(uname -s 2>/dev/null) || kr_system=
    case $kr_system in
        Darwin) kr_os=darwin ;;
        Linux) kr_os=linux ;;
        MINGW* | MSYS* | CYGWIN*) refuse "there is no Windows host in this build. Ubuntu 22.04 under WSL2 runs the Linux host; that is untested." ;;
        *) refuse "this system (${kr_system:-unknown}) is not supported. The host runs on macOS 14 or later and on Linux with glibc 2.35 or later." ;;
    esac

    kr_machine=$(uname -m 2>/dev/null) || kr_machine=
    case $kr_machine in
        x86_64 | amd64) kr_cpu=x86_64 ;;
        arm64 | aarch64) kr_cpu=aarch64 ;;
        *) refuse "this processor (${kr_machine:-unknown}) is not supported. The host runs on x86_64 and arm64." ;;
    esac
    if [ "$kr_os" = darwin ] && [ "$kr_cpu" = x86_64 ]; then
        # uname -m says x86_64 to an Intel Mac and to a shell under Rosetta on an arm64 Mac. The
        # processor key tells them apart: 1 is arm64 (a translated shell), 0 is Intel, any other
        # value is refused. An Intel Mac has no such key, so a failure takes the Intel archive only
        # where its own words say that the key is unknown and a control query answers; every other
        # failure is refused with its words, and the Intel archive is never taken by default.
        if kr_arm=$(sysctl -n hw.optional.arm64 2>&1); then
            case $kr_arm in
                1)
                    say "This shell runs under Rosetta on an arm64 Mac: installing the arm64 host."
                    kr_cpu=aarch64
                    ;;
                0) ;;
                *) refuse "sysctl hw.optional.arm64 answered \"$kr_arm\", which is neither 1 (arm64) nor 0 (Intel)." ;;
            esac
        else
            case $kr_arm in
                *'unknown oid'*)
                    sysctl -n hw.ncpu >/dev/null 2>&1 || refuse "cannot tell whether this shell runs under Rosetta: sysctl answers no query (\"$kr_arm\")."
                    ;;
                *) refuse "cannot tell whether this shell runs under Rosetta: sysctl hw.optional.arm64 failed (\"$kr_arm\")." ;;
            esac
        fi
    fi

    if [ "$kr_os" = darwin ]; then
        kr_target="$kr_cpu-apple-darwin"
        kr_version=$(SYSTEM_VERSION_COMPAT=0 sw_vers -productVersion 2>/dev/null) || kr_version=
        kr_major=${kr_version%%.*}
        case $kr_major in
            '' | *[!0-9]*) refuse "cannot read the macOS version. The host needs macOS 14 or later." ;;
        esac
        [ "$kr_major" -ge 14 ] || refuse "macOS $kr_version is too old. The host needs macOS 14 or later."
    else
        kr_target="$kr_cpu-unknown-linux-gnu"
        kr_libc=$(getconf GNU_LIBC_VERSION 2>/dev/null) || kr_libc=
        case $kr_libc in
            'glibc '[0-9]*.[0-9]*) ;;
            *) refuse "this Linux does not use glibc, or its version cannot be read. The host needs glibc 2.35 or later: Ubuntu 22.04, Debian 12, Fedora 36 or later." ;;
        esac
        kr_libc=${kr_libc#glibc }
        kr_libc_major=${kr_libc%%.*}
        kr_libc_minor=${kr_libc#*.}
        kr_libc_minor=${kr_libc_minor%%.*}
        case $kr_libc_major$kr_libc_minor in
            *[!0-9]*) refuse "cannot read the glibc version ($kr_libc). The host needs glibc 2.35 or later." ;;
        esac
        if [ "$kr_libc_major" -lt 2 ] || { [ "$kr_libc_major" -eq 2 ] && [ "$kr_libc_minor" -lt 35 ]; }; then
            refuse "glibc $kr_libc is too old. The host needs glibc 2.35 or later: Ubuntu 22.04, Debian 12, Fedora 36 or later."
        fi
    fi

    kr_missing=
    for kr_tool in curl tar gzip awk grep head mktemp mkdir wc find rm chmod id sh; do
        command -v "$kr_tool" >/dev/null 2>&1 || kr_missing="$kr_missing $kr_tool"
    done
    if command -v sha256sum >/dev/null 2>&1; then
        kr_sha=sha256sum
    elif command -v shasum >/dev/null 2>&1; then
        kr_sha=shasum
    else
        kr_sha=
        kr_missing="$kr_missing sha256sum"
    fi
    if [ "$kr_os" = darwin ]; then
        command -v od >/dev/null 2>&1 || kr_missing="$kr_missing od"
        [ -x "$KR_CODESIGN" ] || kr_missing="$kr_missing $KR_CODESIGN"
    fi
    [ -z "$kr_missing" ] || refuse "these programs are missing:$kr_missing. Install them and run the install command again."

    # The words for root come from the system found above.
    kr_uid=$(id -u 2>/dev/null) || kr_uid=
    case $kr_uid in
        '' | *[!0-9]*) refuse "cannot tell which user this is: id -u gave no number." ;;
    esac
    if [ "$kr_uid" = 0 ]; then
        if [ "$kr_os" = darwin ]; then
            refuse "this installer does not run as root. Run it again without sudo, from a terminal of your own user. A Mac user is made in System Settings, under Users & Groups."
        fi
        refuse "this installer does not run as root. Run it again without sudo, signed in as the user who will use KalaReach.
    If that user does not exist yet, make it as root:
        useradd --create-home --shell /bin/bash kalareach && passwd kalareach
    then sign in as it with a login that gives the user a session of its own: ssh kalareach@<this host>, or machinectl shell kalareach@
    su - is not enough: it gives no runtime folder, so the user's service could not start."
    fi

    case ${HOME:-} in
        /*) [ -d "$HOME" ] && [ -w "$HOME" ] || refuse "your home directory ($HOME) is not writable." ;;
        *) refuse "HOME is not set to an absolute path." ;;
    esac

    if [ "$kr_os" = darwin ]; then
        kr_store="$HOME/Library/Application Support/KalaReach/host"
    else
        # kr takes XDG_DATA_HOME whenever it is not empty; the installer takes it the same way, and
        # a relative value would send the two to different places.
        case ${XDG_DATA_HOME:-} in
            '') kr_store="$HOME/.local/share/kalareach/host" ;;
            /*) kr_store="$XDG_DATA_HOME/kalareach/host" ;;
            *) refuse "XDG_DATA_HOME is set to a relative path ($XDG_DATA_HOME). The installer and kr would use two different places. Set it to an absolute path, or unset it, and run the install command again." ;;
        esac
    fi

    case ${TMPDIR:-/tmp} in
        /*) kr_tmp_parent=${TMPDIR:-/tmp} ;;
        *) kr_tmp_parent=/tmp ;;
    esac
    kr_tmp=$(mktemp -d "$kr_tmp_parent/kalareach-install.XXXXXXXXXX") || refuse "cannot make a temporary folder in $kr_tmp_parent."

    # The pointer: the release, and for each target the archive's address, length and SHA-256.
    fetch "$KR_SITE_URL" "$kr_tmp/latest.json" 65536 120 'latest.json'
    kr_pointer="$kr_tmp/latest.json"
    # One check of the whole file, before any line of it is read: a carriage return anywhere in it,
    # on a line this script reads or on one it does not, refuses.
    kr_cr_status=0
    awk 'index($0, "\r") { found = 1 } END { exit found }' "$kr_pointer" || kr_cr_status=$?
    case $kr_cr_status in
        0) ;;
        1) refuse "latest.json holds a carriage return." ;;
        *) refuse "cannot read latest.json." ;;
    esac
    expect "$(json_value "$kr_pointer" '' schema)" '^1$' 'the schema'
    unquote "$(json_value "$kr_pointer" '' release)"
    kr_release=$kr_unquoted
    expect "$kr_release" '^[0-9]+\.[0-9]+\.[0-9]+\+[0-9a-f]{12}$' 'the release'
    [ "${#kr_release}" -le 64 ] || refuse "latest.json: the release is not valid."
    expect "$(json_value "$kr_pointer" '' sequence)" '^(0|[1-9][0-9]{0,17})$' 'the sequence'
    unquote "$(json_value "$kr_pointer" "$kr_target" url)"
    kr_url=$kr_unquoted
    kr_length=$(json_value "$kr_pointer" "$kr_target" length)
    expect "$kr_length" '^[1-9][0-9]{0,9}$' "the length for $kr_target"
    [ "$kr_length" -le 1073741824 ] || refuse "latest.json: the length for $kr_target is not valid."
    kr_limit=$kr_length
    unquote "$(json_value "$kr_pointer" "$kr_target" sha256)"
    kr_want=$kr_unquoted
    expect "$kr_want" '^[0-9a-f]{64}$' "the SHA-256 for $kr_target"

    # The archive and its checksum file live at the fixed base, under the release's own tag.
    kr_tag="${kr_release%%+*}%2B${kr_release#*+}"
    kr_asset="kalareach-$kr_target-$kr_release.tar.gz"
    kr_archive_url="$KR_RELEASE_BASE/host/v$kr_tag/kalareach-$kr_target-$kr_tag.tar.gz"
    kr_sums_url="$KR_RELEASE_BASE/host/v$kr_tag/SHA256SUMS"
    [ "$kr_url" = "$kr_archive_url" ] || refuse "the archive address in latest.json is not this release's address under $KR_RELEASE_BASE."

    say "Installing KalaReach $kr_release for $kr_target."
    fetch "$kr_sums_url" "$kr_tmp/SHA256SUMS" 65536 120 'the checksum file'
    # The archive is cut at the length that latest.json gives (see fetch), and must have exactly it.
    fetch "$kr_archive_url" "$kr_tmp/$kr_asset" "$kr_limit" 3600 'the archive'
    [ "$kr_size" = "$kr_limit" ] || refuse "the archive has $kr_size bytes, and latest.json says $kr_limit."
    kr_have=$(sha256_of "$kr_tmp/$kr_asset")
    kr_listed=$(awk -v name="$kr_asset" '$2 == name { n++; hash = $1 } END { if (n == 1) print hash }' "$kr_tmp/SHA256SUMS")
    if [ "$kr_have" != "$kr_want" ] || [ "$kr_have" != "$kr_listed" ]; then
        refuse "the archive's SHA-256 ($kr_have) is not the one the release lists. Nothing was unpacked or installed."
    fi

    # A store that exists takes the archive through its own update, which checks it against the
    # root the store already holds.
    if [ -x "$kr_store/current/bin/kr" ]; then
        say "Handing the archive to the update of the host in \"$kr_store\"."
        "$kr_store/current/bin/kr" host update --archive "$kr_tmp/$kr_asset" || refuse "kr host update did not finish. Read the message of kr above and follow the recovery words in it before you run the install command again."
        cleanup
        say "The host is updated."
        return 0
    fi

    kr_top="kalareach-$kr_target-$kr_release"
    kr_tree="$kr_tmp/unpacked/$kr_top"
    mkdir "$kr_tmp/unpacked" || refuse "cannot make a folder in $kr_tmp."
    tar -xzf "$kr_tmp/$kr_asset" -C "$kr_tmp/unpacked" || refuse "cannot unpack the archive."
    # No release holds a symbolic link: one refusal of every link in the unpacked tree, before
    # anything of the tree is read or run.
    kr_links=$(find "$kr_tmp/unpacked" -type l -print 2>/dev/null) || refuse "cannot read the unpacked archive."
    [ -z "$kr_links" ] || refuse "the archive holds a symbolic link. Nothing was run."
    # No release holds a name with a line feed; a name that line-based tools split is refused here,
    # before any program of the archive runs.
    kr_lf='
'
    kr_odd=$(find "$kr_tmp/unpacked" -name "*$kr_lf*" -print 2>/dev/null) || refuse "cannot read the unpacked archive."
    [ -z "$kr_odd" ] || refuse "the archive holds a name with a line feed. Nothing was run."
    [ -f "$kr_tree/bin/kr" ] && [ -f "$kr_tree/share/update-root.json" ] || refuse "the archive does not hold bin/kr and share/update-root.json under $kr_top."

    kr_root_have=$(sha256_of "$kr_tree/share/update-root.json")
    if [ "$kr_root_have" != "$KR_ROOT_SHA256" ]; then
        refuse "the archive's root file is not the update channel root this installer was made with. Nothing was run."
    fi

    if [ "$kr_os" = darwin ]; then
        kr_requirement=$(requirement "$KR_TEAM_ID")
        # Every regular file of the tree is read for its first four bytes, which are the magic number
        # of a Mach-O file, thin or fat, in either byte order; a match is held to the requirement.
        # The bytes decide, not a program's words about the file: a file that cannot be read is
        # refused, never skipped, and so is a fat header however many slices it names. A file of
        # fewer than four bytes matches nothing. bin/kr must match and pass: the checking shell
        # prints a line when it has, and no other line is accepted. find hands every
        # file to the checking shell as an argument, so that no name is split and no status is lost:
        # find fails where it cannot read a folder, the shell fails where od fails, and a Mach-O
        # file that does not satisfy the requirement fails the shell. Any failure refuses.
        # shellcheck disable=SC2016 # the checking shell expands its own variables
        kr_scan='
            set -f
            codesign=$1
            requirement=$2
            main=$3
            shift 3
            for item do
                bytes=$(od -An -tx1 -N4 "$item") || exit 1
                bytes=$(printf %s $bytes)
                case $bytes in
                    feedface | cefaedfe | feedfacf | cffaedfe) ;;
                    cafebabe | bebafeca | cafebabf | bfbafeca) ;;
                    *) continue ;;
                esac
                "$codesign" --verify --strict -R "$requirement" "$item" >/dev/null 2>&1 || {
                    printf "kalareach install: %s does not satisfy the signature requirement.\n" "$item" >&2
                    exit 1
                }
                if [ "$item" = "$main" ]; then printf "bin/kr checked\n"; fi
            done
        '
        kr_seen=$(find "$kr_tree" -type f -exec sh -c "$kr_scan" sh "$KR_CODESIGN" "$kr_requirement" "$kr_tree/bin/kr" {} +) || refuse "a program of the archive does not satisfy the signature requirement of team $KR_TEAM_ID, or the check could not be made. Nothing was run."
        [ "$kr_seen" = 'bin/kr checked' ] || refuse "bin/kr is not a program of the archive, or it was not checked. Nothing was run."
    fi

    kr_rc=0
    "$kr_tree/bin/kr" host install || kr_rc=$?
    case $kr_rc in
        0) ;;
        126) refuse "the temporary folder ($kr_tmp_parent) does not allow programs to run from it. Set TMPDIR to a folder in your home directory (for example mkdir \"\$HOME/tmp\" and TMPDIR=\"\$HOME/tmp\") and run the install command again." ;;
        127) refuse "the program of the archive cannot run on this system." ;;
        *) refuse "kr host install did not finish. Read the message of kr above." ;;
    esac
    kr_kr="$kr_store/current/bin/kr"
    [ -x "$kr_kr" ] || refuse "the install left no program at \"$kr_kr\"."
    cleanup

    # kr setup needs the person's terminal, which this script's input (a pipe) is not.
    if ( : < /dev/tty ) 2>/dev/null; then
        say "Starting kr setup."
        exec "$kr_kr" setup < /dev/tty
    fi
    say "The host is installed. To finish, run kr setup in a terminal: \"$kr_kr\" setup"
}

kr_install
}
