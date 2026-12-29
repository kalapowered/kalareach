// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

use crate::machines::{MachineCard, MachinesListener, Watch};
use crate::pairing::PairListener;
use crate::push::PushToken;
use crate::session::{
    Attachment, Conversation, ConversationListener, PaletteEntry, TransferProgress,
};
use crate::terminal::{RemoteTerminal, TerminalScreen};
use crate::trouble::{Trouble, not_built};
use crate::web::WebApp;
use kr_wire::{Answer, MachineSettings, Phone, TermSize, When};
use std::sync::Arc;

/// Small secrets, kept by the Keychain or the Keystore. The notification extensions read them too.
#[uniffi::export(with_foreign)]
pub trait SecretStore: Send + Sync {
    /// Nothing only when there is certainly no such secret, because the core then makes a new one.
    /// Throw when the store can't be read now.
    fn load(&self, name: String) -> Result<Option<Vec<u8>>, Unreadable>;
    /// False if it couldn't be kept.
    fn save(&self, name: String, value: Vec<u8>) -> bool;
    fn delete(&self, name: String);
}

/// The Keychain or the Keystore can't be read now, for example before the first unlock after the
/// phone started.
#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum Unreadable {
    #[error("This phone's storage can't be read yet. Unlock the phone and try again.")]
    Locked,
}

impl From<uniffi::UnexpectedUniFFICallbackError> for Unreadable {
    fn from(_: uniffi::UnexpectedUniFFICallbackError) -> Unreadable {
        Unreadable::Locked
    }
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct CoreSetup {
    /// A folder of the app's own for the list of machines and the last state.
    pub folder: String,
    /// "Riley's iPhone"
    pub phone: String,
    /// "iOS 27.2"
    pub system: String,
    /// "0.1.0 (122700)"
    pub version: String,
}

/// One for the whole app.
#[derive(uniffi::Object)]
pub struct Core {}

#[uniffi::export(async_runtime = "tokio")]
impl Core {
    /// Quick: reads the last state and connects to nothing.
    #[uniffi::constructor]
    pub fn new(_setup: CoreSetup, _keep: Arc<dyn SecretStore>) -> Result<Arc<Core>, Trouble> {
        Err(not_built())
    }

    /// The app came to the front (connect to every machine) or went away (close cleanly).
    pub fn active(&self, _active: bool) {}

    /// Wi-Fi and mobile data changed places.
    pub fn network_changed(&self) {}

    // The first screen.

    /// Every machine with its sessions and what waits for an answer. The listener gets the list at
    /// once, as it was last time, and again whenever something in it changes.
    pub fn watch_machines(&self, _listener: Arc<dyn MachinesListener>) -> Arc<Watch> {
        Arc::new(Watch {})
    }

    pub fn machines(&self) -> Vec<MachineCard> {
        Vec::new()
    }

    /// Takes a scanned link, a pasted one, or a typed code, and gives the machine's id.
    pub async fn pair(
        &self,
        _code: String,
        _listener: Arc<dyn PairListener>,
    ) -> Result<String, Trouble> {
        Err(not_built())
    }

    /// Forgets the machine here at once, and tells it to forget this phone when it can.
    pub async fn remove_machine(&self, _machine: String) -> Result<(), Trouble> {
        Err(not_built())
    }

    pub async fn rename_machine(&self, _machine: String, _name: String) -> Result<(), Trouble> {
        Err(not_built())
    }

    pub async fn set_settings(
        &self,
        _machine: String,
        _settings: MachineSettings,
    ) -> Result<(), Trouble> {
        Err(not_built())
    }

    /// The phones that can get into a machine.
    pub async fn phones(&self, _machine: String) -> Result<Vec<Phone>, Trouble> {
        Err(not_built())
    }

    pub async fn remove_phone(&self, _machine: String, _phone: String) -> Result<(), Trouble> {
        Err(not_built())
    }

    // Sessions.

    /// Starts a program, or a plain shell, and gives the session's id.
    pub async fn start(
        &self,
        _machine: String,
        _app: Option<String>,
        _folder: Option<String>,
        _window: bool,
    ) -> Result<String, Trouble> {
        Err(not_built())
    }

