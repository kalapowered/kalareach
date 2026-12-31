// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The machine's side of the connection: pairing, the list of phones, and the streams that phones
//! open (control, terminals, files, forwarded ports).

mod account;
mod control;
pub mod files;
mod forward;
mod join;
mod key;
mod local;
mod net;
mod once;
mod pairing;
mod phones;
mod relays;
mod show;
mod stream;
mod terminal;

pub use files::{base as files_folder, file_ref, mime, session_folder};
pub use net::Reach;
pub use once::too_late;
pub use pairing::PairNews;
pub use show::{can_show, get_the_app, show_pairing};

use crate::hub::call::no;
use crate::hub::{Hub, Who};
use crate::paths;
use kr_net::iroh::endpoint::Connection;
use kr_net::iroh::{Endpoint, SecretKey};
use kr_wire::push::PushPass;
use kr_wire::{Call, Got, Phone, Why, closed};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};
use tokio::time::sleep;

/// How long after a close to a removed phone an answer from it is looked for.
const ANSWERS_WITHIN: Duration = Duration::from_secs(2);

/// A phone that wants pushes.
#[derive(Clone)]
pub struct Pushable {
    /// Its pairing id, the same as in [`Hub::lookers`].
    pub phone: String,
    pub name: String,
    pub pass: PushPass,
    /// Also wants to know when an agent has finished.
    pub finished: bool,
    /// Shows all of a long ask on a card of its own, as iPhones and iPads do.
    pub card: bool,
}

/// The connection to the phones.
#[derive(Clone)]
pub struct Link {
    inner: Arc<Inner>,
}

struct Inner {
    hub: Arc<Hub>,
    key: SecretKey,
    phones: phones::Phones,
    account: account::Account,
    once: once::Once,
    uploads: files::Uploads,
    unfilled: terminal::Unfilled,
    pairing: pairing::Pairing,
    net: net::Net,
    tell: broadcast::Sender<Tell>,
}

/// What the paired phones are told about pairing.
#[derive(Clone, Debug)]
pub enum Tell {
    /// Another phone was paired: its pairing id and name.
    Paired { phone: String, name: String },
    /// Somebody brought a pairing code that was used.
    CodeUsed,
    /// The account removed a phone: its name.
    Removed { name: String },
}

/// Listens for phones. It doesn't fail just because the network is down.
pub async fn start(hub: Arc<Hub>) -> anyhow::Result<Link> {
    let key = key::load(&paths::machine_key())?;
    hub.update_machine(|machine| machine.id = key.public().to_string());
    let link = Link {
        inner: Arc::new(Inner {
            hub,
            key,
            phones: phones::Phones::load(paths::phones())?,
            account: account::Account::load(paths::account()),
            once: once::Once::load(paths::root().join("replies.jsonl")),
            uploads: files::Uploads::default(),
            unfilled: terminal::Unfilled::default(),
            pairing: pairing::Pairing::default(),
            net: net::Net::default(),
            tell: broadcast::channel(16).0,
        }),
    };
    tokio::spawn(net::keep(link.clone()));
    // Listens before anything can remove a phone.
    tokio::spawn(terminal::forget_removed(link.inner.phones.gone(), link.inner.hub.clone()));
    tokio::spawn(account::keep_fresh(link.clone()));
    Ok(link)
}

impl Link {
    /// Returns once a phone could connect: at once while none is paired, because nothing listens
    /// until then.
    pub async fn listening(&self) {
        if !self.inner.phones.is_empty() {
            self.inner.net.endpoint().await;
        }
    }

    /// Tells the phones to connect again in a moment.
    pub async fn stopping(&self) {
        for connection in self.inner.phones.connections() {
            connection.close(closed::RESTARTING.into(), b"");
        }
        self.inner.pairing.end();
        self.inner.net.stop().await;
    }

    pub fn shows_held(&self) -> bool {
        self.inner.phones.shows_held()
    }

    /// No phone is paired.
    pub fn is_alone(&self) -> bool {
        self.inner.phones.is_empty()
    }

    pub fn phones(&self) -> Vec<Phone> {
        self.inner.phones.list("")
    }

    /// Whether a phone was removed and the list on the disk doesn't say so yet.
    pub fn unsaved(&self) -> bool {
        self.inner.phones.unsaved()
    }

