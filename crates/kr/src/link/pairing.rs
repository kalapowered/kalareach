// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The code that `kr pair` shows: one at a time, left on our server under its label, and followed
//! by the next when it dies.

use super::Link;
use crate::system;
use kr_net::iroh::Endpoint;
use kr_net::iroh::endpoint::Connection;
use kr_net::{Intro, IntroError, LIVES, NewPhone, Offer, Tried};
use kr_wire::closed;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout};

/// Connections that may be open at once without having said which code they are for.
const UNNAMED: usize = 8;
/// Between a code that was used up with wrong tries and the next one.
const PAUSE: Duration = Duration::from_secs(10);
/// How many codes one `kr pair` lets be used up that way. Each is three guesses.
const USED_UP: u32 = 3;
/// How long `kr pair` stays after a phone paired, for another one that brings the same code.
const LINGER: Duration = Duration::from_secs(20);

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
    },
    Trouble {
        text: String,
    },
}

#[derive(Clone)]
struct Showing {
    number: u64,
    offer: Arc<Offer>,
    heard: mpsc::Sender<Heard>,
}

enum Heard {
    Paired(NewPhone),
    Wrong {
        left: u8,
    },
    /// Another phone brought the code after it was used.
    Used,
}

#[derive(Default)]
pub struct Pairing {
    showing: Mutex<Option<Showing>>,
    /// How many `kr pair` are open.
    open: AtomicUsize,
    /// Which `kr pair` is which.
    number: AtomicU64,
    /// The connections that haven't said which code they are for, oldest first.
    unnamed: Mutex<VecDeque<Connection>>,
}

impl Pairing {
    fn showing(&self) -> MutexGuard<'_, Option<Showing>> {
        self.showing.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether somebody is pairing a phone now.
    pub fn is_open(&self) -> bool {
        self.open.load(Ordering::Relaxed) > 0
    }

    fn unnamed(&self) -> MutexGuard<'_, VecDeque<Connection>> {
        self.unnamed.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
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
                    let _ = link.inner.new_phones.send((phone.pairing.clone(), phone.name.clone()));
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
            Tried::Used => {
                tracing::warn!("another phone brought a code that was already used");
                let _ = showing.heard.try_send(Heard::Used);
            }
            Tried::Paired(_) | Tried::Nothing => {}
        }
    }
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

/// Shows codes until a phone pairs or nobody listens any more.
pub async fn show(link: Link, news: mpsc::Sender<PairNews>) {
    link.inner.pairing.open.fetch_add(1, Ordering::Relaxed);
    link.inner.net.wake();
    codes(&link, news).await;
    link.inner.pairing.open.fetch_sub(1, Ordering::Relaxed);
}

async fn codes(link: &Link, news: mpsc::Sender<PairNews>) {
    let pairing = &link.inner.pairing;
    let number = pairing.number.fetch_add(1, Ordering::Relaxed) + 1;
    let mut troubled = false;
    let mut used_up = 0;
    loop {
        // A phone finds this computer through the relay, so no code before it is there. The
        // endpoint is not held on to: one that gives way to a new one has to go.
        let intro = tokio::select! {
            endpoint = online(link) => endpoint.map(|endpoint| Intro::new(&endpoint)),
            () = news.closed() => return,
        };
        let Some(intro) = intro else { return };
        let offer = Arc::new(Offer::new(link.inner.key.public()));
        let label = offer.code().label().to_owned();
        match intro.announce(&link.inner.key, &label, LIVES).await {
            Ok(()) => troubled = false,
            Err(error) => {
                if !troubled {
                    troubled = true;
                    let text = format!("{error}. Trying again.");
                    let _ = news.send(PairNews::Trouble { text }).await;
                }
                tokio::select! {
                    () = sleep(Duration::from_secs(3)) => continue,
                    () = news.closed() => return,
                }
            }
        }
        let (heard, mut hear) = mpsc::channel(8);
        let showing = Showing { number, offer: offer.clone(), heard };
        let before = pairing.showing().replace(showing);
        if let Some(before) = before {
            before.offer.end();
        }
        let code = PairNews::Code {
            code: offer.code().to_string(),
            link: offer.code().link(),
            seconds: offer.left().as_secs(),
            first: link.inner.phones.is_empty(),
        };
        let ending = if news.send(code).await.is_err() {
            Ending::Closed
        } else {
            watch(&offer, &mut hear, &news).await
        };
        if let Ending::Paired(phone) = &ending {
            // Its code stays where phones can find it: one that brings it now is told that it
            // was used.
            return paired(phone, &mut hear, &news).await;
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
        let newer = || pairing.number.load(Ordering::Relaxed) != number;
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

/// Says who was paired, and stays a while for another phone that brings the same code.
async fn paired(phone: &NewPhone, hear: &mut mpsc::Receiver<Heard>, news: &mpsc::Sender<PairNews>) {
    // The person is at this computer now, so it can ask them something.
    let asks = system::ask_for_folders().await;
    let name = phone.name.clone();
    let id = phone.pairing.clone();
    if news.send(PairNews::Paired { name, id, asks }).await.is_err() {
        return;
    }
    let other = async {
        while let Some(heard) = hear.recv().await {
            if matches!(heard, Heard::Used) {
                let text = format!("Another phone tried this code after {} used it.", phone.name);
                let _ = news.send(PairNews::Trouble { text }).await;
                return;
            }
        }
    };
    tokio::select! {
        _ = timeout(LINGER, other) => {}
        () = news.closed() => {}
    }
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
                // Only after a phone paired.
                Some(Heard::Used) => {}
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