    pub async fn close(&self, _machine: String, _session: String) -> Result<(), Trouble> {
        Err(not_built())
    }

    /// Folders to start in: the recent ones, or those that begin with `like`.
    pub async fn folders(&self, _machine: String, _like: String) -> Result<Vec<String>, Trouble> {
        Err(not_built())
    }

    /// The person has seen that this program can be started here now.
    pub fn app_seen(&self, _machine: String, _app: String) {}

    /// Follows a session's conversation for as long as the watch lives.
    pub fn watch_conversation(
        &self,
        _machine: String,
        _session: String,
        _listener: Arc<dyn ConversationListener>,
    ) -> Arc<Conversation> {
        Arc::new(Conversation {})
    }

    pub fn terminal(
        &self,
        _machine: String,
        _session: String,
        _fits: TermSize,
        _screen: Arc<dyn TerminalScreen>,
    ) -> Arc<RemoteTerminal> {
        Arc::new(RemoteTerminal {})
    }

    // `front` in the next five is `Session.front` from the session that the screen showed when the
    // person tapped. If another program is in front by then, the machine refuses.

    /// Sends what the person wrote. It is in the conversation at once, as "sending", and comes back
    /// from the machine as an item. Files are paths on the machine, from `upload`.
    pub fn say(
        &self,
        _machine: String,
        _session: String,
        _front: u64,
        _text: String,
        _files: Vec<Attachment>,
        _when: When,
    ) {
    }

    /// Runs a command of the palette, with what the person picked or filled in.
    pub async fn run(
        &self,
        _machine: String,
        _session: String,
        _front: u64,
        _command: String,
        _value: Option<String>,
    ) -> Result<(), Trouble> {
        Err(not_built())
    }

    /// Keys for a full-screen program: "up", "ctrl+o", "enter", "x".
    pub fn press(&self, _machine: String, _session: String, _front: u64, _keys: Vec<String>) {}

    pub fn move_cursor(
        &self,
        _machine: String,
        _session: String,
        _front: u64,
        _row: u32,
        _col: u32,
    ) {
    }

    pub fn scroll(&self, _machine: String, _session: String, _front: u64, _rows: i32) {}

    // Asks.

    /// Answers a permission or a question. If somebody was faster, the error says who and what.
    pub async fn answer(
        &self,
        _machine: String,
        _ask: String,
        _answer: Answer,
    ) -> Result<(), Trouble> {
        Err(not_built())
    }

    // The palette's order. Kept on this phone, by app.

    pub fn palette(&self, _machine: String, _session: String) -> Vec<PaletteEntry> {
        Vec::new()
    }

    pub fn pin(&self, _command: String, _pinned: bool) {}

    pub fn move_pin(&self, _command: String, _to: u32) {}

    pub fn hide(&self, _command: String, _hidden: bool) {}

    // Files and web apps.

    /// Brings a file on this phone to the session's machine.
    pub async fn upload(
        &self,
        _machine: String,
        _session: String,
        _path: String,
        _name: String,
        _progress: Arc<dyn TransferProgress>,
    ) -> Result<Attachment, Trouble> {
        Err(not_built())
    }

    /// Brings a file from a machine to this phone and gives its path here.
    pub async fn download(
        &self,
        _machine: String,
        _path: String,
        _progress: Arc<dyn TransferProgress>,
    ) -> Result<String, Trouble> {
        Err(not_built())
    }

    /// Makes a port of a machine's localhost reachable on this phone while the web app lives.
    pub async fn open_web_app(&self, _machine: String, _port: u16) -> Result<Arc<WebApp>, Trouble> {
        Err(not_built())
    }

    // Notifications.

    /// What Apple or Google gave the app, or nothing when the person turns notifications off. Call
    /// it at every start. The core registers it with our server and gives every machine its own
    /// pass and key, also machines that are paired later.
    pub async fn set_push_token(&self, _token: Option<PushToken>) -> Result<(), Trouble> {
        Err(not_built())
    }
}
