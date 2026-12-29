# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Asks kr for a session and moves this terminal into it, unless it is somewhere that shouldn't:
# inside tmux or screen, an editor or IDE, a terminal that can't draw, or with KR_OFF set.

function __kr_elsewhere
    set -q KR_OFF; and return 0
    for name in TMUX STY ZELLIJ INSIDE_EMACS VIM_TERMINAL NVIM ZED_TERM __kr_asked
        set -q $name; and test -n "$$name"; and return 0
    end
    test -z "$TERM" -o "$TERM" = dumb; and return 0
    contains -- "$TERM_PROGRAM" vscode zed; and return 0
    string match -q 'JetBrains*' -- "$TERMINAL_EMULATOR"; and return 0
    test "$__CFBundleIdentifier" = com.apple.dt.Xcode; and return 0
    string match -q 'com.jetbrains.*' -- "$__CFBundleIdentifier"
end

function __kr_join
    set -l kr @ROOT@/bin/kr
    set -l login
    status is-login; and set login --login
    set -l answer (command mktemp 2>/dev/null)
    or return
    # The shell keeps the time: a program that hangs can't. fish has no read with a time limit.
    $kr new --shell (status fish-path) $login >$answer 2>/dev/null &
    set -l pid $last_pid
    set -l session
    # Some two seconds, with what starting `wc` and `sleep` takes.
    set -l tries 70
    while test $tries -gt 0
        test (command wc -l <$answer) -gt 0; and break
        jobs -q $pid; or break
        command sleep 0.02
        set tries (math $tries - 1)
    end
    # A line that stops half way counts as no answer.
    test (command wc -l <$answer) -gt 0; and read session <$answer
    if jobs -q $pid
        command kill $pid 2>/dev/null
    end
    command rm -f $answer
    test "$session" = -; and return
    # "@" and a name: kr opened this terminal for a phone. It shows that session and goes with it.
    if string match -q '@*' -- "$session"
        set -gx KR_WINDOW (string sub -s 2 -- $session)
        set -gx KR_LOGIN $login
        builtin cd -- $HOME
        exec $kr
    end
    if not string match -qr '^[23456789abcdefghjkmnpqrstuvwxyz]{6}$' -- "$session"
        # Not a name: kr said why, or said nothing at all.
        test -n "$session"; and echo $session
        or echo 'KalaReach did not start. This is a normal terminal.'
        return
    end
    # The terminal is kr's from here: closing it asks no questions, and a session that can't be
    # shown gives it back with a new shell. kr gets no arguments, which a terminal would put in
    # the window's name: they are in the environment.
    set -gx KR_WINDOW $session
    set -gx KR_BACK (status fish-path)
    set -gx KR_LOGIN $login
    exec $kr
    set -e KR_WINDOW KR_BACK KR_LOGIN
end

# A shell that was given back carries the mark that it was asked. Terminals that are started from
# it must not.
set -q __kr_asked; and set -gu __kr_asked 1
if not __kr_elsewhere
    set -g __kr_asked 1
    __kr_join
end
functions -e __kr_join __kr_elsewhere
