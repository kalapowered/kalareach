// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! For the notification extensions. These don't start a [`Core`](crate::Core), because an extension
//! has little memory and a few seconds.

use crate::core::SecretStore;
use crate::trouble::{Trouble, not_built};
use kr_wire::Answer;
use kr_wire::push::Note;
use std::sync::Arc;

/// Where Apple or Google deliver this phone's notifications.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum PushToken {
    Apns {
        /// The device token in hex.
        token: String,
        /// True for builds that Xcode signed for development, and for the simulator.
        sandbox: bool,
        /// The app's bundle id.
        topic: String,
    },
    Fcm {
        token: String,
    },
}

/// A push that this phone could open.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct OpenedNote {
    pub note: Note,
    /// The machine that sent it, by the name that this phone knows.
    pub machine: String,
}

/// Opens the sealed text of a push (base64) with the keys in `keep`.
#[uniffi::export]
pub fn open_note(_sealed: String, _keep: Arc<dyn SecretStore>) -> Result<OpenedNote, Trouble> {
    Err(not_built())
}

/// Connects to the machine, answers, and returns when the machine has said yes or no.
/// Gives up after `seconds`.
#[uniffi::export(async_runtime = "tokio")]
pub async fn answer_from_push(
    _note: Note,
    _answer: Answer,
    _seconds: u32,
    _keep: Arc<dyn SecretStore>,
) -> Result<(), Trouble> {
    Err(not_built())
}
