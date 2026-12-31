// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What differs from shell to shell. Nothing here or elsewhere in `kr` knows a shell by its name:
//! the facts stand in the file of its plugin, and the plugin's code answers the rest. The answers
//! are pure, words in and words out, and none is asked for between a check of the terminal and the
//! keys that follow it. Where one fails, nothing is typed.

pub mod aliases;
#[cfg(windows)]
mod place;

pub use kr_plugin_api::call::Words;
pub use kr_plugin_api::manifest::{Button, Marks, Shell as Facts};

use crate::hold::Start;
use crate::plugins::{self, Plugin, module};
use crate::system::{self, Program};
use kr_plugin_api::Os;
use kr_plugin_api::call::{Alias, Answer, Call, Launch, StartFile};
use kr_plugin_api::manifest::OwnFile;
use std::collections::BTreeMap;
use std::ffi::OsStr;
#[cfg(windows)]
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};

#[cfg(windows)]
pub use place::own;

/// What a line would run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Split {
    pub commands: Vec<Words>,
    /// False where only the shell can tell what a word becomes, as with `$NAME`. What stands
    /// before a program doesn't count.
    pub sure: bool,
    /// What `<` and `>` read from and write to.
    pub files: Vec<String>,
}

impl Split {
    /// The names of its programs, with a space between them.
    pub fn programs(&self) -> String {
        self.commands.iter().filter_map(Words::name).collect::<Vec<_>>().join(" ")
    }

    /// Everything in it that can name a file.
    pub fn names(&self) -> Vec<String> {
        self.commands.iter().flat_map(|it| &it.words).chain(&self.files).cloned().collect()
    }
}

