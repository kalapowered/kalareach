// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The code that `kr pair` shows: one at a time, left on our server under its label, and followed
//! by the next when it dies. A code that paired a phone stays there until its time is up, so that
//! one that brings it again is told, and so are the person and the paired phones.

use super::{Link, Tell};
use crate::hub::now;
use crate::{paths, system};
use kr_net::iroh::endpoint::Connection;
use kr_net::iroh::{Endpoint, EndpointId};
use kr_net::{Intro, IntroError, LIVES, NewPhone, Offer, Tried};
use kr_wire::closed;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout};

/// Connections that may be open at once without having said which code they are for.
const UNNAMED: usize = 8;
/// How many codes are thrown away because another computer shows one that starts the same way.
const ALIKE: usize = 5;
/// Between a code that was used up with wrong tries and the next one.
const PAUSE: Duration = Duration::from_secs(10);
/// How many codes one `kr pair` lets be used up that way. Each is three guesses.
const USED_UP: u32 = 3;
/// How long `kr status` says that somebody tried a used code.
const SAID_FOR: u64 = 24 * 60 * 60 * 1000;

/// What happens while a code is shown.
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "news", rename_all = "snake_case")]
pub enum PairNews {
    /// `link` is what the QR code holds.
    Code {
        code: String,
        link: String,
        seconds: u64,
        /// No phone is paired with this computer yet, so the person may have no app.
        #[serde(default)]
        first: bool,
        /// The address that this computer is signed in with.
        #[serde(default)]
        account: Option<String>,
    },
    /// A phone of the account wants in: the person taps these digits on it.
    Compare {
        digits: String,
    },
    /// They have, and the phone shows two more for the person to type here.
    Type,
    /// The comparison ended without the phone.
    Failed {
        text: String,
    },
    /// Somebody typed a wrong code.
    Wrong {
        left: u8,
    },
    Paired {
        name: String,
        /// What `kr remove` takes.
        #[serde(default)]
        id: String,
        /// macOS has a question on the screen about the person's folders.
        #[serde(default)]
        asks: bool,
        /// Phones that the account removed, which this one's arrival told this computer of.
        #[serde(default)]
        removed: Vec<String>,
        /// The account had removed this phone from here before.
        #[serde(default)]
        back: bool,
    },
    Trouble {
        text: String,
    },
    /// A phone of the account tried and this `kr pair` can't take another: the code still works.
    Note {
        text: String,
    },
}

#[derive(Clone)]
struct Showing {
    number: u64,
    offer: Arc<Offer>,
    heard: mpsc::Sender<Heard>,
    /// Somebody has brought this code after it was used, and that has been passed on.
    warned: Arc<AtomicBool>,
}

enum Heard {
    Paired(NewPhone),
    Wrong { left: u8 },
}

pub type Comparing = (mpsc::Sender<PairNews>, mpsc::Receiver<String>);

#[derive(Default)]
pub struct Pairing {
    showing: Mutex<Option<Showing>>,
    /// How many `kr pair` are open.
    open: AtomicUsize,
    /// Which `kr pair` is which.
    number: AtomicU64,
    /// Held while a code is given to our server and shown. The server keeps the last code that it got,
    /// so an older `kr pair` that took over late would show one that is not there.
    announcing: tokio::sync::Mutex<()>,
    /// The connections that haven't said which code they are for, oldest first.
    unnamed: Mutex<VecDeque<Connection>>,
    /// The `kr pair` that may still compare digits with a phone, once: where its news goes, and
    /// where what its person types comes from.
    comparing: Mutex<Option<Comparing>>,
    /// Held while digits are compared.
    pub comparing_now: tokio::sync::Mutex<()>,
}

impl Pairing {
    fn showing(&self) -> MutexGuard<'_, Option<Showing>> {
        self.showing.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether somebody is pairing a phone now.
    pub fn is_open(&self) -> bool {
        self.open.load(Ordering::Relaxed) > 0
    }

