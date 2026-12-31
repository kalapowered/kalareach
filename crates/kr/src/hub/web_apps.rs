// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The cards of web apps in a session's conversation. The shell and the agents say where one may
//! be. Whether something listens there is seen from the port alone, for as long as the session is
//! open: a server can outlive the agent that started it, and the main process too.
//!
//! One task for each session looks, and nothing else changes what a card says.

pub mod links;

use super::{Cx, Hub, Live, now};
use crate::{system, web};
use futures_util::future::join_all;
use kr_wire::{Item, What};
use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::sync::{Mutex, Notify};
use tokio::task::spawn_blocking;
use tokio::time::{Instant, sleep_until, timeout};

/// How long a port is tried after it was named: a server may print its address before it listens.
const TRIED: Duration = Duration::from_secs(5);
/// The ports that are tried so, and those that one look connects to, at most.
const MOST: usize = 32;
/// The time between two looks: while a port is tried, while a phone shows the session, and
/// otherwise.
const SOON: Duration = Duration::from_millis(500);
const SEEN: Duration = Duration::from_secs(2);
const UNSEEN: Duration = Duration::from_secs(60);
/// How old the system's list of ports may be. It costs more on macOS.
const FRESH: Duration = Duration::from_millis(if cfg!(target_os = "macos") { 5000 } else { 400 });

/// What is known of a session's web apps beside their cards.
#[derive(Default)]
pub struct WebApps {
    /// The ports that were named and have no card that says so yet.
    named: BTreeMap<u16, Named>,
    stirred: Arc<Notify>,
    /// The task runs.
    watched: bool,
}

struct Named {
    url: Option<String>,
    until: Instant,
}

impl Cx {
    /// Something may listen on this port of the computer, now or in a moment. It has a card once
    /// it does. `url`: the address that was named, if one was.
    pub fn web_app(&self, port: u16, url: Option<String>) {
        let begins = self.hub.live(&self.session, |live| {
            let until = Instant::now() + TRIED;
            let apps = &mut live.web_apps;
            if let Some(named) = apps.named.get_mut(&port) {
                named.until = until;
                named.url = url.or(named.url.take());
                return false;
            }
            let says_so = |item: &Item| match &item.what {
                What::Link { port: at, url: known, up, .. } => {
                    *at == port && *up && url.as_ref().is_none_or(|url| url == known)
                }
                _ => false,
            };
            if live.talk.web_apps().any(says_so) {
                return false;
            }
            if apps.named.len() >= MOST {
                let oldest = apps.named.iter().min_by_key(|(_, named)| named.until);
                let oldest = oldest.map(|(port, _)| *port);
                oldest.and_then(|oldest| apps.named.remove(&oldest));
            }
            apps.named.insert(port, Named { url, until });
            apps.stirred.notify_one();
            !std::mem::replace(&mut apps.watched, true)
        });
        if begins == Some(true) {
            tokio::spawn(self.clone().look_at_web_apps(false));
        }
    }

    /// Looks after the cards that an earlier main process put there.
    pub(super) fn take_over_web_apps(&self) {
        let begins = self.hub.live(&self.session, |live| {
            live.web_apps.watched = live.talk.web_apps().next().is_some();
            live.web_apps.watched
        });
        if begins == Some(true) {
            tokio::spawn(self.clone().look_at_web_apps(true));
        }
    }

    /// `anew`: the first look tells the phones of every card. They may have heard of a change that
    /// the last main process didn't live to write down.
    async fn look_at_web_apps(self, mut anew: bool) {
        let ours = |live: &mut Live| (live.arrived.clone(), live.web_apps.stirred.clone());
        let Some((arrived, stirred)) = self.hub.live(&self.session, ours) else { return };
        loop {
            let began = Instant::now();
            // None when the session is over, or was lost and taken in again with a task of its own.
            let ports = self.hub.live(&self.session, |live| {
                Arc::ptr_eq(&live.arrived, &arrived).then(|| live.web_app_ports())
            });
            let Some(ports) = ports.flatten().filter(|ports| !ports.is_empty()) else { return };
            // A server may write down every connection, or take one at a time. So it is looked for
            // in the system's list, and only what isn't there is tried: another person's, or one
            // behind a forwarded port.
            let listed = listed().await;
            let (there, rest): (Vec<_>, Vec<_>) =
                ports.into_iter().partition(|port| listed.contains(port));
            let tried = rest.into_iter().take(MOST).map(async |port| (port, answers(port).await));
            let mut found: BTreeMap<_, _> = join_all(tried).await.into_iter().collect();
            found.extend(there.into_iter().map(|port| (port, true)));
            let Some((opened, again)) =
                self.hub.web_apps_are(&self.session, &arrived, &found, std::mem::take(&mut anew))
            else {
                return;
            };
            for (id, port) in opened {
                self.name_web_app(id, port);
            }
            // Made before the look, so that a phone that comes in between is not missed.
            let comes = arrived.notified();
            let wait = match (again, self.looked_at()) {
                (true, _) => SOON,
                (false, true) => SEEN,
                (false, false) => UNSEEN,
            };
            tokio::select! {
                () = sleep_until(began + wait) => {}
                // It is told what is so now, not what was so a minute ago.
                () = comes => {}
                () = stirred.notified() => sleep_until(began + SOON).await,
            }
        }
    }

