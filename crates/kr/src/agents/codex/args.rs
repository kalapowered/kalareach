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
    // Codex refuses the two together, and it says what the person wants.
    "--no-daemon",
    // Our server can't be told of a profile, and Codex ranks its settings in a way that nothing
    // we add on the way can.
    "-p",
    "--profile",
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

/// Options that say what Codex may do. A screen that runs against a server of its own can't take
/// them when it opens an old conversation: that keeps the permissions that it was saved with.
const PERMISSIONS: &[&str] = &[
    "-a",
    "--ask-for-approval",
    "-s",
    "--sandbox",
    "--approve-for-me",
    "--not-so-yolo",
    "--dangerously-bypass-approvals-and-sandbox",
    "--yolo",
    "--full-auto",
];

/// The same as settings, `-c name=value`.
const PERMISSION_KEYS: &[&str] = &[
    "approval_policy",
    "approvals_reviewer",
    "default_permissions",
    "sandbox_mode",
    "sandbox_workspace_write",
    "network",
];

#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    /// The person's words for the Codex screen.
    pub screen: Vec<OsString>,
    /// Settings that the app server needs too.
    pub server: Vec<OsString>,
    /// Their options alone, for a screen that opens a new conversation.
    pub options: Vec<OsString>,
    /// Those of them that a screen which opens an old conversation can take.
    pub kept: Vec<OsString>,
    /// `-c tui.resume_cwd=...`.
    pub resume_cwd: Option<String>,
    /// They chose the folder.
    pub folder: bool,
    /// They open a conversation from another folder than this one, maybe: by its id, or from the
    /// list of all of them.
    pub elsewhere: bool,
}

/// "--name=value", "-cvalue" or "-c=value".
fn option(text: &str) -> (&str, Option<&str>) {
    match text.split_once('=') {
        Some((name, value)) if name.starts_with("--") || name.len() == 2 => (name, Some(value)),
        _ if !text.starts_with("--") && text.len() > 2 && text.is_char_boundary(2) => {
            (&text[..2], Some(&text[2..]))
        }
        _ => (text, None),
    }
}

/// The option of a running Codex's command line because of which it runs without us, for the note
/// that says so. The words before it may be those of the node that runs it.
pub fn alone_for(args: &[String]) -> Option<&str> {
    let words = || args.iter().map(String::as_str).take_while(|&word| word != "--");
    let options = || words().filter(|word| word.starts_with('-')).map(|word| option(word).0);
    let prints = ["-h", "--help", "-V", "--version"];
    let old = words().any(|word| matches!(word, "resume" | "fork"));
    options()
        .find(|name| NOT_OURS.contains(name) && !prints.contains(name))
        .or_else(|| options().find(|name| old && PERMISSIONS.contains(name)))
}

/// Whether this subcommand runs without Codex's screen.
pub fn has_no_screen(word: &str) -> bool {
    OTHER.contains(&word)
}

/// Nothing when Codex has to run as it is.
pub fn plan(args: &[OsString]) -> Option<Plan> {
    let mut plan = Plan::default();
    let mut args = args.iter();
    let mut first_word = true;
    // `resume` or `fork`, the words after it, and what they were told.
    let (mut old, mut named, mut last, mut all, mut permissions) = (false, 0, false, false, false);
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
            if first_word && matches!(text, "resume" | "fork") {
                old = true;
            } else {
                named += 1;
            }
            first_word = false;
            plan.screen.push(arg.clone());
            continue;
        }
        let (name, inline) = option(text);
        if NOT_OURS.contains(&name) {
            return None;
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
        let mut allows = PERMISSIONS.contains(&name);
        match name {
            "-c" | "--config" => {
                let setting = value.as_deref().and_then(|value| value.to_str()).unwrap_or_default();
                let key = setting.split(['=', '.']).next().unwrap_or_default().trim();
                // A permission profile that is defined here would hold on the server for every
                // conversation that was saved with one of that name.
                if key == "permissions" {
                    return None;
                }
                allows = PERMISSION_KEYS.contains(&key);
                if let Some(value) = setting.strip_prefix("tui.resume_cwd=") {
                    plan.resume_cwd = Some(value.trim().trim_matches(['"', '\'']).to_owned());
                }
                plan.server.extend(words.iter().cloned());
            }
            "--enable" | "--disable" | "--strict-config" => {
                plan.server.extend(words.iter().cloned());
            }
            "-C" | "--cd" => plan.folder = true,
            "--last" => last = true,
            "--all" => all = true,
            _ => {}
        }
        permissions |= allows;
        // These choose a conversation and belong to `resume` and `fork` only.
        if !matches!(name, "--last" | "--all" | "--include-non-interactive") {
            plan.options.extend(words.iter().cloned());
            if !allows {
                plan.kept.extend(words.iter().cloned());
            }
        }
        plan.screen.extend(words);
    }
    // Codex says no to permissions on an old conversation of a server's, so plain Codex runs.
    if old && permissions {
        return None;
    }
    // After `--last`, a word is what to say and not which conversation.
    plan.elsewhere = old && (all || (named > 0 && !last));
    Some(plan)
}