    /// Whether our server still leads phones here for a code, also one that was used: whoever brings
    /// it is to hear so, and not that this computer is off.
    pub fn leads_here(&self) -> bool {
        self.showing().as_ref().is_some_and(|showing| !showing.offer.time_left().is_zero())
    }

    fn unnamed(&self) -> MutexGuard<'_, VecDeque<Connection>> {
        self.unnamed.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The one comparison of the `kr pair` that waits now, if it hasn't had it. Each has its own
    /// answers, so that what is typed is only ever about the digits of the terminal it was typed in.
    pub fn take_comparison(&self) -> Option<Comparing> {
        lock(&self.comparing).take().filter(|(news, _)| !news.is_closed())
    }

    /// Ends the code that shows now.
    pub fn end(&self) {
        if let Some(showing) = self.showing().take() {
            showing.offer.end();
        }
    }

    /// A connection that wants to pair. Without a code to speak of there is nothing to say to it.
    pub async fn serve(&self, link: &Link, connection: Connection) {
        let Some(showing) = self.showing().clone() else {
            connection.close(closed::NOT_PAIRED.into(), b"");
            return;
        };
        {
            // The oldest makes way, so that connections that say nothing can't keep a phone out. A
            // try that has named the code is left alone.
            let mut unnamed = self.unnamed();
            if unnamed.len() >= UNNAMED
                && let Some(oldest) = unnamed.pop_front()
            {
                oldest.close(closed::NOT_PAIRED.into(), b"");
            }
            unnamed.push_back(connection.clone());
        }
        let named = || self.unnamed().retain(|other| other.stable_id() != connection.stable_id());
        let name = link.inner.hub.machine().name;
        let heard = showing.heard.clone();
        let tried = showing
            .offer
            .serve(&connection, &name, named, |phone| match link.inner.phones.add(phone) {
                Ok(before) => {
                    for old in before {
                        // Not "removed", which would make the phone forget the new pairing too.
                        old.close(closed::RESTARTING.into(), b"");
                    }
                    // Said here, so that `kr pair` can't take the code for dead before it hears.
                    let _ = heard.try_send(Heard::Paired(phone.clone()));
                    let (id, name) = (phone.pairing.clone(), phone.name.clone());
                    let _ = link.inner.tell.send(Tell::Paired { phone: id, name });
                    true
                }
                Err(error) => {
                    tracing::warn!("couldn't keep a new phone: {error}");
                    false
                }
            })
            .await;
        // Also the one that never named a code.
        self.unnamed().retain(|other| other.stable_id() != connection.stable_id());
        match tried {
            Tried::Wrong { left } => {
                let _ = showing.heard.send(Heard::Wrong { left }).await;
            }
            // Once for a code, however often it is brought.
            Tried::Used if !showing.warned.swap(true, Ordering::Relaxed) => {
                tracing::warn!("another phone brought a code that was already used");
                if let Err(error) = std::fs::write(paths::used_code(), now().to_string()) {
                    tracing::warn!("couldn't note that: {error}");
                }
                let _ = link.inner.tell.send(Tell::CodeUsed);
            }
            Tried::Used => {}
            Tried::Paired(_) | Tried::Nothing => {}
        }
    }
}

fn lock<T>(held: &Mutex<T>) -> MutexGuard<'_, T> {
    held.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

enum Ending {
    Paired(NewPhone),
    /// `kr pair` was closed.
    Closed,
    /// Another `kr pair` shows a code now.
    Replaced,
    /// Time ran out, or too many tries.
    Dead,
}

/// When somebody last brought a used code, if that was in the last day.
pub fn code_tried() -> Option<u64> {
    let at: u64 = std::fs::read_to_string(paths::used_code()).ok()?.parse().ok()?;
    (now().saturating_sub(at) < SAID_FOR).then_some(at)
}

