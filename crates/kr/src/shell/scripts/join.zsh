# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Asks kr for a session and moves this terminal into it, unless it is somewhere that shouldn't:
# inside tmux or screen, an editor or IDE, a terminal that can't draw, or with KR_OFF set.

# A shell that was given back carries the mark that it was asked. Terminals that are started from
# it must not.
[[ -n ${__kr_asked-} ]] && typeset -g +x __kr_asked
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
    exec {fd}< <(KR_BEFORE=${OLDPWD-} "$kr" new --shell "$zsh" $login 2>/dev/null)
    # Some two seconds for the answer. Just after the computer has started everything is slow, and
    # then it gets up to ten, with a word about it.
    local rest=2 waiting=
    if zmodload zsh/zselect 2>/dev/null && ! zselect -t 100 -r $fd 2>/dev/null; then
      rest=1
      local up=
      if [[ -r /proc/uptime ]]; then
        read -r up _ </proc/uptime
        up=${up%.*}
      else
        # A Mac: the Dock starts when somebody logs in, which after a restart can be long after
        # the computer did. An age of "02:41" is less than three minutes.
        local age=$(/bin/ps -o etime= -p "$(/usr/bin/pgrep -x -U $UID Dock)" 2>/dev/null)
        [[ ${age// } == 0[0-2]:[0-5][0-9] ]] && up=0
      fi
      if [[ $up == <-> ]] && (( up < 180 )); then
        rest=9 waiting=1
        print -rn -- 'Starting KalaReach ...'
      fi
    fi
    # `read -t` only times the first byte, so a line that stops half way would hold the prompt.
    if zmodload zsh/system 2>/dev/null; then
      sysread -i $fd -t $rest session
      [[ $session == *$'\n' ]] && session=${session%$'\n'} || session=
    else
      # One character at a time, so that each has its limit.
      local char=
      while read -t $rest -u $fd -k 1 char 2>/dev/null && [[ $char != $'\n' ]]; do
        session+=$char
      done
      [[ $char == $'\n' ]] || session=
    fi
    exec {fd}<&-
    [[ -n $waiting ]] && print -n -- '\r\e[K'
    trap - INT
    [[ $session == - ]] && return
    # On a Mac kr writes the running program's name over the shell's, and the spaces make room.
    local room=
    [[ $OSTYPE == darwin* ]] && room=${(l:48:: :):-}
    # "@" and a name: kr opened this terminal for a phone. It shows that session and goes with it.
    if [[ $session == @* ]]; then
      builtin cd -q -- ~
      unset OLDPWD
      KR_WINDOW=${session#@} KR_LOGIN=${login:+1} exec -a "${login:+-}zsh$room" "$kr"
    fi
    if [[ ${#session} != 6 || $session == *[^23456789abcdefghjkmnpqrstuvwxyz]* ]]; then
      # Not a name: kr said why, or said nothing at all.
      print -r -- ${session:-'KalaReach did not start. This is a normal terminal.'}
      return
    fi
    # The terminal is kr's from here: closing it asks no questions, and a session that can't be
    # shown gives it back with a new shell. A terminal names a window after its program and the
    # program's arguments, so kr gets the shell's name and none: the rest is in the environment.
    KR_WINDOW=$session KR_BACK=$zsh KR_LOGIN=${login:+1} \
      exec -a "${login:+-}zsh$room" "$kr"
  }
fi
