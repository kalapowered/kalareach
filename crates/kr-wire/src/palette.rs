// SPDX-License-Identifier: Apache-2.0

use serde::{Deserialize, Serialize};

/// One button of the command palette. The machine says what there is, the app orders it by use.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PaletteCommand {
    /// Stays the same between versions, because the app counts uses and keeps pins by it:
    /// "claude/model", "nano/save", "start/claude". "codex/skill/notes" is a skill of an app: it is
    /// in the row of buttons once it is pinned or used, and until then only in the whole list.
    ///
    /// Two words behind the "/" mean the same in every program, and stand first because they are
    /// offered for this moment only: "stop", and "save-open", which saves what the program has open
    /// and then takes the message that was refused with [`crate::Why::Held`]. If the person deletes
    /// that message, the app runs "forget" of the program in front, which has no button.
    pub id: String,
    /// "Model", "Save", "Start Claude Code".
    pub name: String,
    /// What it is in the terminal: "/model", "^O".
    #[serde(default)]
    pub hint: String,
    /// One name from a fixed list that the apps have pictures for. Empty for none.
    #[serde(default)]
    pub icon: String,
    pub does: Does,
    /// The order before the person has used anything. Lower comes first.
    #[serde(default)]
    pub order: u32,
    /// How often the person has used it already, as far as the machine knows, from the shell's
    /// history say. 0 when unknown.
    #[serde(default)]
    #[cfg_attr(feature = "uniffi", uniffi(default = 0))]
    pub used: u32,
    /// It goes next to the buttons that start a program.
    #[serde(default)]
    #[cfg_attr(feature = "uniffi", uniffi(default = false))]
    pub start: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "is", rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Does {
    /// Runs when it is tapped.
    Run,
    /// Shows these first and runs with the one that is picked.
    Pick {
        choices: Vec<PickChoice>,
        #[serde(default)]
        now: Option<String>,
    },
    /// Asks for a line of text first and runs with it.
    Fill { hint: String },
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PickChoice {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub detail: String,
}
