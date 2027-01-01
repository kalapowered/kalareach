#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Runs the one-line install as a new user in clean containers, timed up to the code for the phone.
# Then checks that new shells have `kr`, that a second install changes nothing, that a deleted or
# broken `kr` still leaves a prompt, and that `kr uninstall` leaves the home folder byte for byte as
# it was.
#
#   release/test/install.sh [<case>...]        cases: ubuntu snap debian fedora arch alpine zsh fish arm64
#
# $KR_INSTALL is the address of the install script and $KR_DOWNLOADS of the downloads, by default
# the published ones. It runs on $BUILD_HOST over ssh, or here if that is empty, with podman or
# docker. arm64 needs qemu there.
#
# The code needs our server. With $KR_OFFLINE set it stops waiting when setup has said how to
# remove KalaReach again, so a build served from here can be tested without it: a folder with
# install.sh, test.txt and <version>/kr-linux-x86_64.gz, served over http.

set -euo pipefail

install=${KR_INSTALL:-https://reach.kala.to/install}
downloads=${KR_DOWNLOADS:-}
if [ -z "${BUILD_HOST+set}" ] && [ -r "${KR_RELEASE_CONFIG:-$HOME/.config/kalareach-release.env}" ]; then
    # shellcheck source=/dev/null
    . "${KR_RELEASE_CONFIG:-$HOME/.config/kalareach-release.env}"
fi
host=${BUILD_HOST:-}
[ $# -gt 0 ] || set -- ubuntu snap debian fedora arch alpine zsh fish arm64

# What each case starts from: image, what a person there has, their shell.
case_of() {
    platform=linux/amd64 pipe_to=sh
    case $1 in debian) pipe_to=bash ;; zsh) pipe_to=zsh ;; esac
    case $1 in
        ubuntu | snap) image=docker.io/library/ubuntu:26.04 need='apt-get update -qq && apt-get install -qq -y curl ca-certificates >/dev/null' login=/bin/bash ;;
        debian) image=docker.io/library/debian:trixie need='apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -qq -y wget ca-certificates sudo >/dev/null' login=/bin/bash ;;
        fedora) image=registry.fedoraproject.org/fedora:43 need='dnf install -q -y util-linux-script >/dev/null' login=/bin/bash ;;
        arch) image=docker.io/library/archlinux:latest need='command -v curl >/dev/null' login=/bin/bash ;;
        alpine) image=docker.io/library/alpine:3.22 need='apk add -q doas' login=/bin/ash ;;
        zsh) image=docker.io/library/debian:trixie need='apt-get update -qq && apt-get install -qq -y curl ca-certificates zsh >/dev/null' login=/usr/bin/zsh ;;
        fish) image=docker.io/library/ubuntu:26.04 need='apt-get update -qq && apt-get install -qq -y curl ca-certificates fish >/dev/null' login=/usr/bin/fish ;;
        arm64) image=docker.io/library/alpine:3.22 need='true' login=/bin/ash platform=linux/arm64 ;;
        *) echo "unknown case: $1" >&2; exit 2 ;;
    esac
}

# Runs inside the container as the new user.
read -r -d '' inside <<'SH' || true
set -eu
cd "$HOME"
# A start file of the person's own, to find unchanged afterwards.
case $SHELL in
    */zsh) printf 'export MINE=1\n# no newline at the end' >.zshrc ;;
    */bash) printf 'export MINE=1\nalias ll="ls -l"\n' >>.bashrc ;;
    */fish) mkdir -p .config/fish && echo 'set -g mine 1' >.config/fish/config.fish ;;
