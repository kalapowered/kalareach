#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
#
# Runs the one-line install on a Mac, timed up to the code for the phone, and checks what it
# installed: that Apple knows the program, that it passes its own test, that launchd brings its main
# process back, that new shells have `kr`, and that a broken or deleted `kr` still leaves a prompt.
# Then that `kr uninstall` leaves everything as it was. With an older published version it also sets
# that one up, and times how long it takes to update itself with nobody there.
#
#   release/test/install-mac.sh [<older version>]
#
# It installs and removes KalaReach for the person who runs it, and ends its processes. So it only
# starts on GitHub or in a virtual machine, and somebody has to be logged in at the screen there.
# $KR_INSTALL is the address of the install script, by default the published one.

set -euo pipefail

install=${KR_INSTALL:-https://reach.kala.to/install}
downloads=https://reach.kala.to/dl
label=to.kala.reach
kr=$HOME/.kalareach/bin/kr
if [ "${GITHUB_ACTIONS:-}" != true ] && [ "$(sysctl -n kern.hv_vmm_present 2>/dev/null)" != 1 ]; then
    echo "This installs and removes KalaReach, so it only runs on GitHub or in a virtual machine." >&2
    exit 1
fi
[ ! -e "$HOME/.kalareach" ] || { echo "KalaReach is on this Mac already." >&2; exit 1; }

work=$(mktemp -d)
cd "$HOME"
fail() {
    echo "FAILED: $*"
    tail -n 20 .kalareach/kr.log 2>/dev/null || :
    exit 1
}

# A start file of the person's own, to find unchanged afterwards.
printf '\nexport MINE=1\n# no newline at the end' >>.zshrc

# What setup could touch: the names in the home folder, the start files, and the folders of launchd
# and of the agents.
snapshot() {
    # Without what macOS and zsh write there by themselves.
    find . -maxdepth 1 ! -name '*_history' ! -name .zsh_sessions ! -name .CFUserTextEncoding | sort
    for file in .zshenv .zprofile .zshrc .zlogin .profile .bash_profile .bashrc .config/fish \
        .claude .codex .config/opencode Library/LaunchAgents; do
        [ ! -e "$file" ] || find "$file" -type f -exec stat -f '%Sp %N' {} \; -exec shasum -a 256 {} \; | sort
    done
}
known() { # program
    codesign --verify --strict --check-notarization -R=notarized "$1" || fail "Apple doesn't know $1"
}
same() { # one other what
    diff "$1" "$2" >"$work/diff" || { cat "$work/diff"; fail "$3"; }
}
# A shell makes files of its own on its first run in a terminal.
{ sleep 2; printf 'exit\r'; sleep 1; } | script -q /dev/null zsh -i >/dev/null 2>&1 || :
snapshot >"$work/before"

# As long as there is no stable version, the line installs the test version.
setup=(setup)
version=$(curl -fsSL "$downloads/stable.txt" 2>/dev/null | head -n 1) || :
if [ -z "$version" ]; then
    setup+=(--test)
    version=$(curl -fsSL "$downloads/test.txt" | head -n 1)
fi
echo "$(sw_vers -productVersion) on $(uname -m), and the published version is $version"

# What the person types there: Enter, when setup asks for an email address.
keyboard() {
    until grep -q 'Enter to skip' "$work/install.log" 2>/dev/null || [ -e "$work/closed" ]; do sleep 0.2; done
    printf '\r'
    until [ -e "$work/closed" ]; do sleep 0.2; done
}
# The line as a person types it, in a terminal. -t 0 writes at once what is on its screen.
started=$SECONDS
keyboard | script -q -t 0 "$work/install.log" sh -c "curl -fsSL $install | sh" >/dev/null 2>&1 &
terminal=$!
until grep -q 'Code: ' "$work/install.log" 2>/dev/null; do
    if [ $((SECONDS - started)) -gt 90 ] || ! kill -0 $terminal 2>/dev/null; then
        cat "$work/install.log"
        fail "no code on the screen after $((SECONDS - started)) s"
    fi
    sleep 0.2
done
echo "the code shows after $((SECONDS - started)) s"
# The person closes the window.
touch "$work/closed"
{ kill $terminal; wait $terminal; } 2>/dev/null || :

[ "$("$kr" --version)" = "kr $version" ] || fail "it installed $("$kr" --version)"
program=$(readlink -f "$kr")
file -b "$program" | grep -q "$(uname -m)" || fail "the program is a $(file -b "$program")"
known "$program"
echo "$version is installed, made for $(uname -m), signed and notarised"
said=$(KR_HOME=$work/selftest "$kr" selftest | tail -n 1)
[ "$said" = "ok $version" ] || fail "its own test says: $said"
echo "it passes its own test"

main() { cat .kalareach/run/update.pid 2>/dev/null || :; }
launchctl print "gui/$(id -u)/$label" | grep -q 'state = running' || fail "launchd doesn't run it"
old=$(main)
kill -9 "$old"
since=$SECONDS
until new=$(main) && [ -n "$new" ] && [ "$new" != "$old" ] && kill -0 "$new" 2>/dev/null; do
    [ $((SECONDS - since)) -lt 30 ] || fail "its main process was killed and didn't come back"
    sleep 0.2
done
"$kr" status >/dev/null || fail "kr status after that"
echo "launchd runs it, and brought its main process back $((SECONDS - since)) s after a kill"

found=$(zsh -i -c 'command -v kr' 2>/dev/null </dev/null) || :
[ "$found" = "$kr" ] || fail "a new shell has no kr, but: $found"
echo "a new shell has kr"

snapshot >"$work/after"
curl -fsSL "$install" | sh >/dev/null
snapshot >"$work/again"
same "$work/after" "$work/again" "a second install changed something"
echo "a second install changes nothing"

# With kr broken or deleted, a new terminal must still give a prompt.
prompt() {
    # Typed with a gap, so that only what the shell ran spells it out.
    { sleep 3; printf 'echo al""ive\r'; sleep 2; printf 'exit\r'; sleep 1; } |
        script -q "$work/prompt.log" zsh -i >/dev/null 2>&1 || :
    grep -q alive "$work/prompt.log" || { cat "$work/prompt.log"; fail "with kr $1, no prompt"; }
    echo "with kr $1, a new terminal still has a prompt"
}
cp "$program" "$work/kept"
# A running program can't be written into, so the broken one takes its place as a new file.
rm "$program"
printf 'broken' >"$program"
chmod 755 "$program"
prompt broken
rm "$program"
prompt deleted
cp "$work/kept" "$program"

"$kr" uninstall --yes
snapshot >"$work/removed"
same "$work/before" "$work/removed" "uninstall left a difference"
! launchctl print "gui/$(id -u)/$label" >/dev/null 2>&1 || fail "launchd still has it"
! pgrep -fl "$HOME/.kalareach/" || fail "that still runs"
echo "after uninstall everything is as before"

[ -n "${1:-}" ] || exit 0
case $(uname -m) in arm64) cpu=aarch64 ;; *) cpu=x86_64 ;; esac
curl -fsSL "$downloads/$1/kr-macos-$cpu.gz" | gzip -dc >"$work/older"
chmod 755 "$work/older"
known "$work/older"
[ "$("$work/older" --version)" = "kr $1" ] || fail "$1 says it is $("$work/older" --version)"
"$work/older" "${setup[@]}" </dev/null >/dev/null
since=$SECONDS
# What the main process says of itself, not only what `kr` is. Where it runs from doesn't tell: macOS
# starts it from one place for all versions.
until grep -q "INFO kr $version runs" .kalareach/kr.log 2>/dev/null; do
    [ $((SECONDS - since)) -lt 60 ] || fail "after a minute it is still $("$kr" --version)"
    sleep 0.2
done
"$kr" status >/dev/null || fail "kr status after the update"
echo "$1 updated itself to $version $((SECONDS - since)) s after its setup"
"$kr" uninstall --yes
snapshot >"$work/removed"
same "$work/before" "$work/removed" "uninstall after the update left a difference"
