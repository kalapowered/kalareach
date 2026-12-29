// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Web apps on this machine: an address with a port in the output, while something listens there.

use crate::hub::Cx;
use kr_wire::What;
use std::collections::BTreeSet;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::time::{sleep, timeout};

/// The ports that are watched.
#[derive(Clone, Default)]
pub struct Links {
    watched: Arc<Mutex<BTreeSet<u16>>>,
}

impl Links {
    /// Adds the addresses in the text, styled or not.
    pub fn look(&self, cx: &Cx, text: &str) {
        for (url, port) in find(text) {
            let mut watched = self.watched.lock().unwrap_or_else(|p| p.into_inner());
            if watched.insert(port) {
                tokio::spawn(watch(cx.clone(), self.watched.clone(), url, port));
            }
        }
    }
}

async fn watch(cx: Cx, watched: Arc<Mutex<BTreeSet<u16>>>, url: String, port: u16) {
    // A server may print its address a moment before it listens.
    let mut up = false;
    for _ in 0..10 {
        up = listens(port).await;
        if up {
            break;
        }
        sleep(Duration::from_millis(500)).await;
    }
    if !up {
        watched.lock().unwrap_or_else(|p| p.into_inner()).remove(&port);
        return;
    }
    loop {
        let link = What::Link { url: url.clone(), port, title: format!("localhost:{port}"), up };
        cx.put(format!("link-{port}"), link);
        loop {
            sleep(Duration::from_secs(2)).await;
            if cx.info().is_none() {
                return;
            }
            let now = listens(port).await;
            if now != up {
                up = now;
                break;
            }
        }
    }
}

async fn listens(port: u16) -> bool {
    for address in
        [SocketAddr::from((Ipv4Addr::LOCALHOST, port)), (Ipv6Addr::LOCALHOST, port).into()]
    {
        let connect = timeout(Duration::from_millis(300), TcpStream::connect(address));
        if matches!(connect.await, Ok(Ok(_))) {
            return true;
        }
    }
    false
}

/// The addresses of this machine with a port: what to open, and the port.
fn find(text: &str) -> Vec<(String, u16)> {
    let plain = plain(text);
    let mut found = Vec::new();
    for (at, _) in plain.match_indices("http") {
        let rest = &plain[at..];
        let end = rest.find(|c: char| c.is_whitespace() || "\"'<>`".contains(c));
        let url =
            rest[..end.unwrap_or(rest.len())].trim_end_matches(['.', ',', ';', ':', ')', ']']);
        let Some((scheme, after)) = url.split_once("://") else { continue };
        if scheme != "http" && scheme != "https" {
            continue;
        }
        let here = ["localhost", "127.0.0.1", "0.0.0.0", "[::1]", "[::]"];
        let Some(after) = here.iter().find_map(|host| after.strip_prefix(host)) else { continue };
        let Some(after) = after.strip_prefix(':') else { continue };
        let digits = after.len() - after.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        let Ok(port) = after[..digits].parse::<u16>() else { continue };
        let path = &after[digits..];
        if port != 0 && (path.is_empty() || path.starts_with(['/', '?', '#'])) {
            found.push((format!("{scheme}://localhost:{port}{path}"), port));
        }
    }
    found
}

/// The text without its colours and weight.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('\x1b') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = rest.find('m').map_or(rest.len(), |end| end + 1);
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}
