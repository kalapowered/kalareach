// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

use crate::mailbox::{Mailbox, News};
use kr_wire::{Ask, AskOver, InstalledApp, Machine, Session};
use std::sync::Arc;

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
    /// This phone has no network. It goes on by itself, as with `Connecting`.
    Offline {
        since: u64,
    },
    /// Somebody removed this phone on the machine.
    Removed,
    /// The machine's KalaReach is too new for this app. The app has to be updated.
    UpdateApp,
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
    /// The sessions with something said that failed or still waits here: it goes when they end.
    #[uniffi(default = [])]
    pub unsent: Vec<String>,
}

#[uniffi::export(with_foreign)]
pub trait MachinesListener: Send + Sync {
    fn machines(&self, machines: Vec<MachineCard>);

    /// An ask has ended: somebody answered it, or the program went on. This comes before the list
    /// that no longer has it, so that a screen that shows the ask can say how it ended.
    fn ask_over(&self, machine: String, ask: String, over: AskOver);
}

pub(crate) enum MachinesNews {
    List(Vec<MachineCard>),
    AskOver { machine: String, ask: String, over: AskOver },
}

impl News for MachinesNews {
    fn absorb(&mut self, next: MachinesNews) -> Option<MachinesNews> {
        match (self, next) {
            (MachinesNews::List(old), MachinesNews::List(new)) => {
                *old = new;
                None
            }
            (_, next) => Some(next),
        }
    }
}

/// Something that goes on until this is dropped.
#[derive(uniffi::Object)]
pub struct Watch {
    pub(crate) mailbox: Arc<Mailbox<MachinesNews>>,
}

#[uniffi::export]
impl Watch {
    /// For languages that don't drop things at once.
    pub fn stop(&self) {
        self.mailbox.stop();
    }
}
