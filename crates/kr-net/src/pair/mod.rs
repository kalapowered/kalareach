// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Pairing: a phone and a machine that share a short code learn each other's keys for certain, and
//! the machine puts the phone on its list. The messages are in `kr-wire`.
//!
//! - `proof.rs`: the key exchange and what each side proves with it.
//! - `phone.rs`: the phone's side.
//! - `machine.rs`: a code that shows on a machine, and the machine's side of one try.

mod machine;
mod phone;
mod proof;

pub use machine::{NewPhone, Offer, Tried, new_pairing};
pub use phone::{About, PairError, Paired, Step, pair};

use std::time::Duration;

/// How long the other side has for each message.
const ANSWER: Duration = Duration::from_secs(10);
