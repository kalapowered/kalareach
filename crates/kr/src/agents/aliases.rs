// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The person's own shortcuts: the aliases that their shell knows, how often their history says
//! they use each, and the buttons for them.

use crate::agents::{button, claude, codex, opencode};
use crate::plugins;
use crate::{paths, system};
use kr_wire::{InstalledApp, PaletteCommand};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::OsString;

/// More than anybody picks from. People with a big shell set-up have some two hundred.
const MOST: usize = 300;
/// What stands under a button.
const SHOWN: usize = 80;
/// What is kept of one, to tell what it does: with settings in front of it one can be long.
const KEPT: usize = 2000;
/// This many of those used most go next to the Start buttons, once used this often.
const OFTEN: usize = 4;
const USED: u32 = 3;

/// The last list that was kept, so that a main process that just started offers it before any
/// shell has.
pub fn kept() -> Vec<Alias> {
    let json = std::fs::read(paths::aliases()).unwrap_or_default();
    serde_json::from_slice(&json).unwrap_or_default()
}

/// Only the person can read the file: what an alias stands for can hold a secret.
pub fn keep(aliases: &[Alias]) {
    let file = paths::aliases();
    let new = file.with_extension("new");
    let written = serde_json::to_vec(aliases)
        .map_err(std::io::Error::from)
        .and_then(|json| {
            std::fs::File::create(&new)
                .and_then(|_| system::make_private(&new))
                .and_then(|()| std::fs::write(&new, json))
        })
        .and_then(|()| system::replace(&new, &file));
    if let Err(error) = written {
        tracing::warn!("couldn't keep the aliases: {error}");
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Alias {
    pub name: String,
    /// What it stands for, in one line. It can hold a secret, so it goes to paired phones and
    /// nowhere else.
    pub means: String,
    /// How often it begins a command in the shell's history.
    pub uses: u32,
    /// It starts a coding agent.
    pub agent: bool,
}

impl Alias {
    /// A conversation of this agent can be opened with it: it says nothing to the agent and picks
    /// no conversation of its own.
    pub fn only_starts(&self, app: &str) -> bool {
        self.does_more(app) == Some(false)
    }

    /// Whether it says something to this agent or picks a conversation. None where we can't tell.
    fn does_more(&self, app: &str) -> Option<bool> {
        // One that is cut short may have more. One that runs more than one command, or has words
        // that only a shell takes apart, isn't read.
        if self.means.contains(['"', '\'', ';', '&', '|', '…']) {
            return None;
        }
        let name = |word: &str| word.rsplit('/').next().unwrap_or_default().to_owned();
        let mut words = self.means.split_whitespace();
        let agent = |word: &&str| !word.contains('=') && name(word).contains(app);
        let program = words.find(agent)?;
        let mut words: Vec<&str> = words.collect();
        // `claude review` says something to it, and `claude-wrapper run` doesn't.
        let wrapped = name(program) != app;
        if wrapped {
            let own = words.iter().take_while(|word| !word.starts_with(['-', '/'])).count();
            words.drain(..own);
        }
        let told = || words.iter().map(OsString::from).collect::<Vec<_>>();
        let only_settings = match app {
            "claude" => claude::args::only_settings(&words, wrapped),
            "codex" => codex::args::only_settings(&told()),
            "opencode" => opencode::args::only_settings(&told()),
            _ => words.is_empty(),
        };
        Some(!only_settings)
    }
}

/// What to type before an agent's own name, so that the shell takes no alias of that name which
/// tells the agent more. One that we can't read stays, as does one that only starts it, also
/// through another program: they may hold a key, or a setting without which the agent doesn't find
/// the conversation. In PowerShell `command` is something else.
pub fn past(aliases: &[Alias], name: &str, app: &str, shell: &str) -> &'static str {
    let more = |alias: &Alias| alias.name == name && alias.does_more(app) == Some(true);
    let known = matches!(shell, "bash" | "zsh" | "fish");
    if known && aliases.iter().any(more) { "command " } else { "" }
}

/// What the shell's start script printed, and the end of its history.
pub fn read(shell: &str, printed: &str, history: &str) -> Vec<Alias> {
    let defined: HashMap<String, String> = defined(shell, printed)
        .into_iter()
        .filter(|(name, means)| usable(name) && !means.trim().is_empty())
        .collect();
    let uses = uses(shell, history, &defined);
    let mut all: Vec<Alias> = defined
        .iter()
        .map(|(name, means)| Alias {
            name: name.clone(),
            means: short(means, KEPT),
            uses: uses.get(name.as_str()).copied().unwrap_or(0),
            agent: starts_agent(means, &defined, 0),
        })
        .collect();
    all.sort_by(|a, b| b.uses.cmp(&a.uses).then_with(|| a.name.cmp(&b.name)));
    all.truncate(MOST);
    all
}

/// The buttons at a shell prompt, the most used first. Those that start an agent or are used most
/// go next to the Start buttons.
pub fn buttons(aliases: &[Alias]) -> Vec<PaletteCommand> {
    let mut often = 0;
    aliases
        .iter()
        .map(|alias| {
            let used = alias.uses >= USED && often < OFTEN && !alias.agent;
            often += usize::from(used);
            let id = format!("alias/{}", alias.name);
            let mut command = button(&id, &alias.name, &short(&alias.means, SHOWN), "");
            command.used = alias.uses;
            command.start = alias.agent || used;
            command
        })
        .collect()
}

/// Those that a new session can start with.
pub fn installed(aliases: &[Alias]) -> Vec<InstalledApp> {
    let buttons = buttons(aliases);
    aliases
        .iter()
        .zip(buttons)
        .filter(|(_, button)| button.start)
        .map(|(alias, button)| InstalledApp {
            id: button.id,
            name: button.name,
            new: false,
            agent: alias.agent,
            hint: button.hint,
        })
        .collect()
}

/// A name that can be typed as it is.
fn usable(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.chars().any(|c| c.is_whitespace() || c.is_control())
        // zsh defines these two itself.
        && !matches!(name, "run-help" | "which-command")
}

fn short(means: &str, most: usize) -> String {
    let line = means.split_whitespace().collect::<Vec<_>>().join(" ");
    let line: String = line.chars().filter(|c| !c.is_control()).collect();
    match line.char_indices().nth(most) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line,
    }
}

