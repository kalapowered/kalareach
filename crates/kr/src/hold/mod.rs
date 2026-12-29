// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The holder: one small process per session that owns the terminal. It has threads and no async
//! runtime, and it must work with every later version of `kr`.
//!
//! - `proto.rs`: the messages on its socket. They only ever get additions.
//! - `run.rs`: the process itself.
//! - `client.rs`: how the main process and windows talk to it.

mod client;

pub use client::{Client, Closed, Desk, From, Info, News, Screen};
