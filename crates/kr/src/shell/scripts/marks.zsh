# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Inside a session: marks where prompts and commands start and end (OSC 133) and which folder the
# shell is in (OSC 7), so that the phone can follow. Nothing that you see changes.

(( ${+__kr_marks} )) && return 0
typeset -g __kr_marks=1 __kr_ran=0 __kr_pwd= __kr_esc_was= __kr_going= __kr_put= __kr_spelt=
# A shell started inside this one finds it set, and hands nothing over as the session's own.
[[ ${KR_SHELL-} == $KR_SESSION:* ]] || export KR_SHELL=$KR_SESSION:$$
typeset -ga __kr_kept=()

# The bytes of $1 as they go into a URL, in REPLY.
__kr_encode() {
  emulate -L zsh
  setopt extendedglob no_multibyte
  local text=${1[1,4000]} MATCH MBEGIN MEND
  REPLY=${text//(#m)[^a-zA-Z0-9._~\/-]/%${(l:2::0:)$(( [##16] #MATCH ))}}
}

# Marks in what zsh draws by itself, outside every hook. Where a command's output ends: this comes
# before the hooks that tell the status, and shows when the output didn't end with a new line. And
# where zsh asks whether a word was misspelled, which it does before it tells of a command.
__kr_drawn() {
  [[ -o promptpercent ]] || return 0
  [[ ${PROMPT_EOL_MARK-} == *'133;E'* ]] ||
    typeset -g PROMPT_EOL_MARK=$'%{\e]133;E;aid='$KR_SESSION$'\a%}'${PROMPT_EOL_MARK-'%B%S%#%s%b'}
  [[ -z ${SPROMPT-} || $SPROMPT == *'133;C'* || ${(t)SPROMPT} == *readonly* ]] ||
    SPROMPT=$'%{\e]133;C;aid='$KR_SESSION$'\a%}'$SPROMPT
}

# A coding agent gets no Pushary, which would ask on the phone what KalaReach asks already. Our
# own `claude`, `codex` and `opencode` see to that themselves; this is for one that is started by its
# full path. Only for this command: at the next prompt the shell has what it had.
__kr_quiet() {
  # Under our own options, and what the match leaves behind stays in here.
  emulate -L zsh
  local agent='(^|[[:space:];&|(/])(claude|codex|opencode)($|[[:space:];&|)"'\''])'
  local MATCH MBEGIN MEND match mbegin mend
  # While KalaReach is off, Pushary stays.
  [[ $1 =~ $agent && ! -e @ROOT@/off ]] || return 0
  __kr_kept=("${PUSHARY_API_KEY-}" "${PUSHARY_CONFIG_FILE-}")
  unset PUSHARY_API_KEY
  export PUSHARY_CONFIG_FILE=@ROOT@/no-pushary
}

