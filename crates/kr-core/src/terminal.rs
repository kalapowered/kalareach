// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

use crate::machines::MachineLink;
use kr_wire::TermSize;

/// The app's terminal view.
#[uniffi::export(with_foreign)]
pub trait TerminalScreen: Send + Sync {
    /// Forget everything. What comes next draws the screen from the start.
    fn clear(&self);
    /// Give the bytes to the terminal view before returning. Nothing more is read from the machine
    /// until then, so a fast program can't fill the phone's memory. Never called on the main thread.
    fn draw(&self, bytes: Vec<u8>);
    /// The terminal has this size now, because of this phone or another screen.
    fn size(&self, size: TermSize);
    fn link(&self, link: MachineLink);
    fn ended(&self);
}

/// A session's terminal on this phone. Input waits here while the phone is offline, and nothing is
/// typed twice.
#[derive(uniffi::Object)]
pub struct RemoteTerminal {}

#[uniffi::export]
impl RemoteTerminal {
    pub fn type_in(&self, _bytes: Vec<u8>) {}

    /// The size that would fit this phone's screen now. The terminal takes it with the next input.
    pub fn fits(&self, _size: TermSize) {}

    pub fn stop(&self) {}
}
