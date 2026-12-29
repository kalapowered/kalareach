// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

use kr_wire::{Failure, Why};

/// Why something didn't work. `text` is a whole sentence for the person, ready to show.
#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum Trouble {
    /// The machine said no.
    #[error("{text}")]
    Refused { why: Why, text: String },
    /// The machine didn't answer in time.
    #[error("{text}")]
    NoAnswer { text: String },
    /// This phone isn't paired with that machine any more.
    #[error("{text}")]
    NotPaired { text: String },
    /// The code is wrong, used, or too old.
    #[error("{text}")]
    BadCode { text: String },
    /// Something on this phone went wrong.
    #[error("{text}")]
    Here { text: String },
}

impl From<Failure> for Trouble {
    fn from(failure: Failure) -> Trouble {
        Trouble::Refused { why: failure.why, text: failure.text }
    }
}

pub(crate) fn not_built() -> Trouble {
    Trouble::Here { text: "This isn't built yet.".into() }
}
