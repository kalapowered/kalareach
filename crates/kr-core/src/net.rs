// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The endpoint of the app. It is made when it is first needed and thrown away when the app goes to
//! the back. After a change of the network a connection that no longer replies is made anew on a
//! new one: fresh sockets and a fresh line to the relay are there in a second, while the old ones
//! can sit dead for many seconds. The relay knows only the newest endpoint of a key, so then every
//! connection goes over to it. An old one is kept from coming back to the relay, where it would
//! take the new one's place, and closes once nothing is connected on it. A computer
//! that is off says nothing about the endpoint: while another is connected, it is that one's
//! replies that count.

use crate::trouble::Trouble;
use kr_net::Retired;
use kr_net::iroh::{Endpoint, SecretKey, Watcher};
use std::ops::Deref;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as Lock, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::runtime::Handle;
use tokio::sync::{Mutex, RwLock, RwLockReadGuard, watch};
use tokio::time::{Instant, sleep};

/// An endpoint this young stays when the network changes. An app hears what network it is on when it
/// starts to listen, which is no change, and two endpoints that start together race for the relay:
/// the older one may come last, and then the other hears nothing for seconds.
const FRESH: Duration = Duration::from_secs(1);
/// How long after such a change an endpoint has to be on its relay, which takes it three round
/// trips. One that isn't was on a network that is gone.
pub(crate) const GROWN: Duration = Duration::from_secs(2);

/// How long an endpoint has to get onto a relay before another takes its place, while no computer can
/// be reached. iroh waits up to 16 seconds between its tries, and its `network_change` does nothing
/// as long as the phone's own addresses are the same, as they are when only the router has lost its
/// line. A new endpoint tries at once, and often.
const TIRED: Duration = Duration::from_secs(8);
/// After so many that got onto none, each has as long again: a line can be so slow that one needs
/// more.
const TIRES: u32 = 4;
/// One that has chosen its relay has heard from it, so there is a line. On a slow one it takes up to
/// 20 seconds more until it is connected, and a new endpoint would only begin anew.
const SLOW: Duration = Duration::from_secs(24);

pub(crate) struct Net {
    key: SecretKey,
    endpoint: Mutex<Option<Arc<Bound>>>,
    /// Apart from the endpoint, which stays locked while it is made.
    times: Lock<Times>,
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

#[derive(Default)]
struct Times {
    /// When the endpoint was begun.
    made: Option<Instant>,
    /// When the network last changed, or the app came to the front.
    moved: Option<Instant>,
    /// How many endpoints in a row got onto no relay.
    tired: u32,
}

/// An endpoint, which closes once nothing uses it any more.
pub(crate) struct Bound {
    endpoint: Endpoint,
    retired: Retired,
    runtime: Handle,
    /// What `renewals` said when it was made.
    number: u64,
}

impl Bound {
    pub(crate) fn number(&self) -> u64 {
        self.number
    }

    /// Whether it is connected to a relay. On a slow line that lets no UDP through, iroh finds no
    /// home relay for half a minute, and reaches computers over its relays all the same.
    fn on_relay(&self) -> bool {
        let counts = &self.endpoint.metrics().socket;
        counts.relay_conns_success.get() > counts.relay_conns_closed.get()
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
        let (times, lines) = Default::default();
        Net { key, endpoint: Mutex::new(None), times, held: RwLock::new(()), renewals, lines }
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
        if let Some(endpoint) = held.as_ref() {
            return Ok(endpoint.clone());
        }
        self.times().made = Some(Instant::now());
        let (endpoint, retired) = kr_net::replaceable(self.key.clone())
            .await
            .map_err(|_| Trouble::here("This phone couldn't open a connection."))?;
        let number = *self.renewals.borrow();
        let endpoint = Arc::new(Bound { endpoint, retired, runtime: Handle::current(), number });
        *held = Some(endpoint.clone());
        Ok(endpoint)
    }

    /// The network changed, or the app came to the front. This is noted before anybody is told, so
    /// that an endpoint which is made because of it doesn't count as one from before.
    pub(crate) fn moved(&self) {
        let mut times = self.times();
        times.moved = Some(Instant::now());
        times.tired = 0;
    }