    /// The card is named after its page.
    fn name_web_app(&self, id: String, port: u16) {
        let cx = self.clone();
        tokio::spawn(async move {
            if let Some(title) = web::page_title(port).await {
                cx.hub.name_web_app(&cx.session, &id, title);
            }
        });
    }
}

impl Live {
    /// What to look at: the ports of the cards that say "Open", those that were named, and those
    /// of the other cards, the newest first. With none of them the task ends.
    fn web_app_ports(&mut self) -> Vec<u16> {
        let cards = |open: bool| {
            self.talk.web_apps().filter_map(move |item| match item.what {
                What::Link { port, up, .. } => (up == open).then_some(port),
                _ => None,
            })
        };
        let mut seen = BTreeSet::new();
        let named = self.web_apps.named.keys().copied();
        let mut ports: Vec<u16> = cards(true).chain(named).chain(cards(false)).collect();
        ports.retain(|port| seen.insert(*port));
        self.web_apps.watched = !ports.is_empty();
        ports
    }
}

impl Hub {
    /// The shells of all sessions but this one.
    pub fn other_shells(&self, session: &str) -> Vec<u32> {
        let state = self.state();
        let others = state.sessions.iter().filter(|(id, live)| *id != session && live.shell != 0);
        others.map(|(_, live)| live.shell).collect()
    }

    /// Has the cards say what was found, by port. Gives the cards that opened, and whether a port
    /// that was named is still to be tried. None when the session isn't the one that was looked at.
    fn web_apps_are(
        &self,
        session: &str,
        arrived: &Arc<Notify>,
        found: &BTreeMap<u16, bool>,
        anew: bool,
    ) -> Option<(Vec<(String, u16)>, bool)> {
        let mut state = self.state();
        let live = state.sessions.get_mut(session)?;
        if !Arc::ptr_eq(&live.arrived, arrived) {
            return None;
        }
        let (mut opened, mut events) = (Vec::new(), Vec::new());
        for (&port, &is_up) in found {
            let named = if is_up { live.web_apps.named.remove(&port) } else { None };
            let of_port =
                |item: &&Item| matches!(item.what, What::Link { port: at, .. } if at == port);
            // An earlier version could have two of one port.
            let mut cards: Vec<Item> = live.talk.web_apps().filter(of_port).cloned().collect();
            let new = cards.is_empty() && named.is_some();
            if new {
                let url = format!("http://localhost:{port}");
                let what = What::Link { url, port, title: "Web app".into(), up: false };
                let id = format!("link-{port}");
                cards.push(Item { id, rev: 0, place: 0, at: now(), what, from: None });
            }
            let named = named.and_then(|named| named.url);
            for mut item in cards {
                let What::Link { url, up, title, .. } = &mut item.what else { continue };
                let other = named.as_ref().filter(|named| *named != url);
                if *up == is_up && other.is_none() && !anew {
                    continue;
                }
                if let Some(other) = other {
                    url.clone_from(other);
                }
                if let Some(page) = page_of(url) {
                    page.clone_into(title);
                }
                if !std::mem::replace(up, is_up) && is_up {
                    opened.push((item.id.clone(), port));
                }
                events.push(live.talk.put(session, item));
            }
        }
        let now = Instant::now();
        live.web_apps.named.retain(|_, named| named.until > now);
        let again = !live.web_apps.named.is_empty();
        // Only news is worth a save.
        if !events.is_empty() {
            live.dirty = true;
            live.wake.notify_one();
        }
        events.into_iter().for_each(|event| self.send(event));
        Some((opened, again))
    }

    fn name_web_app(&self, session: &str, id: &str, name: String) {
        let mut state = self.state();
        let Some(live) = state.sessions.get_mut(session) else { return };
        let Some(mut item) = live.talk.item(id).cloned() else { return };
        if let What::Link { url, title, up: true, .. } = &mut item.what
            && page_of(url).is_none()
            && *title != name
        {
            *title = name;
            let event = live.talk.put(session, item);
            live.dirty = true;
            live.wake.notify_one();
            self.send(event);
        }
    }
}

