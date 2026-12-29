// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

use kr_wire::{Ask, InstalledApp, Machine, Session};

/// How this phone stands with a machine.
#[derive(Clone, Debug, PartialEq, uniffi::Enum)]
pub enum MachineLink {
    Connected,
    /// Looking for it. `since` is when it was last there, in milliseconds since 1970.
    Connecting {
        since: u64,
    },
    /// It doesn't answer: it is off, asleep, or has no network.
    Away {
        since: u64,
    },
    /// Somebody removed this phone on the machine.
    Removed,
}

/// A machine on the first screen.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct MachineCard {
    pub machine: Machine,
    pub link: MachineLink,
    /// What needs the person first, then what works, then the rest by last use.
    pub sessions: Vec<Session>,
    pub asks: Vec<Ask>,
    /// The programs that can be started there.
    pub apps: Vec<InstalledApp>,
}

#[uniffi::export(with_foreign)]
pub trait MachinesListener: Send + Sync {
    fn machines(&self, machines: Vec<MachineCard>);
}

/// Something that goes on until this is dropped.
#[derive(uniffi::Object)]
pub struct Watch {}

#[uniffi::export]
impl Watch {
    /// For languages that don't drop things at once.
    pub fn stop(&self) {}
}
