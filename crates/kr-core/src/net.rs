// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The one endpoint of the app. It is made when it is first needed, thrown away when the app goes
//! to the back, and made anew when the network changes: fresh sockets and a fresh line to the relay
//! are back in half a second, while the old ones can sit dead for many seconds.

use crate::trouble::Trouble;
use kr_net::iroh::{Endpoint, SecretKey};
use tokio::sync::{Mutex, RwLock, RwLockReadGuard, watch};

pub(crate) struct Net {
    key: SecretKey,
    endpoint: Mutex<Option<Endpoint>>,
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
        if let Some(endpoint) = held.as_ref() {
            return Ok(endpoint.clone());
        }
        let endpoint = kr_net::endpoint(self.key.clone(), &[])
            .await
            .map_err(|_| Trouble::here("This phone couldn't open a connection."))?;
        *held = Some(endpoint.clone());
        Ok(endpoint)
    }

    /// Throws the endpoint away. The next use makes a new one.
    pub(crate) async fn restart(&self) {
        let _free = self.held.write().await;
        let old = self.endpoint.lock().await.take();
        self.generation.send_modify(|generation| *generation += 1);
        if let Some(old) = old {
            // Closing waits for the other side; nobody has to wait for that.
            tokio::spawn(async move { old.close().await });
        }
    }
}
