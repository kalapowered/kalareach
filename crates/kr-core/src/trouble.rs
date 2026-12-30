// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

use kr_wire::{Failure, Got, Why};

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
    /// The code is right and the account takes no more devices: offer `sign_in_alone`.
    #[error("{text}")]
    Full { text: String },
    /// Something on this phone went wrong.
    #[error("{text}")]
    Here { text: String },
}

impl Trouble {
    pub(crate) fn here(text: impl Into<String>) -> Trouble {
        Trouble::Here { text: text.into() }
    }

    pub(crate) fn unreachable(name: &str) -> Trouble {
        Trouble::NoAnswer { text: format!("Can't reach {name}. Check that it is on and online.") }
    }

    /// What was asked for may have left this phone, so nobody can say that nothing came of it.
    pub(crate) fn no_answer(name: &str, sent: bool) -> Trouble {
        if !sent {
            return Trouble::unreachable(name);
        }
        Trouble::NoAnswer { text: format!("{name} didn't answer. Check before you try again.") }
    }

    pub(crate) fn not_paired(name: &str) -> Trouble {
        Trouble::NotPaired {
            text: format!("This phone isn't paired with {name} any more. Run kr pair on it."),
        }
    }

    pub(crate) fn stopped() -> Trouble {
        Trouble::here("Stopped.")
    }
}

impl From<Failure> for Trouble {
    fn from(failure: Failure) -> Trouble {
        Trouble::Refused { why: failure.why, text: failure.text }
    }
}

/// What a machine replied, when all that matters is whether it did it.
pub(crate) fn done(got: Got) -> Result<(), Trouble> {
    match got {
        Got::Done => Ok(()),
        other => Err(surprise(other)),
    }
}

/// A reply of a kind that this call never gets.
pub(crate) fn surprise(got: Got) -> Trouble {
    match got {
        Got::No { failure } => failure.into(),
        _ => Trouble::here("The computer's reply made no sense. Update KalaReach on both."),
    }
}
