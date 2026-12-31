// SPDX-License-Identifier: Apache-2.0

use crate::Millis;
use serde::{Deserialize, Serialize};

/// Something that a program waits for a person to decide.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Ask {
    /// Never used again for another ask, so an old answer can't hit a new question.
    pub id: String,
    pub session: String,
    /// "claude", with its name "Claude Code".
    pub app: String,
    pub app_name: String,
    pub folder: String,
    pub since: Millis,
    pub what: AskWhat,
    /// What `what` shows is not all that would happen: it was cut, or it holds characters that
    /// don't show. Nobody can allow what they can't read, so there is no Allow then.
    #[serde(default)]
    #[cfg_attr(feature = "uniffi", uniffi(default = false))]
    pub partly_shown: bool,
    /// It changes a file outside the session's folder, or one that something runs by itself. Allow
    /// comes on only once the whole change was on the screen.
    #[serde(default)]
    #[cfg_attr(feature = "uniffi", uniffi(default = false))]
    pub see_first: bool,
    /// How much it changes in files: "48 lines added, 6 removed". Empty for anything else.
    #[serde(default)]
    #[cfg_attr(feature = "uniffi", uniffi(default = ""))]
    pub changed: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "is", rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum AskWhat {
    Permission {
        /// "Run a command", "Edit a file", "Open a web page".
        title: String,
        /// Exactly what it wants to do: the command, the path, the address.
        detail: String,
        #[serde(default)]
        detail_is: DetailIs,
        /// The agent's own words about it, if it gave any.
        #[serde(default)]
        why: Option<String>,
        #[serde(default)]
        diff: Option<String>,
        /// The ways to say "and don't ask me again" that the agent offers.
        #[serde(default)]
        always: Vec<Choice>,
    },
    Question {
        questions: Vec<Question>,
    },
    /// Something in the terminal waits for a key, and no hook or interface of the program says
    /// what. A phone shows the piece of the screen as it is, and can press keys on it.
    InTerminal {
        /// What waits, in a few words. Empty if nothing is known but that a key is waited for.
        text: String,
        /// That piece of the screen, line by line. Empty if only the terminal can answer.
        #[serde(default)]
        #[cfg_attr(feature = "uniffi", uniffi(default = []))]
        rows: Vec<String>,
        /// The keys to offer: "up", "down", "left", "right", "enter", "esc", "tab", "space", or one
        /// character such as "1" or "y".
        #[serde(default)]
        #[cfg_attr(feature = "uniffi", uniffi(default = []))]
        keys: Vec<String>,
        /// Which picture of the screen `rows` is. A key goes with it, and is typed only while the
        /// screen still shows that.
        #[serde(default)]
        #[cfg_attr(feature = "uniffi", uniffi(default = 0))]
        seen: u64,
        /// The name of a page that the person opened to read, such as "Usage". It waits for nothing:
        /// no phone rings for it, and it isn't among what needs the person. `rows` are then its
        /// lines from the top, each one whole however wide the terminal is, with empty ones between
        /// its parts. "esc" closes it, and `keys` has besides that only those that show more of it:
        /// "left" and "right" for its tabs, "pageup" and "pagedown" for what is above and below.
        #[serde(default)]
        #[cfg_attr(feature = "uniffi", uniffi(default = None))]
        page: Option<String>,
    },
    #[serde(other)]
    Unknown,
}

/// How `detail` reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum DetailIs {
    /// A command line.
    Command,
    /// Files or folders, one on each line. Words may follow after an empty line.
    Paths,
    /// Sentences, such as a plan.
    Text,
    #[default]
    #[serde(other)]
    Other,
}

impl AskWhat {
    /// Something that the person opened to read, which waits for nothing.
    pub fn is_page(&self) -> bool {
        matches!(self, AskWhat::InTerminal { page: Some(_), .. })
    }

    /// One that only the terminal can answer.
    pub fn in_terminal(text: impl Into<String>) -> AskWhat {
        let text = text.into();
        AskWhat::InTerminal { text, rows: Vec::new(), keys: Vec::new(), seen: 0, page: None }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Question {
    pub id: String,
    pub text: String,
    /// Empty when only free text makes sense.
    #[serde(default)]
    pub choices: Vec<Choice>,
    /// More than one choice can be picked.
    #[serde(default)]
    pub many: bool,
    /// The person can type something else.
    #[serde(default)]
    pub free: bool,
    /// Don't show what they type.
    #[serde(default)]
    pub secret: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Choice {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "is", rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum Answer {
    Allow {
        /// One of the `always` choices, or nothing for just this once.
        #[serde(default)]
        always: Option<String>,
    },
    Deny {
        /// Something to tell the agent instead.
        #[serde(default)]
        say: Option<String>,
    },
    Replies {
        replies: Vec<QuestionReply>,
    },
    /// One key on what an `InTerminal` ask shows. It doesn't end the ask.
    Key {
        key: String,
        seen: u64,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct QuestionReply {
    pub question: String,
    #[serde(default)]
    pub choices: Vec<String>,
    #[serde(default)]
    pub text: Option<String>,
}

/// How an ask ended.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "is", rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum AskOver {
    Answered {
        /// "Riley's iPhone", or nothing if it was at the machine.
        #[serde(default)]
        by: Option<String>,
        /// "Allowed", "Denied", or the reply.
        reply: String,
    },
    /// The agent went on, was stopped, or quit.
    Gone,
    #[serde(other)]
    Unknown,
}
