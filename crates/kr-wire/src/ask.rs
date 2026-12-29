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
    /// A dialog that only the terminal can answer, for example "do you trust this folder?".
    InTerminal {
        text: String,
    },
    #[serde(other)]
    Unknown,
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
