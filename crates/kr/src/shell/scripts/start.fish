# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Written by kr, which replaces this file: changes here are lost.
# Sourced from conf.d/kalareach.fish. It does nothing when kr is gone.

# Not for a root shell that kept this person's home (sudo -E, and sudo on a Mac), which reads these
# too.
if test -x @ROOT@/bin/kr; and test -O @ROOT@
    contains -- @ROOT@/bin $PATH
    or set -gx PATH @ROOT@/bin $PATH
    # A shell that was given a command runs that, in the terminal it was opened in. fish says so
    # nowhere but in its own arguments.
    set -l args (command ps -o args= -p $fish_pid 2>/dev/null)
    if status is-interactive; and isatty stdin; and isatty stdout
        and not string match -qr -- '\s(-[a-zA-Z]*c|--command)' $args
        if set -q KR_SESSION[1]; and test "$KR_TTY" = (command tty)
            source @ROOT@/shell/marks.fish
        else if not string match -qr -- '\s(-[a-zA-Z]*C|--init-command)' $args
            # What it was told to run first would be lost in a new session.
            source @ROOT@/shell/join.fish
        end
    end
end
