// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

use kr_wire::TermSize;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

/// Who attaches to a session.
#[derive(Clone, Debug)]
pub struct Screen {
    /// The same after a reconnect, so that input which was sent twice is typed once.
    pub id: String,
    /// The size that fits this screen. The terminal takes it with the first input from here.
    /// Nothing for somebody who only reads, or who types without a screen (the Conversation).
    pub size: Option<TermSize>,
}

/// Where the output starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum From {
    /// As far back as the holder has it.
    Start,
    /// This byte, if the holder still has it. Otherwise the first one that it has.
    Offset(u64),
    /// Only what comes from now on.
    Now,
}

/// What a holder tells everybody who is attached.
#[derive(Clone, Debug)]
pub enum News {
    Output {
        /// Of the first byte.
        offset: u64,
        bytes: Vec<u8>,
    },
    /// The terminal has this size from here on.
    Size(TermSize),
    /// All input from this screen up to this number has been typed.
    Typed(u64),
    /// A window at the desk came or went, or somebody typed there.
    Desk(Desk),
    /// The shell ended. Nothing follows.
    Ended,
}

/// Who is at the desk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Desk {
    /// A window shows this session now.
    pub window: bool,
    /// When somebody last typed in that window, in milliseconds since 1970.
    pub typed: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Info {
    /// The version of `kr` that holds this session.
    pub version: String,
    pub holder: u32,
    pub shell: u32,
    /// The process group in front of the terminal. Zero if the system doesn't say.
    pub front: u32,
    pub started: u64,
    pub size: TermSize,
    /// The bytes that the holder still has.
    pub first: u64,
    pub next: u64,
    pub desk: Desk,
    /// Started for somebody at the desk, not from a phone.
    pub from_window: bool,
    /// Only for a session whose window `kr` opened itself.
    pub own_window: bool,
}

/// The holder isn't there any more.
#[derive(Debug)]
pub struct Closed;

impl std::fmt::Display for Closed {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("this session has ended")
    }
}

impl std::error::Error for Closed {}

/// A connection to one holder. Clones share it.
#[derive(Clone)]
pub struct Client {}

impl Client {
    /// Attaches to a session. News starts with the output from `from`.
    pub async fn attach(
        _session: &str,
        _screen: Screen,
        _from: From,
    ) -> anyhow::Result<(Client, mpsc::Receiver<News>)> {
        anyhow::bail!("not built yet")
    }

    pub async fn info(&self) -> Result<Info, Closed> {
        Err(Closed)
    }

    /// Types these bytes once. `number` goes up by one with every input from this screen.
    pub async fn input(&self, _number: u64, _bytes: &[u8]) -> Result<(), Closed> {
        Err(Closed)
    }

    /// Like `input`, for somebody who doesn't count.
    pub async fn type_in(&self, _bytes: &[u8]) -> Result<(), Closed> {
        Err(Closed)
    }

    /// The size that fits this screen now.
    pub async fn fits(&self, _size: TermSize) -> Result<(), Closed> {
        Err(Closed)
    }

    /// Keeps a blob with the session, for the next main process.
    pub async fn stash(&self, _name: &str, _blob: Vec<u8>) -> Result<(), Closed> {
        Err(Closed)
    }

    pub async fn stashed(&self, _name: &str) -> Result<Option<Vec<u8>>, Closed> {
        Err(Closed)
    }

    /// Ends the programs in the session the way a closed terminal does, and makes sure of it.
    pub async fn close(&self) -> Result<(), Closed> {
        Err(Closed)
    }
}
