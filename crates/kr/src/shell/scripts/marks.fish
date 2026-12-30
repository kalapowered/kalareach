# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Inside a session: marks where prompts and commands start and end (OSC 133) and which folder the
# shell is in (OSC 7), so that the phone can follow. Nothing that you see changes.

if not set -q __kr_marks
    set -g __kr_marks 1
    # A shell started inside this one finds it set, and hands nothing over as the session's own.
    string match -q -- "$KR_SESSION:*" "$KR_SHELL"; or set -gx KR_SHELL $KR_SESSION:$fish_pid

    # A coding agent gets no Pushary, which would ask on the phone what KalaReach asks already.
    # Our own `claude`, `codex` and `opencode` see to that themselves; this is for one that is
    # started by its full path. Only for this command, and only with variables of this shell's own,
    # which leave what the person has saved for all shells as it was.
    function __kr_quiet
        string match -qr -- '(^|[\s;&|(/])(claude|codex|opencode)($|[\s;&|)"\'])' "$argv[1]"
        or return 0
        # While KalaReach is off, Pushary stays.
        test -e @ROOT@/off; and return 0
        set -g __kr_kept
        for name in PUSHARY_API_KEY PUSHARY_CONFIG_FILE
            set -qg $name; and set -a __kr_kept $name=$$name
        end
        set -gx PUSHARY_API_KEY ''
        set -gx PUSHARY_CONFIG_FILE @ROOT@/no-pushary
    end

    function __kr_restore
        set -q __kr_kept; or return 0
        set -eg PUSHARY_API_KEY
        set -eg PUSHARY_CONFIG_FILE
        for entry in $__kr_kept
            set -l pair (string split -m1 = -- $entry)
            set -gx $pair[1] $pair[2]
        end
        set -e __kr_kept
    end

    function __kr_command --on-event fish_preexec
        __kr_quiet "$argv[1]"
        printf '\e]133;C;cmdline_url=%s;aid=%s\a' (string escape --style=url -- "$argv[1]") "$KR_SESSION"
    end

    function __kr_command_over --on-event fish_postexec
        printf '\e]133;D;%s;aid=%s\a' $status "$KR_SESSION"
        __kr_restore
    end

    # kr's own claude and codex come first, so that they are connected however they are started.
    function __kr_path
        set -l shims @ROOT@/shims
        test -d $shims; and test "$PATH[1]" != $shims
        and set -gx PATH $shims (string match -v -- $shims $PATH)
    end

    # The abbreviations and aliases. Aliases are functions that fish doesn't come with, and
    # printing those all at once is quick, while `alias` alone takes long.
    function __kr_aliases
        abbr --show
        if not builtin -q path
            alias
            return
        end
        set -l names (functions -n | string split ', ')
        # Printing a function that is still in its file reads the file, which holds up the
        # prompt. Of those, only what `alias --save` wrote is wanted.
        set -l skip (status list-files functions 2>/dev/null | string match -r '[^/]+(?=\.fish$)')
        set -l files $fish_function_path/*.fish
        if test -n "$files"
            set -l other (command grep -L -e "--description 'alias " $files 2>/dev/null)
            test -n "$other"; and set -a skip (path basename -E $other)
        end
        if test -n "$skip"
            set skip (string escape --style=regex -- $skip)
            set names (string match -v -r -- '^(?:'(string join '|' -- $skip)')$' $names)
        end
        test -n "$names"; and functions -- $names
    end

    # At the first prompt, when everything in the person's start files has run.
    function __kr_prompt --on-event fish_prompt
        __kr_path
        if not set -q __kr_wrapped
            set -g __kr_wrapped 1
            if functions -q fish_prompt
                functions -c fish_prompt __kr_their_prompt
                # The mark after the prompt has to come from inside it.
                function fish_prompt
                    __kr_their_prompt
                    printf '\e]133;B;aid=%s;aside=1\a' "$KR_SESSION"
                end
            end
            # Where installed programs are found from: this shell's PATH, without our own folder.
            set -l file @ROOT@/path
            set -l found (string join : (string match -v -- @ROOT@/shims $PATH))
            set -l old
            set -l inner
            test "$KR_SHELL" = "$KR_SESSION:$fish_pid"; or set inner inner
            test -r $file; and read old <$file
            test -n "$inner" -o "$old" = "$found"; or printf '%s\n' $found >$file 2>/dev/null
            # For buttons on the phone, with how often the history uses each.
            set -l data $XDG_DATA_HOME
            test -n "$data"; or set data ~/.local/share
            set -l name fish
            set -q fish_history; and set name $fish_history
            __kr_aliases 2>/dev/null | @ROOT@/bin/kr aliases fish $data/fish/$name"_history" $inner >/dev/null 2>&1 &
            disown 2>/dev/null
        end
        # Between commands only, so that what runs can't move the folder that the phone sees.
        if test "$PWD" != "$__kr_pwd"
            set -g __kr_pwd $PWD
            printf '\e]7;file://%s%s\a' "$hostname" (string escape --style=url -- "$PWD")
        end
        printf '\e]133;A;aid=%s\a' "$KR_SESSION"
        if set -q __kr_saved
            commandline -r -- $__kr_saved
            commandline -C $__kr_cursor
            set -e __kr_saved
        end
    end

    # Puts the half-typed line aside until the next prompt, for a command that comes from the phone.
    # That one is typed letter by letter, so vi keys must not be left where letters are commands. kr
    # types it only once this has said that nothing else stands there.
    function __kr_aside
        # Its lines one by one, as fish drops the last of the new lines at the end of a text.
        set -l line (commandline)
        if test -n "$line"
            set -g __kr_saved $line
            set -g __kr_cursor (commandline -C)
            commandline -r ''
        end
        # Only vi keys type in a mode of that name.
        bind -M insert '' >/dev/null 2>&1; and set fish_bind_mode insert
        printf '\e]133;S;aid=%s\a' "$KR_SESSION"
    end
    for mode in default insert visual replace replace_one operator
        bind -M $mode \e\[57999u __kr_aside
    end
end
