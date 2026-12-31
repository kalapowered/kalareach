#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Builds, signs, notarises and publishes one version of kr. It runs on a Mac that has the keys.
#
#   release/release.sh [--channel test|stable] [--dry-run] [--unchecked] [<commit>]
#   release/release.sh --promote <version>     make a published test version the stable one
#   release/release.sh --back <version>        name this older version as the newest again
#
# <commit> is origin/main by default. It has to be on main, or be a fix: changes that main has,
# picked on top of a commit of main. --dry-run builds, signs, notarises and checks, and publishes
# nothing. A commit of main is published once GitHub's check of it is green, or with --unchecked.
# A published version is never replaced. The version is the one in Cargo.toml with the
# number of commits as its last part. Run again for the same commit, it uses the programs that it
# finished building before, because what comes after the build can fail on its own.
#
# --back is for a version that does harm: from then on nobody gets it any more, on either channel. A
# computer that has it already keeps it until a newer one is out, because kr never installs an older
# version by itself.
#
# Settings are in $KR_RELEASE_CONFIG (default ~/.config/kalareach-release.env), a bash file with:
#   WORK                  folder for what comes out
#   RELEASE_TARGET        where cargo builds on this Mac, or empty for $WORK/target
#   BUILD_HOST            a Linux machine reached over ssh, for the Linux programs. It runs both, so
#                         one with x86_64 needs qemu-user for arm64
#   BUILD_DIR             a folder of our own on it
#   BUILD_SETUP           a command that makes cargo available there, or empty
#   ZIG                   the zig program there, for static programs
#   SIGNING_KEY           the Ed25519 private key (PEM) whose public half is in brand/
#   KEYCHAIN, KEYCHAIN_PASSWORD_FILE, IDENTITY     the Developer ID certificate
#   NOTARY_KEY, NOTARY_KEY_ID, NOTARY_ISSUER       the App Store Connect API key
#   BUCKET                the R2 bucket behind the downloads address
#   DOWNLOADS_URL         that address, for a rehearsal; by default the one built into kr
#   WRANGLER              how to call wrangler, with its account set in the environment
#   BUILD_WRAPPER         a command to put before a heavy local build, or empty
#   MAC_CHECK_HOST        a Mac reached over ssh where the Mac programs check themselves, or empty
#   WINDOWS_HOST          a Windows computer reached over ssh that builds kr.exe, or empty
#                         (windows-host.sh says what else it takes)
#   WINDOWS_SIGN_REPO     the repository on GitHub whose workflow signs kr.exe. Only a dry run goes
#                         without: Windows can take a kr.exe that has no signature for malware.

set -euo pipefail

usage() { sed -n '/^#   release/,/^# number/p' "$0" | sed 's/^# \{0,1\}//'; exit 2; }
say() { printf '\n== %s\n' "$*"; }
die() { printf 'release: %s\n' "$*" >&2; exit 1; }

channel=test dry_run='' unchecked='' promote='' back='' commit=origin/main
while [ $# -gt 0 ]; do
    case $1 in
        --channel) channel=$2; shift ;;
        --dry-run) dry_run=1 ;;
        --unchecked) unchecked=1 ;;
        --promote) promote=$2; shift ;;
        --back) back=$2; shift ;;
        -h | --help) usage ;;
        -*) usage ;;
        *) commit=$1 ;;
    esac
    shift
done
case $channel in test | stable) ;; *) die "the channel is test or stable" ;; esac
[ -z "$promote$back" ] || [ -z "$dry_run" ] || die "--promote and --back publish, so they have no dry run"
[ -z "$promote" ] || [ -z "$back" ] || usage

