// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The endpoint that phones connect to. There is none until a phone is paired or `kr pair` runs.
//! On a Mac it has no direct paths until a phone is paired and the person has allowed the local
//! network (see `local`).
//!
//! A new one is made after the computer slept, and when the relay can be reached again after an
//! outage: iroh waits up to 16 seconds by then, and a phone should be back within two.

use super::relays::Relays;
use super::{Link, local, stream};
use crate::hub::now;
use kr_net::iroh::endpoint::Connection;
use kr_net::iroh::{Endpoint, RelayUrl, Watcher};
use kr_wire::{ALPN, JOIN_ALPN, PAIR_ALPN, closed};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::net::UdpSocket;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::{Notify, watch};
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::{sleep, sleep_until, timeout};

/// How often the endpoint is looked at while something is under way or wrong with it.
const WRONG: Duration = Duration::from_secs(1);
/// And while nothing is: seldom, so that a computer where nothing happens isn't woken every
/// second. What changes with the relay, and a code for pairing, are heard of at once. A sleep
/// that the relay doesn't tell of is noticed this much later: the timer stands still with it.
const WELL: Duration = Duration::from_secs(5);
/// How long a computer must have slept before its connections are surely dead.
const ASLEEP: Duration = Duration::from_secs(20);
/// How long the relay may be out of reach before a fresh start is worth trying.
const DOWN: Duration = Duration::from_secs(2);
/// The same for an endpoint that hasn't had the relay yet. On Windows it takes 3 seconds to pick
/// one, and a fresh start in that time would only begin the wait again.
const FIRST: Duration = Duration::from_secs(10);
/// How long after a fresh start that didn't help before the next one.
const AGAIN: Duration = Duration::from_secs(30);
/// Connections that are still being set up.
const HANDSHAKES: usize = 64;
/// How long the endpoint stays once nobody can be there, so that what was said last gets out.
const IDLE: Duration = Duration::from_secs(10);
/// How often it is looked at whether direct paths are still, or now, allowed.
const ALLOWED: Duration = Duration::from_secs(60);
const REFUSED: Duration = Duration::from_secs(3);
/// How long a Mac that let kr send has to say no before it counts. It also says so for a moment
/// after it slept.
const STAYS: Duration = Duration::from_secs(5);
/// How long the relay is missing before the person is told. A start and a short gap are not news.
const SETTLE: u64 = 5_000;

/// Whether phones can get to this computer now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Reach {
    /// Also while no phone is paired: nothing listens then.
    #[default]
    Ok,
    /// This computer has had no network since then.
    NoNetwork { since: u64 },
    /// It has one, and our relay can't be reached through it since then.
    NoRelay { since: u64 },
}

pub struct Net {
    endpoint: watch::Sender<Option<Endpoint>>,
    stopped: watch::Sender<bool>,
    /// There may be somebody to listen for now.
    wanted: Notify,
    /// A relay that a phone's connection found to be gone, and where to go from it.
    gone: watch::Sender<Option<(RelayUrl, RelayUrl)>>,
    /// Since when the relay has been missing.
    lost: Mutex<Option<u64>>,
}

impl Default for Net {
    fn default() -> Net {
        Net {
            endpoint: watch::channel(None).0,
            stopped: watch::channel(false).0,
            wanted: Notify::new(),
            gone: watch::channel(None).0,
            lost: Mutex::new(None),
        }
    }
}

impl Net {
    /// The endpoint, once there is one.
    pub async fn endpoint(&self) -> Option<Endpoint> {
        let mut current = self.endpoint.subscribe();
        let found = current.wait_for(Option::is_some).await.ok()?;
        found.clone()
    }

    pub fn wake(&self) {
        self.wanted.notify_one();
    }

    fn lost(&self) -> MutexGuard<'_, Option<u64>> {
        self.lost.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn reach(&self) -> Reach {
        match *self.lost() {
            Some(since) if now().saturating_sub(since) >= SETTLE => {
                if networked() {
                    Reach::NoRelay { since }
                } else {
                    Reach::NoNetwork { since }
                }
            }
            _ => Reach::Ok,
        }
    }

    pub async fn stop(&self) {
        self.stopped.send_replace(true);
        let endpoint = self.endpoint.send_replace(None);
        if let Some(endpoint) = endpoint {
            let _ = timeout(Duration::from_secs(2), endpoint.close()).await;
        }
    }
}

