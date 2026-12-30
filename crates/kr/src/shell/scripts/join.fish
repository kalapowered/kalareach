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

# Up for less than three minutes, or on a Mac: logged in for less than that.
function __kr_just_started
    set -l up
    if test -r /proc/uptime
        read -l line </proc/uptime
        set up (string replace -r '[. ].*' '' -- $line)
    else
        # A Mac: the Dock starts when somebody logs in, which after a restart can be long after
        # the computer did. An age of "02:41" is less than three minutes.
        set -l dock (command /usr/bin/pgrep -x -U (command id -u) Dock)
        set -l age (command /bin/ps -o etime= -p "$dock" 2>/dev/null)
        string match -qr '^ *0[0-2]:[0-5][0-9]$' -- "$age"; and return 0
        return 1
    end
    test -n "$up"; and test $up -lt 180
end

function __kr_join
    set -l kr @ROOT@/bin/kr
    set -l login
    status is-login; and set login --login
    set -l answer (command mktemp 2>/dev/null)
    or return
    # The shell keeps the time: a program that hangs can't. fish has no read with a time limit.
    # Through `head`, so that giving up closes the pipe: kr then sees that nobody waits, and ends the
    # session that it started. Killed, it would leave one behind that no window opens.
    $kr new --shell (status fish-path) $login 2>/dev/null | command head -n 1 >$answer &
    set -l pid $last_pid
    set -l session
    # Some two seconds for the answer, with what starting `wc` and `sleep` takes. Just after the
    # computer has started everything is slow, and then it gets up to ten, with a word about it.
    set -l tries 70
    set -l deadline
    while true
        test (command wc -l <$answer) -gt 0; and break
        jobs -q $pid; or break
        if set -q deadline[1]
            test (command date +%s) -lt $deadline; or break
        else
            test $tries -gt 0; or break
            set tries (math $tries - 1)
            if test $tries -eq 35; and __kr_just_started
                printf 'Starting KalaReach ...'
                set deadline (math (command date +%s) + 9)
            end
        end
        command sleep 0.02
    end
    set -q deadline[1]; and printf '\r\e[K'
    # A line that stops half way counts as no answer.
    test (command wc -l <$answer) -gt 0; and read session <$answer
    if jobs -q $pid
        command kill $pid 2>/dev/null
        # Or fish says so when `kr` ends, in the middle of what the person does by then.
        disown $pid 2>/dev/null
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
functions -e __kr_join __kr_elsewhere __kr_just_started
