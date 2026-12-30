// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What `kr` and the apps' core share: an iroh endpoint that uses only our relays, frames on iroh
//! streams, both sides of pairing, and accounts.

mod account;
mod code;
mod dns;
mod endpoint;
mod frame;
mod intro;
mod name;
mod pair;
mod push;
mod relays;
#[cfg(feature = "testing")]
pub mod testing;

pub use account::*;
pub use code::Code;
pub use dns::Retired;
pub use endpoint::{
    KEEP_ALIVE, address, api, closed_with, endpoint, relayed_endpoint, replaceable, widen,
};
pub use frame::{FrameError, Frames, send, send_term};
pub use intro::{Intro, IntroError, LIVES, signed_text};
pub use iroh;
pub use name::{hidden, hides, plain_name};
pub use pair::{About, NewPhone, Offer, PairError, Paired, Step, Tried, new_pairing, pair};
pub use push::{ask_id, hidden_id};
pub use relays::{answers, instead_of, lost_relay, move_relay, relays, works};
