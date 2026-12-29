# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Asks kr for a session and moves this terminal into it, unless it is somewhere that shouldn't:
# inside tmux or screen, an editor or IDE, a terminal that can't draw, or with KR_OFF set.

# A shell that was given back carries the mark that it was asked. Terminals that are started from
# it must not.
[[ -n ${__kr_asked-} ]] && export -n __kr_asked
if [[ -z ${KR_OFF+x}${TMUX-}${STY-}${ZELLIJ-}${INSIDE_EMACS-}${VIM_TERMINAL-}${NVIM-}${ZED_TERM-}${__kr_asked-} &&
  -n ${TERM-} && ${TERM-} != dumb && ${TERM_PROGRAM-} != vscode && ${TERM_PROGRAM-} != zed &&
  ${TERMINAL_EMULATOR-} != JetBrains* && ${__CFBundleIdentifier-} != com.apple.dt.Xcode &&
  ${__CFBundleIdentifier-} != com.jetbrains.* ]]; then
  __kr_asked=1
  __kr_join() {
    local kr=@ROOT@/bin/kr session= login= int
    shopt -q login_shell && login=--login
    int=$(trap -p INT)
    # The shell keeps the time: a program that hangs can't.
    trap '' INT
    # A line that stops half way counts as no answer.
    read -t 2 -r session < <(KR_BEFORE=${OLDPWD-} "$kr" new --shell "$BASH" $login 2>/dev/null) ||
      session=
    eval "${int:-trap - INT}"
    [[ $session == - ]] && return
    # On a Mac kr writes the running program's name over the shell's, and the spaces make room.
    local room=
    [[ $OSTYPE == darwin* ]] && printf -v room '%48s' ''
    # "@" and a name: kr opened this terminal for a phone. It shows that session and goes with it.
    if [[ $session == @* ]]; then
      builtin cd -- ~ && unset OLDPWD
      KR_WINDOW=${session#@} KR_LOGIN=$login exec -a "${login:+-}bash$room" "$kr"
    fi
    if [[ ${#session} != 6 || $session == *[!23456789abcdefghjkmnpqrstuvwxyz]* ]]; then
      # Not a name: kr said why, or said nothing at all.
      printf '%s\n' "${session:-KalaReach did not start. This is a normal terminal.}"
      return
    fi
    # The terminal is kr's from here: closing it asks no questions, and a session that can't be
    # shown gives it back with a new shell. A terminal names a window after its program and the
    # program's arguments, so kr gets the shell's name and none: the rest is in the environment.
    KR_WINDOW=$session KR_BACK=$BASH KR_LOGIN=$login exec -a "${login:+-}bash$room" "$kr"
  }
  __kr_join
  unset -f __kr_join
fi