repo=$(cd "$(dirname "$0")/.." && pwd)
# shellcheck source=release/linux.sh
. "$repo/release/linux.sh"
# shellcheck source=release/github.sh
. "$repo/release/github.sh"
config=${KR_RELEASE_CONFIG:-$HOME/.config/kalareach-release.env}
[ -r "$config" ] || die "no settings at $config"
# shellcheck source=/dev/null
. "$config"
: "${WORK:?}" "${SIGNING_KEY:?}" "${BUCKET:?}" "${WRANGLER:?}"
# The settings may move XDG_CONFIG_HOME for another tool. gh keeps its own where it is.
export GH_CONFIG_DIR="${GH_CONFIG_DIR:-$HOME/.config/gh}"

downloads=${DOWNLOADS_URL:-$(sed -n 's/^pub const DOWNLOADS: &str = "\(.*\)";$/\1/p' "$repo/brand/src/lib.rs")}
[ -n "$downloads" ] || die "no downloads address in brand/"

# The public half of the signing key, as the program has it.
public_key() { openssl pkey -in "$SIGNING_KEY" -pubout -outform DER | tail -c 32 | od -An -v -tx1 | tr -d ' \n'; }

sha256() { shasum -a 256 "$1" | cut -d' ' -f1; }

# The signature is the first line, the signed bytes are the rest.
sign() { # body out
    { openssl pkeyutl -sign -inkey "$SIGNING_KEY" -rawin -in "$1" | base64 | tr -d '\n'; printf '\n'; cat "$1"; } >"$2"
}

# True if a file of a published version or channel is there.
status_of() { curl -sS -o /dev/null -w '%{http_code}' "$downloads/$1"; }

put() { # key file
    local type=text/plain
    case $1 in *.gz) type=application/gzip ;; esac
    $WRANGLER r2 object put "$BUCKET/$1" --file "$2" --content-type "$type" --remote >"$WORK/put.log" 2>&1 ||
        { tail -20 "$WORK/put.log" >&2; die "couldn't upload $1"; }
    echo "  $1"
}

# The version that a channel is at, or nothing if it has none. The list isn't signed and its first
# line goes into shell commands, so only a version number is taken from it.
newest_of() { # channel
    local code version
    code=$(curl -sS -o "$WORK/newest" -w '%{http_code}' "$downloads/$1.txt") || die "couldn't reach $downloads"
    [ "$code" != 404 ] || return 0
    [ "$code" = 200 ] || die "$downloads/$1.txt answers $code"
    version=$(head -1 "$WORK/newest")
    case $version in *[!0-9.]* | '') die "$1 is at something that is no version" ;; esac
    printf '%s\n' "$version"
}

# Stops if this version is out or the channel is past it.
not_out_yet() {
    [ "$(status_of "$version/manifest")" = 404 ] || die "$version is published already, or the server doesn't answer"
    local at
    at=$(newest_of "$channel")
    newer "$version" "$at" || die "$channel is at $at already"
    # What a newer set repaired would be broken again.
    at=$(set_of "$channel.manifest")
    [ "$plugins_serial" -ge "$at" ] || die "$channel has set $at of the plugins already, and this is set $plugins_serial"
}

# The number of the set of plugins in the version that a channel is at, or on its list of plugins.
# 0 if there is none.
set_of() { # <channel>.manifest or plugins/<channel>.list
    local code
    code=$(curl -sS -o "$WORK/newest" -w '%{http_code}' "$downloads/$1") || die "couldn't reach $downloads"
    case $code in
        200) tail -n +2 "$WORK/newest" | jq -r '.serial // .plugins.serial // 0' ;;
        404) echo 0 ;;
        *) die "$downloads/$1 answers $code" ;;
    esac
}

newer() { # a b: a is a later version than b
    [ -z "$2" ] || { [ "$1" != "$2" ] && [ "$(printf '%s\n%s\n' "$1" "$2" | sort -t. -k1,1n -k2,2n -k3,3n | tail -1)" = "$1" ]; }
}

# One release at a time: two would build in the same folders and could publish over each other.
only_one() {
    mkdir -p "$WORK"
    # Let go when the script ends, however it ends.
    exec 9>"$WORK/release.lock"
    lockf -s -t 0 9 || die "another release is being made"
}

