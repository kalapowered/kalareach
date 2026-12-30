// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a program and all that it started listen on.

use crate::system;
use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};

/// The TCP ports where somebody listens for this computer's own programs.
pub fn local() -> BTreeSet<u16> {
    let here = [IpAddr::from(Ipv4Addr::LOCALHOST), Ipv6Addr::LOCALHOST.into()];
    let all = system::listeners(|_| false).into_iter();
    all.filter(|(_, at, _)| at.is_unspecified() || here.contains(at))
        .map(|(.., port)| port)
        .collect()
}

/// Whether it is this process, or one below it, that answers at an address of this computer. It
/// blocks.
pub fn answers_at(pid: u32, at: SocketAddr) -> bool {
    let below = below(pid);
    is_theirs(&system::listeners(|of| of == pid || below.contains(&of)), at)
}

/// Among all that listen, what listens at just this address comes first, and then what listens at
/// all of them. What does so for IPv6 takes IPv4 too, unless somebody else is there for that.
fn is_theirs(all: &[(bool, IpAddr, u16)], at: SocketAddr) -> bool {
    let rank = |address: IpAddr| match address {
        address if address == at.ip() => Some(0),
        IpAddr::V4(all) if all.is_unspecified() && at.is_ipv4() => Some(1),
        IpAddr::V6(all) if all.is_unspecified() => Some(1 + u8::from(at.is_ipv4())),
        _ => None,
    };
    let there = all.iter().filter(|(.., port)| *port == at.port());
    // Of two at the same address, which only programs that work together can have, one is enough.
    let there = there.filter_map(|(theirs, address, _)| Some((rank(*address)?, !theirs)));
    there.min().is_some_and(|(_, others)| !others)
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
fn ports(ours: impl Fn(u32) -> bool) -> BTreeSet<u16> {
    let all = system::listeners(ours).into_iter();
    all.filter(|&(theirs, ..)| theirs).map(|(.., port)| port).collect()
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn finds_who_answers_at_an_address() {
        let us = std::process::id();
        let (v4, v6) = (IpAddr::from(Ipv4Addr::LOCALHOST), IpAddr::from(Ipv6Addr::LOCALHOST));
        for (address, over_v4, over_v6) in
            [("127.0.0.1", true, false), ("0.0.0.0", true, false), ("::1", false, true)]
        {
            // A machine may have no IPv6.
            let socket = match TcpListener::bind((address, 0)) {
                Err(_) if address.contains(':') => continue,
                socket => socket.expect("a port"),
            };
            let port = socket.local_addr().expect("an address").port();
            let answers = |at| answers_at(us, SocketAddr::new(at, port));
            assert_eq!((answers(v4), answers(v6)), (over_v4, over_v6), "{address}");
            drop(socket);
            assert!(!answers(v4) && !answers(v6), "{address} is closed");
        }
    }

    #[test]
    fn whoever_listens_at_just_the_address_comes_first() {
        let at = |address: &str| address.parse::<IpAddr>().expect("an address");
        let theirs = |ours: &str, others: &str, asked: &str| {
            let all = [(true, at(ours), 5173), (false, at(others), 5173), (false, at(asked), 80)];
            is_theirs(&all, SocketAddr::new(at(asked), 5173))
        };
        assert!(theirs("::1", "127.0.0.1", "::1"));
        assert!(!theirs("::1", "127.0.0.1", "127.0.0.1"));
        assert!(theirs("127.0.0.1", "0.0.0.0", "127.0.0.1"));
        assert!(!theirs("::", "0.0.0.0", "127.0.0.1"));
        assert!(theirs("::", "192.168.1.5", "127.0.0.1"));
        assert!(!theirs("192.168.1.5", "10.0.0.1", "127.0.0.1"));
    }
}