/// The page that an address names, such as "tides.html". The front page has another title, and a
/// server that only shows files has none there that says anything.
fn page_of(url: &str) -> Option<&str> {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let name = path.rsplit('/').next().unwrap_or(path);
    let is_page = [".html", ".htm"].iter().any(|end| name.len() > end.len() && name.ends_with(end));
    // Signs that an address writes as numbers don't read well.
    (is_page && !name.contains('%')).then_some(name)
}

/// The ports where somebody listens, for all sessions together.
async fn listed() -> Arc<BTreeSet<u16>> {
    static LAST: Mutex<Option<(Instant, Arc<BTreeSet<u16>>)>> = Mutex::const_new(None);
    let mut last = LAST.lock().await;
    if let Some((at, ports)) = &*last
        && at.elapsed() < FRESH
    {
        return ports.clone();
    }
    let at = Instant::now();
    let ports = Arc::new(spawn_blocking(system::local_ports).await.unwrap_or_default());
    *last = Some((at, ports.clone()));
    ports
}

async fn answers(port: u16) -> bool {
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

#[cfg(all(test, unix))]
mod tests {
    use super::super::tests::{machine, nano};
    use super::*;

    #[test]
    fn every_card_is_looked_at_and_only_news_is_told() {
        let hub = Hub::new(machine());
        hub.typed_at_desk(nano(), 0);
        let arrived = hub.arrived("s");
        let card = |port: u16, up: bool| {
            let what = What::Link {
                url: format!("http://localhost:{port}/a"),
                port,
                title: String::new(),
                up,
            };
            hub.put(
                "s",
                Item { id: format!("link-{port}"), rev: 0, place: 0, at: 0, what, from: None },
            );
        };
        (1..=40).for_each(|port| card(port, false));
        card(50, true);
        card(41, false);
        let ports = hub.live("s", Live::web_app_ports).expect("the session");
        assert_eq!((ports.len(), ports[0], ports[1]), (42, 50, 41));

        let (_, mut events) = hub.watch();
        let mut told = |port: u16, up: bool, anew: bool| {
            hub.live("s", |live| live.dirty = false);
            let found = BTreeMap::from([(port, up)]);
            hub.web_apps_are("s", &arrived, &found, anew).expect("the session");
            let told = std::iter::from_fn(|| events.try_recv().ok()).count();
            // Each look would else save the whole session.
            assert_eq!(hub.live("s", |live| live.dirty), Some(told > 0));
            told
        };
        assert_eq!((told(50, true, false), told(1, false, false)), (0, 0));
        assert_eq!((told(50, true, true), told(1, false, true)), (1, 1), "after a restart");
        assert_eq!((told(50, false, false), told(1, true, false)), (1, 1));
        // Nobody named this one.
        assert_eq!(told(60, true, false), 0);
        // An address that was named while the server started goes on its card.
        let named = |port: u16, url: &str| {
            let named = Named { url: Some(url.to_owned()), until: Instant::now() + TRIED };
            hub.live("s", |live| live.web_apps.named.insert(port, named));
        };
        named(60, "http://localhost:60/lab");
        named(1, "http://localhost:1/b");
        assert_eq!(told(60, false, false), 0);
        assert_eq!((told(60, true, false), told(1, true, false)), (1, 1));
        let url = |id: &str| match hub.live("s", |live| live.talk.item(id).cloned()) {
            Some(Some(Item { what: What::Link { url, up: true, .. }, .. })) => url,
            other => panic!("{other:?}"),
        };
        assert_eq!(url("link-60"), "http://localhost:60/lab");
        assert_eq!(url("link-1"), "http://localhost:1/b");
        // A card is called as the page that its address names, or else as the front page.
        let title = |id: &str| match hub.live("s", |live| live.talk.item(id).cloned()) {
            Some(Some(Item { what: What::Link { title, .. }, .. })) => title,
            other => panic!("{other:?}"),
        };
        hub.name_web_app("s", "link-60", "My lab".to_owned());
        assert_eq!(title("link-60"), "My lab");
        named(60, "http://localhost:60/notes/tides.html?dark#top");
        assert_eq!(told(60, true, false), 2, "its name, then its other address");
        hub.name_web_app("s", "link-60", "Directory listing for /".to_owned());
        assert_eq!(title("link-60"), "tides.html");
        // The session was lost and taken in again, and that one has a task of its own.
        let found = BTreeMap::from([(1, false)]);
        assert!(hub.web_apps_are("s", &Arc::default(), &found, false).is_none());
    }
}
