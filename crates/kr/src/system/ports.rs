// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a program and all that it started listen on.

use crate::system;
use std::collections::BTreeSet;
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};

/// The TCP ports of this process and all below it. It blocks.
pub fn of(pid: u32) -> BTreeSet<u16> {
    let below = below(pid);
    ports(|of| of == pid || below.contains(&of))
}

/// The TCP ports of what a process started. It blocks. That is what listens below it, and also what
/// left its parents (`nohup server &`) but still works in its folder.
///
/// `stand_in`: this process only stands in for its program, which runs directly below it and listens
/// for itself. `others`: shells and programs of other sessions, perhaps in the same folder. What
/// they and all below them listen on is theirs.
pub fn of_all(pid: u32, stand_in: bool, others: &[u32]) -> BTreeSet<u16> {
    let parents = parents();
    let below = below_in(&parents, &[pid]);
    let mut theirs = below_in(&parents, others);
    theirs.extend(others);
    let itself = |of: u32| of == pid || stand_in && parents.contains(&(of, pid));
    // In the home folder or at the top, that a program works there says nothing about who started it.
    let folder = system::folder_of(pid).filter(|folder| {
        folder.parent().is_some() && std::env::home_dir().as_ref() != Some(folder)
    });
    let ours = |of: u32| {
        !itself(of)
            && (below.contains(&of)
                || !theirs.contains(&of)
                    && folder.as_ref().is_some_and(|folder| {
                        system::folder_of(of).is_some_and(|works| works.starts_with(folder))
                    }))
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

/// Every process that this one started, and what those started.
pub fn below(pid: u32) -> BTreeSet<u32> {
    below_in(&parents(), &[pid])
}

/// These processes themselves are only among them where one of them is below another.
fn below_in(parents: &[(u32, u32)], pids: &[u32]) -> BTreeSet<u32> {
    let mut found = BTreeSet::new();
    let mut left = pids.to_vec();
    while let Some(parent) = left.pop() {
        for &(child, of) in parents {
            if of == parent && found.insert(child) {
                left.push(child);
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