# Writes <channel>.manifest and <channel>.txt from a manifest body and its files.
channel_files() { # channel body folder
    local out=$3
    jq -c --arg channel "$1" '.channel = $channel' "$2" >"$out/$1.body"
    sign "$out/$1.body" "$out/$1.manifest"
    jq -r '.version, (.files | to_entries[] | "kr-\(.key).gz \(.value.sha256) \(.value.path)")' "$out/$1.body" >"$out/$1.txt"
}

only_one

if [ -n "$promote$back" ]; then
    version=$promote$back
    mkdir -p "$WORK/promote"
    out=$WORK/promote
    curl -sS -f "$downloads/$version/manifest" -o "$out/published" || die "$version isn't published"
    head -1 "$out/published" | base64 -d >"$out/signature"
    tail -n +2 "$out/published" >"$out/body"
    openssl pkey -in "$SIGNING_KEY" -pubout -out "$out/public.pem"
    openssl pkeyutl -verify -pubin -inkey "$out/public.pem" -rawin -in "$out/body" -sigfile "$out/signature" >/dev/null ||
        die "the published manifest of $version isn't signed by this key"
    [ "$(jq -r .version "$out/body")" = "$version" ] || die "the manifest at $version is of another version"
fi

if [ -n "$back" ]; then
    went=''
    for channel in stable test; do
        at=$(newest_of "$channel")
        newer "$at" "$back" || continue
        channel_files "$channel" "$out/body" "$out"
        say "Taking $channel back from $at to $back"
        # First what a new installation asks for, then what the others look at.
        put "$channel.txt" "$out/$channel.txt"
        put "$channel.manifest" "$out/$channel.manifest"
        curl -sS -f "$downloads/$channel.manifest" | cmp - "$out/$channel.manifest" || die "the list differs"
        went=1
    done
    [ -n "$went" ] || die "no channel is past $back"
    exit 0
fi

if [ -n "$promote" ]; then
    # A computer reads the plugins of its own channel. Without them there, one that comes from the test
    # channel would go back to those inside kr, and none of them would get newer ones.
    of_test=$(set_of plugins/test.list)
    of_stable=$(set_of plugins/stable.list)
    [ "$of_stable" -ge "$of_test" ] ||
        die "test has set $of_test of the plugins and stable has $of_stable. First: release/plugins.sh --channel stable <plugins repository>"
    at=$(newest_of stable)
    newer "$promote" "$at" || die "the stable version is $at already"
    windows_path=$(jq -r '.files["windows-x86_64"].path // empty' "$out/body")
    if [ -n "$windows_path" ]; then
        curl -sS -f "$downloads/$windows_path" | gzip -dc >"$out/kr.exe"
        python3 -I "$repo/release/check-signed.py" --has "$out/kr.exe" || die "kr.exe of $promote isn't signed"
    fi
    channel_files stable "$out/body" "$out"
    # Its computers never had the test versions in between.
    if [ -n "$at" ]; then
        say "Updating $at to $promote before anybody else does"
        rm -rf "${out:?}/dl"
        mkdir -p "$out/dl/$promote"
        cp "$out/stable.manifest" "$out/dl/"
        file=$(jq -r '.files["linux-x86_64"].path' "$out/body")
        curl -sS -f "$downloads/$file" -o "$out/dl/$file"
        KR_DOWNLOADS=$downloads BUILD_HOST=${BUILD_HOST:-} BUILD_DIR=${BUILD_DIR:-} \
            "$repo/release/test/update-from-published.sh" "$at" "$promote" "$out/dl" stable ||
            die "$at can't update to $promote"
    fi
    say "Publishing $promote as the stable version"
    put stable.manifest "$out/stable.manifest"
    put stable.txt "$out/stable.txt"
    exit 0
fi

