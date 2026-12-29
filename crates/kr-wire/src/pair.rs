// SPDX-License-Identifier: Apache-2.0

//! Pairing. On a connection with [`PAIR_ALPN`](crate::PAIR_ALPN) the phone opens one stream and the
//! two sides take turns: the phone's `Start`, `Confirm` and `Keep`, each answered by the machine's
//! `Start`, `Confirm` and `Kept`, or by `No` at any point.
//!
//! `spake` is one SPAKE2 message with the whole code as the password, `mac` the proof that the
//! sender arrived at the same key. The phone proves it first.

use serde::{Deserialize, Serialize};

/// No pairing frame is bigger than this.
pub const MAX_PAIR_FRAME: usize = 4 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "pair", rename_all = "snake_case")]
pub enum PairFromPhone {
    Start {
        /// The first three characters of the code. They are public.
        label: String,
        spake: Vec<u8>,
    },
    Confirm {
        mac: Vec<u8>,
    },
    /// The phone has written this machine down. Now the machine may keep the phone.
    Keep {
        /// "Riley's iPhone"
        name: String,
        /// "iOS 27.2"
        system: String,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "pair", rename_all = "snake_case")]
pub enum PairFromMachine {
    Start {
        spake: Vec<u8>,
    },
    Confirm {
        mac: Vec<u8>,
        /// The id that this pairing will have if the phone sends `Keep`.
        pairing: String,
        /// The machine's name.
        name: String,
    },
    /// The phone is on the machine's list now, and the code is used up.
    Kept,
    No {
        why: PairRefused,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairRefused {
    /// The two codes differ.
    Wrong,
    /// The code is used up, expired, or not the one that shows now.
    Over,
    /// Another phone was paired with this code. Only a phone that knew the code hears it.
    Used,
    /// Another phone is trying right now.
    Busy,
    #[serde(other)]
    Other,
}
