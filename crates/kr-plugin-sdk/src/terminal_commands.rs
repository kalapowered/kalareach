//! The commands an agent takes at its own terminal, as a connector table declares them.
//!
//! An agent that runs in a terminal reads some lines as commands of its own, each spelled with a
//! marker at the start of the line. A table's `terminal_commands` member lists the ones that its
//! publisher has run against the build the table is qualified for. The list describes commands. It
//! registers no operation, grants nothing and writes nothing to a terminal: a host that reads it
//! shows a person what the agent takes, and the person types it at the agent's own screen.
//!
//! Each entry is a name and a summary:
//!
//! * the name is one token, spelled without the marker, with no white space and no control
//!   character, so that a name never holds an Enter or a second line;
//! * the summary is the package format's summary text, which has its own limit and its own list of
//!   characters it refuses;
//! * no two entries have one name, and the list holds at most [`MAX_TERMINAL_COMMANDS`].
//!
//! A table that does not state the member means what it meant before: the package declares no
//! commands.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::acp::REQUIRED_TEXT_PREFIXES;
use crate::text::{Summary, is_forbidden_text_char};

/// The SDK version the `terminal_commands` member of a connector table arrived at: the first
/// release that has it. A package that states one declares an `sdk_range` that admits no earlier
/// version.
pub const ARRIVAL: &str = "0.1.14";

/// The most commands the member may list.
pub const MAX_TERMINAL_COMMANDS: usize = 64;

/// The most characters a command's name may hold.
pub const MAX_NAME_CHARS: usize = 64;

/// One command that an agent takes at its own terminal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct TerminalCommand {
    /// The command's name, without its marker: one token of at most 64 characters, with no marker
    /// (`/` or `$`), no white space and no control character.
    pub name: String,
    /// What the command does, in the package format's summary text.
    pub summary: Summary,
}

/// What is wrong with a table's list of terminal commands, each problem as a sentence that begins
/// "the terminal_commands member".
///
/// One list for the package check, the worker and any reader of the member, so that a table that
/// passes the check is one the host can show.
#[must_use]
pub fn problems(commands: &[TerminalCommand]) -> Vec<String> {
    let mut problems = Vec::new();
    if commands.is_empty() {
        problems.push(
            "the terminal_commands member lists no command; a table that declares none leaves the \
             member out"
                .to_owned(),
        );
    }
    if commands.len() > MAX_TERMINAL_COMMANDS {
        problems.push(format!(
            "the terminal_commands member lists {} commands, over the limit of \
             {MAX_TERMINAL_COMMANDS}",
            commands.len()
        ));
    }
    let mut names = BTreeSet::new();
    for command in commands {
        if let Some(problem) = name_problem(&command.name) {
            problems.push(format!(
                "the terminal_commands member names the command {:?}, {problem}",
                command.name
            ));
        }
        if !names.insert(command.name.as_str()) {
            problems.push(format!(
                "the terminal_commands member lists the command {:?} twice",
                command.name
            ));
        }
    }
    problems
}

/// What is wrong with one command's name, where something is.
fn name_problem(name: &str) -> Option<String> {
    if name.is_empty() {
        return Some("which is empty".to_owned());
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Some(format!(
            "which is over the limit of {MAX_NAME_CHARS} characters"
        ));
    }
    if let Some(character) = name.chars().find(|character| character.is_control()) {
        return Some(format!(
            "which holds the control character U+{:04X}",
            u32::from(character)
        ));
    }
    if let Some(character) = name.chars().find(|character| character.is_whitespace()) {
        return Some(format!(
            "which holds the white space U+{:04X}",
            u32::from(character)
        ));
    }
    if let Some(character) = name
        .chars()
        .find(|character| is_forbidden_text_char(*character))
    {
        return Some(format!(
            "which holds the hidden character U+{:04X}",
            u32::from(character)
        ));
    }
    REQUIRED_TEXT_PREFIXES
        .iter()
        .find(|marker| name.contains(**marker))
        .map(|marker| format!("which holds the marker {marker}, and a name is written without it"))
}
