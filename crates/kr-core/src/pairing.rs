// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum PairStep {
    /// Asks our server which machine shows this code.
    Looking,
    Connecting,
    /// Both sides prove that they know the code.
    Checking,
    Done {
        machine: String,
        name: String,
    },
}

#[uniffi::export(with_foreign)]
pub trait PairListener: Send + Sync {
    fn step(&self, step: PairStep);
}
