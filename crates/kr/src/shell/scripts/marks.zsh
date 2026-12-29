# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Inside a session: marks where prompts and commands start and end (OSC 133) and which folder the
# shell is in (OSC 7), so that the phone can follow. Nothing that you see changes.

(( ${+__kr_marks} )) && return 0
typeset -g __kr_marks=1 __kr_ran=0 __kr_pwd=

# The bytes of $1 as they go into a URL, in REPLY.
__kr_encode() {
  emulate -L zsh
  setopt extendedglob no_multibyte
  local text=${1[1,4000]} MATCH MBEGIN MEND
  REPLY=${text//(#m)[^a-zA-Z0-9._~\/-]/%${(l:2::0:)$(( [##16] #MATCH ))}}
}

# Says where a command's output ends: zsh draws this mark before the hooks that tell the status,
# and shows it when the output didn't end with a new line.
__kr_eol() {
  [[ -o promptpercent && ${PROMPT_EOL_MARK-} != *'133;E'* ]] || return 0
  typeset -g PROMPT_EOL_MARK=$'%{\e]133;E;aid='$KR_SESSION$'\a%}'${PROMPT_EOL_MARK-'%B%S%#%s%b'}
}

__kr_precmd() {
  local -i code=$?
  if (( __kr_ran )); then
    print -n "\e]133;D;$code;aid=$KR_SESSION\a"
    __kr_ran=0
  fi
  if [[ $PWD != $__kr_pwd ]]; then
    __kr_pwd=$PWD
    local REPLY
    __kr_encode $PWD
    print -n "\e]7;file://$HOST$REPLY\a"
  fi
  __kr_path
  __kr_eol
  print -n "\e]133;A;aid=$KR_SESSION\a"
}

__kr_preexec() {
  local REPLY
  __kr_encode "${1:-$3}"
  print -n "\e]133;C;cmdline_url=$REPLY;aid=$KR_SESSION\a"
  __kr_ran=1
}

__kr_line_ready() {
  print -n "\e]133;B;aid=$KR_SESSION\a" >$TTY
}

# kr's own claude and codex come first, so that they are connected however they are started.
__kr_path() {
  # Whatever the options are, a folder with a space in its name stays one folder.
  emulate -L zsh
  local shims=@ROOT@/shims
  [[ $path[1] == "$shims" || ! -d $shims ]] || path=("$shims" ${path:#"$shims"})
}

__kr_return() { return $1 }

# At the first prompt, when everything in the person's start files has run.
__kr_first_prompt() {
  local code=$?
  add-zsh-hook -d precmd __kr_first_prompt
  add-zsh-hook precmd __kr_precmd
  add-zsh-hook preexec __kr_preexec
  autoload -Uz add-zle-hook-widget && add-zle-hook-widget line-init __kr_line_ready
  # Puts the half-typed line aside until the next prompt, for a command that comes from the phone.
  local map
  for map in emacs viins vicmd; do
    bindkey -M $map '\e[57999u' push-input
  done
  # Where installed programs are found from: this shell's PATH, without our own folder.
  local file=@ROOT@/path found= old=
  found=${(j.:.)path:#@ROOT@/shims}
  [[ -r $file ]] && old=$(<$file)
  [[ $old == $found ]] || print -r -- $found >|$file 2>/dev/null
  # The aliases, and how often the history uses each, for buttons on the phone.
  ( print -rN -- "${(@kv)aliases}" |
        @ROOT@/bin/kr aliases zsh "${SHELL_SESSION_HISTFILE_SHARED-${HISTFILE-}}" ) &>/dev/null &!
  # The status back for the mark. Not `(exit $code)`: zsh runs exit hooks in a subshell, and
  # Terminal's one saves the shell's state.
  __kr_return $code
  __kr_precmd
}

autoload -Uz add-zsh-hook
add-zsh-hook precmd __kr_first_prompt