    fn times(&self) -> MutexGuard<'_, Times> {
        self.times.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the endpoint is from before a change of the network, as far as its age tells.
    pub(crate) fn is_old(&self) -> bool {
        let times = self.times();
        times.made.zip(times.moved).is_some_and(|(made, moved)| {
            moved > made + FRESH || (moved > made && made.elapsed() >= GROWN)
        })
    }

    /// Whether the endpoint has chosen its relay and isn't connected to it. Where a network lets no
    /// UDP through, choosing takes it seconds, and it connects to a computer all the same.
    pub(crate) fn off_relay(&self) -> bool {
        // Locked, it is only being made.
        let Ok(endpoint) = self.endpoint.try_lock() else { return false };
        let Some(endpoint) = endpoint.as_ref() else { return false };
        let relays = endpoint.home_relay_status().get();
        !relays.is_empty() && !relays.iter().any(|relay| relay.is_connected())
    }

    /// Whether the endpoint has had its time and is on no relay. One that is on a relay is fine, and
    /// the computer is off.
    fn is_tired(&self, endpoint: &Bound) -> bool {
        let mut times = self.times();
        if endpoint.on_relay() {
            times.tired = 0;
            return false;
        }
        let chosen = !endpoint.home_relay_status().get().is_empty();
        let time = if chosen { SLOW } else { TIRED * (1 + times.tired / TIRES) };
        let tired = times.made.is_some_and(|made| made.elapsed() >= time);
        times.tired += u32::from(tired);
        tired
    }

    /// On Android only the app hears of a change, so the endpoint is told: it then looks for its
    /// sockets, its relay and its paths again.
    pub(crate) async fn changed(&self) {
        let endpoint = self.endpoint.lock().await.clone();
        if let Some(endpoint) = endpoint {
            endpoint.network_change().await;
        }
    }

    pub(crate) fn connected(&self) -> Connected {
        self.lines.fetch_add(1, Ordering::SeqCst);
        self.times().tired = 0;
        Connected(self.lines.clone())
    }

    /// Before a computer is dialled: renews only while no other is connected. One that replies
    /// stays where it is, and one that doesn't renews for all of them. Without a network a new
    /// endpoint would only cost the battery, unless the old one is from before that.
    pub(crate) async fn renew_unused(&self, online: bool) {
        if self.lines.load(Ordering::SeqCst) > 0 {
            return;
        }
        if self.is_old() {
            self.renew().await;
        } else if online {
            self.replace(|endpoint| self.is_tired(endpoint)).await;
        }
    }

    /// The only connection has fallen silent. As long as it stands, the endpoint sends a new one's
    /// first packets where the old one's went, so only a new endpoint finds a computer that is
    /// somewhere else by now, or whose main process started again. Another connection that works
    /// says that the endpoint is fine.
    pub(crate) fn silent(&self) {
        if self.lines.load(Ordering::SeqCst) <= 1 {
            self.moved();
        }
    }

    /// Has the next use make a new endpoint, if the network changed since this one was made and
    /// nothing holds it. For a connection that doesn't reply after a change, so its age is no matter.
    pub(crate) async fn renew(&self) {
        self.replace(|_| {
            let times = self.times();
            times.made.zip(times.moved).is_some_and(|(made, moved)| moved > made)
        })
        .await;
    }

