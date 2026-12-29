// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Whether phones may come straight to this computer over its local network.
//!
//! A Mac asks its person before a program may use that network. Until the answer is yes it lets
//! the program hear from there and drops what it sends, so a connection that takes such a path
//! goes silent. The endpoint has no direct paths until then: everything goes through the relay.

/// Whether this computer lets kr send to the networks that it is on: None while there is none to
/// ask about. The first ask is what makes a Mac put the question to its person.
#[cfg(target_os = "macos")]
pub fn allowed() -> Option<bool> {
    use socket2::{Domain, Socket, Type};
    use std::net::SocketAddr;

    // The group that names are announced to, and the discard port: nothing answers this. Sent
    // through each network in turn, so that a VPN which takes the rest doesn't answer for them.
    let group = SocketAddr::from(([224, 0, 0, 251], 9)).into();
    let mut answer = None;
    let networks = netdev::get_interfaces()
        .into_iter()
        .filter(|network| network.is_up() && network.is_broadcast() && !network.is_loopback())
        .flat_map(|network| network.ipv4);
    for network in networks {
        let sent = Socket::new(Domain::IPV4, Type::DGRAM, None).and_then(|socket| {
            socket.set_multicast_if_v4(&network.addr())?;
            socket.send_to(&[], &group)
        });
        match sent {
            Ok(_) => answer = Some(true),
            // "No route to host" is how a Mac that may not send says so.
            Err(error) if error.raw_os_error() == Some(libc::EHOSTUNREACH) => return Some(false),
            Err(_) => {}
        }
    }
    answer
}

#[cfg(not(target_os = "macos"))]
pub fn allowed() -> Option<bool> {
    Some(true)
}
