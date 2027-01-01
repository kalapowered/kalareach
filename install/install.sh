#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Installs KalaReach for the person who runs it:  curl -fsSL https://reach.kala.to/install | sh
#
# It downloads one program for this computer, checks it and runs `kr setup`. Nothing needs root, and
# nothing stays behind if it fails. KR_CHANNEL=test asks for test versions.
#
# `kr uninstall` removes KalaReach again.

set -eu

# Everything is in one function, so a script that arrived only in part runs nothing.
install_kalareach() {
    [ -n "${HOME:-}" ] || stop "Set HOME to your home folder and run this again."
    # As after sudo on a Mac: what root writes into another's home, that person can't use. (Every
    # shell that runs this has -O, though POSIX leaves it out.)
    if [ "$(id -u)" = 0 ]; then
        for folder in "$HOME" "${KR_HOME:-$HOME/.kalareach}"; do
            # shellcheck disable=SC3067
            [ ! -e "$folder" ] || [ -O "$folder" ] ||
                stop "$folder belongs to somebody else. Run this without sudo."
        done
        # KalaReach shows the windows of whoever runs this. With `curl ... | sudo sh` that would be
        # root, and the person would miss their own. A shell of root's, as `sudo -i` opens, is right.
        by=sudo person=${SUDO_USER:-}
        [ -n "$person" ] || by=doas person=${DOAS_USER:-root}
        if [ "$person" != root ]; then
            # Either one waits for what it runs, or becomes it: then our parent isn't root's.
            case $(cat "/proc/$PPID/comm" 2>/dev/null || :) in
                sudo* | doas) stop "Run this without $by." ;;
            esac
            # shellcheck disable=SC3067
            [ ! -e "/proc/$PPID" ] || [ -O "/proc/$PPID" ] || stop "Run this without $by."
            echo "Installing KalaReach for root, not for $person."
        fi
    fi

    # Installed already: from here on only what the release keys signed gets in, so kr looks for
    # itself. A kr that doesn't run, or one built from source, is replaced below.
    installed=${KR_HOME:-$HOME/.kalareach}/bin/kr
    case $("$installed" --version 2>/dev/null || :) in
        'kr '*source*) ;;
        'kr '*)
            case ${KR_CHANNEL:-} in
                test) "$installed" update --test || : ;;
                stable) "$installed" update --stable || : ;;
                *) "$installed" update || : ;;
            esac
            KR_FROM=$PPID "$installed" setup </dev/null
            return
            ;;
    esac
    downloads=${KR_DOWNLOADS:-https://reach.kala.to/dl}

    case $(uname -s) in
        Linux) os=linux ;;
        Darwin) os=macos ;;
        *) stop "It doesn't run on $(uname -s) yet." ;;
    esac
    case $(uname -m) in
        x86_64 | amd64) cpu=x86_64 ;;
        aarch64 | arm64) cpu=aarch64 ;;
        *) stop "It doesn't run on $(uname -m) processors yet." ;;
    esac
    # A terminal under Rosetta says x86_64 on an Apple processor.
    if [ "$os" = macos ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || :)" = 1 ]; then
        cpu=aarch64
    fi
    name=kr-$os-$cpu.gz

    # A download has worked when the file has something in it: some versions of curl exit as if all
    # was well when there is nothing at the address and they were told to retry.
    if command -v curl >/dev/null 2>&1; then
        fetch() { curl -fsSL --retry 2 -o "$2" "$1" && [ -s "$2" ]; }
    elif command -v wget >/dev/null 2>&1; then
        fetch() { wget -q -O "$2" "$1" && [ -s "$2" ]; }
    else
        stop "Install curl or wget and run this again."
    fi
    if command -v sha256sum >/dev/null 2>&1; then
        hash_of() { sha256sum "$1"; }
    elif command -v shasum >/dev/null 2>&1; then
        hash_of() { shasum -a 256 "$1"; }
    elif command -v openssl >/dev/null 2>&1; then
        hash_of() { openssl dgst -sha256 -r "$1"; }
    else
        stop "Install sha256sum or openssl and run this again."
    fi
    command -v gzip >/dev/null 2>&1 || stop "Install gzip and run this again."

    # Beside where it ends up: /tmp may not let programs run. The name has no dot, because curl from
    # Ubuntu's snap store can't write into a hidden folder of the home.
    work=$(mktemp -d "$HOME/kalareach-install.XXXXXX" 2>/dev/null) || failed "Couldn't write to $HOME."
    trap 'rm -rf "$work"' EXIT
    trap 'exit 130' HUP INT TERM

    # Where there is no stable list yet, take the test one. Remove this once there is a stable
    # release: from then on a list that can't be fetched is a failure.
    channel=${KR_CHANNEL:-stable}
    if ! fetch "$downloads/$channel.txt" "$work/list" 2>/dev/null; then
        channel='test'
        fetch "$downloads/test.txt" "$work/list" ||
            failed "Couldn't reach $downloads. Check the internet connection and run this again."
    fi
    # Each line of the list: file name, checksum, place. Read them apart: zsh doesn't split words.
    line=$(grep "^$name " "$work/list") || stop "There is no version for this computer yet."
    read -r _ checksum place <<EOF
$line
EOF

    echo "Downloading KalaReach..."
    fetch "$downloads/$place" "$work/kr.gz" || failed "The download broke off. Run this again."
    sum=$(hash_of "$work/kr.gz")
    [ "${sum%% *}" = "$checksum" ] || stop "The download arrived damaged. Run this again."
    gzip -dc "$work/kr.gz" >"$work/kr" || failed "Couldn't unpack it. Run this again."
    chmod 755 "$work/kr"

    if [ "$channel" = test ]; then
        set -- --test
        # Test versions that nobody asked for last only until there is a stable one. Said this
        # way, a version that doesn't know it takes no notice.
        [ "${KR_CHANNEL:-}" = test ] || export KR_TEST_FOR_NOW=1
    else
        set --
    fi
    # Our parent is the shell that the person is in: setup says what to type in it.
    KR_FROM=$PPID "$work/kr" setup "$@" </dev/null
}

# A full disk fails a download the way a broken network does, so say which it was.
failed() {
    # The column before the percentage: a file system's name may have spaces in it.
    free=$(df -Pk "$HOME" 2>/dev/null |
        awk 'NR == 2 { for (i = 2; i <= NF; i++) if ($i ~ /%$/) { print $(i - 1); exit } }') || free=
    case $free in
        '' | *[!0-9]*) ;;
        *) [ "$free" -ge 50000 ] || stop "There isn't enough room in $HOME. Free 50 MB and run this again." ;;
    esac
    stop "$1"
}

stop() {
    echo "KalaReach was not installed. $1" >&2
    exit 1
}

install_kalareach