/// Whether these words only set something, so that `resume` and a conversation can follow them and
/// we can still stand in.
pub fn only_settings(words: &[OsString]) -> bool {
    let says_nothing = plan(words).is_some_and(|plan| plan.screen == plan.options);
    let resumes = [words, &["resume".into(), "conversation".into()]].concat();
    says_nothing && plan(&resumes).is_some()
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
            "--no-daemon",
            "-p work",
            "--profile=work fix it",
            "-c permissions.dev.extends=x",
            "--version",
            "resume --help",
        ] {
            assert!(of(line).is_none(), "{line}");
        }
    }

    #[test]
    fn names_the_option_that_keeps_it_to_itself() {
        let of = |line: &str| {
            let args: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
            alone_for(&args).map(str::to_owned)
        };
        assert_eq!(of("node /opt/bin/codex -p work").as_deref(), Some("-p"));
        assert_eq!(of("codex -pwork fix it").as_deref(), Some("-p"));
        assert_eq!(of("codex --add-dir=../x").as_deref(), Some("--add-dir"));
        assert_eq!(of("codex resume --last -a never").as_deref(), Some("-a"));
        for line in ["codex", "codex -a never", "codex resume abc", "codex -- -p", "codex -V"] {
            assert_eq!(of(line), None, "{line}");
        }
    }

    #[test]
    fn splits_what_the_server_needs() {
        let plan = of("-c a=1 --config=b=2 -cc=3 --enable x -m gpt hello").unwrap();
        assert_eq!(words(&plan.server), "-c a=1 --config=b=2 -cc=3 --enable x");
        assert_eq!(words(&plan.screen), "-c a=1 --config=b=2 -cc=3 --enable x -m gpt hello");
        assert!(!plan.folder);
        let plan = of("-c tui.resume_cwd=\"current\" resume abc").unwrap();
        assert_eq!(plan.resume_cwd.as_deref(), Some("current"));
    }

    #[test]
    fn keeps_options_for_another_conversation() {
        let plan = of("-i a.png b.png -a never -c sandbox_mode=x -m gpt -C /tmp do this").unwrap();
        assert_eq!(words(&plan.options), "-a never -c sandbox_mode=x -m gpt -C /tmp");
        assert_eq!(words(&plan.kept), "-m gpt -C /tmp");
        assert!(plan.folder);
        assert!(of("-é hello").is_some());
    }

    #[test]
    fn leaves_the_permissions_of_an_old_conversation_to_codex() {
        for line in [
            "--yolo resume",
            "resume --last -a never",
            "-s read-only fork abc",
            "resume abc -c approval_policy=\"never\"",
            "-csandbox_workspace_write.network_access=true resume abc",
        ] {
            assert!(of(line).is_none(), "{line}");
        }
        assert!(of("resume abc -c model=x").is_some());
    }

    #[test]
    fn knows_when_a_conversation_may_be_from_another_folder() {
        for (line, elsewhere) in [
            ("", false),
            ("fix it", false),
            ("resume", false),
            ("resume --last", false),
            ("resume --last go on", false),
            ("resume --all", true),
            ("resume abc", true),
            ("fork abc go on", true),
        ] {
            assert_eq!(of(line).unwrap().elsewhere, elsewhere, "{line}");
        }
    }
}