esac
snapshot() {
    find . -print | grep -v -e '_history$' -e '^\./\.local/share/fish' -e '^\./\.cache' \
        -e '/fish_variables$' -e '/\.wget-hsts$' | sort |
        while IFS= read -r file; do
            if [ -L "$file" ]; then echo "$file -> $(readlink "$file")"
            elif [ -f "$file" ]; then echo "$(stat -c %a "$file") $(sha256sum "$file")"
            else echo "$(stat -c %a "$file") $file/"; fi
        done
}
# Not every system here has cmp and diff.
same() { # one other what
    [ "$(cat "$1")" = "$(cat "$2")" ] && return 0
    echo "$3:"
    grep -vxF -f "$2" "$1" | sed 's/^/  before: /' || :
    grep -vxF -f "$1" "$2" | sed 's/^/  after:  /' || :
    exit 1
}
# A shell makes folders of its own on its first run in a terminal. That is not ours to put back.
(sleep 2; printf 'exit\r') | timeout 20 script -qec "$SHELL -i" /dev/null >/dev/null 2>&1 || :
snapshot >/tmp/before
# No container runs the curl from Ubuntu's snap store. A snap may not write into what is hidden in the
# home, and neither may this one.
if [ "$CASE" = snap ]; then
    mkdir /tmp/snap
    cat >/tmp/snap/curl <<'CURL'
#!/bin/sh
case "$*" in *"-o $HOME/."*) echo "curl: (23) client returned ERROR on write" >&2; exit 23 ;; esac
exec /usr/bin/curl "$@"
CURL
    chmod 755 /tmp/snap/curl
    PATH=/tmp/snap:$PATH
fi
if command -v curl >/dev/null; then get='curl -fsSL'; else get='wget -qO-'; fi
$get "$KR_INSTALL" >/tmp/install.sh
# With sudo or doas it would be root's, and this person's windows would be missing. A shell of root's
# own is another matter: there it goes on, here until it finds no download.
for by in sudo doas; do
    command -v $by >/dev/null || continue
    for way in "cat /tmp/install.sh | timeout 20 $by $PIPE_TO" "timeout 20 $by sh -c \"\$(cat /tmp/install.sh)\"" \
        "timeout 20 $by sh /tmp/install.sh"; do
        said=$(eval "$way" 2>&1 | tail -1)
        [ "$said" = "KalaReach was not installed. Run this without $by." ] || { echo "$way: $said"; exit 1; }
    done
    said=$(echo 'KR_DOWNLOADS=http://127.0.0.1:1 sh /tmp/install.sh' | timeout 20 $by -s 2>&1) || :
    case $said in
        *"KalaReach for root, not for $(id -un)."*"Couldn't reach"*) echo "$by alone doesn't install, a shell of root's does" ;;
        *) echo "in a shell of root's: $said"; exit 1 ;;
    esac
done
started=$(date +%s)
# The line as a person types it, in a real terminal.
mkfifo /tmp/typed
script -qefc "$get $KR_INSTALL | $PIPE_TO" /tmp/install.log </tmp/typed >/dev/null 2>&1 &
terminal=$!
exec 3>/tmp/typed
skipped=''
shown='Code: '
[ -z "$KR_OFFLINE" ] || shown='It runs now'
while ! grep -q "$shown" /tmp/install.log 2>/dev/null; do
    # Setup asks for an email address first, and Enter skips that.
    if [ -z "$skipped" ] && grep -q 'Enter to skip' /tmp/install.log 2>/dev/null; then
        printf '\r' >&3
        skipped=1
    fi
    [ $(($(date +%s) - started)) -lt 60 ] && kill -0 $terminal 2>/dev/null ||
        { echo "no \"$shown\" on the screen:"; cat /tmp/install.log; exit 1; }
    sleep 0.2
done
echo "\"$shown\" shows after $(($(date +%s) - started))s"
sed -n 's/\r$//; /^Downloading/,/^It runs now/p' /tmp/install.log | sed 's/^/  | /'
# "It runs now" isn't the last that setup does.
[ -z "$KR_OFFLINE" ] || sleep 1
# The person closes the window.
kill $terminal
exec 3>&-
sleep 1
[ -z "$(find . -maxdepth 1 -name '*kalareach-install*')" ] || { echo "the download stayed behind"; exit 1; }
# Before the first new window, which would have it look too. One that was built from source never looks.
waited=0
until grep -q '"tried": *[1-9]' .kalareach/update.json; do
    case $(.kalareach/bin/kr --version) in *'updates are off'*) break ;; esac
    [ $waited -lt 10 ] || { echo "the first look for newer plugins didn't come"; exit 1; }
    waited=$((waited + 1))
    sleep 1
done

