# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Written by kr, which replaces this file: changes here are lost.
# Sourced at the top of .bashrc (and of the login file). It does nothing when kr is gone.

# Not for a root shell that kept this person's home (sudo -E, and sudo on a Mac), which reads these
# too. (Git Bash says nothing useful about who owns a folder.)
if [ -x @ROOT@/bin/kr ] && [[ -O @ROOT@ || $OSTYPE == msys ]]; then
  case ":$PATH:" in
    *:@ROOT@/bin:*) ;;
    *) PATH=@ROOT@/bin:$PATH ;;
  esac
  # A shell that was given a command or a script runs that, in the terminal it was opened in.
  # bash 3.2 reads its start files before it takes up a script, so there only its arguments tell.
  __kr_script() {
    ((BASH_VERSINFO[0] < 4)) && [[ $- != *s* ]] || return 1
    local line words word skip=
    line=$(/bin/ps -ww -o args= -p $$ 2>/dev/null)
    read -r -a words <<<"${line#"$0"}"
    ((${#words[@]})) || return 1
    for word in "${words[@]}"; do
      if [[ -n $skip ]]; then
        skip=
        continue
      fi
      case $word in
        --rcfile | --init-file | [-+]*[oO]) skip=1 ;;
        [-+]*) ;;
        *) return 0 ;;
      esac
    done
    return 1
  }
  if [[ $- == *i* && -t 0 && -t 1 && -z ${BASH_EXECUTION_STRING-} && (! -f $0 || $0 -ef $BASH) ]] &&
    ! __kr_script; then
    if [[ $OSTYPE == msys ]]; then
      # Git Bash. kr says whether this console is a session already: a variable alone doesn't,
      # because a window that was opened from a session inherits it.
      if [[ -n ${KR_SESSION-} ]] && timeout 2 @ROOT@/bin/kr new --inside 2>/dev/null; then
        # kr's own codex comes first, so that it is connected however it is started.
        PATH=@ROOT@/shims:$PATH
      else
        . @ROOT@/shell/join.bash
      fi
    elif [[ -n ${KR_SESSION-} && ${KR_TTY-} == "$(tty)" ]]; then
      . @ROOT@/shell/marks.bash
    else
      . @ROOT@/shell/join.bash
    fi
  fi
  unset -f __kr_script
fi
