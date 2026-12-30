// SPDX-License-Identifier: Apache-2.0

//! What the KalaReach apps and `kr` say to each other.
//!
//! One iroh connection per machine. The app opens every stream. The first frame on a stream is an
//! [`Open`] that says what the stream is for. A frame is a big-endian `u32` length and that many
//! bytes of JSON. After its first frame:
//!
//! - a control stream carries [`Request`] frames from the app and [`Event`] frames from the machine;
//! - on every other stream the machine says with one [`Opened`] frame if it can do that. Then a
//!   terminal carries [`term`] frames both ways, a download the file's bytes from the machine, and a
//!   forward the raw bytes of one TCP connection both ways. An upload carries the file's bytes from
//!   the app first, and the [`Opened`] frame comes after them.
//!
//! Rules for changes: fields and variants are only ever added, new fields have a default, and
//! readers ignore what they don't know. A new `kr` has to work with the app from the release before.

#[cfg(feature = "uniffi")]
uniffi::setup_scaffolding!();

mod account;
mod ask;
mod frame;
mod item;
mod pair;
mod palette;
pub mod push;
mod session;
mod talk;
pub mod term;

pub use account::*;
pub use ask::*;
pub use frame::*;
pub use item::*;
pub use pair::*;
pub use palette::*;
pub use session::*;
pub use talk::*;

/// The protocol of a paired phone's connection.
pub const ALPN: &[u8] = b"kalareach/1";
/// The protocol of a phone that wants to pair with a code.
pub const PAIR_ALPN: &[u8] = b"kalareach-pair/1";
/// Goes up when something is added that the other side may want to know about.
pub const WIRE: u32 = 4;
/// The first computer that keeps to `Request::within`.
pub const WITHIN: u32 = 2;
/// The first app that shows a message that a stop held back, with its Send and Delete.
pub const HELD: u32 = 3;
/// The first app that takes `Event::More`.
pub const MORE: u32 = 4;

/// Milliseconds since 1970.
pub type Millis = u64;
