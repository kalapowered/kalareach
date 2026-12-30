// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What goes over the local socket, as JSON frames (`kr_wire::frame`). The main process says hello
//! first. The command, a window and an agent's hook can be a newer or an older `kr` than it is, so
//! fields are only added.

use crate::agents::aliases::Alias;
use crate::link::Reach;
use kr_wire::{Ask, Call, Got, InstalledApp, Machine, Phone, Session, TermSize};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
#[serde(tag = "to", rename_all = "snake_case")]
pub enum ToMain {
    Status,
    /// From the main process's own guard: is it still answering?
    Ping,
    /// What a phone could ask for, from somebody at this computer.
    Call {
        call: Call,
        #[serde(default)]
        key: Option<String>,
    },
    /// From a window that the main process opened for a phone: the start record that it would
    /// have used itself. The main process starts the session instead, so that the system takes
    /// what runs in it for `kr` and not for the terminal app.
    Window {
        start: Box<kr_hold::Start>,
    },
    /// A holder is there that the main process may not know yet.
    Announce {
        session: String,
    },
    Snapshot {
        session: String,
    },
    /// From a window that has just been opened, before it shows its session: which sessions from
    /// before a restart it is to say are still waiting for a window.
    Waiting {
        folder: String,
    },
    /// From a window that has just been opened over SSH: which sessions, other than `own`, run
    /// something or wait for an answer.
    Running {
        own: String,
    },
    /// From `kr hook <agent>`. `id` is the ask's and stays the same when it connects again.
    Hook {
        agent: String,
        session: String,
        id: String,
        event: serde_json::Value,
        /// Where a plugin says how its hooks are read: what this one says of itself.
        #[serde(default)]
        about: Option<Box<kr_plugin_api::Hook>>,
        /// It runs in a pane of this: tmux and its like.
        #[serde(default)]
        panes_of: Option<String>,
    },
    /// The hook has printed the answer.
    Printed,
    /// From `kr aliases`: the aliases that the shell of a session knows, when it starts.
    Aliases {
        session: String,
        /// Which shell it is: one started inside the session's shell has its own.
        #[serde(default)]
        shell: String,
        /// Of a shell started inside the session's own.
        #[serde(default)]
        inner: bool,
        aliases: Vec<Alias>,
    },
    /// A code for a new phone, and what happens with it.
    Pair,
    /// During `Pair`: the two digits that the person typed from the phone.
    Confirm {
        digits: String,
    },
    /// Mails a code to this address.
    SignIn {
        email: String,
    },
    SignInCode {
        email: String,
        code: String,
        /// Sign every other device out of the account: the answer to `FromMain::Full`.
        #[serde(default)]
        alone: bool,
    },
    SignOut,
    Remove {
        phone: String,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "from", rename_all = "snake_case")]
pub enum FromMain {
    Hello {
        version: String,
    },
    Status {
        status: Box<Status>,
    },
    Got {
        got: Got,
    },
    /// To `SignInCode`: the code is right and the account takes no more devices.
    Full,
    /// `len` bytes of escape sequences follow, outside any frame.
    Snapshot {
        offset: u64,
        size: TermSize,
        len: usize,
    },
    /// The numbers of the sessions that wait, to be said.
    Waiting {
        numbers: Vec<u32>,
    },
    /// The numbers of the sessions that run something, to be said.
    Running {
        numbers: Vec<u32>,
    },
    /// What the hook prints for its agent.
    Print {
        value: serde_json::Value,
    },
    /// Nothing to print, or nothing there.
    Nothing,
    /// The session of this hook isn't there, so a phone sees nothing of its agent.
    NotHere,
    Done,
    Pair {
        news: serde_json::Value,
    },
    Removed {
        phone: Option<Phone>,
    },
    #[serde(other)]
    Unknown,
}

/// Whether the main process keeps the computer awake, and if not, why.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Staying {
    /// It sleeps as usual, as there is no phone that could want it.
    #[default]
    NoPhone,
    /// Awake while plugged in.
    PluggedIn,
    /// Awake on battery too.
    Always,
    /// It isn't plugged in, and staying awake then wasn't asked for.
    OnBattery,
    /// The system wouldn't have it.
    Cannot,
}

/// What `kr status` shows.
#[derive(Serialize, Deserialize)]
pub struct Status {
    #[serde(default)]
    pub awake: Staying,
    pub machine: Machine,
    pub sessions: Vec<Listed>,
    /// As many as one answer holds.
    pub asks: Vec<Ask>,
    pub phones: Vec<Phone>,
    /// Whether the phones can get here now.
    #[serde(default)]
    pub reach: Reach,
    /// When somebody last brought a used pairing code, if that was in the last day.
    #[serde(default)]
    pub tried: Option<u64>,
    /// The address that this computer is signed in with.
    #[serde(default)]
    pub account: Option<String>,
    /// The programs on this computer that phones get a button for.
    #[serde(default)]
    pub apps: Vec<InstalledApp>,
    /// The phones that the account removed from here lately: name and when.
    #[serde(default)]
    pub left: Vec<(String, u64)>,
    /// A phone was removed and the list of phones couldn't be saved.
    #[serde(default)]
    pub unsaved: bool,
}

#[derive(Serialize, Deserialize)]
pub struct Listed {
    /// The short number that `kr open` and `kr close` take.
    pub number: u32,
    pub session: Session,
}
