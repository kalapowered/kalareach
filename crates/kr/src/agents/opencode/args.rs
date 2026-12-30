// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What an `opencode` command line means for us: whether it opens the screen, which we can stand
//! in front of, and what to say to it when it starts again.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// With one of these, OpenCode runs as it is. `mini` is the small screen, so it is ours.
const OTHER: &[&str] = &[
    "upgrade",
    "update",
    "machine",
    "uninstall",
    "acp",
    "api",
    "debug",
    "auth",
    "mcp",
    "plugin",
    "models",
    "stats",
    "run",
    "session",
    "service",
    "reload",
    "pair",
    "serve",
];

#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    /// The words for the screen.
    pub first: Vec<OsString>,
    /// The words for a start again on another conversation: without those that pick one or say
    /// something.
    pub again: Vec<OsString>,
    /// The folder that OpenCode was told to work in.
    pub folder: Option<PathBuf>,
}

/// Whether these words, the program's own name first, start one of its commands, such as `opencode
/// auth login`, which are used like any other command.
pub fn is_command(args: &[String]) -> bool {
    // `kr opencode` and node have it after their own name.
    let names_it = |word: &&String| Path::new(word).file_stem().is_some_and(|it| it == "opencode");
    let first = args.iter().skip(1).find(|word| !names_it(word));
    let prints = ["--help", "-h", "--version", "-v"];
    first.is_some_and(|word| OTHER.iter().chain(&prints).any(|other| word == other))
}

/// Nothing when OpenCode has to run as it is: not the screen, or words that we don't know.
pub fn plan(args: &[OsString]) -> Option<Plan> {
    let mut plan = Plan::default();
    let mut words = args.iter().peekable();
    let mini = words.peek().is_some_and(|first| *first == "mini");
    if mini {
        let first = words.next()?;
        plan.first.push(first.clone());
        plan.again.push(first.clone());
    }
    while let Some(word) = words.next() {
        let text = word.to_str()?;
        let (flag, joined) = match text.split_once('=') {
            Some((flag, _)) if flag.starts_with('-') => (flag, true),
            _ => (text, false),
        };
        // Whether it takes a value, and whether it is said again.
        let (value, again) = match flag {
            // It asks for a server of its own, which ours is.
            "--standalone" => continue,
            "--session" | "-s" | "--prompt" | "-p" => (true, false),
            "--continue" | "-c" | "--fork" => (false, false),
            "--auto" | "--print-logs" | "--replay" | "--no-replay" => (false, true),
            "--log-level" | "--model" | "-m" | "--agent" | "--replay-limit" => (true, true),
            _ if flag.starts_with('-') => return None,
            _ => {
                let folder = PathBuf::from(word);
                if mini || plan.folder.is_some() || OTHER.contains(&text) || !folder.is_dir() {
                    return None;
                }
                plan.folder = Some(folder);
                (false, true)
            }
        };
        let mut said = vec![word.clone()];
        if value && !joined {
            said.push(words.next()?.clone());
        }
        if again {
            plan.again.extend(said.iter().cloned());
        }
        plan.first.extend(said);
    }
    Some(plan)
}

/// Whether these words only set something, so that `-s` and a conversation can follow them.
pub fn only_settings(words: &[OsString]) -> bool {
    let whole = |plan: Plan| {
        plan.folder.is_none()
            && plan.first == plan.again
            && plan.first.first().is_none_or(|first| first != "mini")
    };
    plan(words).is_some_and(whole)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<OsString> {
        line.split_whitespace().map(OsString::from).collect()
    }

    #[test]
    fn a_command_is_told_by_its_first_word() {
        let is_command = |line: &str| {
            is_command(&line.split_whitespace().map(str::to_owned).collect::<Vec<_>>())
        };
        for command in [
            "opencode auth login",
            "/home/a/.opencode/bin/opencode run hi",
            "/home/a/.kalareach/bin/kr opencode run hi",
            "node /usr/lib/node_modules/@opencode/cli/bin/opencode models",
            "opencode --version",
        ] {
            assert!(is_command(command), "{command}");
        }
        for screen in ["opencode", "opencode run-it", "opencode --prompt run", "kr opencode mini"] {
            assert!(!is_command(screen), "{screen}");
        }
    }

    #[test]
    fn stands_in_front_of_the_screen_only() {
        let screen = plan(&words("--standalone -s ses_1 --prompt hi --auto")).expect("the screen");
        assert_eq!(screen.first, words("-s ses_1 --prompt hi --auto"));
        assert_eq!(screen.again, words("--auto"));
        let mini = plan(&words("mini --model=a/b -c")).expect("the small screen");
        assert_eq!(mini.first, words("mini --model=a/b -c"));
        assert_eq!(mini.again, words("mini --model=a/b"));
        let folder = plan(&words("/")).expect("a folder");
        assert_eq!(folder.folder, Some(PathBuf::from("/")));
        for other in
            ["run hi", "serve", "--server http://x", "--help", "-v", "--new-flag", "nowhere"]
        {
            assert_eq!(plan(&words(other)), None, "{other}");
        }
    }
}