: "${BUILD_HOST:?}" "${BUILD_DIR:?}" "${ZIG:?}" "${KEYCHAIN:?}" "${KEYCHAIN_PASSWORD_FILE:?}" "${IDENTITY:?}"
export BUILD_HOST BUILD_DIR BUILD_SETUP
: "${NOTARY_KEY:?}" "${NOTARY_KEY_ID:?}" "${NOTARY_ISSUER:?}"
[ -n "$dry_run" ] || [ -z "${WINDOWS_HOST:-}" ] || [ -n "${WINDOWS_SIGN_REPO:-}" ] ||
    die "kr.exe would have no signature. Set WINDOWS_SIGN_REPO."

git -C "$repo" fetch -q origin main
commit=$(git -C "$repo" rev-parse --verify "$commit^{commit}")
on_main() {
    git -C "$repo" merge-base --is-ancestor "$commit" origin/main && return
    # Or a fix: everything it adds to a commit of main is a change that main has.
    [ -z "$(git -C "$repo" rev-list --merges "origin/main..$commit")" ] &&
        ! git -C "$repo" cherry origin/main "$commit" | grep -q '^+'
}
[ -n "$dry_run" ] || on_main || die "only what is on main is published"
# A fix that was picked for this release alone has no check there.
if [ -z "$dry_run$unchecked" ] && git -C "$repo" merge-base --is-ancestor "$commit" origin/main; then
    github=$(git -C "$repo" remote get-url origin | sed 's/\.git$//; s/.*github\.com[:/]//')
    green=$(checked_on_github "$github" "$commit")
    [ -n "$green" ] || die "GitHub's check of ${commit:0:12} isn't green"
fi
series=$(git -C "$repo" show "$commit:Cargo.toml" | sed -n 's/^version = "\([0-9]*\.[0-9]*\)\.[0-9]*"$/\1/p' | head -1)
[ -n "$series" ] || die "no version in Cargo.toml"
version=$series.$(git -C "$repo" rev-list --count "$commit")

git -C "$repo" show "$commit:brand/src/lib.rs" | grep -q "\"$(public_key)\"" ||
    die "the signing key isn't one of the keys built into this commit, so machines would refuse it"

# shellcheck source=release/plugins-pinned.sh
. "$repo/release/plugins-pinned.sh"
# The number of this set. A signed list replaces it only with a higher one, see plugins.sh.
plugins_serial=$(git -C "$plugins" rev-list --count "$plugins_commit")

[ -n "$dry_run" ] || not_out_yet

out=$WORK/$version
# The programs as they came out of the build, before anything signed them, with their sums under a
# line that says what they were built from.
built=$out/built
from="$commit ${WINDOWS_HOST:-without Windows}"
reuse=''
if [ "$(head -n 1 "$built/sums" 2>/dev/null)" = "$from" ] &&
    (cd "$built" && tail -n +2 sums | shasum -a 256 -c --status); then
    reuse=1
fi
[ -n "$reuse" ] || rm -rf "${built:?}"
rm -rf "${out:?}/bin" "${out:?}/dl" "${out:?}/windows" "${out:?}/plugins"
mkdir -p "$out/dl/$version" "$out/bin" "$WORK/src"
say "kr $version from ${commit:0:12}, with the plugins from ${plugins_commit:0:12}"

git -C "$repo" show "$commit:crates/kr/plugins.sums" >"$out/plugins.sums"
# What each program has to say of itself: its modules, and the number of the set.
{ cat "$out/plugins.sums" && echo "$plugins_serial  SERIAL"; } >"$out/inside"
is_whole() { # system, what `kr plugins --hashes` and then `kr selftest` said there
    [ "$(tail -1 <<<"$2")" = "ok $version" ] || die "the program for $1 fails its own check"
    diff "$out/inside" <(sed '$d' <<<"$2") >&2 || die "the program for $1 has other plugins"
    echo "  $1: the plugins of set $plugins_serial, and its own check is fine"
}