pub async fn keep(link: Link) {
    let net = &link.inner.net;
    let mut stopped = net.stopped.subscribe();
    // When a fresh start was last tried without the relay coming back.
    let mut tried: Option<Instant> = None;
    let mut relays = Relays::new();
    let mut direct = false;
    while !*stopped.borrow() {
        if !wanted(&link) {
            tried = None;
            *net.lost() = None;
            tokio::select! {
                () = net.wanted.notified() => continue,
                _ = stopped.wait_for(|stopped| *stopped) => return,
            }
        }
        let protocols = [ALPN, PAIR_ALPN, JOIN_ALPN];
        // Once an endpoint takes direct paths, only `stale` takes that back.
        direct = direct || may_go_direct(&link);
        let made = match direct {
            true => kr_net::endpoint(link.inner.key.clone(), &protocols).await,
            false => kr_net::relayed_endpoint(link.inner.key.clone(), &protocols).await,
        };
        let endpoint = match made {
            Ok(endpoint) => endpoint,
            Err(error) => {
                tracing::warn!("can't listen for phones: {error}");
                net.lost().get_or_insert_with(now);
                sleep(Duration::from_secs(5)).await;
                continue;
            }
        };
        relays.keep_to(&endpoint).await;
        net.endpoint.send_replace(Some(endpoint.clone()));
        let reachable = tokio::select! {
            () = accept(&link, &endpoint) => true,
            reachable = stale(&link, &endpoint, &mut direct, &mut relays, &mut tried) => reachable,
            _ = stopped.wait_for(|stopped| *stopped) => return,
        };
        net.endpoint.send_replace(None);
        relays.stop_checking();
        for connection in link.inner.phones.connections() {
            connection.close(closed::RESTARTING.into(), b"");
        }
        // An old endpoint that lived on would connect to the relay again and take the new one's
        // place there. A close that is cut off half way leaves it living, so it runs to its end on
        // a task of its own. After the network was away that end is most of a minute off, spent
        // waiting for connections that are gone: then the endpoint is dropped instead, which stops
        // it at once.
        if reachable {
            let closing = tokio::spawn(async move { endpoint.close().await });
            let _ = timeout(Duration::from_secs(1), closing).await;
        } else {
            // A connection that still works says why it ends, so that the phone comes back at once.
            sleep(Duration::from_millis(100)).await;
        }
    }
}

/// Whether anybody can be there: a paired phone, one that is being paired or brings a used code, or
/// a removed one that has yet to hear of it. A computer that is signed in listens too: the account's
/// phones add it, and say when to look at the account.
fn wanted(link: &Link) -> bool {
    !link.inner.phones.is_empty()
        || link.inner.phones.owes_word()
        || link.inner.pairing.is_open()
        || link.inner.pairing.leads_here()
        || link.inner.account.is_busy()
        || link.inner.account.signed().is_some()
}

async fn accept(link: &Link, endpoint: &Endpoint) {
    // Both go with this, so that nothing keeps an endpoint that was given up alive: the
    // handshakes, and what listens for loss.
    let mut running = JoinSet::new();
    let (_given_up, current) = watch::channel(());
    let mut handshakes = VecDeque::new();
    while let Some(incoming) = endpoint.accept().await {
        while running.try_join_next().is_some() {}
        handshakes.retain(|handshake: &AbortHandle| !handshake.is_finished());
        // With too many on the way the oldest makes way, so that handshakes that somebody starts
        // and never finishes can't keep a phone out.
        if handshakes.len() >= HANDSHAKES
            && let Some(oldest) = handshakes.pop_front()
        {
            oldest.abort();
        }
        let (link, endpoint, current) = (link.clone(), endpoint.clone(), current.clone());
        let handshake = running.spawn(async move {
            let connection = timeout(Duration::from_secs(10), async { incoming.await }).await;
            let Ok(Ok(connection)) = connection else { return };
            if connection.alpn() == ALPN {
                let listening =
                    listen_for_loss(link.clone(), endpoint, connection.clone(), current);
                tokio::spawn(listening);
            }
            // A task of its own, which making way for a handshake doesn't touch.
            tokio::spawn(async move {
                if connection.alpn() == ALPN {
                    link.look_at_the_door(&connection.remote_id().to_string()).await;
                    stream::serve(link, connection).await;
                } else if connection.alpn() == PAIR_ALPN {
                    link.inner.pairing.serve(&link, connection).await;
                } else if connection.alpn() == JOIN_ALPN {
                    super::join::serve(link, connection).await;
                }
            });
        });
        handshakes.push_back(handshake);
    }
}

/// Says when the relay that carries a phone's connection is gone, for as long as the endpoint
/// that it came to is the one in use.
async fn listen_for_loss(
    link: Link,
    endpoint: Endpoint,
    connection: Connection,
    mut current: watch::Receiver<()>,
) {
    tokio::select! {
        _ = current.changed() => {}
        _ = connection.closed() => {}
        lost = kr_net::lost_relay(&endpoint, &connection) => {
            link.inner.net.gone.send_replace(Some(lost));
        }
    }
}

