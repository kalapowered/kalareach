//! A connector lists terminal slash commands for the page to display.
//! The page supplies the slash. Names are unique by exact byte comparison.
//! Omit the list when the package declares no commands.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::acp::REQUIRED_TEXT_PREFIXES;
use crate::text::{Summary, is_forbidden_text_char};

/// The SDK version the `terminal_commands` member of a connector table arrived at: the first
/// release that has it. A package that states one declares an `sdk_range` that admits no earlier
/// version.
pub const ARRIVAL: &str = "0.1.14";

/// Maximum size of the compact JSON array in bytes.
pub const MAX_LIST_BYTES: usize = 65_536;

/// The most commands the member may list.
pub const MAX_TERMINAL_COMMANDS: usize = 64;

/// The most characters a command's name may hold.
pub const MAX_NAME_CHARS: usize = 64;

/// One command that an agent takes at its own terminal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct TerminalCommand {
    /// Use 1 to 64 printable ASCII characters. Exclude spaces, slashes and dollar signs.
    #[schemars(length(min = 1, max = 64), regex(pattern = "^[!-#%-.0-~]+$"))]
    pub name: String,
    /// What the command does, in the package format's summary text.
    pub summary: Summary,
}

// A derived struct also accepts positional arrays. Pass only maps to the derived
// reader so that every accepted member has the same key the arrival check reads.
impl<'de> Deserialize<'de> for TerminalCommand {
    fn deserialize<D: serde::Deserializer<'de>>(reader: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(remote = "TerminalCommand", deny_unknown_fields)]
        struct Fields {
            name: String,
            summary: Summary,
        }

        struct Object;
        impl<'de> serde::de::Visitor<'de> for Object {
            type Value = TerminalCommand;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a terminal command object")
            }

            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                map: M,
            ) -> Result<Self::Value, M::Error> {
                Fields::deserialize(serde::de::value::MapAccessDeserializer::new(map))
            }
        }

        reader.deserialize_map(Object)
    }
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
    if serde_json::to_writer(ByteLimit::default(), commands).is_err() {
        problems.push(format!(
            "the terminal_commands member exceeds {MAX_LIST_BYTES} bytes of compact JSON"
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
    if !name.is_ascii() {
        return Some("which contains a non-ASCII character".to_owned());
    }
    REQUIRED_TEXT_PREFIXES
        .iter()
        .find(|marker| name.contains(**marker))
        .map(|marker| format!("which holds the marker {marker}, and a name is written without it"))
}

#[derive(Default)]
struct ByteLimit(usize);

impl std::io::Write for ByteLimit {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.len() > MAX_LIST_BYTES - self.0 {
            return Err(std::io::ErrorKind::FileTooLarge.into());
        }
        self.0 += buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(crate) fn read_list<'de, D: serde::Deserializer<'de>>(
    reader: D,
) -> Result<Option<Vec<TerminalCommand>>, D::Error> {
    Vec::deserialize(reader).map(Some)
}