/// Names and what they stand for.
fn defined(shell: &str, printed: &str) -> Vec<(String, String)> {
    match shell {
        // `alias gs='git status'`, and `'it'\''s'` for a quote.
        "bash" => words(printed, false)
            .into_iter()
            .filter_map(|word| {
                let (name, means) = word.split_once('=')?;
                Some((name.to_owned(), means.to_owned()))
            })
            .collect(),
        // `abbr -a -- gco 'git checkout'`, and each alias as the function that it is. The bodies
        // of functions are indented.
        "fish" => printed
            .lines()
            .filter(|line| !line.starts_with(char::is_whitespace))
            .filter_map(|line| fish(&words(line, true)))
            .collect(),
        // Each ended by a zero byte.
        _ => {
            let parts: Vec<&str> = printed.split('\0').collect();
            let pairs = parts.chunks_exact(2).map(|pair| (pair[0], pair[1]));
            // Two that zsh has before anyone defines one.
            let own = pairs
                .filter(|&pair| !matches!(pair, ("run-help", "man") | ("which-command", "whence")));
            own.map(|(name, means)| (name.to_owned(), means.to_owned())).collect()
        }
    }
}

fn fish(line: &[String]) -> Option<(String, String)> {
    let (name, means) = match line.first()?.as_str() {
        // Ones that work anywhere in a line or compute what they stand for are no commands.
        "abbr"
            if line.iter().any(|word| {
                word == "anywhere"
                    || word == "--function"
                    || word == "--regex"
                    || word.starts_with("--set-cursor")
            }) =>
        {
            return None;
        }
        "abbr" => line.get(line.iter().position(|word| word == "--")? + 1..)?.split_first()?,
        // What older versions of fish print.
        "alias" => line.get(1..)?.split_first()?,
        "function" => {
            let name = line.get(1)?;
            let at = line.iter().position(|word| word == "--description")?;
            // `alias gs git\ status`, or with `=` when it was defined so.
            let means = line.get(at + 1)?.strip_prefix("alias ")?.strip_prefix(name.as_str())?;
            return Some((name.clone(), means.strip_prefix([' ', '='])?.to_owned()));
        }
        _ => return None,
    };
    Some((name.clone(), means.join(" ")))
}

