// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Web apps that Claude Code starts: a port that something of its listens on after a command of
//! its shell, and didn't before.

use super::text::short;
use crate::system;
use kr_wire::What;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How long after a command it looks for a new port, and how often it looks at the ones it has.
const AFTER_COMMAND: Duration = Duration::from_secs(20);
const SOON: Duration = Duration::from_secs(2);
const LATER: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct Links {
    /// What listened before the command that is watched.
    before: BTreeSet<u16>,
    /// The command whose ports are wanted, and until when.
    watch: Option<(String, Instant)>,
    up: BTreeMap<u16, String>,
    looked: Option<Instant>,
    looking: bool,
}

impl Links {
    /// A command is about to run. True if the ports of this moment are wanted as "before".
    pub fn command_starts(&mut self) -> bool {
        let quiet = self.watch.is_none();
        if quiet {
            self.watch = Some((String::new(), Instant::now() + AFTER_COMMAND));
            self.looking = true;
        }
        quiet
    }

    pub fn command_ran(&mut self, command: &str) {
        self.watch = Some((short(command, 80), Instant::now() + AFTER_COMMAND));
    }

    /// True when it is time to look.
    pub fn due(&mut self) -> bool {
        if self.watch.as_ref().is_some_and(|(_, until)| Instant::now() > *until) {
            self.watch = None;
        }
        let every = match (&self.watch, self.up.is_empty()) {
            (Some(_), _) => SOON,
            (None, false) => LATER,
            (None, true) => return false,
        };
        let due = !self.looking && self.looked.is_none_or(|at| at.elapsed() >= every);
        self.looking |= due;
        due
    }

    /// The ports as they were before a command.
    pub fn before(&mut self, ports: BTreeSet<u16>) {
        self.before = ports;
        self.looking = false;
    }

    /// The items that change with the ports of this moment.
    pub fn found(&mut self, ports: &BTreeSet<u16>) -> Vec<(String, What)> {
        self.looking = false;
        self.looked = Some(Instant::now());
        let item = |port: u16, title: &str, up: bool| {
            let url = format!("http://localhost:{port}");
            (format!("link:{port}"), What::Link { url, port, title: title.to_owned(), up })
        };
        let mut out = Vec::new();
        self.up.retain(|&port, title| {
            let still = ports.contains(&port);
            if !still {
                out.push(item(port, title, false));
            }
            still
        });
        // A command that hasn't run yet has no name, and what is new then isn't its doing.
        if let Some((title, _)) = self.watch.as_ref().filter(|(title, _)| !title.is_empty()) {
            for &port in ports.difference(&self.before) {
                if let Entry::Vacant(new) = self.up.entry(port) {
                    new.insert(title.clone());
                    out.push(item(port, title, true));
                }
            }
        }
        out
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
    let mut ports = BTreeSet::new();
    if cfg!(target_os = "linux") {
        // "LISTEN 0 511 127.0.0.1:8765 0.0.0.0:* users:(("python3",pid=12,fd=3))"
        for line in output("ss", &["-ltnpH"]).lines() {
            let mut pids = line.split("pid=").skip(1);
            let found = pids.any(|rest| {
                rest.split(',').next().and_then(|of| of.parse().ok()).is_some_and(ours)
            });
            if found {
                ports.extend(line.split_whitespace().nth(3).and_then(port_of));
            }
        }
    } else {
        // One field a line: "p123" for a process, "n127.0.0.1:8765" for what it listens on.
        let list = output("/usr/sbin/lsof", &["-nP", "-a", "-iTCP", "-sTCP:LISTEN", "-Fn"]);
        let mut theirs = false;
        for line in list.lines() {
            if let Some(of) = line.strip_prefix('p') {
                theirs = of.parse().ok().is_some_and(ours);
            } else if let Some(address) = line.strip_prefix('n')
                && theirs
            {
                ports.extend(port_of(address));
            }
        }
    }
    ports
}

fn port_of(address: &str) -> Option<u16> {
    address.rsplit_once(':')?.1.parse().ok()
}

fn below(pid: u32) -> BTreeSet<u32> {
    let table = output("ps", &["-ax", "-o", "pid=,ppid="]);
    let pairs: Vec<(u32, u32)> = table
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace().map(str::parse);
            Some((fields.next()?.ok()?, fields.next()?.ok()?))
        })
        .collect();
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

fn output(program: &str, args: &[&str]) -> String {
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).stderr(Stdio::null());
    let output = command.output().map(|output| output.stdout).unwrap_or_default();
    String::from_utf8_lossy(&output).into_owned()
}