# Each of these three builds on another computer, and leaves its programs in $out/bin.
build_macos() {
    # The source as it was committed, so nothing of this checkout gets in.
    rm -rf "${WORK:?}/src"
    mkdir -p "$WORK/src"
    # Files get the time of now: cargo takes one that is older than its last build for unchanged, and
    # the time of the commit can well be older than that.
    git -C "$repo" archive "$commit" | tar -xm -C "$WORK/src"
    cargo_home=${CARGO_HOME:-$HOME/.cargo}
    target=${RELEASE_TARGET:-$WORK/target}
    (
        cd "$WORK/src"
        export KR_VERSION=$version KR_PLUGINS=$out/plugins
        export MACOSX_DEPLOYMENT_TARGET=13.0 CARGO_TARGET_DIR=$target
        # Debug assertions let a test server be named, so no release build has them.
        export CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=false
        # Folders of this computer don't belong in the program.
        remap="--remap-path-prefix=$WORK/src=/kr --remap-path-prefix=$target=/target"
        # With the rust-src component, the standard library's paths are the local ones.
        remap="$remap --remap-path-prefix=$(rustc --print sysroot)=/rust"
        export RUSTFLAGS="$remap --remap-path-prefix=$cargo_home=/cargo"
        export CFLAGS="-ffile-prefix-map=$WORK/src=/kr -ffile-prefix-map=$cargo_home=/cargo"
        ${BUILD_WRAPPER:-} cargo build --release --locked -p kr \
            --target aarch64-apple-darwin --target x86_64-apple-darwin
    )
    cp "$target/aarch64-apple-darwin/release/kr" "$out/bin/macos-aarch64"
    cp "$target/x86_64-apple-darwin/release/kr" "$out/bin/macos-x86_64"
}

build_linux() {
    # The settings are of this computer, so they are filled in here.
    # shellcheck disable=SC2029,SC2087
    git -C "$repo" archive "$commit" |
        ssh "$BUILD_HOST" "rm -rf '${BUILD_DIR:?}/src' '${BUILD_DIR:?}/plugins' && mkdir -p '$BUILD_DIR/src' && tar -xm -C '$BUILD_DIR/src'"
    # shellcheck disable=SC2029
    COPYFILE_DISABLE=1 tar --no-xattrs -C "$out" -cf - plugins | ssh "$BUILD_HOST" "tar -xm -C '$BUILD_DIR'"
    # shellcheck disable=SC2087
    ssh "$BUILD_HOST" bash -s <<EOF
set -euo pipefail
${BUILD_SETUP:-}
cd '$BUILD_DIR/src'
export KR_VERSION=$version KR_PLUGINS='$BUILD_DIR/plugins'
export CARGO_TARGET_DIR='$BUILD_DIR/target' CARGO_ZIGBUILD_ZIG_PATH='$ZIG'
export CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=false
remap="--remap-path-prefix=$BUILD_DIR/src=/kr --remap-path-prefix=$BUILD_DIR/target=/target"
remap="\$remap --remap-path-prefix=\$(rustc --print sysroot)=/rust"
export RUSTFLAGS="\$remap --remap-path-prefix=\${CARGO_HOME:-\$HOME/.cargo}=/cargo $LINUX_RUSTFLAGS"
export CFLAGS="-ffile-prefix-map=$BUILD_DIR/src=/kr -ffile-prefix-map=\${CARGO_HOME:-\$HOME/.cargo}=/cargo"
cargo zigbuild --release --locked -p kr --target x86_64-unknown-linux-musl --target aarch64-unknown-linux-musl
EOF
    for cpu in x86_64 aarch64; do
        # shellcheck disable=SC2087
        said=$(ssh "$BUILD_HOST" bash -s <<EOF
set -euo pipefail
export HOME=\$(mktemp -d) KR_HOME=
trap 'rm -rf "\${HOME:?}"' EXIT
KR_HOME=\$HOME/kr
program='$BUILD_DIR/target/$cpu-unknown-linux-musl/release/kr'
"\$program" plugins --hashes
"\$program" selftest | tail -1
EOF
        ) || die "the program for linux-$cpu fails its own check, or $BUILD_HOST can't run it: $(tail -1 <<<"$said")"
        is_whole "linux-$cpu" "$said"
        scp -q "$BUILD_HOST:$BUILD_DIR/target/$cpu-unknown-linux-musl/release/kr" "$out/bin/linux-$cpu"
    done
}

