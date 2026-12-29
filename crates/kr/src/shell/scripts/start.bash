# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Written by kr, which replaces this file: changes here are lost.
# Sourced at the top of .bashrc (and of the login file). It does nothing when kr is gone.

if [ -x @ROOT@/bin/kr ]; then
  case ":$PATH:" in
    *:@ROOT@/bin:*) ;;
    *) PATH=@ROOT@/bin:$PATH ;;
  esac
  # A shell that was given a command or a script runs that, in the terminal it was opened in.
  # (bash 3.2 doesn't say that it was given a script.)
  if [[ $- == *i* && -t 0 && -t 1 && -z ${BASH_EXECUTION_STRING-} && (! -f $0 || $0 -ef $BASH) ]]; then
    if [[ -n ${KR_SESSION-} && ${KR_TTY-} == "$(tty)" ]]; then
      . @ROOT@/shell/marks.bash
    else
      . @ROOT@/shell/join.bash
    fi
  fi
fi