__kr_restore() {
  emulate -L zsh
  (( $#__kr_kept )) || return 0
  [[ -z $__kr_kept[1] ]] || export PUSHARY_API_KEY=$__kr_kept[1]
  unset PUSHARY_CONFIG_FILE
  [[ -z $__kr_kept[2] ]] || export PUSHARY_CONFIG_FILE=$__kr_kept[2]
  __kr_kept=()
}

__kr_precmd() {
  local -i code=$?
  __kr_restore
  __kr_spells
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
  __kr_drawn
  print -n "\e]133;A;aid=$KR_SESSION\a"
}

__kr_preexec() {
  local REPLY
  __kr_spells
  __kr_quiet "$3"
  __kr_encode "${1:-$3}"
  print -n "\e]133;C;cmdline_url=$REPLY;aid=$KR_SESSION\a"
  __kr_ran=1
}

__kr_line_ready() {
  # zsh has drawn by now what stands there already, such as a line that was put aside.
  local typed=$PREBUFFER$BUFFER
  # What was put aside is back. Where more is to be read already, such as the second line of what a
  # phone sent, that would be added to it, and so would the rest of a loop that a phone sends line by
  # line: so it comes back at the prompt after this one. What `vared` edits is another one.
  if [[ -n $__kr_put && -n $BUFFER && $CONTEXT != vared ]]; then
    if (( PENDING )) || [[ $CONTEXT != start ]]; then
      zle .push-line -n 1
    else
      typeset -g __kr_put=
    fi
  fi
  print -n "\e]133;B;aid=$KR_SESSION;aside=1${typed:+;typed=1}\a" >$TTY
  if [[ -n $__kr_going ]]; then
    typeset -g __kr_going=
    # Not where something else put a line there, as `print -z` does. kr asks once more.
    [[ -n $BUFFER ]] || __kr_gone
  fi
}

# kr's own claude and codex come first, so that they are connected however they are started.
__kr_path() {
  # Whatever the options are, a folder with a space in its name stays one folder.
  emulate -L zsh
  local shims=@ROOT@/shims
  [[ $path[1] == "$shims" || ! -d $shims ]] || path=("$shims" ${path:#"$shims"})
}

# Puts the half-typed line aside until the next prompt, for a command that comes from the phone. That
# one is typed letter by letter, so vi keys must not be left where letters are commands. kr types it
# only once this has said that nothing else stands there.
__kr_aside() {
  zle -K main
  typeset -g __kr_going=1
  if [[ -n $PREBUFFER$BUFFER ]]; then
    # zsh crashes on this with lines selected, and a number typed before it would count.
    REGION_ACTIVE=0
    # Where a line goes on, this ends here, and the line is aside at the prompt that zsh draws then.
    zle .push-input -n 1 || { __kr_going=; return 1 }
    typeset -g __kr_put=1
  fi
  __kr_gone
}

# zsh asks nothing about the spelling of the phone's line: the next one would be the answer.
__kr_gone() {
  typeset -g __kr_going=
  if [[ -z $__kr_spelt && ( -o correct || -o correct_all ) ]]; then
    typeset -g __kr_spelt=${+CORRECT_IGNORE}${+CORRECT_IGNORE_FILE} __kr_words=${CORRECT_IGNORE-} __kr_files=${CORRECT_IGNORE_FILE-}
    typeset -g CORRECT_IGNORE='*' CORRECT_IGNORE_FILE='*'
  fi
  print -n "\e]133;S;aid=$KR_SESSION\a" >$TTY
}

# Before what was typed runs, which may set these itself.
__kr_spells() {
  [[ -n $__kr_spelt ]] || return 0
  typeset -g CORRECT_IGNORE=$__kr_words CORRECT_IGNORE_FILE=$__kr_files
  # Which of the two there were.
  [[ $__kr_spelt == 1* ]] || unset CORRECT_IGNORE
  [[ $__kr_spelt == *1 ]] || unset CORRECT_IGNORE_FILE
  typeset -g __kr_spelt=
}

# With the usual keys, a lone Esc waits for the key after it. When that is the phone's, its first byte
# and the Esc are read as one key, which is this one. The rest is still to be read.
__kr_esc_esc() {
  local key rest= ours='[57999u'
  while (( PENDING )) && [[ $rest != "$ours" && $ours == "$rest"* ]]; do
    read -k key
    rest+=$key
  done
  if [[ $rest == "$ours" ]]; then
    __kr_aside
  else
    [[ -z $rest ]] || zle -U "$rest"
    zle $__kr_esc_was
  fi
}

__kr_return() { return $1 }

# At the first prompt, when everything in the person's start files has run.
__kr_first_prompt() {
  local code=$?
  add-zsh-hook -d precmd __kr_first_prompt
  add-zsh-hook precmd __kr_precmd
  add-zsh-hook preexec __kr_preexec
  # zsh loads this by itself only once a key is bound, which add-zle-hook-widget doesn't do.
  zmodload zsh/zle
  autoload -Uz add-zle-hook-widget && add-zle-hook-widget line-init __kr_line_ready
  zle -N __kr_aside
  zle -N __kr_esc_esc
  local map
  for map in emacs viins vicmd; do
    bindkey -M $map '\e[57999u' __kr_aside
  done
  # Behind a vi command that waits for a movement: that is cancelled first. zsh 5.0 has no such keys.
  bindkey -M viopp -s '\e[57999u' '\e\e[57999u' 2>/dev/null
  # And behind one that waits for a letter, which takes the Esc.
  bindkey -M vicmd -s '[57999u' '\e[57999u'
  typeset -g __kr_esc_was="${$(bindkey -M emacs '\e\e')##* }"
  [[ $__kr_esc_was != undefined-key ]] || typeset -g __kr_esc_was=beep
  # One that types a text has no name to go on with, and stays.
  [[ $__kr_esc_was == *'"' ]] || bindkey -M emacs '\e\e' __kr_esc_esc
  # Where installed programs are found from: this shell's PATH, without our own folder.
  local file=@ROOT@/path found= old= inner=
  [[ $KR_SHELL == $KR_SESSION:$$ ]] || inner=inner
  found=${(j.:.)path[@]:#@ROOT@/shims}
  [[ -r $file ]] && old=$(<$file)
  [[ -n $inner || $old == $found ]] || print -r -- $found >|$file 2>/dev/null
  # The aliases, and how often the history uses each, for buttons on the phone.
  ( print -rN -- "${(@kv)aliases}" |
        @ROOT@/bin/kr aliases zsh "${SHELL_SESSION_HISTFILE_SHARED-${HISTFILE-}}" $inner ) &>/dev/null &!
  # The status back for the mark. Not `(exit $code)`: zsh runs exit hooks in a subshell, and
  # Terminal's one saves the shell's state.
  __kr_return $code
  __kr_precmd
}

autoload -Uz add-zsh-hook
add-zsh-hook precmd __kr_first_prompt