#[derive(Clone)]
pub struct Shell {
    /// The name of its program.
    kind: String,
    /// None: nobody knows this name.
    plugin: Option<Arc<Plugin>>,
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
        let plugin = plugins::for_shell(&kind)?;
        Some(Shell { kind, plugin: Some(plugin) })
    }

    /// The shell that this program is, if it is one.
    pub fn of(program: &Program) -> Option<Shell> {
        Shell::called(&program.name)
    }

    /// The shell of this name, or whichever answers for one that we don't know.
    pub fn reading(name: &str) -> Shell {
        Shell::called(name).unwrap_or_else(|| Shell { kind: name.to_owned(), plugin: None })
    }

    /// The one that answers for those without code of their own.
    pub fn usual() -> Option<Shell> {
        let plugin = usual()?;
        let kind = plugin.shell.as_ref()?.kinds.first()?.name.clone();
        Some(Shell { kind, plugin: Some(plugin) })
    }

    /// Every one with code of its own, under each of its names.
    pub fn all() -> Vec<Shell> {
        let mut all = Vec::new();
        for plugin in plugins::all().iter().filter(|plugin| plugin.interface.is_some()) {
            for kind in plugin.shell.iter().flat_map(|shell| &shell.kinds) {
                all.push(Shell { kind: kind.name.clone(), plugin: Some(plugin.clone()) });
            }
        }
        all
    }

    /// Those, each under one name.
    pub fn one_of_each() -> Vec<Shell> {
        let mut all = Shell::all();
        all.dedup();
        all
    }

    /// The person's own.
    pub fn login() -> Shell {
        let shell = system::login_shell();
        Shell::reading(&shell.file_name().unwrap_or_default().to_string_lossy())
    }

    pub fn facts(&self) -> &Facts {
        static NONE: LazyLock<Facts> = LazyLock::new(Facts::default);
        self.plugin.as_ref().and_then(|plugin| plugin.shell.as_ref()).unwrap_or(&NONE)
    }

    /// What says which start files it reads, and so which aliases it knows. One file names several
    /// that we have no code for, and they have nothing else in common.
    pub fn id(&self) -> &str {
        self.with_code().map_or(&self.kind, |plugin| &plugin.id)
    }

    /// Where its program is.
    #[cfg(windows)]
    pub fn program(&self) -> Option<PathBuf> {
        place::find(self.facts().kinds.iter().find(|kind| kind.name == self.kind)?)
    }

    /// The name of its program.
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// What a person calls it. Windows has names for its windows, elsewhere it is the program's.
    pub fn name(&self) -> &str {
        let mut kinds = self.facts().kinds.iter().filter(|_| cfg!(windows));
        let kind = kinds.find(|kind| kind.name == self.kind);
        kind.map(|kind| &*kind.title).filter(|title| !title.is_empty()).unwrap_or(&self.kind)
    }

    /// The keys of its own that a phone gets at its prompt.
    pub fn buttons(&self) -> &[Button] {
        self.plugin.as_ref().map_or(&[], |plugin| &plugin.buttons)
    }

    /// What our lines in it mark for us on this system.
    pub fn marks(&self) -> Marks {
        let facts = self.facts();
        if facts.marks_not_on.contains(&plugins::here()) { Marks::None } else { facts.marks }
    }

    /// A new window with it becomes a session by itself.
    pub fn joins(&self) -> bool {
        self.facts().joins && self.marks() != Marks::None
    }

    /// Typed at its prompt, this puts what is on the line aside until the next prompt. No keyboard
    /// has the key.
    pub fn aside_keys(&self) -> Vec<u8> {
        self.keys(|facts| &facts.aside_keys)
    }

    /// Typed at its prompt after a Stop, this throws away what was typed there.
    pub fn wipe_keys(&self) -> Vec<u8> {
        self.keys(|facts| &facts.wipe_keys)
    }

    fn keys(&self, of: impl Fn(&Facts) -> &BTreeMap<String, String>) -> Vec<u8> {
        let system = match plugins::here() {
            Os::Mac => "mac",
            Os::Linux => "linux",
            Os::Windows => "windows",
        };
        let keys = |facts: &Facts| of(facts).get(system).cloned();
        let usual = || keys(usual()?.shell.as_ref()?);
        keys(self.facts()).or_else(usual).unwrap_or_default().into_bytes()
    }

    pub fn quote(&self, word: &str) -> Option<String> {
        self.text(Call::Quote { shell: self.kind.clone(), word: word.to_owned() })
    }

    /// The same for a script, which then runs without the engine around it.
    pub fn quote_in_script(&self, word: &str) -> Option<String> {
        let call = Call::Quote { shell: self.kind.clone(), word: word.to_owned() };
        text(module::ask_inside(&self.answers()?, &call)?)
    }

    /// The words that start a program, which may be a path.
    pub fn to_run(&self, program: &str) -> Option<String> {
        if plain(program) {
            return Some(program.to_owned());
        }
        self.text(Call::ToRun { shell: self.kind.clone(), program: program.to_owned() })
    }

    pub fn go_to(&self, folder: &str) -> Option<String> {
        self.text(Call::GoTo { shell: self.kind.clone(), folder: folder.to_owned() })
    }

    /// The line with the names in it as people read them.
    pub fn shown(&self, line: &str) -> String {
        let call = || Call::Shown { shell: self.kind.clone(), line: line.to_owned() };
        // Without one, no name is written in numbers.
        let shown = line.contains('$').then(|| self.text(call())).flatten();
        shown.unwrap_or_else(|| line.to_owned())
    }

    /// What it says of a line that it didn't run.
    pub fn refused(&self, printed: &str) -> Option<String> {
        let call = Call::Refused { shell: self.kind.clone(), printed: printed.to_owned() };
        match self.ask(call)? {
            Answer::Maybe { text } => text,
            _ => None,
        }
    }

    /// How a session starts it, where it isn't started as any program is.
    pub fn launch(&self, start: &Start) -> Option<Launch> {
        if !self.facts().launch.contains(&plugins::here()) {
            return None;
        }
        let variable = |name: &String| {
            let (_, value) = start.env.iter().find(|(had, _)| same_variable(had, name))?;
            Some((name.clone(), value.to_str()?.to_owned()))
        };
        let call = Call::Launch {
            os: plugins::here(),
            session: start.session.clone(),
            path: start.shell.to_str()?.to_owned(),
            login: start.login,
            env: self.facts().env.iter().filter_map(variable).collect(),
        };
        match self.ask(call)? {
            Answer::Launch(launch) => Some(launch),
            _ => None,
        }
    }

    /// The text goes on by design, so what is typed next is the rest of it. None: nobody knows, so
    /// nothing is typed.
    pub fn open(&self, text: &str) -> Option<bool> {
        match self.ask(Call::Open { shell: self.kind.clone(), text: text.to_owned() })? {
            Answer::Yes { yes } => Some(yes),
            _ => None,
        }
    }

    pub fn split(&self, line: &str) -> Split {
        let call = Call::Split { shell: self.kind.clone(), line: line.to_owned() };
        match self.ask(call) {
            Some(Answer::Split { commands, sure, files }) => Split { commands, sure, files },
            // The program that it starts is still told by its first word.
            _ => {
                let words = line.split_whitespace().map(str::to_owned).collect();
                let commands = vec![Words { words, program: Some(0) }];
                Split { commands, ..Split::default() }
            }
        }
    }

    /// The person's aliases, from what its start script printed and the end of its history. None:
    /// they couldn't be read.
    pub fn aliases(&self, printed: String, history: String) -> Option<Vec<Alias>> {
        if self.with_code().is_none() {
            return Some(Vec::new());
        }
        match self.ask(Call::Aliases { shell: self.kind.clone(), printed, history })? {
            Answer::Aliases { aliases } => Some(aliases),
            _ => None,
        }
    }

    /// The start files that get our line, and what says that a person uses this shell.
    pub fn start_files(
        &self,
        folders: BTreeMap<String, String>,
        env: BTreeMap<String, String>,
    ) -> Option<(Vec<StartFile>, Vec<String>)> {
        let (shell, os) = (self.kind.clone(), plugins::here());
        // They are written as they are, and a line end in one would be a line of its own.
        let ends = |file: &StartFile| {
            file.ends.as_deref().is_none_or(|ends| matches!(ends, "\n" | "\r\n"))
        };
        let plain = |file: &StartFile| {
            let mut texts = file.paths.iter().chain([&file.line]).chain(&file.made);
            !texts.any(|text| text.contains(char::is_control)) && ends(file)
        };
        match self.ask(Call::StartFiles { shell, os, folders, env })? {
            Answer::StartFiles { files, signs } => {
                files.iter().all(plain).then_some((files, signs))
            }
            // It has none.
            Answer::Unknown => Some((vec![], vec![])),
            _ => None,
        }
    }

    /// The line that reads a start file again. `file` is a word already.
    pub fn read_again(&self, file: &str) -> Option<String> {
        self.text(Call::ReadAgain { shell: self.kind.clone(), file: file.to_owned() })
    }

    /// The scripts that our line loads on this system, each with its text.
    pub fn scripts(&self) -> Vec<(&OwnFile, &'static str)> {
        let files = self.with_code().map_or(&[][..], |plugin| kr_plugins::files(&plugin.id));
        let text = |from: &str| files.iter().find(|(name, _)| *name == from).map(|(_, text)| *text);
        let here =
            self.facts().scripts.iter().filter(|file| !file.not_on.contains(&plugins::here()));
        here.filter_map(|file| Some((file, text(&file.from)?))).collect()
    }

    /// Words to be typed. A control character in them would be a key.
    fn text(&self, call: Call) -> Option<String> {
        text(self.ask(call)?)
    }

    /// Asks its own code, or that of the one that answers for those without.
    fn ask(&self, call: Call) -> Option<Answer> {
        let id = self.answers()?;
        match call {
            // What it says runs without the engine around it: from the person's start files, or as
            // the shell itself.
            Call::StartFiles { .. } | Call::Launch { .. } => module::ask_inside(&id, &call),
            _ => module::ask(&id, &call),
        }
    }

    fn answers(&self) -> Option<String> {
        self.with_code().or(usual().as_ref()).map(|plugin| plugin.id.clone())
    }

    fn with_code(&self) -> Option<&Arc<Plugin>> {
        self.plugin.as_ref().filter(|plugin| plugin.interface.is_some())
    }
}

