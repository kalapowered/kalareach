// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

use crate::machines::MachineLink;
use kr_wire::{Failure, FileRef, Item, PaletteCommand, ScreenText, Session};

/// What the app shows of a conversation. Called from any thread, in order.
#[uniffi::export(with_foreign)]
pub trait ConversationListener: Send + Sync {
    /// New and changed items. Replace those with the same id and keep them sorted by `place`.
    /// `fresh`: these are all of them, so forget the rest. `older`: there are more before these.
    fn items(&self, items: Vec<Item>, fresh: bool, older: bool);

    /// What was said on this phone and isn't an item yet. Shown after the items.
    fn sending(&self, sending: Vec<Sending>);

    /// The session itself changed: its state, its commands, the program in front.
    fn session(&self, session: Session);

    /// The text of a full-screen program such as nano, or nothing when there is none.
    fn screen(&self, screen: Option<ScreenText>);

    fn link(&self, link: MachineLink);

    fn ended(&self);
}

/// Follows a conversation until it is dropped.
#[derive(uniffi::Object)]
pub struct Conversation {}

#[uniffi::export(async_runtime = "tokio")]
impl Conversation {
    /// Gets items before the first one. They come through the listener.
    pub async fn older(&self) {}

    /// The whole output of a `Ran` item.
    pub async fn output(&self, _item: String) -> Result<String, crate::Trouble> {
        Err(crate::trouble::not_built())
    }

    /// The person has seen the end, so "finished" becomes "idle".
    pub fn seen(&self) {}

    /// Sends something again that failed.
    pub fn retry(&self, _sending: String) {}

    /// Takes back something that wasn't sent.
    pub fn cancel(&self, _sending: String) {}

    pub fn stop(&self) {}
}

/// Something the person said that the machine hasn't confirmed.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct Sending {
    pub id: String,
    pub text: String,
    pub files: Vec<Attachment>,
    /// Nothing while it is on its way.
    pub failed: Option<Failure>,
}

/// A file from this phone that is on the machine now.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct Attachment {
    /// As the person sees it: "file1.txt". In the text it is "[file1.txt]".
    pub name: String,
    pub file: FileRef,
}

/// A command with its place in this phone's palette. `Core::palette` gives the pinned ones first in
/// the person's order, then by recent use, and the hidden ones last.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct PaletteEntry {
    pub command: PaletteCommand,
    pub pinned: bool,
    pub hidden: bool,
}

#[uniffi::export(with_foreign)]
pub trait TransferProgress: Send + Sync {
    /// Return false to stop.
    fn progress(&self, done: u64, total: u64) -> bool;
}
