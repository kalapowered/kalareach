//! Shortcut eligibility belongs to the session opening and the selected host.
//! Writers only borrow these two small projections, never either registry.
use kr_client::pairing::checkpoint::PairingId;
use kr_protocol::scalars::Uuid;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Host {
    pairing: Option<PairingId>,
    link: u64,
    input: Option<u64>,
}

impl Host {
    pub(crate) fn update(
        &mut self,
        pairing: Option<PairingId>,
        link: u64,
        input: bool,
        revision: u64,
    ) -> bool {
        let replaced = self.pairing != pairing || self.link != link;
        if !replaced && self.input.is_some() == input {
            return false;
        }
        self.pairing = pairing;
        self.link = link;
        self.input = input.then_some(revision);
        true
    }
}

#[derive(Debug)]
pub(crate) struct Opening(watch::Sender<Option<u64>>);

impl Opening {
    pub(crate) fn new(eligible: bool) -> Self {
        let opening = Self(watch::channel(None).0);
        opening.set(eligible, true);
        opening
    }

    pub(crate) fn set(&self, eligible: bool, replaced: bool) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        self.0.send_if_modified(|current| {
            if !replaced && current.is_some() == eligible {
                return false;
            }
            *current = eligible.then(|| NEXT.fetch_add(1, Ordering::Relaxed));
            true
        });
    }

    pub(crate) fn observe(
        &self,
        host: watch::Receiver<Host>,
        pairing: PairingId,
        share: bool,
    ) -> Contact {
        Contact {
            session: self.0.subscribe(),
            host,
            pairing,
            share,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Contact {
    session: watch::Receiver<Option<u64>>,
    host: watch::Receiver<Host>,
    pairing: PairingId,
    share: bool,
}

impl Contact {
    // Hold both read guards until the writer returns from this poll.
    pub(crate) fn during<T>(&self, run: impl FnOnce(Option<Uuid>) -> T) -> T {
        let host = self.host.borrow();
        let session = self.session.borrow();
        let id = session.and_then(|opening| {
            if host.pairing != Some(self.pairing) {
                return None;
            }
            let connection = if self.share { host.link } else { host.input? };
            let mut bytes = [0; 16];
            bytes[..8].copy_from_slice(&opening.to_be_bytes());
            bytes[8..].copy_from_slice(&connection.to_be_bytes());
            Some(Uuid::from_bytes(bytes))
        });
        run(id)
    }

    pub(crate) async fn changed(&mut self) {
        tokio::select! {
            _ = self.session.changed() => {},
            _ = self.host.changed() => {},
        }
    }
}