    async fn replace(&self, spent: impl FnOnce(&Bound) -> bool) {
        if let Ok(_free) = self.held.try_write()
            && let Some(old) = self.endpoint.lock().await.take_if(|endpoint| spent(endpoint))
        {
            old.retired.retire();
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
                let_go(&mut held);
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
            let_go(&mut held);
        }
    }
}

/// Who still uses the endpoint may finish. It doesn't come back to the relay: when the app is in
/// front again, a newer one has its place there.
fn let_go(held: &mut Option<Arc<Bound>>) {
    if let Some(old) = held.take() {
        old.retired.retire();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_net::iroh::{RelayMode, endpoint::presets};
    use tokio::time::timeout;

    fn ago(time: Duration) -> Instant {
        Instant::now().checked_sub(time).expect("this computer runs for longer")
    }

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

    #[tokio::test]
    async fn an_endpoint_that_gets_onto_no_relay_gives_way_after_a_while() {
        kr_net::testing::local();
        let net = Net::new(SecretKey::generate());
        let first = net.endpoint().await.expect("bound");
        // A computer that is off says nothing about it, however long that goes on.
        timeout(Duration::from_secs(20), first.online()).await.expect("on a relay");
        net.times().made = Some(ago(TIRED * 9));
        net.renew_unused(true).await;
        assert!(Arc::ptr_eq(&first, &net.endpoint().await.expect("bound")), "it was on its relay");

        // From here on each has only begun to look for a relay.
        let net = Net::new(SecretKey::generate());
        let stays = async |age: Duration, online| {
            let before = net.endpoint().await.expect("bound");
            net.times().made = Some(ago(age));
            net.renew_unused(online).await;
            Arc::ptr_eq(&before, &net.endpoint().await.expect("bound"))
        };
        assert!(stays(TIRED / 2, true).await, "it had no time");
        assert!(stays(TIRED * 9, false).await, "the phone has no network");
        for _ in 0..TIRES {
            assert!(!stays(TIRED, true).await, "it had its time");
        }
        assert!(stays(TIRED, true).await, "the line is slow, so it has longer");
        assert!(!stays(TIRED * 2, true).await, "that was longer");
        net.moved();
        net.renew().await;
        assert!(!stays(TIRED, true).await, "another network begins anew");
    }

    #[tokio::test]
    async fn an_endpoint_that_reaches_a_computer_before_it_has_a_home_relay_stays() {
        kr_net::testing::local();
        let computer = kr_net::endpoint(SecretKey::generate(), &[b"test"]).await.expect("bound");
        timeout(Duration::from_secs(20), computer.online()).await.expect("on a relay");
        let net = Net::new(SecretKey::generate());
        let first = net.endpoint().await.expect("bound");
        let answering = async { computer.accept().await.expect("a dial").await.expect("a phone") };
        let dialling = async { first.connect(kr_net::address(computer.id()), b"test").await };
        let (_theirs, ours) = tokio::join!(answering, dialling);
        let _ours = ours.expect("connected over a relay");
        assert!(first.home_relay_status().get().is_empty(), "iroh found its home relay sooner");
        net.times().made = Some(ago(TIRED * 9));
        net.renew_unused(true).await;
        assert!(Arc::ptr_eq(&first, &net.endpoint().await.expect("bound")), "it was on a relay");
    }

    #[tokio::test]
    async fn an_endpoint_whose_relay_has_fallen_silent_gives_way() {
        let (url, _relay, line) = kr_net::testing::relay_on_a_line().await;
        let endpoint = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::custom([url.parse().expect("a URL")]))
            .bind()
            .await
            .expect("bound");
        let retired = Retired::default();
        let first = Arc::new(Bound { endpoint, retired, runtime: Handle::current(), number: 0 });
        let net = Net::new(SecretKey::generate());
        *net.endpoint.lock().await = Some(first.clone());
        let stays = async || {
            net.times().made = Some(ago(TIRED * 9));
            net.renew_unused(true).await;
            net.endpoint.lock().await.is_some()
        };
        timeout(Duration::from_secs(20), first.online()).await.expect("on a relay");
        assert!(stays().await, "it was on its relay");

        // Nobody closes the connection. iroh asks the relay for a sign of life all the same.
        line.send(false).expect("the line is there");
        tokio::time::pause();
        sleep(Duration::from_secs(21)).await;
        assert!(!stays().await, "it stayed on a relay that is silent");
    }

    #[tokio::test]
    async fn an_app_that_comes_to_the_front_makes_one_endpoint() {
        let net = Net::new(SecretKey::generate());
        net.moved();
        let first = net.endpoint().await.expect("bound");
        // The app hears what network it is on.
        net.moved();
        net.renew_unused(true).await;
        assert!(Arc::ptr_eq(&first, &net.endpoint().await.expect("bound")), "it made another");
        // It may have been a real change, so it isn't forgotten.
        sleep(GROWN).await;
        net.renew_unused(true).await;
        assert!(!Arc::ptr_eq(&first, &net.endpoint().await.expect("bound")), "it kept an old one");
    }
}
