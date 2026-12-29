# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Written by kr, which replaces this file: changes here are lost.
# Sourced at the top of .bashrc (and of the login file). It does nothing when kr is gone.

if [ -x @ROOT@/bin/kr ]; then
  case ":$PATH:" in
    *:@ROOT@/bin:*) ;;
    *) PATH=@ROOT@/bin:$PATH ;;
  esac
  # A shell that was given a command runs that, in the terminal it was opened in.
  if [[ $- == *i* && -t 0 && -t 1 && -z ${BASH_EXECUTION_STRING-} ]]; then
    if [[ -n ${KR_SESSION-} && ${KR_TTY-} == "$(tty)" ]]; then
      . @ROOT@/shell/marks.bash
    else
      . @ROOT@/shell/join.bash
    fi
  fi
fi