build_windows() {
    export WINDOWS_HOST WINDOWS_DIR WINDOWS_SETUP WINDOWS_PAUSE
    KR_PLUGINS=$out/plugins "$repo/release/windows-host.sh" "$commit" "$version" "$out/windows"
    cp "$out/windows/kr.exe" "$out/bin/windows-x86_64"
    # Its first line says which kr.exe the rest is about.
    [ "$(head -1 "$out/windows/said")" = "$(sha256 "$out/bin/windows-x86_64")  kr.exe" ] ||
        die "what the Windows computer says is about another kr.exe"
    is_whole windows-x86_64 "$(tail -n +2 "$out/windows/said")"
}

build() {
    say "Building the plugins"
    "$repo/release/plugin-modules.sh" "$plugins" "$plugins_commit" "$out/plugins"
    (cd "$out/plugins" && shasum -a 256 -- *.wasm) | diff "$out/plugins.sums" - >&2 ||
        die "the modules aren't the ones in crates/kr/plugins.sums"
    echo "$plugins_serial" >"$out/plugins/SERIAL"

    local systems=(macos linux) jobs=() failed='' i system
    [ -z "${WINDOWS_HOST:-}" ] || systems+=(windows)
    say "Building for ${systems[*]} at the same time. What each says is in $out/<system>.log"
    for system in "${systems[@]}"; do
        "build_$system" >"$out/$system.log" 2>&1 &
        jobs+=("$!")
    done
    # All of them end before this does, so that nothing builds on behind the next run's back.
    for i in "${!systems[@]}"; do
        system=${systems[$i]}
        if wait "${jobs[$i]}"; then
            echo "  $system is built"
            grep 'its own check is fine$' "$out/$system.log" || :
        else
            tail -20 "$out/$system.log" >&2
            failed="$failed $system"
        fi
    done
    [ -z "$failed" ] || die "it didn't build for$failed"
}

