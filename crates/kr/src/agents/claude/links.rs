// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Web apps that Claude Code starts: a port that something of its listens on after a command of
//! its shell, and didn't before.

use crate::system;
use kr_wire::What;
use std::collections::BTreeSet;
#[cfg(unix)]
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
    /// Until when the ports of a command are wanted, and whether that command has run.
    watch: Option<(Instant, bool)>,
    up: BTreeSet<u16>,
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
        let item = |port: u16, up: bool| {
            let url = format!("http://localhost:{port}");
            (format!("link:{port}"), What::Link { url, port, title: String::new(), up })
        };
        let mut out = Vec::new();
        self.up.retain(|&port| {
            let still = ports.contains(&port);
            if !still {
                out.push(item(port, false));
            }
            still
        });
        // Before the command has run, what is new isn't its doing.
        if self.watch.is_some_and(|(_, ran)| ran) {
            for &port in ports.difference(&self.before) {
                if self.up.insert(port) {
                    out.push(item(port, true));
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
    listeners().into_iter().filter(|&(of, _)| ours(of)).map(|(_, port)| port).collect()
}

/// Every TCP port that is listened on, with the process that does it.
#[cfg(target_os = "linux")]
fn listeners() -> Vec<(u32, u16)> {
    // "LISTEN 0 511 127.0.0.1:8765 0.0.0.0:* users:(("python3",pid=12,fd=3))"
    let mut all = Vec::new();
    for line in output("ss", &["-ltnpH"]).lines() {
        let Some(port) = line.split_whitespace().nth(3).and_then(port_of) else { continue };
        for rest in line.split("pid=").skip(1) {
            all.extend(rest.split(',').next().and_then(|of| of.parse().ok()).map(|of| (of, port)));
        }
    }
    all
}

#[cfg(target_os = "macos")]
fn listeners() -> Vec<(u32, u16)> {
    // One field a line: "p123" for a process, "n127.0.0.1:8765" for what it listens on.
    let list = output("/usr/sbin/lsof", &["-nP", "-a", "-iTCP", "-sTCP:LISTEN", "-Fn"]);
    let mut all = Vec::new();
    let mut of = None;
    for line in list.lines() {
        if let Some(number) = line.strip_prefix('p') {
            of = number.parse().ok();
        } else if let Some(address) = line.strip_prefix('n') {
            all.extend(of.zip(port_of(address)));
        }
    }
    all
}

#[cfg(windows)]
fn listeners() -> Vec<(u32, u16)> {
    system::listeners()
}

#[cfg(unix)]
fn port_of(address: &str) -> Option<u16> {
    address.rsplit_once(':')?.1.parse().ok()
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
#[cfg(unix)]
fn parents() -> Vec<(u32, u32)> {
    output("ps", &["-ax", "-o", "pid=,ppid="])
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace().map(str::parse);
            Some((fields.next()?.ok()?, fields.next()?.ok()?))
        })
        .collect()
}

#[cfg(windows)]
fn parents() -> Vec<(u32, u32)> {
    kr_hold::windows::console::processes().into_iter().map(|(pid, (of, _))| (pid, of)).collect()
}

#[cfg(unix)]
fn output(program: &str, args: &[&str]) -> String {
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).stderr(Stdio::null());
    let output = command.output().map(|output| output.stdout).unwrap_or_default();
    String::from_utf8_lossy(&output).into_owned()
}
