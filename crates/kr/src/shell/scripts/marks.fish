# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
# Inside a session: marks where prompts and commands start and end (OSC 133) and which folder the
# shell is in (OSC 7), so that the phone can follow. Nothing that you see changes.

if not set -q __kr_marks
    set -g __kr_marks 1

    function __kr_command --on-event fish_preexec
        printf '\e]133;C;cmdline_url=%s;aid=%s\a' (string escape --style=url -- "$argv[1]") "$KR_SESSION"
    end

    function __kr_command_over --on-event fish_postexec
        printf '\e]133;D;%s;aid=%s\a' $status "$KR_SESSION"
    end

    # kr's own claude and codex come first, so that they are connected however they are started.
    function __kr_path
        set -l shims @ROOT@/shims
        test -d $shims; and test "$PATH[1]" != $shims
        and set -gx PATH $shims (string match -v -- $shims $PATH)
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
                    printf '\e]133;B;aid=%s\a' "$KR_SESSION"
                end
            end
            # Where installed programs are found from: this shell's PATH, without our own folder.
            set -l file @ROOT@/path
            set -l found (string join : (string match -v -- @ROOT@/shims $PATH))
            set -l old
            test -r $file; and read old <$file
            test "$old" = "$found"; or printf '%s\n' $found >$file 2>/dev/null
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
    function __kr_aside
        set -g __kr_saved (commandline | string collect)
        set -g __kr_cursor (commandline -C)
        commandline -r ''
    end
    bind \e\[57999u __kr_aside
    bind -M insert \e\[57999u __kr_aside
end
