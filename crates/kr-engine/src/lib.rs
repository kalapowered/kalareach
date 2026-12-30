// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Runs plugins. A plugin is a WebAssembly module (`kr-plugin-api` has what it and KalaReach say to
//! each other). It is code from somebody else, so it gets nothing but what is handed to it, and it
//! can hold up nobody: each instance has a thread of its own, a limit for everything that it can
//! take, and is started again when it has gone wrong.
//!
//! - `code.rs`: a plugin's code, which is a module or linked in.
//! - `wasm.rs`: the engine. No other file knows which one it is. `pack.rs`: files in a module.
//! - `instance.rs`: one plugin that runs, its thread, and how it starts again.
//! - `life.rs`: what it has open from one start to the next.
//! - `mail.rs`: what it is told, and answers.
//! - `files.rs`, `processes.rs`, `http.rs`: what it can ask for that needs nothing of a session.
//! - `streams.rs`: what goes on, from all of these, `grows.rs`: a file that grows, and `waiting.rs`:
//!   what of it wasn't taken yet.
//!
//! What needs the screen, the keyboard, a phone or the terminal goes to the [`Host`].

mod code;
mod contained;
mod cut;
mod files;
mod grows;
mod http;
mod instance;
mod life;
mod mail;
mod pack;
mod processes;
mod streams;
mod waiting;
mod wasm;

pub use code::{Code, Native};
pub use contained::is_contained;
pub use files::{May, Readable};
pub use http::Local;
pub use instance::{Down, Host, Instance};
pub use kr_plugin_api as api;
pub use mail::Asked;
pub use processes::{Program, Settings, Tree};
pub use streams::Stream;

use std::fmt;
use std::time::Duration;

/// What a plugin may take. Over a limit it ends and is started again.
#[derive(Clone, Debug)]
pub struct Limits {
    /// Bytes of memory.
    pub memory: usize,
    /// Work for one message, in instructions, so that a busy computer doesn't end a good plugin.
    pub work: u64,
    /// And on top of that for each byte of the message.
    pub work_per_byte: u64,
    /// Instructions a second in the long run. One that does more is slowed down.
    pub steady: u64,
    /// Requests that wait for their answer. With half of them open, it first hears answers.
    pub open: usize,
    /// How long it then waits for one before it hears of something else.
    pub answer: Duration,
    /// Bytes on their way, in each direction.
    pub waiting: usize,
    /// Streams that are open.
    pub streams: usize,
    /// Lines in the log, a minute.
    pub lines: usize,
    /// How long it waits before it starts again, for each time that it went wrong. After the last
    /// one it stays down.
    pub again: &'static [Duration],
    /// Once it has gone well for so long, the count begins anew.
    pub well: Duration,
}

const AGAIN: [Duration; 4] = [
    Duration::from_millis(200),
    Duration::from_secs(1),
    Duration::from_secs(5),
    Duration::from_secs(30),
];

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            memory: 64 << 20,
            work: 3_000_000_000,
            work_per_byte: 500,
            // About half of what one core does.
            steady: 300_000_000,
            // An agent's plugin shows a thousand items of an earlier conversation at once, and can
            // ask for several things for each.
            open: 8192,
            answer: Duration::from_secs(30),
            waiting: 64 << 20,
            streams: 32,
            lines: 60,
            again: &AGAIN,
            well: Duration::from_secs(10 * 60),
        }
    }
}

/// Why a plugin was ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wrong {
    /// It failed by itself, with these words.
    Broke(String),
    /// It wanted more memory than it may have.
    Memory,
    /// It did more for one message than it may.
    Work,
    /// It sent more than it may.
    Flood,
    /// It didn't keep up with what it was told.
    Behind,
    /// It called what it may not call where it did.
    NotAllowed,
    /// The host wanted it to end.
    Stopped,
}

impl Limits {
    /// The most bytes in one message: one that fills the memory of a plugin would only end it.
    fn message(&self) -> usize {
        self.memory / 4
    }
}

impl fmt::Display for Wrong {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Wrong::Broke(words) => write!(f, "it broke: {words}"),
            Wrong::Memory => f.write_str("it wanted too much memory"),
            Wrong::Work => f.write_str("it worked too long on one message"),
            Wrong::Flood => f.write_str("it sent too much"),
            Wrong::Behind => f.write_str("it didn't keep up"),
            Wrong::NotAllowed => f.write_str("it called what it may not call there"),
            Wrong::Stopped => f.write_str("it was stopped"),
        }
    }
}

impl std::error::Error for Wrong {}

/// How much a line of a plugin's log matters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Error,
    Warn,
    Info,
}

impl Level {
    fn of(number: u32) -> Level {
        match number {
            0 => Level::Error,
            1 => Level::Warn,
            _ => Level::Info,
        }
    }
}
