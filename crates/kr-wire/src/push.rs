// SPDX-License-Identifier: Apache-2.0

//! Pushes. The machine seals a [`Note`] for one phone and hands it to our server with that phone's
//! pass. The server and Apple or Google see the sealed bytes, their size, and whether it is loud.
//!
//! Sealed bytes: one byte `1`, a 12 byte random nonce, then ChaCha20-Poly1305 over the JSON of the
//! note with [`SEAL_AAD`] as additional data. In a push they travel as base64.

use crate::Millis;
use serde::{Deserialize, Serialize};

pub const SEAL_VERSION: u8 = 1;
pub const SEAL_AAD: &[u8] = b"kalareach push 1";
/// Apple and Google take 4 KB for everything, so the JSON of a note stays under this.
pub const MAX_NOTE: usize = 2400;

/// What a phone gives a machine so that it can push to that phone.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct PushPass {
    /// For our server. It only allows pushes to this one phone.
    pub pass: String,
    /// 32 bytes in base64 that only the phone and this machine know.
    pub key: String,
}

/// What the phone reads after it has opened the seal.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct Note {
    /// The machine's public key.
    pub machine: String,
    pub session: String,
    pub at: Millis,
    /// "Claude Code on Studio Mac".
    pub title: String,
    pub body: String,
    pub what: NoteWhat,
    /// What waited on this machine when the push went out, if it fits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "uniffi", uniffi(default = None))]
    pub open: Option<OpenAsks>,
}

/// The quiet push that takes a notification away can go missing, so every push also says what still
/// waits. A phone removes the notification of an ask that is older than `at` and not listed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct OpenAsks {
    pub at: Millis,
    pub asks: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "is", rename_all = "snake_case")]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum NoteWhat {
    /// Allow and Deny.
    Permission {
        ask: String,
    },
    /// One question. Several at once open the app.
    Question {
        ask: String,
        question: String,
        #[serde(default)]
        choices: Vec<NoteChoice>,
        #[serde(default)]
        free: bool,
    },
    /// Only the app or the machine can answer it.
    NeedsYou {
        ask: String,
    },
    Finished,
    /// Another phone was paired with this machine. The buttons are Remove and nothing else.
    Paired {
        phone: String,
        name: String,
    },
    /// Somebody brought a pairing code that another phone had used. No buttons.
    CodeUsed,
    /// The ask was answered somewhere else, so take its notification away.
    Over {
        ask: String,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct NoteChoice {
    pub id: String,
    pub name: String,
}
