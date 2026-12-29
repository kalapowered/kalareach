// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The one endpoint of the app. It is made when it is first needed, thrown away when the app goes
//! to the back, and made anew when the network changes and nothing on it answers any more: fresh
//! sockets and a fresh line to the relay are back in half a second, while the old ones can sit dead
//! for many seconds.

use crate::trouble::Trouble;
use kr_net::iroh::{Endpoint, SecretKey};
use std::time::Duration;
use tokio::sync::{Mutex, RwLock, RwLockReadGuard, watch};
use tokio::time::Instant;

pub(crate) struct Net {
    key: SecretKey,
    /// And when it was made.
    endpoint: Mutex<Option<(Endpoint, Instant)>>,
    /// Goes up when the endpoint is thrown away, so that every connection starts again.
    generation: watch::Sender<u64>,
    /// Read while something needs one endpoint from its start to its end.
    held: RwLock<()>,
}

impl Net {
    pub(crate) fn new(key: SecretKey) -> Net {
        let generation = watch::Sender::new(0);
        Net { key, endpoint: Mutex::new(None), generation, held: RwLock::new(()) }
    }

    /// Keeps the endpoint from being thrown away for as long as the result is held. Pairing does:
    /// connections start again by themselves, a pairing doesn't.
    pub(crate) async fn hold(&self) -> RwLockReadGuard<'_, ()> {
        self.held.read().await
    }

    pub(crate) fn key(&self) -> &SecretKey {
        &self.key
    }

    pub(crate) fn generations(&self) -> watch::Receiver<u64> {
        self.generation.subscribe()
    }

    pub(crate) async fn endpoint(&self) -> Result<Endpoint, Trouble> {
        let mut held = self.endpoint.lock().await;
        if let Some((endpoint, _)) = held.as_ref() {
            return Ok(endpoint.clone());
        }
        let endpoint = kr_net::endpoint(self.key.clone(), &[])
            .await
            .map_err(|_| Trouble::here("This phone couldn't open a connection."))?;
        *held = Some((endpoint.clone(), Instant::now()));
        Ok(endpoint)
    }

    /// Throws the endpoint away, if `still` says so of its age once nothing holds it. The next use
    /// makes a new one.
    pub(crate) async fn restart_if(&self, still: impl FnOnce(Option<Duration>) -> bool) {
        let _free = self.held.write().await;
        let mut held = self.endpoint.lock().await;
        if !still(held.as_ref().map(|(_, made)| made.elapsed())) {
            return;
        }
        let old = held.take();
        self.generation.send_modify(|generation| *generation += 1);
        if let Some((old, _)) = old {
            // Closing waits for the other side; nobody has to wait for that.
            tokio::spawn(async move { old.close().await });
        }
    }
}