interactive() { "$SHELL" -i -c "$1" 2>/dev/null </dev/null; }
case $SHELL in
    */zsh | */bash | */fish)
        found=$(interactive 'command -v kr')
        [ "$found" = "$HOME/.kalareach/bin/kr" ] || { echo "a new shell has no kr, but: $found"; exit 1; }
        echo "a new shell has kr $("$found" --version | cut -d' ' -f2)"
        ;;
    *)
        # sh and ash read their start file at login, and only get `kr` on their path.
        found=$("$SHELL" -l -c 'command -v kr' </dev/null)
        [ "$found" = "$HOME/.kalareach/bin/kr" ] || { echo "a new login has no kr, but: $found"; exit 1; }
        echo "a new login has kr"
        ;;
esac

snapshot >/tmp/after
sh /tmp/install.sh >/dev/null
snapshot >/tmp/again
grep -v '\.kalareach' /tmp/after >/tmp/a; grep -v '\.kalareach' /tmp/again >/tmp/b
same /tmp/a /tmp/b "a second install changed something"
echo "a second install changes nothing"

# Whoever read its output may be gone, such as an ssh connection that broke off.
{ code=0; "$HOME/.kalareach/bin/kr" setup || code=$?; echo "$code" >/tmp/code; } 2>&1 | true
[ "$(cat /tmp/code)" = 0 ] || { echo "setup ends with $(cat /tmp/code) when nobody reads it"; exit 1; }
echo "setup finishes also when nobody reads it"

# With kr deleted or broken, a new terminal must still give a prompt.
target=$(readlink -f .kalareach/bin/kr)
cp "$target" /tmp/kept
prompt() {
    # Typed with a gap, so that only what the shell ran spells it out.
    out=$( (sleep 2; printf 'echo al""ive\r'; sleep 2; printf 'exit\r') |
        timeout 20 script -qec "$SHELL -i" /dev/null 2>&1 || true)
    case $out in *alive*) echo "with kr $1, a new terminal still has a prompt" ;;
        *) echo "with kr $1, no prompt: $out"; cp /tmp/kept "$target"; exit 1 ;;
    esac
}
# A running program can't be written into, so the broken one takes its place as a new file.
rm "$target"
printf 'broken' >"$target"
chmod 755 "$target"
prompt broken
rm "$target"
prompt deleted
cp /tmp/kept "$target"
chmod 755 "$target"

"$HOME/.kalareach/bin/kr" uninstall --yes
snapshot >/tmp/removed
same /tmp/before /tmp/removed "uninstall left a difference"
echo "after uninstall the home folder is as before"
SH

run() {
    local name=$1 image need login platform pipe_to
    case_of "$name"
    local tag=kr-install-$name
    local build="FROM $image
RUN $need
RUN if command -v useradd >/dev/null; then useradd -m -s $login tester; else adduser -D -s $login tester && apk add -q util-linux-misc; fi
RUN mkdir -p /etc/sudoers.d && echo 'tester ALL=(ALL) NOPASSWD: ALL' >/etc/sudoers.d/tester && echo 'permit nopass tester' >/etc/doas.conf
USER tester
ENV HOME=/home/tester SHELL=$login
WORKDIR /home/tester"
    # Looked up where the containers run.
    # shellcheck disable=SC2016
    local engine='engine=$(command -v podman || command -v docker)'
    local options="--platform $platform"
    printf '%s\n' "$build" | on_host "$engine; \$engine build -q $options -t $tag - >/dev/null"
    # shellcheck disable=SC2016
    printf '%s' "$inside" | on_host "$engine; \$engine run --rm -i $options --network host -e TERM=xterm -e KR_INSTALL='$install' -e CASE=$name -e PIPE_TO=$pipe_to -e KR_OFFLINE='${KR_OFFLINE:-}' ${downloads:+-e KR_DOWNLOADS='$downloads'} $tag sh"
}

# shellcheck disable=SC2029
on_host() { if [ -n "$host" ]; then ssh "$host" "$1"; else bash -c "$1"; fi; }

failed=''
for name in "$@"; do
    echo "== $name"
    run "$name" || failed="$failed $name"
done
[ -z "$failed" ] || { echo "FAILED:$failed"; exit 1; }
echo "all passed"
