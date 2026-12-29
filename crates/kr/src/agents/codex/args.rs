// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a `codex` command line means for us: whether we can stand in, and which of its settings
//! the app server needs too.

use std::ffi::OsString;

/// Every subcommand but `resume` and `fork`. With one of these, Codex runs as it is.
const OTHER: &[&str] = &[
    "agents",
    "tcp-tunnel",
    "exec",
    "e",
    "review",
    "login",
    "git-credential",
    "logout",
    "mcp",
    "plugin",
    "app-server",
    "remote-control",
    "app",
    "completion",
    "update",
    "doctor",
    "sandbox",
    "debug",
    "execpolicy",
    "queue",
    "archive",
    "delete",
    "migrate-rollouts",
    "migrate-nfs-db",
    "unarchive",
    "responses-api-proxy",
    "exec-server",
    "features",
    "help",
];

/// Options whose value is the next word.
const VALUED: &[&str] = &[
    "-c",
    "--config",
    "--enable",
    "--disable",
    "--remote",
    "--remote-auth-token-env",
    "--env",
    "-m",
    "--model",
    "--local-provider",
    "-p",
    "--profile",
    "-s",
    "--sandbox",
    "-C",
    "--cd",
    "--add-dir",
    "-a",
    "--ask-for-approval",
];

/// With any of these, Codex runs as it is: it can't do them on a server that is given to it, or it
/// only prints something.
const NOT_OURS: &[&str] = &[
    "--remote",
    "--remote-auth-token-env",
    "--add-dir",
    "--worktree",
    "--cloud",
    "--env",
    "--dangerously-bypass-hook-trust",
    "-h",
    "--help",
    "-V",
    "--version",
];

#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    /// The person's words for the Codex screen.
    pub screen: Vec<OsString>,
    /// Settings that the app server needs too.
    pub server: Vec<OsString>,
    /// Their options alone, for a screen that opens another conversation.
    pub options: Vec<OsString>,
    pub profile: Option<String>,
    /// They chose the folder.
    pub folder: bool,
}

/// Nothing when Codex has to run as it is.
pub fn plan(args: &[OsString]) -> Option<Plan> {
    let mut plan = Plan::default();
    let mut args = args.iter();
    let mut first_word = true;
    while let Some(arg) = args.next() {
        let Some(text) = arg.to_str() else {
            // Not something that we read, so it can only be a prompt or a path.
            plan.screen.push(arg.clone());
            continue;
        };
        if text == "--" {
            plan.screen.push(arg.clone());
            plan.screen.extend(args.cloned());
            break;
        }
        if !text.starts_with('-') || text == "-" {
            if first_word && OTHER.contains(&text) {
                return None;
            }
            first_word = false;
            plan.screen.push(arg.clone());
            continue;
        }
        // "--name=value", "-cvalue" or "-c=value".
        let (name, inline) = match text.split_once('=') {
            Some((name, value)) if name.starts_with("--") || name.len() == 2 => (name, Some(value)),
            _ if !text.starts_with("--") && text.len() > 2 => (&text[..2], Some(&text[2..])),
            _ => (text, None),
        };
        if NOT_OURS.contains(&name) {
            return None;
        }
        if name == "--no-daemon" {
            // Our server is not the shared one that this turns off, and Codex refuses the two
            // together.
            continue;
        }
        if name == "-i" || name == "--image" {
            plan.screen.push(arg.clone());
            // One or more files follow.
            while inline.is_none() {
                match args.clone().next() {
                    Some(next) if !next.to_string_lossy().starts_with('-') => {
                        plan.screen.push(next.clone());
                        args.next();
                    }
                    _ => break,
                }
            }
            continue;
        }
        let value = match inline {
            Some(value) => Some(OsString::from(value)),
            None if VALUED.contains(&name) => args.clone().next().cloned(),
            None => None,
        };
        let mut words = vec![arg.clone()];
        if inline.is_none() && VALUED.contains(&name) {
            words.extend(args.next().cloned());
        }
        match name {
            "-c" | "--config" | "--enable" | "--disable" | "--strict-config" => {
                plan.server.extend(words.iter().cloned());
            }
            "-p" | "--profile" => plan.profile = value.and_then(|value| value.into_string().ok()),
            "-C" | "--cd" => plan.folder = true,
            _ => {}
        }
        // These choose a conversation and belong to `resume` and `fork` only.
        if !matches!(name, "--last" | "--all" | "--include-non-interactive") {
            plan.options.extend(words.iter().cloned());
        }
        plan.screen.extend(words);
    }
    Some(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(line: &str) -> Option<Plan> {
        plan(&line.split_whitespace().map(OsString::from).collect::<Vec<_>>())
    }

    fn words(list: &[OsString]) -> String {
        list.iter().map(|word| word.to_string_lossy()).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn stands_in_only_for_the_screen() {
        assert!(of("").is_some());
        assert!(of("fix the tests").is_some());
        assert!(of("resume --last").is_some());
        assert!(of("-m exec fork").is_some());
        for line in [
            "exec fix",
            "-c a=1 exec fix",
            "login",
            "mcp list",
            "--remote unix://",
            "--add-dir ../x",
            "--worktree",
            "--version",
            "resume --help",
        ] {
            assert!(of(line).is_none(), "{line}");
        }
    }

    #[test]
    fn splits_what_the_server_needs() {
        let plan =
            of("-c a=1 --config=b=2 -cc=3 --enable x -m gpt --no-daemon -p work hello").unwrap();
        assert_eq!(words(&plan.server), "-c a=1 --config=b=2 -cc=3 --enable x");
        assert_eq!(
            words(&plan.screen),
            "-c a=1 --config=b=2 -cc=3 --enable x -m gpt -p work hello"
        );
        assert_eq!(plan.profile.as_deref(), Some("work"));
        assert!(!plan.folder);
    }

    #[test]
    fn keeps_options_for_another_conversation() {
        let plan = of("resume --last -i a.png b.png -a never -C /tmp do this").unwrap();
        assert_eq!(words(&plan.options), "-a never -C /tmp");
        assert!(plan.folder);
    }
}
