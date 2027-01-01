// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The holder: one small process per session that owns the terminal. See `docs/architecture.md`.
//!
//! A holder can never be updated while it runs, so every later `kr` has to work with it. That is why
//! this is a crate of its own with few dependencies, threads instead of an async runtime, and
//! messages that only ever get additions.

mod client;
pub mod holder;
pub mod proto;
mod ring;
mod start;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
pub mod windows;

pub use client::{Conn, Sender};
pub use proto::{Desk, Ended, From, If, Info, Program, Reads};
pub use start::{Start, Started};
#[cfg(unix)]
pub use unix::{
    Member, User, forget_dead, members, parent, program, run, same_user, start, started, user,
};
#[cfg(windows)]
pub use windows::{run, start, started};

/// The version of `kr`, as a release names it.
pub const VERSION: &str = match option_env!("KR_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

/// A name for a new session, short enough to type.
pub fn new_id() -> String {
    const LETTERS: &[u8] = b"23456789abcdefghjkmnpqrstuvwxyz";
    let mut left = random();
    (0..6)
        .map(|_| {
            let letter = LETTERS[(left % LETTERS.len() as u64) as usize];
            left /= LETTERS.len() as u64;
            char::from(letter)
        })
        .collect()
}

/// Random enough to tell two things apart, not for secrets: the standard library seeds this from
/// the system's random source.
pub fn random() -> u64 {
    use std::hash::{BuildHasher, Hasher, RandomState};
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u32(std::process::id());
    hasher.finish()
}