/// The words of what a shell printed, without their quotes.
fn words(text: &str, fish: bool) -> Vec<String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(end) if c == end => quote = None,
            // In double quotes, and in the single quotes of fish, `\` keeps the quote and itself.
            Some(end) if c == '\\' && (end == '"' || fish) => {
                let next = chars.next_if(|&next| next == end || next == '\\' || next == '$');
                word.get_or_insert_default().push(next.unwrap_or(c));
            }
            Some(_) => word.get_or_insert_default().push(c),
            None if c == '\'' || c == '"' => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            None if c == '\\' => {
                if let Some(next) = chars.next().filter(|&next| next != '\n') {
                    word.get_or_insert_default().push(next);
                }
            }
            None if c.is_whitespace() => words.extend(word.take()),
            None => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    words
}

/// How often each name begins a command in the history.
fn uses<'a>(
    shell: &str,
    history: &str,
    names: &'a HashMap<String, String>,
) -> HashMap<&'a str, u32> {
    let mut uses = HashMap::new();
    for line in history.lines() {
        let line = match shell {
            // `: 1700000000:0;git status` when it keeps the times.
            "zsh" if line.starts_with(": ") => line.split_once(';').map_or(line, |(_, at)| at),
            "bash" if line.starts_with('#') => continue,
            "fish" => match line.strip_prefix("- cmd: ") {
                Some(line) => line,
                None => continue,
            },
            _ => line,
        };
        for (name, _) in begins(line).filter_map(|word| names.get_key_value(word)) {
            *uses.entry(name.as_str()).or_insert(0) += 1;
        }
    }
    uses
}

/// The words of a line that begin its commands: in `cd shop && claude` both. What stands in
/// quotes begins none.
pub fn begins(line: &str) -> impl Iterator<Item = &str> {
    let (mut quote, mut last) = (None, ' ');
    let ends = move |c: char| {
        let before = std::mem::replace(&mut last, c);
        match quote {
            Some(end) => {
                quote = quote.filter(|_| c != end);
                false
            }
            // Behind a backslash it is a letter of a name. The other signs are not looked at that
            // way: in PowerShell a folder can end in a backslash.
            None if (c == '\'' || c == '"') && before != '\\' => {
                quote = Some(c);
                false
            }
            None => matches!(c, ';' | '|' | '&' | '(' | ')'),
        }
    };
    line.split(ends).filter_map(|command| {
        command.split_whitespace().find(|word| !word.contains('=') && *word != "sudo")
    })
}

