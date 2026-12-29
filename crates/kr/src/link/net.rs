// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The endpoint that phones connect to. A new one is made after the computer slept, and when the
//! relay can be reached again after an outage: iroh waits up to 16 seconds by then, and a phone
//! should be back within two.

use super::{Link, stream};
use kr_net::iroh::{Endpoint, Watcher};
use kr_wire::{ALPN, PAIR_ALPN, closed};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use tokio::net::TcpStream;
use tokio::sync::{Semaphore, watch};
use tokio::time::{MissedTickBehavior, interval, sleep, timeout};

/// How long a computer must have slept before its connections are surely dead.
const ASLEEP: Duration = Duration::from_secs(20);
/// How long the relay may be out of reach before a fresh start is worth trying.
const DOWN: Duration = Duration::from_secs(2);
/// How long after a fresh start that didn't help before the next one.
const AGAIN: Duration = Duration::from_secs(30);
/// Connections that are still being set up.
const HANDSHAKES: usize = 64;

pub struct Net {
    endpoint: watch::Sender<Option<Endpoint>>,
    stopped: watch::Sender<bool>,
}

impl Default for Net {
    fn default() -> Net {
        Net { endpoint: watch::channel(None).0, stopped: watch::channel(false).0 }
    }
}

impl Net {
    /// The endpoint, once there is one.
    pub async fn endpoint(&self) -> Option<Endpoint> {
        let mut current = self.endpoint.subscribe();
        let found = current.wait_for(Option::is_some).await.ok()?;
        found.clone()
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
    while !*stopped.borrow() {
        let endpoint = match kr_net::endpoint(link.inner.key.clone(), &[ALPN, PAIR_ALPN]).await {
            Ok(endpoint) => endpoint,
            Err(error) => {
                tracing::warn!("can't listen for phones: {error}");
                sleep(Duration::from_secs(5)).await;
                continue;
            }
        };
        net.endpoint.send_replace(Some(endpoint.clone()));
        tokio::select! {
            () = accept(&link, &endpoint) => {}
            () = stale(&link, &endpoint, &mut tried) => {}
            _ = stopped.wait_for(|stopped| *stopped) => return,
        }
        net.endpoint.send_replace(None);
        for connection in link.inner.phones.connections() {
            connection.close(closed::RESTARTING.into(), b"");
        }
        let _ = timeout(Duration::from_secs(1), endpoint.close()).await;
    }
}

async fn accept(link: &Link, endpoint: &Endpoint) {
    let handshakes = Arc::new(Semaphore::new(HANDSHAKES));
    while let Some(incoming) = endpoint.accept().await {
        // With too many on the way, dropping the next one refuses it.
        let Ok(permit) = handshakes.clone().try_acquire_owned() else { continue };
        let link = link.clone();
        tokio::spawn(async move {
            let connection = timeout(Duration::from_secs(10), async { incoming.await }).await;
            drop(permit);
            let Ok(Ok(connection)) = connection else { return };
            if connection.alpn() == ALPN {
                stream::serve(link, connection).await;
            } else if connection.alpn() == PAIR_ALPN {
                link.inner.pairing.serve(&link, connection).await;
            }
        });
    }
}

/// Returns when this endpoint should give way to a new one.
async fn stale(link: &Link, endpoint: &Endpoint, tried: &mut Option<Instant>) {
    let mut tick = interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let (mut mono, mut wall) = (Instant::now(), SystemTime::now());
    let mut down: Option<Instant> = None;
    loop {
        tick.tick().await;
        // The monotonic clock stands still while the computer sleeps, the wall clock doesn't.
        let slept = wall.elapsed().unwrap_or_default().saturating_sub(mono.elapsed());
        (mono, wall) = (Instant::now(), SystemTime::now());
        // Nobody to be there for.
        if link.inner.phones.is_empty() && !link.inner.pairing.is_showing() {
            down = None;
            continue;
        }
        if slept > ASLEEP {
            tracing::info!("the computer slept, connecting afresh");
            return;
        }
        if endpoint.home_relay_status().get().iter().any(|status| status.is_connected()) {
            (down, *tried) = (None, None);
            continue;
        }
        let since = *down.get_or_insert_with(Instant::now);
        // A connection that goes directly must not be cut to get the relay back.
        if since.elapsed() >= DOWN
            && !link.inner.phones.is_open()
            && tried.is_none_or(|at| at.elapsed() >= AGAIN)
            && reachable().await
        {
            tracing::info!("the relay is back in reach, connecting afresh");
            *tried = Some(Instant::now());
            return;
        }
    }
}

async fn reachable() -> bool {
    let relay = kr_net::relay();
    let (Some(host), Some(port)) = (relay.host_str(), relay.port_or_known_default()) else {
        return false;
    };
    // A name with a dot at the end is how a URL may spell it, not how it is looked up.
    let host = host.trim_end_matches('.').to_owned();
    matches!(timeout(Duration::from_secs(2), TcpStream::connect((host, port))).await, Ok(Ok(_)))
}
