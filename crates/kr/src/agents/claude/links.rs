// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Web apps that Claude Code starts: a port that something of its listens on after a command of
//! its shell, and didn't before.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

/// How long after a command it looks for a new port, and how often.
const AFTER_COMMAND: Duration = Duration::from_secs(20);
const EVERY: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct Links {
    /// What listened before the command that is watched.
    before: BTreeSet<u16>,
    /// Until when the ports of a command are wanted, and whether that command has run.
    watch: Option<(Instant, bool)>,
    looked: Option<Instant>,
    looking: bool,
}

impl Links {
    /// A command is about to run. True if the ports of this moment are wanted as "before".
    pub fn command_starts(&mut self) -> bool {
        let quiet = self.watch.is_none();
        if quiet {
            self.watch = Some((Instant::now() + AFTER_COMMAND, false));
            self.looking = true;
        }
        quiet
    }

    pub fn command_ran(&mut self) {
        self.watch = Some((Instant::now() + AFTER_COMMAND, true));
    }

    /// A command's new ports are still wanted.
    pub fn watching(&self) -> bool {
        self.watch.is_some()
    }

    /// True when it is time to look.
    pub fn due(&mut self) -> bool {
        if self.watch.is_some_and(|(until, _)| Instant::now() > until) {
            self.watch = None;
        }
        let due = self.watch.is_some()
            && !self.looking
            && self.looked.is_none_or(|at| at.elapsed() >= EVERY);
        self.looking |= due;
        due
    }

    /// The ports as they were before a command.
    pub fn before(&mut self, ports: BTreeSet<u16>) {
        self.before = ports;
        self.looking = false;
    }

    /// Which of the ports of this moment are the command's doing.
    pub fn found(&mut self, ports: &BTreeSet<u16>) -> Vec<u16> {
        self.looking = false;
        self.looked = Some(Instant::now());
        // Before the command has run, what is new isn't its doing.
        let ran = self.watch.is_some_and(|(_, ran)| ran);
        ports.difference(&self.before).copied().filter(|_| ran).collect()
    }
}
