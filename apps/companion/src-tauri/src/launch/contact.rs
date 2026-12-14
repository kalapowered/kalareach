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
    revision: u64,
}

impl Host {
    pub(crate) fn update(
        &mut self,
        pairing: Option<PairingId>,
        link: u64,
        input: bool,
        revision: u64,
    ) -> bool {
        // Reads need the current publication even when eligibility has not changed.
        self.revision = revision;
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
pub(crate) struct Opening(watch::Sender<(Option<u64>, u64)>);

impl Opening {
    pub(crate) fn new(eligible: bool) -> Self {
        Self(watch::channel((eligible.then(Self::next), 0)).0)
    }

    fn next() -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        NEXT.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn set(&self, eligible: bool, replaced: bool) -> u64 {
        self.0.send_if_modified(|(current, revision)| {
            *revision += 1;
            if !replaced && current.is_some() == eligible {
                return false;
            }
            *current = eligible.then(Self::next);
            true
        });
        self.revision()
    }

    pub(crate) fn revision(&self) -> u64 {
        self.0.borrow().1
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
    session: watch::Receiver<(Option<u64>, u64)>,
    host: watch::Receiver<Host>,
    pairing: PairingId,
    share: bool,
}

impl Contact {
    pub(crate) fn observe(&self) -> Self {
        let mut next = self.clone();
        next.session.mark_unchanged();
        next.host.mark_unchanged();
        next
    }

    // Hold both read guards until the writer returns from this poll.
    pub(crate) fn during<T>(&self, run: impl FnOnce(Option<Uuid>) -> T) -> T {
        self.read(|quote| run(quote.map(|value| value.contact)))
    }

    pub(crate) fn quote(&self) -> Option<super::ContactQuote> {
        self.read(|quote| quote)
    }

    fn read<T>(&self, run: impl FnOnce(Option<super::ContactQuote>) -> T) -> T {
        if self.host.has_changed().is_err() || self.session.has_changed().is_err() {
            return run(None);
        }
        let host = self.host.borrow();
        let session = self.session.borrow();
        let id = session.0.and_then(|opening| {
            if host.pairing != Some(self.pairing) {
                return None;
            }
            let connection = if self.share { host.link } else { host.input? };
            let mut bytes = [0; 16];
            bytes[..8].copy_from_slice(&opening.to_be_bytes());
            bytes[8..].copy_from_slice(&connection.to_be_bytes());
            Some(super::ContactQuote {
                contact: Uuid::from_bytes(bytes),
                host_revision: host.revision,
                session_revision: session.1,
            })
        });
        run(id)
    }

    pub(crate) async fn changed(&mut self) {
        tokio::select! {
            Ok(()) = self.session.changed() => {},
            Ok(()) = self.host.changed() => {},
            () = std::future::pending() => {},
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_protocol::ids::DeviceId;
    use kr_protocol::scalars::EndpointKey;

    fn pairing(id: u8) -> PairingId {
        PairingId {
            host_device_id: DeviceId::new(Uuid::from_bytes([1; 16])),
            host_endpoint_id: EndpointKey::from_bytes([2; 32]),
            device_id: DeviceId::new(Uuid::from_bytes([id; 16])),
        }
    }

    #[test]
    fn pairing_rights_do_not_control_a_share_or_revive_a_cancelled_attempt() {
        let id = pairing(3);
        let (host, receiver) = watch::channel(Host::default());
        let session = Opening::new(true);
        let other = Opening::new(true);
        let paired = session.observe(receiver.clone(), id, false);
        let shared = other.observe(receiver.clone(), id, true);
        let foreign = session.observe(receiver, pairing(4), false);
        let observe = |contact: &Contact| contact.during(|token| token);
        assert_eq!(observe(&paired), None);
        host.send_if_modified(|h| h.update(Some(id), 2, true, 7));
        let original = observe(&paired).unwrap();
        let read = paired.quote().unwrap();
        assert_eq!((read.host_revision, read.session_revision), (7, 0));
        let share = observe(&shared).unwrap();
        assert_ne!(original, share);
        assert_eq!(observe(&foreign), None);
        assert!(!host.send_if_modified(|h| h.update(Some(id), 2, true, 8)));
        assert_eq!(observe(&paired), Some(original));
        assert_eq!(session.set(true, false), 1);
        let current = paired.quote().unwrap();
        assert_eq!((current.host_revision, current.session_revision), (8, 1));
        assert_eq!(read.contact, current.contact);
        host.send_if_modified(|h| h.update(Some(id), 2, false, 9));
        assert_eq!(observe(&paired), None);
        assert_eq!(observe(&shared), Some(share));
        host.send_if_modified(|h| h.update(Some(id), 2, true, 10));
        assert_ne!(observe(&paired).unwrap(), original);
        assert_eq!(observe(&shared), Some(share));
        session.set(false, false);
        assert_eq!(observe(&paired), None);
        assert_eq!(observe(&shared), Some(share));
        session.set(true, false);
        let resumed = observe(&paired).unwrap();
        assert_ne!(resumed, original);
        host.send_if_modified(|h| h.update(None, 2, false, 11));
        assert_eq!(observe(&paired), None);
        assert_eq!(observe(&shared), None);
        host.send_if_modified(|h| h.update(Some(id), 3, true, 12));
        assert_ne!(observe(&shared).unwrap(), share);
        assert_ne!(observe(&paired).unwrap(), resumed);
        host.send_if_modified(|h| h.update(Some(pairing(4)), 4, true, 13));
        assert_eq!(observe(&paired), None);
        assert_eq!(observe(&shared), None);
    }
}
