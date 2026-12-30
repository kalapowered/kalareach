# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Written by kr, which replaces this file: changes here are lost.
# Sourced from ~/.profile, which plain sh and sometimes bash read. It does nothing when kr is gone.

if [ -n "${BASH_VERSION-}" ] && ! shopt -qo posix; then
  . @ROOT@/shell/start.bash
elif [ -x @ROOT@/bin/kr ] && [ -O @ROOT@ ]; then
  # Plain sh gets the command, but no session of its own.
  case ":$PATH:" in
    *:@ROOT@/bin:*) ;;
    *) PATH=@ROOT@/bin:$PATH ;;
  esac
fi
