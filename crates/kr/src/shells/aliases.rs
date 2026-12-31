// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The person's own shortcuts: the aliases that their shell knows, how often their history says
//! they use each, and the buttons for them.

use crate::hub::buttons::button;
use crate::plugins::{self, command_name, module};
use crate::shells::Shell;
use crate::{paths, system};
use kr_wire::{InstalledApp, PaletteCommand};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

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
    pub fn only_starts(&self, app: &str, shell: &Shell) -> bool {
        self.does_more(app, shell) == Some(false)
    }

    /// Whether it says something to this agent or picks a conversation. None where we can't tell.
    fn does_more(&self, app: &str, shell: &Shell) -> Option<bool> {
        // Words typed behind it reach the agent. In `claude ;` or `claude # mine` they don't.
        const BEHIND: &str = "behind";
        let mut split = shell.split(&format!("{} {BEHIND}", self.means));
        // One that is cut short may have more.
        let [only] = split.commands.as_mut_slice() else { return None };
        if self.means.ends_with('…') || only.words.pop()? != BEHIND {
            return None;
        }
        let agent = plugins::with_id(app)?;
        let mut words = only.command().iter().map(String::as_str);
        let is_it =
            |word: &&str| !word.contains('=') && plugins::named_after(command_name(word), &agent);
        let program = command_name(words.find(is_it)?);
        let words: Vec<&str> = words.collect();
        // `claude review` says something to it, and `claude-wrapper run` doesn't.
        let wrapped = plugins::for_command(program).is_none_or(|one| one.id != agent.id);
        let only_sets = match module::with_id(app) {
            Some(module) => module.only_sets(&words, wrapped),
            // The first words are the wrapper's.
            None => words.iter().all(|word| wrapped && !word.starts_with(['-', '/'])),
        };
        match only_sets {
            // Also with a word that only the shell can tell, as in `--model opus[1m]`.
            true => Some(false),
            false => split.sure.then_some(true),
        }
    }
}

/// What to type before an agent's own name, so that the shell takes no alias of that name which
/// tells the agent more. One that we can't read stays, as does one that only starts it, also
/// through another program: they may hold a key, or a setting without which the agent doesn't find
/// the conversation.
pub fn past(aliases: &[Alias], name: &str, app: &str, shell: &Shell) -> String {
    let more = |alias: &Alias| alias.name == name && alias.does_more(app, shell) == Some(true);
    if aliases.iter().any(more) { shell.facts().past_alias.clone() } else { String::new() }
}

/// What the shell's start script printed, and the end of its history.
pub fn read(shell: &Shell, printed: String, history: String) -> Option<Vec<Alias>> {
    let defined = shell.aliases(printed, history)?;
    let usable: Vec<_> = defined
        .into_iter()
        .filter(|alias| usable(&alias.name) && !alias.means.trim().is_empty())
        .collect();
    let starts: HashMap<_, _> =
        usable.iter().map(|alias| (alias.name.as_str(), &alias.starts[..])).collect();
    let mut all: Vec<Alias> = usable
        .iter()
        .map(|alias| Alias {
            name: alias.name.clone(),
            means: short(&alias.means, KEPT),
            uses: alias.used,
            agent: starts_agent(&alias.starts, &starts, 0),
        })
        .collect();
    all.sort_by(|a, b| b.uses.cmp(&a.uses).then_with(|| a.name.cmp(&b.name)));
    all.truncate(MOST);
    Some(all)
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
}

fn short(means: &str, most: usize) -> String {
    let line = means.split_whitespace().collect::<Vec<_>>().join(" ");
    let line: String = line.chars().filter(|c| !c.is_control()).collect();
    match line.char_indices().nth(most) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line,
    }
}

/// Whether this line starts an agent: the agent itself, a program named after it that runs it,
/// like `claude-wrapper`, or another alias that does.
fn starts_agent(line: &[String], all: &HashMap<&str, &[String]>, depth: u32) -> bool {
    let Some(program) = plugins::led(line).first() else { return false };
    let name = program.rsplit(['/', '\\']).next().unwrap_or_default();
    plugins::named_after_agent(name)
        || depth < 3 && all.get(name).is_some_and(|line| starts_agent(line, all, depth + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(shell: &str, printed: &str, history: &str) -> Vec<Alias> {
        let shell = Shell::called(shell).unwrap();
        super::read(&shell, printed.to_owned(), history.to_owned()).unwrap()
    }

    fn summary(aliases: &[Alias]) -> Vec<(&str, &str, u32, bool)> {
        aliases.iter().map(|a| (a.name.as_str(), a.means.as_str(), a.uses, a.agent)).collect()
    }

    /// Settings in front of a program that runs the agent, longer than a button shows.
    const WRAPPED: &str = "noglob env -u ANTHROPIC_API_KEY SOME_TOOL_DEFER=1 SOME_TOOL_KEEPS_LOGS=1 \
                       claude-wrapper run --dangerously-skip-permissions";

    #[test]
    fn an_alias_that_only_starts_an_agent_is_told_apart() {
        let only_starts = |app: &str, means: &str| {
            let alias = Alias { name: "c".into(), means: means.into(), uses: 0, agent: true };
            alias.only_starts(app, &Shell::reading("zsh"))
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
            // Their commands have another name than their plugins, or they have no module.
            ("cursor", "cursor-agent"),
            ("gemini", "gemini-wrapper run"),
            // What the shell makes of a word doesn't matter where the word only sets something.
            ("claude", "claude --model opus[1m]"),
            ("claude", "claude --settings $HOME/work.json"),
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
            ("claude", "claude ;"),
            ("claude", "claude # mine"),
            ("claude", "claude 2>"),
            ("claude", "claude $ASK"),
            ("claude", "claude --model opus[1m] $ASK"),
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
            ("cursor", "cursor-agent \"fix the tests\""),
            ("gemini", "gemini-wrapper run --yolo"),
        ] {
            assert!(!only_starts(app, more), "{more}");
        }
        let zsh = format!("proj\0cd ~/work/claude-app\0ai\0{WRAPPED}\0");
        let aliases = read("zsh", &zsh, "");
        let start = aliases
            .iter()
            .filter(|alias| alias.agent && alias.only_starts("claude", &Shell::reading("zsh")));
        assert_eq!(start.map(|alias| alias.name.as_str()).collect::<Vec<_>>(), ["ai"]);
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
            past(&aliases, app, app, &Shell::reading(shell))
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
            ("claude", WRAPPED),
            ("claude", "source ~/.keys && claude"),
            // Another alias.
            ("claude", "ai"),
        ] {
            assert_eq!(past(app, stays, "zsh"), "", "{stays}");
        }
        assert_eq!(super::past(&[], "codex", "codex", &Shell::reading("zsh")), "");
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
