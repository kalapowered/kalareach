// SPDX-License-Identifier: Apache-2.0

use crate::Millis;
use serde::{Deserialize, Serialize};

/// One thing in a conversation. The machine sends it again with a higher `rev` when it changes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Item {
    pub id: String,
    pub rev: u64,
    /// Where it goes: items are shown in this order.
    pub place: u64,
    pub at: Millis,
    pub what: What,
    /// Where the links of a reply start, if it has some that name no folder: whoever follows one
    /// later may find the session somewhere else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub from: Option<String>,
}

/// Text fields marked "styled" may hold colour and weight as SGR escape sequences and nothing else.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "is", rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum What {
    /// What I said.
    Said {
        text: String,
        #[serde(default)]
        files: Vec<FileRef>,
        /// It waits in the queue until the agent is done with what it does now.
        #[serde(default)]
        queued: bool,
        /// It waited, and the agent was stopped before it took it. Nothing sends it unless the
        /// person says so, with the buttons "held/send" and "held/delete", whose value is this
        /// item's id. `queued` stays true.
        #[serde(default)]
        #[cfg_attr(feature = "uniffi", uniffi(default = false))]
        held: bool,
    },
    /// What the agent said, in Markdown.
    Wrote {
        text: String,
        /// More is coming.
        #[serde(default)]
        writing: bool,
    },
    /// The agent's thinking. Shown closed.
    Thought {
        text: String,
    },
    /// A command or a tool.
    Ran {
        /// The command line, or what the tool did: "Read Checkout.tsx".
        title: String,
        #[serde(default)]
        detail: String,
        state: RunState,
        /// The end of the output, styled.
        #[serde(default)]
        output: String,
        /// There is more output than that. Ask for it with `Output`.
        #[serde(default)]
        more: bool,
        #[serde(default)]
        exit: Option<i32>,
        #[serde(default)]
        took: Option<Millis>,
        /// The folder, when it isn't the one of the item before.
        #[serde(default)]
        folder: Option<String>,
        /// The picture of the row, by the names that buttons have. Empty for the plain one.
        #[serde(default)]
        #[cfg_attr(feature = "uniffi", uniffi(default = ""))]
        icon: String,
        /// The output is words to read, in Markdown, such as what one agent said to another. No
        /// program printed it. It has their start then, and not their end.
        #[serde(default)]
        #[cfg_attr(feature = "uniffi", uniffi(default = false))]
        words: bool,
    },
    Edited {
        file: FileRef,
        #[serde(default)]
        created: bool,
        #[serde(default)]
        added: u32,
        #[serde(default)]
        removed: u32,
        /// A unified diff.
        #[serde(default)]
        diff: String,
    },
    /// A file for me to open.
    File {
        file: FileRef,
    },
    /// A web app on the machine.
    Link {
        url: String,
        port: u16,
        #[serde(default)]
        title: String,
        /// Something still listens on that port.
        #[serde(default)]
        up: bool,
    },
    Plan {
        text: String,
    },
    Todo {
        entries: Vec<TodoEntry>,
    },
    /// A permission or a question in the flow of the conversation. When it is about one run of a
    /// tool, its item has that run's item id with "/ask" after it, and the two are shown as one line.
    Asked {
        ask: String,
        title: String,
        #[serde(default)]
        detail: String,
        /// Nothing while it is open.
        #[serde(default)]
        reply: Option<String>,
    },
    /// A line from KalaReach or the program: "Studio Mac restarted".
    Note {
        text: String,
        #[serde(default)]
        bad: bool,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum RunState {
    Running,
    Good,
    Failed,
    /// Denied, or stopped by a person.
    Stopped,
    /// It is open and waits for the person: an agent, an editor, a REPL, a shell over ssh.
    Open,
    #[serde(other)]
    Unknown,
}

/// A file on the machine.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct FileRef {
    pub path: String,
    pub name: String,
    #[serde(default)]
    pub size: u64,
    /// For example "image/png". Empty if we don't know.
    #[serde(default)]
    pub mime: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct TodoEntry {
    pub text: String,
    pub state: TodoState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum TodoState {
    Open,
    Doing,
    Done,
    #[serde(other)]
    Unknown,
}

/// The text of a full-screen program such as nano.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct ScreenText {
    /// "notes.md", when the program says it.
    pub title: String,
    /// The rows that matter, styled, without the program's own title and key rows.
    pub rows: Vec<String>,
    /// The cursor, counted in `rows` and in columns.
    pub cursor: Option<Spot>,
    /// A message or a prompt from the program: "Save modified buffer?".
    pub status: String,
    /// The rows, counted in `rows`, whose line goes on in the next one.
    pub wraps: Vec<u32>,
    /// It is a file that the person writes in, so a tap places the cursor and opens no address. An
    /// older machine leaves it out.
    #[cfg_attr(feature = "uniffi", uniffi(default = false))]
    pub edits: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Spot {
    pub row: u32,
    pub col: u32,
}
