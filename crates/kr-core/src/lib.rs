// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What the phone apps run on: the connection, the keys, the state and the actions. The apps have
//! screens and nothing clever.
//!
//! A screen starts a watch with a listener and gets whole values, on a thread of the core's own. It
//! keeps the [`Watch`] and drops it when it goes away.

mod account;
#[cfg(target_os = "android")]
mod android;
mod calls;
mod core;
mod direct;
mod files;
mod goodbye;
mod machines;
mod mailbox;
mod menu;
mod model;
mod net;
mod outbox;
mod pairing;
mod palette;
mod push;
mod quiet;
mod remote;
mod session;
mod shared;
mod store;
mod talk;
mod terminal;
mod trouble;
mod web;

pub use crate::core::{Core, CoreSetup, SecretStore, Unreadable};
pub use account::{
    AccountCard, AccountDevice, AccountListener, AccountWatch, HowCut, JoinListener, JoinStep,
    Joining, Waiting,
};
pub use machines::{MachineCard, MachineLink, MachinesListener, Watch};
pub use menu::{MenuChoice, menu_choices};
pub use outbox::Unconfirmed;
pub use pairing::{PairListener, PairStep};
pub use push::{OpenedNote, PushToken, answer_from_push, open_note};
pub use session::{
    Attachment, Conversation, ConversationListener, PaletteEntry, Sending, TransferProgress,
};
pub use terminal::{RemoteTerminal, TerminalScreen, safe_paste};
pub use trouble::Trouble;
pub use web::{WebApp, WebProxy};

uniffi::setup_scaffolding!();
kr_wire::uniffi_reexport_scaffolding!();