/// Not before a phone is paired: the first look makes a Mac ask its person about the local
/// network, and that question must not stand between a phone and its pairing.
fn may_go_direct(link: &Link) -> bool {
    !cfg!(target_os = "macos") || (!link.inner.phones.is_empty() && local::allowed() == Some(true))
}

/// Returns when this endpoint should give way to a new one, and says whether what is connected to
/// it can still be reached.
async fn stale(
    link: &Link,
    endpoint: &Endpoint,
    direct: &mut bool,
    relays: &mut Relays,
    tried: &mut Option<Instant>,
) -> bool {
    let mut home = endpoint.home_relay_status();
    let mut due = Instant::now();
    let (mut mono, mut wall) = (Instant::now(), SystemTime::now());
    let mut down: Option<Instant> = None;
    let mut used = Instant::now();
    let mut patience = FIRST;
    let mut looked = Instant::now();
    let mut refused: Option<Instant> = None;
    let mut gone = link.inner.net.gone.subscribe();
    loop {
        tokio::select! {
            () = sleep_until(due.into()) => {}
            Ok(_) = home.updated() => {}
            () = link.inner.net.wanted.notified() => {}
            Ok(()) = gone.changed() => {
                let lost = gone.borrow_and_update().clone();
                if let Some((lost, next)) = lost
                    && relays.leave(endpoint, &lost, &next).await
                {
                    (down, patience) = (None, FIRST);
                }
                continue;
            }
        }
        // The monotonic clock stands still while the computer sleeps, the wall clock doesn't.
        let slept = wall.elapsed().unwrap_or_default().saturating_sub(mono.elapsed());
        (mono, wall) = (Instant::now(), SystemTime::now());
        due = mono + WRONG;
        if wanted(link) {
            used = Instant::now();
        } else if used.elapsed() >= IDLE {
            return true;
        }
        if slept > ASLEEP {
            tracing::info!("the computer slept, connecting afresh");
            link.inner.account.look_soon();
            return false;
        }
        // A new endpoint would cut off a phone that is being paired or joined.
        let busy = link.inner.pairing.is_open() || link.inner.account.is_busy();
        if busy {
            looked = Instant::now();
        }
        // Looked at again soon while the answer is awaited or in doubt, seldom once it is yes.
        let every = if *direct && refused.is_none() { ALLOWED } else { REFUSED };
        if looked.elapsed() >= every && !link.inner.phones.is_empty() {
            looked = Instant::now();
            if !*direct {
                if may_go_direct(link) {
                    *direct = true;
                    tracing::info!("phones may now come straight to this computer");
                    return true;
                }
            } else if local::allowed() != Some(false) {
                refused = None;
            } else if refused.get_or_insert_with(Instant::now).elapsed() >= STAYS {
                *direct = false;
                tracing::info!("this computer may not use its network, so phones come by relay");
                return true;
            }
        }
        if relays.back(endpoint).await {
            (down, patience) = (None, FIRST);
        }
        let here = relays.current();
        if home.get().iter().any(|status| status.url() == here && status.is_connected()) {
            if !busy && refused.is_none() && relays.on_first() {
                due = mono + WELL;
                // A Mac is asked about its network soon after a phone is paired.
                if !*direct && !link.inner.phones.is_empty() {
                    due = due.min(looked + REFUSED);
                }
            }
            (down, *tried) = (None, None);
            *link.inner.net.lost() = None;
            patience = DOWN;
            continue;
        }
        link.inner.net.lost().get_or_insert_with(now);
        let since = *down.get_or_insert_with(Instant::now);
        // Moving cuts nothing that still works, so it needn't wait as long as a fresh start.
        if since.elapsed() >= DOWN
            && let Some(moved) = relays.move_on(endpoint).await
        {
            if moved {
                (down, patience) = (None, FIRST);
            }
            // Looking takes a while, so how the relay is now is read anew.
            continue;
        }
        if since.elapsed() < patience {
            continue;
        }
        // A connection that goes directly must not be cut to get the relay back. One through the
        // relay is as good as gone.
        if !link.inner.phones.any_direct()
            && tried.is_none_or(|at| at.elapsed() >= AGAIN)
            && kr_net::answers(endpoint, relays.current()).await
        {
            tracing::info!("the relay is back in reach, connecting afresh");
            *tried = Some(Instant::now());
            return false;
        }
    }
}

/// Whether this computer has a way to the internet at all. Nothing is sent: connecting a datagram
/// socket only looks for a route, here to addresses that are kept for examples.
fn networked() -> bool {
    let routed =
        |from: &str, to: &str| UdpSocket::bind(from).and_then(|socket| socket.connect(to)).is_ok();
    routed("0.0.0.0:0", "192.0.2.1:9") || routed("[::]:0", "[2001:db8::1]:9")
}