/// Shows codes until a phone pairs or nobody listens any more.
pub async fn show(link: Link, news: mpsc::Sender<PairNews>, answers: mpsc::Receiver<String>) {
    link.inner.pairing.open.fetch_add(1, Ordering::Relaxed);
    *lock(&link.inner.pairing.comparing) = Some((news.clone(), answers));
    link.inner.net.wake();
    codes(&link, news.clone()).await;
    // Kept, its sender would leave `kr pair` waiting for news that can't come.
    {
        let mut comparing = lock(&link.inner.pairing.comparing);
        if comparing.as_ref().is_some_and(|(one, _)| one.same_channel(&news)) {
            *comparing = None;
        }
    }
    link.inner.pairing.open.fetch_sub(1, Ordering::Relaxed);
}

async fn codes(link: &Link, news: mpsc::Sender<PairNews>) {
    let pairing = &link.inner.pairing;
    let number = pairing.number.fetch_add(1, Ordering::Relaxed) + 1;
    let newer = || pairing.number.load(Ordering::Relaxed) != number;
    // What was last said about our server, so that it is said once.
    let mut told = "";
    let mut used_up = 0;
    loop {
        // A phone finds this computer through the relay, so no code before it is there. The
        // endpoint is not held on to: one that gives way to a new one has to go.
        let intro = tokio::select! {
            endpoint = online(link) => endpoint.map(|endpoint| Intro::new(&endpoint)),
            () = news.closed() => return,
        };
        let Some(intro) = intro else { return };
        let (me, intro) = (link.inner.key.public(), &intro);
        let offer = apart(me, |label| async move {
            let others = timeout(Duration::from_secs(2), intro.lookup(&label)).await;
            // Where our server doesn't say, the code is shown all the same.
            matches!(others, Ok(Ok(others)) if others.iter().any(|other| *other != me))
        });
        let offer = Arc::new(offer.await);
        let label = offer.code().label().to_owned();
        let turn = pairing.announcing.lock().await;
        if newer() {
            drop(turn);
            return another(&news).await;
        }
        match intro.announce(&link.inner.key, &label, LIVES).await {
            Ok(()) => told = "",
            Err(error) => {
                // Our server counts what a network asks for by the minute.
                let (text, again) = match error {
                    IntroError::Refused(429) => (
                        "Too many people are pairing from this network. Trying again in a minute.",
                        60,
                    ),
                    _ => ("Can't get a code yet. Trying again.", 3),
                };
                if told != text {
                    told = text;
                    tracing::warn!("couldn't give out a code: {error}");
                    let _ = news.send(PairNews::Trouble { text: text.to_owned() }).await;
                }
                drop(turn);
                tokio::select! {
                    () = sleep(Duration::from_secs(again)) => continue,
                    () = news.closed() => return,
                }
            }
        }
        let (heard, mut hear) = mpsc::channel(8);
        let showing = Showing { number, offer: offer.clone(), heard, warned: Arc::default() };
        let before = pairing.showing().replace(showing);
        if let Some(before) = before {
            before.offer.end();
        }
        drop(turn);
        // Before the new phone can get in and pass on what it removed.
        let before = link.inner.phones.names();
        let lately = link.inner.phones.left_lately();
        let code = PairNews::Code {
            code: offer.code().to_string(),
            link: offer.code().link(),
            seconds: offer.left().as_secs(),
            first: link.inner.phones.is_empty(),
            account: link.signed_in(),
        };
        let ending = if news.send(code).await.is_err() {
            Ending::Closed
        } else {
            watch(&offer, &mut hear, &news).await
        };
        if let Ending::Paired(phone) = &ending {
            let removed = link.taken_off(before).await;
            // The person is at this computer now, so it can ask them something.
            let asks = system::ask_for_folders().await;
            let (name, id) = (phone.name.clone(), phone.pairing.clone());
            let back = lately.iter().any(|left| left.is(&phone.key.to_string()));
            let _ = news.send(PairNews::Paired { name, id, asks, removed, back }).await;
            // Its code stays where phones can find it, so that the next one to bring it hears.
            return;
        }
        {
            let mut showing = pairing.showing();
            if showing.as_ref().is_some_and(|showing| showing.number == number) {
                *showing = None;
            }
        }
        // Before our server is told, which can take a moment.
        offer.end();
        // Its label stays on the server for five minutes otherwise.
        let _ = timeout(Duration::from_secs(5), intro.withdraw(&link.inner.key, &label)).await;
        match ending {
            Ending::Paired(_) | Ending::Closed => return,
            _ if newer() => return another(&news).await,
            // kr is stopping.
            Ending::Replaced => return,
            Ending::Dead => {}
        }
        // Three tries use a code up early.
        if !offer.time_left().is_zero() {
            used_up += 1;
            if used_up == USED_UP {
                let text = "Too many wrong codes. Run kr pair again when you are ready.";
                let _ = news.send(PairNews::Trouble { text: text.to_owned() }).await;
                return;
            }
            let text = "That code is used up. A new one shows in a moment.";
            let _ = news.send(PairNews::Trouble { text: text.to_owned() }).await;
            tokio::select! {
                () = sleep(PAUSE) => {}
                () = news.closed() => return,
            }
        }
        if newer() {
            return another(&news).await;
        }
    }
}

