// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What differs from shell to shell. Nothing else in `kr` knows a shell by its name: it asks a
//! [`Shell`]. The answers are pure, words in and words out, and none is asked for between a check
//! of the terminal and the keys that follow it.
//!
//! - `zsh.rs`, `bash.rs`, `fish.rs`, `sh.rs`, `powershell.rs`, `cmd.rs`: one shell each, its facts
//!   and what it reads in its own way.
//! - `other.rs`: those that we only know to be shells.
//! - `posix.rs`: how sh, zsh, bash and fish quote.
//! - `words.rs`: a line as its commands and their words.
//! - `block.rs`: whether a line is whole.
//! - `printed.rs`: the words of what a shell printed about its aliases.

mod bash;
mod block;
mod cmd;
mod fish;
mod other;
mod posix;
mod powershell;
mod printed;
#[cfg(test)]
mod quoting;
mod sh;
mod words;
mod zsh;

pub use words::{Split, Words};

use crate::system::{self, Program};

/// What our lines in a shell mark for us.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Marks {
    /// It has no lines of ours, on this system.
    None,
    /// Each prompt, and not when a command starts.
    Prompts,
    Commands,
}

/// What the main process has to know without asking.
pub struct Facts {
    pub id: &'static str,
    /// The programs that read the same words.
    pub kinds: &'static [&'static str],
    pub marks: Marks,
    /// A new window with it becomes a session by itself.
    pub joins: bool,
    /// Its own prompt never reads whole lines: where one is read, something else asks.
    pub edits: bool,
    /// What it asks with "(y/n)" is answered with Enter.
    pub answers_with_enter: bool,
    /// What stands before a word so that it isn't taken for an alias.
    pub past_alias: &'static str,
    /// Typed at its prompt, this puts what is on the line aside until the next prompt. No keyboard
    /// has the key. Empty: it has none.
    pub aside_keys: &'static str,
    /// It answers for a shell that has no answers of its own.
    pub answers_for_others: bool,
}

impl Facts {
    const NONE: Facts = Facts {
        id: "",
        kinds: &[],
        marks: Marks::None,
        joins: false,
        edits: false,
        answers_with_enter: false,
        past_alias: "",
        aside_keys: "",
        answers_for_others: false,
    };
}

/// An alias of the person's.
pub struct Alias {
    pub name: String,
    pub means: String,
    /// How often it begins a command in the history.
    pub used: u32,
    /// What it stands for, as commands.
    pub starts: Split,
}

/// What a shell answers in its own way. `kind` is the program's name.
trait Answers: Sync {
    fn facts(&self) -> &Facts;

    /// This word as the shell reads it back unchanged. A folder that somebody else named must not
    /// be read as a command.
    fn quote(&self, word: &str) -> String {
        posix::quote(word)
    }

    /// The words that start a program by its path.
    fn to_run(&self, program: &str) -> String {
        self.quote(program)
    }

    /// The line that goes to a folder.
    fn go_to(&self, _kind: &str, folder: &str) -> String {
        format!("cd {}", self.quote(folder))
    }

    /// What it says of a line that it didn't run.
    fn refused(&self, kind: &str, printed: &str) -> Option<String> {
        const REFUSES: [&str; 5] =
            ["syntax error", "parse error", "event not found", "unexpected", "unmatched"];
        printed::said(kind, printed).filter(|why| REFUSES.iter().any(|words| why.contains(words)))
    }

    /// The text goes on by design, so what is typed next is the rest of it.
    fn open(&self, text: &str) -> bool {
        block::open(text)
    }

    fn split(&self, line: &str) -> Split {
        words::split(line, &words::POSIX)
    }

    /// The person's aliases, from what the start script printed and the end of the history.
    fn aliases(&self, _printed: &str, _history: &str) -> Vec<Alias> {
        Vec::new()
    }
}

const ALL: [&dyn Answers; 6] =
    [&zsh::Zsh, &bash::Bash, &fish::Fish, &sh::Sh, &powershell::PowerShell, &cmd::Cmd];

#[derive(Clone)]
pub struct Shell {
    kind: String,
    answers: &'static dyn Answers,
}

/// Two programs that read the same words are the same shell.
impl PartialEq for Shell {
    fn eq(&self, other: &Shell) -> bool {
        self.id() == other.id()
    }
}

impl Shell {
    /// The shell that runs under this name, if it is one.
    pub fn called(name: &str) -> Option<Shell> {
        let kind = system::plain_name(name).to_ascii_lowercase();
        let has = |answers: &&'static dyn Answers| answers.facts().kinds.contains(&kind.as_str());
        let own = ALL.into_iter().find(has);
        let answers = own.or_else(|| other::ALL.iter().map(|it| it as _).find(has))?;
        Some(Shell { kind, answers })
    }

    /// The shell that this program is, if it is one.
    pub fn of(program: &Program) -> Option<Shell> {
        Shell::called(&program.name)
    }

    /// The shell of this name, or whichever answers for one that we don't know.
    pub fn reading(name: &str) -> Shell {
        Shell::called(name).unwrap_or_else(|| Shell { kind: name.to_owned(), answers: &other::ANY })
    }

    /// The person's own.
    pub fn login() -> Shell {
        let shell = system::login_shell();
        Shell::reading(&shell.file_name().unwrap_or_default().to_string_lossy())
    }

    pub fn facts(&self) -> &'static Facts {
        self.answers.facts()
    }

    /// What says which start files it reads, and so which aliases it knows.
    pub fn id(&self) -> &str {
        self.facts().id
    }

    /// The name of its program.
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// See [`Facts::aside_keys`].
    pub fn aside_keys(&self) -> &'static [u8] {
        match self.facts().aside_keys {
            "" => usual().facts().aside_keys.as_bytes(),
            keys => keys.as_bytes(),
        }
    }

    // From here on it is None where the shell's part of `kr` fails. Then nothing is typed.

    pub fn quote(&self, word: &str) -> Option<String> {
        Some(self.answers.quote(word))
    }

    /// The words that start a program, which may be a path.
    pub fn to_run(&self, program: &str) -> Option<String> {
        if plain(program) {
            return Some(program.to_owned());
        }
        Some(self.answers.to_run(program))
    }

    pub fn go_to(&self, folder: &str) -> Option<String> {
        Some(self.answers.go_to(&self.kind, folder))
    }

    pub fn refused(&self, printed: &str) -> Option<String> {
        self.answers.refused(&self.kind, printed)
    }

    pub fn open(&self, text: &str) -> bool {
        self.answers.open(text)
    }

    pub fn split(&self, line: &str) -> Split {
        self.answers.split(line)
    }

    /// What its start script printed, and the end of its history.
    pub fn aliases(&self, printed: &str, history: &str) -> Vec<Alias> {
        self.answers.aliases(printed, history)
    }
}

/// The one that answers for those without answers of their own.
fn usual() -> &'static dyn Answers {
    ALL.into_iter().find(|answers| answers.facts().answers_for_others).expect("one for each system")
}

/// Whether every shell reads a path or a word as it stands.
pub fn plain(text: &str) -> bool {
    text.chars().all(|c| c.is_ascii_alphanumeric() || "/._+-".contains(c))
}
