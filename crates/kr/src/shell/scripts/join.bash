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
    local kr=@ROOT@/bin/kr session= login= int shell=$BASH
    # Git Bash: kr is a program of Windows, which goes by the file's whole name.
    [[ $OSTYPE == msys ]] && shell=${BASH%.exe}.exe
    shopt -q login_shell && login=--login
    int=$(trap -p INT)
    # The shell keeps the time: a program that hangs can't.
    trap '' INT
    {
      # Some two seconds for the answer. Just after the computer has started everything is slow,
      # and then it gets up to ten, with a word about it. A line that stops half way counts as no
      # answer.
      if ! read -t 1 -r session; then
        local head=$session up= other= age= rest=1 waiting=
        if [[ -r /proc/uptime ]]; then
          read -r up other </proc/uptime
          up=${up%.*}
        else
          # A Mac: the Dock starts when somebody logs in, which after a restart can be long after
          # the computer did. An age of "02:41" is less than three minutes.
          age=$(/bin/ps -o etime= -p "$(/usr/bin/pgrep -x -U "$UID" Dock)" 2>/dev/null)
          [[ ${age// /} == 0[0-2]:[0-5][0-9] ]] && up=0
        fi
        if [[ -n $up && $up != *[!0-9]* ]] && ((up < 180)); then
          rest=9 waiting=1
          printf 'Starting KalaReach ...'
        fi
        read -t $rest -r session && session=$head$session || session=
        [[ -n $waiting ]] && printf '\r\033[K'
      fi
    } < <(KR_BEFORE=${OLDPWD-} "$kr" new --shell "$shell" $login 2>/dev/null)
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
    if [[ $OSTYPE == msys ]]; then
      # Windows has no way to put kr in the shell's place: it runs as a child, and gives the
      # window back with 199.
      "$kr" window "$session" --back "$shell"
      local code=$?
      [[ $code == 199 ]] && return
      exit $code
    fi
    # The terminal is kr's from here: closing it asks no questions, and a session that can't be
    # shown gives it back with a new shell. A terminal names a window after its program and the
    # program's arguments, so kr gets the shell's name and none: the rest is in the environment.
    KR_WINDOW=$session KR_BACK=$BASH KR_LOGIN=$login exec -a "${login:+-}bash$room" "$kr"
  }
  __kr_join
  unset -f __kr_join
fi
