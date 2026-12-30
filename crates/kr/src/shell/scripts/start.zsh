# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Written by kr, which replaces this file: changes here are lost.
# Sourced at the top of .zshrc. It does nothing when kr is gone.

# Not for a root shell that kept this person's home (sudo -E, and sudo on a Mac), which reads these
# too.
if [[ -x @ROOT@/bin/kr && -O @ROOT@ ]]; then
  [[ :$PATH: == *:@ROOT@/bin:* ]] || path=(@ROOT@/bin $path)
  # A shell that was given a command or a script runs that, in the terminal it was opened in.
  if [[ -o interactive && -t 0 && -t 1 && -z ${ZSH_EXECUTION_STRING-}${ZSH_SCRIPT-} ]]; then
    if [[ -n ${KR_SESSION-} && ${KR_TTY-} == $TTY ]]; then
      source @ROOT@/shell/marks.zsh
    else
      source @ROOT@/shell/join.zsh
    fi
  fi
fi
