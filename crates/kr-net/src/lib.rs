// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What `kr` and the apps' core share: an iroh endpoint that uses only our relay, frames on iroh
//! streams, and both sides of pairing.

mod code;
mod dns;
mod endpoint;
mod frame;
mod intro;
mod name;
mod pair;
#[cfg(feature = "testing")]
pub mod testing;

pub use code::Code;
pub use endpoint::{address, api, closed_with, endpoint, relay, widen};
pub use frame::{FrameError, Frames, send, send_term};
pub use intro::{Intro, IntroError, LIVES, signed_text};
pub use iroh;
pub use name::{hides, plain_name};
pub use pair::{About, NewPhone, Offer, PairError, Paired, Step, Tried, pair};
