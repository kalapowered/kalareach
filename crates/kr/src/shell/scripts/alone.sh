# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Succeeds in a terminal that new sessions leave alone. bash and zsh read this file, and fish and
# `kr setup` have sh run it. In all of them, typing `kr` still starts a session.

# Inside tmux and its like, in an editor, and the shell that Midnight Commander works with.
[ -n "${TMUX-}${STY-}${ZELLIJ-}${INSIDE_EMACS-}${VIM_TERMINAL-}${NVIM-}${ZED_TERM-}${MC_SID-}" ] ||
  case ${TERM_PROGRAM-} in vscode | zed) ;; *) false ;; esac ||
  case ${TERMINAL_EMULATOR-} in JetBrains*) ;; *) false ;; esac ||
  case ${__CFBundleIdentifier-} in com.apple.dt.Xcode | com.jetbrains.*) ;; *) false ;; esac ||
  # A terminal that can't draw, and Linux's own console: many start their desktop from its login,
  # which only works there. Over ssh from such a console the terminal is another one.
  case ${TERM-} in
    '' | dumb) ;;
    linux) case $(tty) in /dev/tty[0-9]*) ;; *) false ;; esac ;;
    *) false ;;
  esac