if [ -n "$reuse" ]; then
    say "Using the programs that were built for this commit before"
    cp "$built"/*-* "$out/bin/"
else
    build
fi

say "Checking that no folder of a build machine is in them"
for program in "$out"/bin/*; do
    # All of it is read: a reader that stops early would fail the pipe. grep says 1 if there is none.
    found=$(strings -a "$program" | { grep -E "/Users/|/Volumes/|/home/|\\\\Users\\\\|$BUILD_DIR" || [ $? = 1 ]; })
    [ -z "$found" ] || die "$(basename "$program") has a build folder in it: $(head -3 <<<"$found")"
done

if [ -z "$reuse" ]; then
    mkdir -p "$built"
    cp "$out"/bin/*-* "$built/"
    { echo "$from" && (cd "$built" && shasum -a 256 ./*-*); } >"$built/sums"
fi

say "Checking that the Linux program doesn't grow while a program prints"
"$repo/release/test/memory.sh" "$out/bin/linux-x86_64"

if [ -e "$out/bin/windows-x86_64" ]; then
    if [ -n "${WINDOWS_SIGN_REPO:-}" ]; then
        say "Signing for Windows"
        export WINDOWS_HOST WINDOWS_DIR WINDOWS_PAUSE WINDOWS_SIGN_REPO BUCKET WRANGLER
        DOWNLOADS=$downloads "$repo/release/sign-windows.sh" "$out/bin/windows-x86_64"
    else
        echo "  kr.exe isn't signed, as this is a dry run"
    fi
fi

say "Signing for macOS"
# The password goes to `security -i` on stdin, never onto a command line.
printf 'unlock-keychain -p "%s" "%s"\n' "$(cat "$KEYCHAIN_PASSWORD_FILE")" "$KEYCHAIN" | security -i >/dev/null
for program in "$out"/bin/macos-*; do
    codesign --force --timestamp --options runtime --keychain "$KEYCHAIN" --sign "$IDENTITY" \
        --identifier to.kala.reach.kr "$program"
    codesign --verify --strict "$program"
done
# A new installation has nothing to test it with, so it has to start here. Not from a removable
# volume, which macOS asks about.
run_folder=$(mktemp -d /private/tmp/kr-release.XXXXXX)
# With nothing from the shell around it, which may be in a session of an installed kr.
starts() { env -i HOME="$run_folder" KR_HOME="$run_folder/home" "$run_folder/kr-$1" "${@:2}"; } # processor, words
for cpu in aarch64 x86_64; do
    arch=$([ "$cpu" = aarch64 ] && echo arm64 || echo x86_64)
    arch -"$arch" /usr/bin/true 2>/dev/null || die "this Mac can't run $arch programs: they need Rosetta"
    # A name for each: macOS keeps what it knows of a program that ran, by its file.
    cp "$out/bin/macos-$cpu" "$run_folder/kr-$cpu"
    [ "$(starts "$cpu" --version)" = "kr $version" ] ||
        die "the program for macOS on $cpu doesn't start"
    starts "$cpu" plugins --hashes | diff "$out/inside" - >&2 ||
        die "the program for macOS on $cpu has other plugins"
done
rm -rf "${run_folder:?}"

# An update tries a new version before it takes over, but a new installation has no older one to
# try it with. So the Mac programs run their own check on a real Mac first.
if [ -n "${MAC_CHECK_HOST:-}" ]; then
    say "Letting the Mac programs check themselves on $MAC_CHECK_HOST"
    for cpu in aarch64 x86_64; do
        arch=$([ "$cpu" = aarch64 ] && echo arm64 || echo x86_64)
        # shellcheck disable=SC2029
        if ! ssh "$MAC_CHECK_HOST" "arch -$arch /usr/bin/true" 2>/dev/null; then
            [ "$cpu" = x86_64 ] || die "$MAC_CHECK_HOST can't be reached. Start it, or unset MAC_CHECK_HOST."
            echo "  it can't run x86_64 programs"
            continue
        fi
        there=$(ssh "$MAC_CHECK_HOST" 'mktemp -d /private/tmp/kr-check.XXXXXX')
        scp -q "$out/bin/macos-$cpu" "$MAC_CHECK_HOST:$there/kr"
        # shellcheck disable=SC2029
        said=$(ssh "$MAC_CHECK_HOST" "cd '$there' && HOME='$there' KR_HOME='$there/home' ./kr selftest | tail -1; rm -rf '${there:?}'")
        [ "$said" = "ok $version" ] || die "the program for macOS on $cpu fails its own check on $MAC_CHECK_HOST"
        echo "  $said on $cpu"
    done
fi

say "Notarising"
rm -rf "${out:?}/notarise"
mkdir -p "$out/notarise"
cp "$out"/bin/macos-* "$out/notarise/"
(cd "$out/notarise" && zip -q -r ../notarise.zip .)
xcrun notarytool submit "$out/notarise.zip" --key "$NOTARY_KEY" --key-id "$NOTARY_KEY_ID" \
    --issuer "$NOTARY_ISSUER" --wait --timeout 30m --output-format json >"$out/notary.json"
jq -e '.status == "Accepted"' "$out/notary.json" >/dev/null || die "Apple refused it: $(cat "$out/notary.json")"
echo "  accepted, submission $(jq -r .id "$out/notary.json")"

say "Packing"
files='{}'
for program in "$out"/bin/*; do
    system=$(basename "$program")
    packed=$out/dl/$version/kr-$system.gz
    gzip -9 -n -c "$program" >"$packed"
    # Each on a line of its own, so that nothing is signed without one of them.
    size=$(wc -c <"$packed" | tr -d ' ')
    unpacked=$(wc -c <"$program" | tr -d ' ')
    sum=$(sha256 "$packed")
    [ "$size" -lt 10000000 ] || die "$system is $size bytes to download, over 10 MB"
    files=$(jq -c --arg system "$system" --arg path "$version/kr-$system.gz" --arg sha256 "$sum" \
        --argjson size "$size" --argjson unpacked "$unpacked" \
        '.[$system] = {path: $path, sha256: $sha256, size: $size, unpacked: $unpacked}' <<<"$files")
    printf '  %-16s %s bytes, %s unpacked\n' "$system" "$size" "$unpacked"
done
# Which plugins are in it, for whoever wants to build them again.
their_sums=$(jq -Rn --arg commit "$plugins_commit" --argjson serial "$plugins_serial" \
    '{commit: $commit, serial: $serial, modules: ([inputs | split("  ") | {(.[1] | rtrimstr(".wasm")): .[0]}] | add)}' <"$out/plugins.sums")
jq -cn --arg channel "$channel" --arg version "$version" --argjson files "$files" --argjson plugins "$their_sums" \
    '{channel: $channel, version: $version, files: $files, plugins: $plugins}' >"$out/body"
sign "$out/body" "$out/dl/$version/manifest"
channel_files "$channel" "$out/body" "$out/dl"
# Test machines also get every stable version.
if [ "$channel" = stable ]; then
    # Asked on a line of its own, so that no answer stops the release.
    test_at=$(newest_of test)
    if newer "$version" "$test_at"; then
        channel_files test "$out/body" "$out/dl"
    fi
fi
git -C "$repo" show "$commit:install/install.sh" >"$out/dl/install.sh"
if git -C "$repo" cat-file -e "$commit:install/install.ps1" 2>/dev/null; then
    git -C "$repo" show "$commit:install/install.ps1" >"$out/dl/install.ps1"
fi

# The version that is out must be able to take this one. Proven on Linux, in a container.
previous=$(newest_of "$channel")
[ -n "$previous" ] || previous=$(newest_of test)
if [ -n "$previous" ]; then
    say "Updating $previous to $version before anybody else does"
    KR_DOWNLOADS=$downloads BUILD_HOST=$BUILD_HOST BUILD_DIR=$BUILD_DIR \
        "$repo/release/test/update-from-published.sh" "$previous" "$version" "$out/dl" "$channel" ||
        die "$previous can't update to $version"
fi

if [ -n "$dry_run" ]; then
    say "Dry run: nothing is published. Everything is in $out"
    exit 0
fi

say "Publishing"
# Building took a while, and somebody else may have published meanwhile.
not_out_yet
for file in "$out/dl/$version"/*; do
    put "$version/$(basename "$file")" "$file"
done
put install.sh "$out/dl/install.sh"
[ ! -f "$out/dl/install.ps1" ] || put install.ps1 "$out/dl/install.ps1"
# The lists last, so they only ever name files that are there. The manifest goes first: whoever
# installs from the .txt asks for the manifest next.
for list in "$out"/dl/*.txt; do
    name=$(basename "$list" .txt)
    put "$name.manifest" "$out/dl/$name.manifest"
    put "$name.txt" "$list"
done

say "Checking what anybody gets"
curl -sS -f "$downloads/$channel.manifest" | cmp - "$out/dl/$channel.manifest" || die "the list differs"
curl -sS -f "$downloads/$version/kr-linux-x86_64.gz" | cmp - "$out/dl/$version/kr-linux-x86_64.gz" || die "a download differs"
say "$version is out on $channel: ${downloads%/dl}/install"
