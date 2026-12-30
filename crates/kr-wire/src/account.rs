// SPDX-License-Identifier: Apache-2.0

//! Signing in. An account only lets a person's computers and phones find each other: trust is made
//! between the devices. `docs/accounts.md` has the rules that both sides follow.
//!
//! On a connection with [`JOIN_ALPN`] the side that dialled opens one stream, and frames go both
//! ways as everywhere, at most [`MAX_JOIN_FRAME`].

use crate::Millis;
use serde::{Deserialize, Serialize};

/// The protocol of two devices of one account that compare digits or show a grant.
pub const JOIN_ALPN: &[u8] = b"kalareach-join/1";
/// No frame of it is bigger than this.
pub const MAX_JOIN_FRAME: usize = 16 * 1024;
/// What the commitment is hashed from, before a 0x00 byte and the values.
pub const COMMIT_LABEL: &[u8] = b"kalareach-join-1 commit";
/// What the six digits are hashed from, before a 0x00 byte and the values.
pub const NUMBER_LABEL: &[u8] = b"kalareach-join-1 number";
/// The two digits that a phone shows after its person tapped the number, to type at a computer.
pub const CHECK_LABEL: &[u8] = b"kalareach-join-1 check";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "join", rename_all = "snake_case")]
pub enum Join {
    /// From the side that dialled.
    Start {
        account: String,
        name: String,
        system: String,
        /// SHA-256 over the dialler's nonce and both keys, base64url.
        commit: String,
        /// It shows the two check digits after the right number.
        #[serde(default)]
        check: bool,
    },
    Nonce {
        /// 32 random bytes, base64url.
        nonce: String,
        name: String,
        system: String,
        /// From a computer: the id that the pairing will have.
        #[serde(default)]
        pairing: String,
        /// From a computer: it asks for the phone's two check digits.
        #[serde(default)]
        check: bool,
    },
    Reveal {
        nonce: String,
    },
    /// My person said yes to the digits. A new phone says it once the other phone did, since
    /// nobody taps a number on it.
    Yes,
    /// From a computer: the phone is on its list now.
    Kept {
        #[serde(default)]
        pairing: String,
        #[serde(default)]
        name: String,
    },
    /// Between phones, after both said yes: what I let you into.
    Give {
        grants: Vec<Grant>,
    },
    /// A new phone to a computer, with a grant that one of its phones signed.
    Vouched {
        grant: Grant,
    },
    No {
        why: JoinRefused,
    },
    /// A phone of the account to a computer: something was removed there, look at the account
    /// now.
    Look {
        account: String,
    },
    /// The computer has looked, and has told the account who can get in now.
    Looked,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoinRefused {
    /// The person said no, or tapped other digits.
    Declined,
    /// It isn't waiting for a comparison now, or isn't on that account.
    NotWaiting,
    /// The grant wasn't accepted.
    Refused,
    /// The person tapped a number that the other screen doesn't show, so it isn't asked again for
    /// a while. An app that doesn't know it takes it for a broken connection.
    Wrong,
    #[serde(other)]
    Other,
}

/// What a phone signs: `phone` may get into `computer` too.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Grant {
    pub account: String,
    pub phone: String,
    pub computer: String,
    /// The signer's pairing with that computer.
    pub pairing: String,
    pub made: Millis,
    pub phone_name: String,
    pub computer_name: String,
    /// The public key that signed.
    #[serde(default)]
    pub signer: String,
    /// base64url without padding.
    #[serde(default)]
    pub sig: String,
}

impl Grant {
    /// What `signer` signs. Nothing if a field has a line break, which would let one signature say
    /// two things.
    pub fn text(&self) -> Option<String> {
        lines(&[
            "kalareach-grant-1",
            &self.account,
            &self.phone,
            &self.computer,
            &self.pairing,
            &self.made.to_string(),
            &self.phone_name,
            &self.computer_name,
        ])
    }
}

/// One pairing of a phone on one computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Door {
    pub computer: String,
    pub pairing: String,
}

/// What a phone signs to take a device off the account.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Removal {
    pub account: String,
    /// The key of the computer or phone that goes.
    pub removed: String,
    pub made: Millis,
    #[serde(default)]
    pub signer: String,
    #[serde(default)]
    pub sig: String,
    /// The pairings of a removed phone that its remover saw on the account. Nothing from an app
    /// that doesn't name them. Not signed: a removal only closes a door, and whoever could change
    /// this could have made one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<Vec<Door>>,
    /// The pairing that the signer had with each computer that it was in when it made this, or
    /// took it on. A computer takes the removal only while that pairing is the one that is in, so
    /// what was signed on a lost phone stops counting once it is paired again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<Vec<Door>>,
    /// The keys that signed it before `signer` did: a phone that passes it on signs it again, and
    /// adds the one that it had it from.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub earlier: Vec<String>,
}

impl Removal {
    /// What `signer` signs.
    pub fn text(&self) -> Option<String> {
        lines(&["kalareach-remove-1", &self.account, &self.removed, &self.made.to_string()])
    }
}

fn lines(fields: &[&str]) -> Option<String> {
    (!fields.iter().any(|field| field.contains(['\n', '\r']))).then(|| fields.join("\n"))
}
