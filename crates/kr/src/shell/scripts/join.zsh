# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Asks kr for a session and moves this terminal into it, unless it is somewhere that shouldn't:
# inside tmux or screen, an editor or IDE, a terminal that can't draw, or with KR_OFF set.

if [[ -z ${KR_OFF+x}${TMUX-}${STY-}${ZELLIJ-}${INSIDE_EMACS-}${VIM_TERMINAL-}${NVIM-}${ZED_TERM-}${__kr_asked-}
    && ${TERM-} != (dumb|) && ${TERM_PROGRAM-} != (vscode|zed)
    && ${TERMINAL_EMULATOR-} != JetBrains*
    && ${__CFBundleIdentifier-} != (com.apple.dt.Xcode|com.jetbrains.*) ]]; then
  __kr_asked=1
  () {
    local kr=@ROOT@/bin/kr session= fd
    local -a login
    [[ -o login ]] && login=(--login)
    # This zsh. A Mac's zsh doesn't say where it is, and the login shell may be another one.
    local zsh=${ZSH_EXEPATH:-${SHELL-}}
    [[ ${zsh:t} == zsh* ]] || zsh=${commands[zsh]:-$zsh}
    # The shell keeps the time: a program that hangs can't.
    setopt localoptions localtraps
    trap '' INT
    exec {fd}< <("$kr" new --shell "$zsh" $login 2>/dev/null)
    # `read -t` only times the first byte, so a line that stops half way would hold the prompt.
    if zmodload zsh/system 2>/dev/null; then
      sysread -i $fd -t 2 session
      [[ $session == *$'\n' ]] && session=${session%$'\n'} || session=
    else
      read -t 2 -u $fd -r session
    fi
    exec {fd}<&-
    trap - INT
    [[ $session == - ]] && return
    if [[ -z $session || $session == *[^a-z0-9]* ]]; then
      # Not a name: kr said why, or said nothing at all.
      print -r -- ${session:-'KalaReach did not start. This is a normal terminal.'}
      return
    fi
    # The terminal is kr's from here: closing it asks no questions, and a session that can't be
    # shown gives it back with a new shell. A terminal names a window after its program and the
    # program's arguments, so kr gets the shell's name and none: the rest is in the environment.
    # On a Mac kr writes the running program's name over the shell's, and the spaces make room.
    local room=
    [[ $OSTYPE == darwin* ]] && room=${(l:48:: :):-}
    KR_WINDOW=$session KR_BACK=$zsh KR_LOGIN=${login:+1} \
      exec -a "${login:+-}zsh$room" "$kr"
  }
fi
