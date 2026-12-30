// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A TCP port on which nothing answers, for a test that starts a server there or wants nobody.

use std::io::ErrorKind;
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener};

/// One that is free on both addresses of "localhost": another program can have it on `[::1]` alone,
/// and then something still answers there once the test's own server has gone.
pub fn free() -> u16 {
    loop {
        let ours = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = ours.local_addr().unwrap().port();
        let other = TcpListener::bind((Ipv6Addr::LOCALHOST, port));
        // Any other error means that this computer has no IPv6.
        if other.err().is_none_or(|error| error.kind() != ErrorKind::AddrInUse) {
            return port;
        }
    }
}
