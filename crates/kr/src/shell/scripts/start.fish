# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Written by kr, which replaces this file: changes here are lost.
# Sourced from conf.d/kalareach.fish. It does nothing when kr is gone.

if test -x @ROOT@/bin/kr
    contains -- @ROOT@/bin $PATH
    or set -gx PATH @ROOT@/bin $PATH
    if status is-interactive; and isatty stdin; and isatty stdout
        if set -q KR_SESSION[1]; and test "$KR_TTY" = (command tty)
            source @ROOT@/shell/marks.fish
        else
            source @ROOT@/shell/join.fish
        end
    end
end
