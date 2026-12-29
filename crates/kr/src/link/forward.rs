// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One connection to a server on this machine, for a phone that opened a `localhost` link. Never
//! to anywhere else.

use super::stream::failure;
use kr_net::iroh::endpoint::{RecvStream, SendStream};
use kr_net::send;
use kr_wire::{Opened, Why};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::time::timeout;

pub async fn run(port: u16, mut to: SendStream, from: RecvStream) {
    let Some(mut server) = connect(port).await else {
        let text = format!("Nothing is listening on port {port} on this computer.");
        let failure = failure(Why::NothingThere, &text);
        let _ = send(&mut to, &Opened::No { failure }).await;
        let _ = to.finish();
        return;
    };
    if send(&mut to, &Opened::Forwarding).await.is_err() {
        return;
    }
    let mut phone = tokio::io::join(from, to);
    let _ = tokio::io::copy_bidirectional(&mut phone, &mut server).await;
}

/// Servers listen on one of the two names of this computer.
async fn connect(port: u16) -> Option<TcpStream> {
    for address in [IpAddr::V4(Ipv4Addr::LOCALHOST), IpAddr::V6(Ipv6Addr::LOCALHOST)] {
        let connected = timeout(Duration::from_secs(5), TcpStream::connect((address, port))).await;
        if let Ok(Ok(server)) = connected {
            let _ = server.set_nodelay(true);
            return Some(server);
        }
    }
    None
}
