// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Web apps on this machine: an address with a port in the output, while something listens there.

use crate::hub::Cx;
use kr_wire::What;
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::time::{sleep, timeout};

/// The ports that one session watches at most.
const MOST: usize = 8;
/// A longer address isn't one that a person opens.
const LONGEST: usize = 2048;
/// How often a port is looked at while a phone looks at the session, and otherwise.
const SEEN: Duration = Duration::from_secs(2);
const UNSEEN: Duration = Duration::from_secs(60);

#[derive(Clone, Default)]
pub struct Links {
    watched: Arc<Mutex<Watched>>,
}

#[derive(Default)]
struct Watched {
    ports: BTreeMap<u16, Site>,
    /// Numbers the watchers, so that one whose port was given up knows.
    started: u64,
}

struct Site {
    url: String,
    up: bool,
    watcher: u64,
}

fn lock(watched: &Mutex<Watched>) -> MutexGuard<'_, Watched> {
    watched.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Links {
    /// Adds the addresses in the text, styled or not.
    pub fn look(&self, cx: &Cx, text: &str) {
        for (url, port) in find(text) {
            self.add(cx, url, port, false);
        }
    }

    /// Watches again what an earlier main process watched and has put in the conversation.
    pub fn restore(&self, cx: &Cx, addresses: &[String]) {
        for (url, port) in addresses.iter().flat_map(|address| find(address)) {
            self.add(cx, url, port, true);
        }
    }

    pub fn addresses(&self) -> Vec<String> {
        lock(&self.watched).ports.values().map(|site| site.url.clone()).collect()
    }

    fn add(&self, cx: &Cx, url: String, port: u16, known: bool) {
        let mut watched = lock(&self.watched);
        if let Some(site) = watched.ports.get_mut(&port) {
            // The watcher says the new address.
            site.url = url;
            return;
        }
        if watched.ports.len() >= MOST {
            // The place of one that is down is free for a new one.
            let down = watched.ports.iter().find(|(_, site)| !site.up).map(|(port, _)| *port);
            let Some(down) = down else { return };
            watched.ports.remove(&down);
        }
        watched.started += 1;
        let watcher = watched.started;
        watched.ports.insert(port, Site { url, up: false, watcher });
        tokio::spawn(watch(cx.clone(), self.watched.clone(), port, watcher, known));
    }
}

async fn watch(cx: Cx, watched: Arc<Mutex<Watched>>, port: u16, watcher: u64, known: bool) {
    // A server may print its address a moment before it listens.
    let mut up = listens(port).await;
    for _ in 0..10 {
        if up || known {
            break;
        }
        sleep(Duration::from_millis(500)).await;
        up = listens(port).await;
    }
    let mut said = None;
    let arrived = cx.arrived();
    loop {
        let url = {
            let mut watched = lock(&watched);
            let Some(site) = watched.ports.get_mut(&port).filter(|site| site.watcher == watcher)
            else {
                return;
            };
            site.up = up;
            let url = site.url.clone();
            // Nothing ever listened here.
            if !up && !known && said.is_none() {
                watched.ports.remove(&port);
                return;
            }
            url
        };
        if said.as_ref() != Some(&(url.clone(), up)) {
            said = Some((url.clone(), up));
            let link = What::Link { url, port, title: String::new(), up };
            cx.put(format!("link-{port}"), link);
        }
        // Made before the look, so that a phone that comes in between is not missed.
        let comes = arrived.notified();
        if cx.looked_at() {
            sleep(SEEN).await;
        } else {
            // A phone that comes is told what is so now, not what was so a minute ago.
            tokio::select! {
                () = sleep(UNSEEN) => {}
                () = comes => {}
            }
        }
        if cx.info().is_none() {
            return;
        }
        up = listens(port).await;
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
        let rest = rest.char_indices().nth(LONGEST).map_or(rest, |(end, _)| &rest[..end]);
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
pub fn plain(text: &str) -> String {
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
