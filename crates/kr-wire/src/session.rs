// SPDX-License-Identifier: Apache-2.0

use crate::{Millis, PaletteCommand};
use serde::{Deserialize, Serialize};

/// The machine as its phones see it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Machine {
    /// Its public key, in the text form that iroh uses.
    pub id: String,
    pub name: String,
    pub os: Os,
    /// For example "macOS 27.2" or "Ubuntu 26.04".
    pub system: String,
    /// Version of `kr`, for example "0.1.4".
    pub version: String,
    /// The person's home folder, so the app can show `~`.
    pub home: String,
    /// False on a server without a screen, where a session can't open a window.
    #[serde(default)]
    pub can_show_windows: bool,
    /// An update is ready or being installed.
    #[serde(default)]
    pub updating: bool,
    #[serde(default)]
    pub settings: MachineSettings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Os {
    Mac,
    Linux,
    Windows,
    #[serde(other)]
    Other,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct MachineSettings {
    /// Keep a laptop awake on battery too, so that a phone can reach it. Off unless the person
    /// asks for it. On mains power it stays awake without this.
    pub awake_on_battery: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct TermSize {
    pub cols: u16,
    pub rows: u16,
}

/// One terminal.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Session {
    pub id: String,
    /// What to call it: "Claude Code", "nano", "cargo build", or the shell's name.
    pub title: String,
    /// The program in front, if we know it: "claude", "codex", "nano", "shell".
    #[serde(default)]
    pub app: Option<String>,
    /// Goes up when another program comes in front. What a phone sends names the one it meant.
    #[serde(default)]
    pub front: u64,
    /// The folder it is in, as a full path.
    pub folder: String,
    pub state: SessionState,
    /// One line about what it is doing now, without what the title says already.
    #[serde(default)]
    pub line: String,
    pub kind: SessionKind,
    /// A window on the machine's screen shows it.
    #[serde(default)]
    pub window: bool,
    pub size: TermSize,
    pub started: Millis,
    /// When something last happened in it.
    pub active: Millis,
    /// The commands for the program in front.
    #[serde(default)]
    pub commands: Vec<PaletteCommand>,
    /// The program in front works and takes more text: "queue" and "now" both make sense.
    #[serde(default)]
    pub can_queue: bool,
    /// A quiet second line that tells it apart: the last command of an idle shell, or of an agent that
    /// isn't working the question that its reply ended on, or the start of the last message to it.
    #[serde(default)]
    #[cfg_attr(feature = "uniffi", uniffi(default = ""))]
    pub detail: String,
    /// The program in front asks for a password: what is typed doesn't show. It is the number of
    /// this question, which [`Call::Password`](crate::Call) names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub password: Option<Millis>,
    /// The program in front takes attached files that a message doesn't name: an agent, or nano.
    #[serde(default)]
    #[cfg_attr(feature = "uniffi", uniffi(default = false))]
    pub takes_files: bool,
    /// Whether the terminal that the program in front was told about is dark. Terminal is drawn that
    /// way, or by the phone's own look if nobody knows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub dark: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "is", rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum SessionState {
    /// A prompt, or an agent that waits for me to say something.
    Idle,
    Working {
        since: Millis,
    },
    /// A permission, a question, or a dialog that only the terminal can answer.
    NeedsYou {
        since: Millis,
    },
    /// Finished, and I haven't looked at it since.
    Finished {
        at: Millis,
        #[serde(default)]
        failed: bool,
    },
    #[serde(other)]
    Unknown,
}

/// How Conversation shows the session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum SessionKind {
    /// Commands and their output.
    Shell,
    /// Messages with an agent.
    Agent,
    /// The text of a full-screen program, with its cursor.
    Screen,
    #[serde(other)]
    Unknown,
}

/// A program on the machine that a session can start with.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct InstalledApp {
    /// "claude", "codex", "opencode", "nano", "docker".
    pub id: String,
    /// "Claude Code".
    pub name: String,
    /// It is new on this machine and the person hasn't seen that yet.
    #[serde(default)]
    pub new: bool,
    /// A coding agent, so it comes before nano.
    #[serde(default)]
    pub agent: bool,
    /// A few words about it for its button, or empty.
    #[serde(default)]
    #[cfg_attr(feature = "uniffi", uniffi(default = ""))]
    pub hint: String,
}

/// Somebody who can control this machine.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Phone {
    /// The id of its pairing. Pairing again gives a new one.
    pub id: String,
    /// "Riley's iPhone".
    pub name: String,
    pub paired: Millis,
    #[serde(default)]
    pub seen: Option<Millis>,
    /// It is connected now.
    #[serde(default)]
    pub here: bool,
    /// It is the one that asks.
    #[serde(default)]
    pub this: bool,
}