/// A code that starts like no other that shows now. Of the computers whose codes start the same way
/// a phone tries only the oldest, so at a later one each try would end with "That code doesn't
/// match."
async fn apart<F: Future<Output = bool>>(me: EndpointId, taken: impl Fn(String) -> F) -> Offer {
    for _ in 0..ALIKE {
        let offer = Offer::new(me);
        if !taken(offer.code().label().to_owned()).await {
            return offer;
        }
    }
    Offer::new(me)
}

/// The endpoint, once it has the relay. One that gave way to a new one while this waited never
/// gets it, so the current one is looked up again every second.
async fn online(link: &Link) -> Option<Endpoint> {
    loop {
        let endpoint = link.inner.net.endpoint().await?;
        if timeout(Duration::from_secs(1), endpoint.online()).await.is_ok() {
            return Some(endpoint);
        }
    }
}

async fn another(news: &mpsc::Sender<PairNews>) {
    let text = "Another kr pair shows a code now.".to_owned();
    let _ = news.send(PairNews::Trouble { text }).await;
}

async fn watch(
    offer: &Offer,
    hear: &mut mpsc::Receiver<Heard>,
    news: &mpsc::Sender<PairNews>,
) -> Ending {
    loop {
        tokio::select! {
            () = news.closed() => return Ending::Closed,
            heard = hear.recv() => match heard {
                Some(Heard::Paired(phone)) => return Ending::Paired(phone),
                Some(Heard::Wrong { left }) => {
                    let _ = news.send(PairNews::Wrong { left }).await;
                    if left == 0 {
                        return Ending::Dead;
                    }
                }
                // A newer `kr pair` took over, or kr is stopping.
                None => return Ending::Replaced,
            },
            () = sleep(offer.left().min(Duration::from_millis(500))) => {
                if offer.is_over() {
                    // A try that is under way may yet pair, and be heard from.
                    offer.settled().await;
                    while let Ok(heard) = hear.try_recv() {
                        if let Heard::Paired(phone) = heard {
                            return Ending::Paired(phone);
                        }
                    }
                    return Ending::Dead;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_net::iroh::SecretKey;
    use std::cell::RefCell;
    use std::future::ready;

    #[tokio::test]
    async fn a_code_that_starts_like_another_computers_is_thrown_away() {
        let me = SecretKey::from_bytes(&[7; 32]).public();
        let labels = RefCell::new(Vec::new());
        // The first two are taken.
        let offer = apart(me, |label| {
            labels.borrow_mut().push(label);
            ready(labels.borrow().len() < 3)
        });
        let offer = offer.await;
        assert_eq!(labels.borrow().len(), 3);
        assert_eq!(offer.code().label(), labels.borrow()[2]);

        // Somebody who takes every label keeps nobody from getting a code.
        apart(me, |_| ready(true)).await;
    }
}
