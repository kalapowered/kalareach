// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What the words after `claude` in an alias mean for a conversation that is to open with it again.

/// With one of these, Claude Code opens a conversation of its own choice, a new one, or no screen.
const PICKS: &[&str] = &[
    "-c",
    "--continue",
    "-r",
    "--resume",
    "--fork-session",
    "--session-id",
    "--from-pr",
    "--teleport",
    "--cloud",
    "--environment",
    "-w",
    "--worktree",
    "--bg",
    "--background",
    "--desktop",
    "-p",
    "--print",
];

/// The next word is the value, if it is no option.
const VALUED: &[&str] = &[
    "--agent",
    "--agents",
    "--append-system-prompt",
    "--append-system-prompt-file",
    "--autocompact",
    "-d",
    "--debug",
    "--debug-file",
    "--effort",
    "--fallback-model",
    "--model",
    "-n",
    "--name",
    "--permission-mode",
    "--plugin-dir",
    "--plugin-url",
    "--remote-control",
    "--remote-control-session-name-prefix",
    "--setting-sources",
    "--settings",
    "--system-prompt",
    "--system-prompt-file",
    "--system-prompt-snapshot",
];

/// All words up to the next option are values.
const MANY: &[&str] = &[
    "--add-dir",
    "--allowedTools",
    "--allowed-tools",
    "--betas",
    "--disallowedTools",
    "--disallowed-tools",
    "--file",
    "--mcp-config",
    "--tools",
];

/// Whether these words only set something, so that `--resume` and a conversation can follow them.
/// `wrapped`: they went to a program that runs Claude Code and can have options of its own.
pub fn only_settings(words: &[&str], wrapped: bool) -> bool {
    let mut words = words.iter().peekable();
    while let Some(word) = words.next() {
        let (name, joined) = word.split_once('=').map_or((*word, false), |(name, _)| (name, true));
        if !word.starts_with('-') || name == "--" || PICKS.contains(&name) {
            return false;
        }
        let value = |word: &&&str| !word.starts_with('-');
        if joined {
            continue;
        } else if MANY.contains(&name) {
            while words.next_if(value).is_some() {}
        } else if VALUED.contains(&name) {
            words.next_if(value);
        } else if wrapped {
            // Its value, maybe, but `/review` is said to Claude Code.
            words.next_if(|word| !word.starts_with(['-', '/']));
        }
    }
    true
}