/// Whether this line starts an agent: the agent itself, a program named after it that runs it,
/// like `claude-wrapper`, or another alias that does.
fn starts_agent(means: &str, all: &HashMap<String, String>, depth: u32) -> bool {
    let mut words = words(means, false).into_iter();
    let mut skip = false;
    let program = words.find(|word| {
        // `env -u NAME` and the like, and settings in front of the command.
        if std::mem::take(&mut skip) {
            return false;
        }
        skip = word == "-u" || word == "--unset";
        let before = ["noglob", "nocorrect", "command", "builtin", "exec", "nice", "time", "nohup"];
        !(before.contains(&word.as_str())
            || matches!(word.as_str(), "env" | "npx" | "bunx")
            || word.starts_with('-')
            || word.contains('='))
    });
    let Some(program) = program else { return false };
    let name = program.rsplit(['/', '\\']).next().unwrap_or_default();
    let name = name.trim_end_matches(".exe").trim_end_matches(".cmd");
    if plugins::for_command(name).is_some_and(|app| app.program.agent)
        || ["claude", "codex", "opencode", "gemini", "aider"].iter().any(|at| name.contains(at))
    {
        return true;
    }
    depth < 3 && all.get(name).is_some_and(|means| starts_agent(means, all, depth + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_command_of_a_line_begins_with_a_word() {
        let begins = |line| begins(line).collect::<Vec<_>>().join(" ");
        assert_eq!(begins("clc"), "clc");
        assert_eq!(begins("cd ~/shop && FOO=1 clc --model opus; date"), "cd clc date");
        assert_eq!(begins("(cd ~/shop && clc)"), "cd clc");
        assert_eq!(begins("claude 'Why does make && cc main.c fail?'; date"), "claude date");
        assert_eq!(begins(r"cd ~/Sarah\'s\ shop && clc"), "cd clc");
        assert_eq!(begins(r"cd C:\shop\; clc"), "cd clc");
    }

    fn summary(aliases: &[Alias]) -> Vec<(&str, &str, u32, bool)> {
        aliases.iter().map(|a| (a.name.as_str(), a.means.as_str(), a.uses, a.agent)).collect()
    }

    /// Settings in front of a program that runs the agent, longer than a button shows.
    const CLC: &str = "noglob env -u ANTHROPIC_API_KEY SOME_TOOL_DEFER=1 SOME_TOOL_KEEPS_LOGS=1 \
                       claude-wrapper run --dangerously-skip-permissions";

    #[test]
    fn an_alias_that_only_starts_an_agent_is_told_apart() {
        let only_starts = |app: &str, means: &str| {
            let alias = Alias { name: "c".into(), means: means.into(), uses: 0, agent: true };
            alias.only_starts(app)
        };
        for (app, starts) in [
            ("claude", "claude"),
            ("claude", "claude --model haiku --permission-mode manual"),
            ("claude", "claude --add-dir ../a ../b --effort=high --debug --verbose"),
            (
                "claude",
                "env -u ANTHROPIC_API_KEY claude-wrapper run --dangerously-skip-permissions",
            ),
            ("claude", "claude-wrapper run --account work --model opus"),
            ("claude", "/opt/bin/claude --verbose"),
            ("codex", "codex -c model_reasoning_effort=high -m gpt --search"),
            ("codex", "codex-wrapper run --cd /w"),
            ("opencode", "opencode --model a/b --auto"),
        ] {
            assert!(only_starts(app, starts), "{starts}");
        }
        for (app, more) in [
            ("claude", "claude review"),
            ("claude", "claude --resume"),
            ("claude", "claude --resume=abc"),
            ("claude", "claude \"fix the tests\""),
            ("claude", "claude --permission-mode plan /review"),
            ("claude", "claude --dangerously-skip-permissions review"),
            ("claude", "claude-wrapper run /review"),
            ("claude", "claude-wrapper run --dangerously-skip-permissions /review"),
            ("claude", "claude --debug --continue"),
            ("claude", "claude -- review"),
            ("claude", "claude; clear"),
            ("claude", "cd ~/shop && claude"),
            ("claude", "claude --append-system-prompt-file a/very/long/path…"),
            ("claude", "codex"),
            ("claude", "c2"),
            ("codex", "codex resume --last"),
            ("codex", "codex -m gpt fork"),
            ("codex", "codex --search agents"),
            ("codex", "codex --search review"),
            ("codex", "codex --worktree"),
            // An old conversation keeps its permissions, and Codex takes no others from us.
            ("codex", "codex --yolo"),
            ("codex", "codex -c sandbox_mode=read-only"),
            ("opencode", "opencode -s ses_1"),
            ("opencode", "opencode --fork"),
            ("opencode", "opencode -p fix"),
            ("opencode", "opencode --auto mini"),
            ("opencode", "opencode mini"),
            ("opencode", "opencode sub"),
        ] {
            assert!(!only_starts(app, more), "{more}");
        }
        let zsh = format!("proj\0cd ~/work/claude-app\0clc\0{CLC}\0");
        let aliases = read("zsh", &zsh, "");
        let start = aliases.iter().filter(|alias| alias.agent && alias.only_starts("claude"));
        assert_eq!(start.map(|alias| alias.name.as_str()).collect::<Vec<_>>(), ["clc"]);
        // The button has room for its beginning.
        let hint = &buttons(&aliases)[0].hint;
        assert!(hint.ends_with('…') && hint.chars().count() == SHOWN + 1, "{hint}");
    }

    #[test]
    fn an_alias_of_the_agents_own_name_stays_unless_it_says_more() {
        // As the shell prints it, so that we judge what we would have kept.
        let past = |app: &str, means: &str, shell: &str| {
            let aliases = read("zsh", &format!("{app}\0{means}\0"), "");
            assert_eq!(aliases.len(), 1);
            past(&aliases, app, app, shell)
        };
        for shell in ["bash", "zsh", "fish"] {
            assert_eq!(past("codex", "codex --yolo", shell), "command ");
            assert_eq!(past("claude", "claude --continue", shell), "command ");
            assert_eq!(past("claude", "caffeinate -i claude -c", shell), "command ");
        }
        assert_eq!(past("codex", "codex.cmd --yolo @args", "powershell"), "");
        assert_eq!(past("codex", "codex.cmd --yolo @args", "pwsh"), "");
        for (app, stays) in [
            ("codex", "codex --search"),
            ("codex", "CODEX_HOME=\"$HOME/.codex-work\" codex"),
            ("codex", "codex -c model_reasoning_effort='high'"),
            ("claude", "CLAUDE_CONFIG_DIR=\"$HOME/.claude-work\" claude"),
            ("claude", "op run --env-file=.env -- claude"),
            ("claude", "aws-vault exec work -- claude"),
            ("claude", "caffeinate -i claude --dangerously-skip-permissions"),
            ("claude", CLC),
            ("claude", "source ~/.keys && claude"),
            // Another alias.
            ("claude", "clc"),
        ] {
            assert_eq!(past(app, stays, "zsh"), "", "{stays}");
        }
        assert_eq!(super::past(&[], "codex", "codex", "zsh"), "");
    }

    #[test]
    fn each_shells_aliases_and_their_use() {
        let zsh = "cw\0noglob env -u ANTHROPIC_API_KEY LOG=1 claude-wrapper run\0\
                   gs\0git status\0run-help\0man\0";
        let history = ": 1:0;gs\n: 2:0;cd x && gs\ncw\ngs --short | head\n";
        assert_eq!(
            summary(&read("zsh", zsh, history)),
            [
                ("gs", "git status", 3, false),
                ("cw", "noglob env -u ANTHROPIC_API_KEY LOG=1 claude-wrapper run", 1, true),
            ]
        );
        let bash = "alias gs='git status'\nalias say='echo it'\\''s done'\nalias c='claude'\n";
        assert_eq!(
            summary(&read("bash", bash, "#1700000000\nsay\n")),
            [
                ("say", "echo it's done", 1, false),
                ("c", "claude", 0, true),
                ("gs", "git status", 0, false)
            ]
        );
        let fish = "abbr -a -- gco 'git checkout'\nabbr -a --position anywhere -- L '| less'\n\
                    function cx --wraps='codex --search' --description 'alias cx codex --search'\n    \
                    alias no 'in a body'\nend\nfunction say --description 'alias say=echo it\\'s'\n";
        assert_eq!(
            summary(&read("fish", fish, "- cmd: gco main\n  when: 1\n")),
            [
                ("gco", "git checkout", 1, false),
                ("cx", "codex --search", 0, true),
                ("say", "echo it's", 0, false),
            ]
        );
    }

    #[test]
    fn what_goes_next_to_the_start_buttons() {
        let zsh = "a\0ls\0b\0pwd\0cc\0claude\0x\0echo\0y\0cc\0";
        let aliases = read("zsh", zsh, &"a\nb\n".repeat(3));
        let start: Vec<String> =
            buttons(&aliases).into_iter().filter(|b| b.start).map(|b| b.id).collect();
        assert_eq!(start, ["alias/a", "alias/b", "alias/cc", "alias/y"]);
    }
}
