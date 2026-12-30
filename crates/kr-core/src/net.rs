// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The endpoint of the app. It is made when it is first needed and thrown away when the app goes to
//! the back. After a change of the network a connection that no longer replies is made anew on a
//! new one: fresh sockets and a fresh line to the relay are there in a second, while the old ones
//! can sit dead for many seconds. The relay knows only the newest endpoint of a key, so then every
//! connection goes over to it, and an old one closes once nothing is connected on it. A computer
//! that is off says nothing about the endpoint: while another is connected, it is that one's
//! replies that count.

use crate::trouble::Trouble;
use kr_net::iroh::{Endpoint, SecretKey};
use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::runtime::Handle;
use tokio::sync::{Mutex, RwLock, RwLockReadGuard, watch};
use tokio::time::sleep;

pub(crate) struct Net {
    key: SecretKey,
    endpoint: Mutex<Option<Held>>,
    /// Read while something needs the endpoint from its start to its end.
    held: RwLock<()>,
    /// How many endpoints have given way to a newer one.
    renewals: watch::Sender<u64>,
    /// The connections to computers that are in use.
    lines: Arc<AtomicUsize>,
}

/// Counts one connection for as long as it is kept.
pub(crate) struct Connected(Arc<AtomicUsize>);

impl Drop for Connected {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Held {
    endpoint: Arc<Bound>,
    /// The network has changed since it was made.
    stale: bool,
}

/// An endpoint, which closes once nothing uses it any more.
pub(crate) struct Bound {
    endpoint: Endpoint,
    runtime: Handle,
    /// What `renewals` said when it was made.
    number: u64,
}

impl Bound {
    pub(crate) fn number(&self) -> u64 {
        self.number
    }
}

impl Deref for Bound {
    type Target = Endpoint;

    fn deref(&self) -> &Endpoint {
        &self.endpoint
    }
}

impl Drop for Bound {
    fn drop(&mut self) {
        let endpoint = self.endpoint.clone();
        // Closing waits for the other side; nobody has to wait for that.
        self.runtime.spawn(async move { endpoint.close().await });
    }
}

impl Net {
    pub(crate) fn new(key: SecretKey) -> Net {
        let renewals = watch::Sender::new(0);
        let lines = Arc::default();
        Net { key, endpoint: Mutex::new(None), held: RwLock::new(()), renewals, lines }
    }

    /// Keeps the endpoint from being thrown away for as long as the result is held. Pairing does:
    /// connections start again by themselves, a pairing doesn't.
    pub(crate) async fn hold(&self) -> RwLockReadGuard<'_, ()> {
        self.held.read().await
    }

    pub(crate) fn key(&self) -> &SecretKey {
        &self.key
    }

    pub(crate) fn renewals(&self) -> watch::Receiver<u64> {
        self.renewals.subscribe()
    }

    pub(crate) async fn endpoint(&self) -> Result<Arc<Bound>, Trouble> {
        let mut held = self.endpoint.lock().await;
        if let Some(held) = held.as_ref() {
            return Ok(held.endpoint.clone());
        }
        let endpoint = kr_net::endpoint(self.key.clone(), &[])
            .await
            .map_err(|_| Trouble::here("This phone couldn't open a connection."))?;
        let number = *self.renewals.borrow();
        let endpoint = Arc::new(Bound { endpoint, runtime: Handle::current(), number });
        *held = Some(Held { endpoint: endpoint.clone(), stale: false });
        Ok(endpoint)
    }

    /// The network changed. On Android only the app hears of that, so the endpoint is told: it
    /// then looks for its sockets, its relay and its paths again.
    pub(crate) async fn changed(&self) {
        let endpoint = self.endpoint.lock().await.as_mut().map(|held| {
            held.stale = true;
            held.endpoint.clone()
        });
        if let Some(endpoint) = endpoint {
            endpoint.network_change().await;
        }
    }

    pub(crate) fn connected(&self) -> Connected {
        self.lines.fetch_add(1, Ordering::SeqCst);
        Connected(self.lines.clone())
    }

    /// Before a computer is dialled: renews only while no other is connected. One that replies
    /// stays where it is, and one that doesn't renews for all of them.
    pub(crate) async fn renew_unused(&self) {
        if self.lines.load(Ordering::SeqCst) == 0 {
            self.renew().await;
        }
    }

    /// Has the next use make a new endpoint, if the network changed since this one was made and
    /// nothing holds it.
    pub(crate) async fn renew(&self) {
        if let Ok(_free) = self.held.try_write()
            && self.endpoint.lock().await.take_if(|held| held.stale).is_some()
        {
            self.renewals.send_modify(|renewals| *renewals += 1);
        }
    }

    /// Waits until a newer endpoint has taken this one's place. A dial that may wait long, and can
    /// be made again, gives way then: an old endpoint that lived on would take the new one's place
    /// at the relay.
    pub(crate) async fn renewed(&self, endpoint: &Bound) {
        let number = endpoint.number();
        // The sender is ours, so it can't be gone.
        let _ = self.renewals.subscribe().wait_for(|now| *now != number).await;
    }

    /// Lets go of the endpoint now, if nothing holds it and `still` says so. For who has a result
    /// to report: whoever holds it lets go of it when done.
    pub(crate) async fn close_unused(&self, still: impl FnOnce() -> bool) {
        if let Ok(_free) = self.held.try_write() {
            let mut held = self.endpoint.lock().await;
            if still() {
                *held = None;
            }
        }
    }

    /// Lets go of the endpoint, if `still` says so once nothing holds it.
    pub(crate) async fn close_if(&self, still: impl FnOnce() -> bool) {
        // Not `write().await`: a writer that waits keeps new readers out, and an answer from a
        // notification must not wait behind a pairing.
        let _free = loop {
            if let Ok(free) = self.held.try_write() {
                break free;
            }
            sleep(Duration::from_millis(200)).await;
        };
        let mut held = self.endpoint.lock().await;
        if still() {
            *held = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::timeout;

    #[tokio::test]
    async fn closing_that_has_to_wait_keeps_nobody_out() {
        let net = Net::new(SecretKey::generate());
        let pairing = net.hold().await;
        let closing = net.close_if(|| true);
        tokio::pin!(closing);
        let soon = Duration::from_millis(500);
        assert!(timeout(soon, &mut closing).await.is_err(), "closed under a pairing");
        assert!(timeout(soon, net.hold()).await.is_ok(), "an answer was kept out");
        drop(pairing);
        closing.await;
    }
}