    /// The phones that the account removed from here in the last week: name and when.
    pub fn left_lately(&self) -> Vec<(String, u64)> {
        let left = self.inner.phones.left_lately();
        left.into_iter().map(|left| (left.name, left.at)).collect()
    }

    pub async fn remove(&self, pairing: &str) -> Option<Phone> {
        let (phone, connections) = self.inner.phones.remove(pairing)?;
        for connection in connections {
            self.dismiss(connection);
        }
        Some(phone)
    }

    /// Closes a removed phone's connection. If anything comes from the phone after that, it has
    /// heard: it answers the close, and whatever it sends before it has is answered with the close
    /// again.
    fn dismiss(&self, connection: Connection) {
        connection.close(closed::NOT_PAIRED.into(), b"");
        let before = connection.stats().udp_rx.datagrams;
        let key = connection.remote_id().to_string();
        let Some(removed) = self.inner.phones.untold(&key) else { return };
        let link = self.clone();
        tokio::spawn(async move {
            sleep(ANSWERS_WITHIN).await;
            if connection.stats().udp_rx.datagrams > before {
                link.inner.phones.told(&key, removed);
            }
        });
    }

    /// The phones that a push can go to. A removed phone is gone from it at once.
    pub fn pushable(&self) -> Vec<Pushable> {
        self.inner.phones.pushable()
    }

    /// Our server says that this pass of a phone is no good. A newer one stays.
    pub fn pass_gone(&self, phone: &str, pass: &PushPass) {
        self.inner.phones.pass_gone(phone, pass);
    }

    /// The key by which phones and our server know this machine.
    pub fn key(&self) -> &SecretKey {
        &self.inner.key
    }

    /// The endpoint, once there is one. What it trusts, we trust for our server too.
    pub async fn endpoint(&self) -> Option<Endpoint> {
        self.inner.net.endpoint().await
    }

    /// What the paired phones are to hear of from now on.
    pub fn tells(&self) -> broadcast::Receiver<Tell> {
        self.inner.tell.subscribe()
    }

    /// When somebody last brought a used pairing code, if that was in the last day.
    /// Whether the person is about to type a code that was mailed to them.
    pub fn awaits_code(&self) -> bool {
        self.inner.account.awaits_code()
    }

    pub fn code_tried(&self) -> Option<u64> {
        pairing::code_tried()
    }

    /// Whether phones can get to this computer now.
    pub fn reach(&self) -> Reach {
        if self.inner.phones.is_empty() { Reach::Ok } else { self.inner.net.reach() }
    }

    /// Shows a code until a phone pairs with it or the receiver is dropped.
    pub fn pair(&self) -> (mpsc::Receiver<PairNews>, mpsc::Sender<String>) {
        let (news, receiver) = mpsc::channel(8);
        let (answer, answers) = mpsc::channel(1);
        tokio::spawn(pairing::show(self.clone(), news, answers));
        (receiver, answer)
    }

    /// The calls about phones.
    pub async fn call(&self, who: &Who, call: Call) -> Got {
        let me = who.id();
        match call {
            Call::Phones => Got::Phones { phones: self.inner.phones.list(me) },
            Call::RemovePhone { phone } => match self.remove(&phone).await {
                Some(_) => Got::Done,
                None => no(Why::Gone, "That phone couldn't be removed."),
            },
            // A removal that comes late names an old pairing and does nothing.
            Call::Leave { pairing } => {
                if pairing == me
                    && let Some((_, connections)) = self.inner.phones.leaves(me)
                {
                    for connection in connections {
                        connection.close(closed::NOT_PAIRED.into(), b"");
                    }
                }
                Got::Done
            }
            Call::Forget { removal } => match self.removed_by(&removal) {
                Ok(()) => Got::Done,
                Err(Why::AddedAgain) => no(
                    Why::AddedAgain,
                    "That phone was paired here again. Type kr remove here if it should go.",
                ),
                Err(why) => no(why, "This computer didn't accept that removal."),
            },
            Call::SetPush { pass, finished } if !me.is_empty() => {
                if self.inner.phones.set_push(me, pass, finished) {
                    Got::Done
                } else {
                    no(Why::Other, "Notifications couldn't be set up.")
                }
            }
            _ => no(Why::Unsupported, "Type kr update on your computer first."),
        }
    }
}
