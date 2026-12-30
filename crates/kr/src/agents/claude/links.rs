// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Web apps that Claude Code starts: a port that something of its listens on after a command of
//! its shell, and didn't before.

use crate::system;
use std::collections::BTreeSet;
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};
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

/// The TCP ports of what this Claude Code started. It blocks. That is what listens below it, and
/// also what left its parents (`nohup server &`) but still works in its folder.
pub fn listening(pid: u32) -> BTreeSet<u16> {
    let below = below(pid);
    // In the home folder or at the top, that a program works there says nothing about who started it.
    let folder = system::folder_of(pid).filter(|folder| {
        folder.parent().is_some() && std::env::home_dir().as_ref() != Some(folder)
    });
    let ours = |of: u32| {
        below.contains(&of)
            || folder.as_ref().is_some_and(|folder| {
                system::folder_of(of).is_some_and(|works| works.starts_with(folder))
            })
    };
    ports(ours)
}

/// The ports that these processes listen on.
#[cfg(target_os = "linux")]
fn ports(ours: impl Fn(u32) -> bool) -> BTreeSet<u16> {
    system::listening(ours)
}

#[cfg(not(target_os = "linux"))]
fn ports(ours: impl Fn(u32) -> bool) -> BTreeSet<u16> {
    system::listeners().into_iter().filter(|&(of, ..)| ours(of)).map(|(.., port)| port).collect()
}

fn below(pid: u32) -> BTreeSet<u32> {
    let pairs = parents();
    let mut found = BTreeSet::new();
    let mut parents = vec![pid];
    while let Some(parent) = parents.pop() {
        for &(child, of) in &pairs {
            if of == parent && found.insert(child) {
                parents.push(child);
            }
        }
    }
    found
}

/// Every process with the one that started it.
#[cfg(target_os = "macos")]
fn parents() -> Vec<(u32, u32)> {
    output("ps", &["-ax", "-o", "pid=,ppid="])
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace().map(str::parse);
            Some((fields.next()?.ok()?, fields.next()?.ok()?))
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn parents() -> Vec<(u32, u32)> {
    system::parents()
}

#[cfg(windows)]
fn parents() -> Vec<(u32, u32)> {
    kr_hold::windows::console::processes().into_iter().map(|(pid, (of, _))| (pid, of)).collect()
}

#[cfg(target_os = "macos")]
fn output(program: &str, args: &[&str]) -> String {
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).stderr(Stdio::null());
    let output = command.output().map(|output| output.stdout).unwrap_or_default();
    String::from_utf8_lossy(&output).into_owned()
}
