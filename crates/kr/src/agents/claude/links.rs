// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Web apps that Claude Code starts: a port that something below it listens on after a command of
//! its shell, and didn't before.

use super::text::short;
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

/// The TCP ports that the processes below this one listen on. It blocks.
pub fn listening(pid: u32) -> BTreeSet<u16> {
    let below = below(pid);
    if below.is_empty() {
        return BTreeSet::new();
    }
    if cfg!(target_os = "linux") {
        // "LISTEN 0 511 127.0.0.1:8765 0.0.0.0:* users:(("python3",pid=12,fd=3))"
        let ports = output("ss", &["-ltnpH"]);
        let ours = ports.lines().filter(|line| {
            let mut pids = line.split("pid=").skip(1);
            pids.any(|rest| rest.split(',').next().is_some_and(|pid| below.contains(pid)))
        });
        ours.filter_map(|line| port_of(line.split_whitespace().nth(3)?)).collect()
    } else {
        // One field a line: "p123" for a process, "n127.0.0.1:8765" for what it listens on.
        let list = below.into_iter().collect::<Vec<_>>().join(",");
        let ports =
            output("/usr/sbin/lsof", &["-nP", "-a", "-iTCP", "-sTCP:LISTEN", "-Fn", "-p", &list]);
        ports.lines().filter_map(|line| port_of(line.strip_prefix('n')?)).collect()
    }
}

fn port_of(address: &str) -> Option<u16> {
    address.rsplit_once(':')?.1.parse().ok()
}

fn below(pid: u32) -> BTreeSet<String> {
    let table = output("ps", &["-ax", "-o", "pid=,ppid="]);
    let pairs: Vec<(&str, &str)> = table
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some((fields.next()?, fields.next()?))
        })
        .collect();
    let mut found = BTreeSet::new();
    let mut parents = vec![pid.to_string()];
    while let Some(parent) = parents.pop() {
        for (child, of) in &pairs {
            if *of == parent && found.insert((*child).to_owned()) {
                parents.push((*child).to_owned());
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