/// A line end or another key in it would do something by itself.
fn text(answer: Answer) -> Option<String> {
    match answer {
        Answer::Text { text } if !text.contains(char::is_control) => Some(text),
        _ => None,
    }
}

/// The one that answers for those without code of their own.
fn usual() -> Option<Arc<Plugin>> {
    let answers = |shell: &Facts| shell.answers_for_others.contains(&plugins::here());
    plugins::all().iter().find(|one| one.shell.as_ref().is_some_and(answers)).cloned()
}

/// The programs that are shells.
pub fn names() -> Vec<String> {
    let all = plugins::all();
    let shells = all.iter().filter_map(|plugin| plugin.shell.as_ref());
    shells.flat_map(|shell| &shell.kinds).map(|kind| kind.name.clone()).collect()
}

/// Windows doesn't mind how a variable's name is written.
pub fn same_variable(one: &OsStr, other: &str) -> bool {
    one == other || cfg!(windows) && one.eq_ignore_ascii_case(other)
}

/// Whether every shell reads a path or a word as it stands.
pub fn plain(text: &str) -> bool {
    text.chars().all(|c| c.is_ascii_alphanumeric() || "/._+-".contains(c))
}

#[cfg(test)]
mod tests {
    use super::Shell;

    #[test]
    fn a_shell_says_which_questions_are_read_as_a_line() {
        let line = |shell: &str, question: &str| {
            let shell = Shell::called(shell).expect("a shell");
            shell.facts().answers_with_enter.include(question)
        };
        assert!(line("cmd", "Go on (y/n)?"));
        assert!(line("cmd", "Terminate batch job (Y/N)?"));
        assert!(!line("cmd", "Go on (y/n) [Y,N]?"));
        assert!(!line("cmd", "What is your name?"));
        assert!(!line("pwsh", "Go on (y/n)?"));
    }
}
