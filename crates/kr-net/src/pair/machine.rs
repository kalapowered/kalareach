// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A code that shows on a machine, and the machine's side of one try.
//!
//! A code dies after five minutes, after one phone was paired with it, or after the third try
//! failed. Tries go one at a time and are counted when they start, so trying in parallel or
//! breaking off gains nothing.
//!
//! A phone that brings a used code and knows it is told so, and so is the person: the first one
//! may not have been theirs.

use super::ANSWER;
use super::proof::{Exchange, Proofs};
use crate::{Code, Frames, LIVES, plain_name, send};
use data_encoding::HEXLOWER;
use iroh::EndpointId;
use iroh::endpoint::{Connection, SendStream};
use kr_wire::{PairFromMachine, PairFromPhone, PairRefused};
use ring::rand::{SecureRandom, SystemRandom};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};
use tokio::time::timeout;

const TRIES: u8 = 3;
/// How long a try waits for the one before it. Less than a phone waits for an answer, so that it
/// hears why.
const TURN: Duration = Duration::from_secs(8);

/// A phone that knew the code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewPhone {
    pub key: EndpointId,
    /// A new random id for this pairing. Removing names it.
    pub pairing: String,
    pub name: String,
    pub system: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Tried {
    Paired(NewPhone),
    /// Somebody didn't know the code.
    Wrong {
        left: u8,
    },
    /// Another phone that knows the code came after the code was used.
    Used,
    /// Nothing that the person needs to hear about.
    Nothing,
}

pub struct Offer {
    /// The key of the machine that shows the code.
    machine: EndpointId,
    code: Code,
    made: Instant,
    /// The monotonic clock stands still while a computer sleeps, so the wall clock counts too.
    made_at: SystemTime,
    life: Duration,
    turn: tokio::sync::Mutex<()>,
    tries: Mutex<Tries>,
}

#[derive(Default)]
struct Tries {
    started: u8,
    over: bool,
    /// The phone that was paired with this code.
    used_by: Option<EndpointId>,
}

/// What a connection gets when its turn comes.
enum Turn {
    /// This try, counted from one.
    Try(u8),
    /// The code was used. The phone may still hear so, if it knows the code.
    Late,
    Nothing,
}

impl Offer {
    /// A fresh code for the machine with this key.
    pub fn new(machine: EndpointId) -> Offer {
        Offer {
            machine,
            code: Code::new(),
            made: Instant::now(),
            made_at: SystemTime::now(),
            life: LIVES,
            turn: tokio::sync::Mutex::new(()),
            tries: Mutex::default(),
        }
    }

    /// A code that a test doesn't have to wait five minutes for.
    #[cfg(feature = "testing")]
    pub fn living(mut self, life: Duration) -> Offer {
        self.life = life;
        self
    }

    pub fn code(&self) -> &Code {
        &self.code
    }

    /// How long the code still lives.
    pub fn left(&self) -> Duration {
        if self.tries().over { Duration::ZERO } else { self.time_left() }
    }

    /// What is left of its five minutes, also when it has been used up.
    pub fn time_left(&self) -> Duration {
        let asleep_too = self.made_at.elapsed().unwrap_or_default();
        self.life.saturating_sub(self.made.elapsed().max(asleep_too))
    }

    pub fn is_over(&self) -> bool {
        self.left().is_zero()
    }

    /// Nobody can pair with this code any more.
    pub fn end(&self) {
        self.tries().over = true;
    }

    fn tries(&self) -> MutexGuard<'_, Tries> {
        self.tries.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Waits for a try that is under way: whether it pairs is then known.
    pub async fn settled(&self) {
        drop(self.turn.lock().await);
    }

    /// One try by the phone at the other end of a connection with the pairing protocol. `named` is
    /// called when the connection turns out to be for this code. `keep` puts the phone on the
    /// list; it is called at most once for one code.
    pub async fn serve(
        &self,
        connection: &Connection,
        name: &str,
        named: impl FnOnce() + Send,
        keep: impl FnOnce(&NewPhone) -> bool + Send,
    ) -> Tried {
        let Ok(Ok((mut to, from))) = timeout(ANSWER, connection.accept_bi()).await else {
            return Tried::Nothing;
        };
        let mut from = Frames::new(from);
        let Some(PairFromPhone::Start { label, spake }) = hear(&mut from).await else {
            return Tried::Nothing;
        };
        // A code from before. It doesn't count, but it tells nothing either.
        if label != self.code.label() {
            refuse(connection, &mut to, PairRefused::Over).await;
            return Tried::Nothing;
        }
        named();
        let Ok(turn) = timeout(TURN, self.turn.lock()).await else {
            refuse(connection, &mut to, PairRefused::Busy).await;
            return Tried::Nothing;
        };
        // A phone that left while it waited has seen nothing, so it hasn't had a try.
        if connection.close_reason().is_some() {
            return Tried::Nothing;
        }
        let started = match self.turn_of(connection.remote_id()) {
            Turn::Try(started) => started,
            Turn::Late => {
                // There is nothing left to guess, so these are not counted and take no turns.
                // Nobody can use them up to keep the next phone from hearing what happened.
                drop(turn);
                let proved = self.exchange(connection, &mut to, &mut from, &spake).await.is_ok();
                let why = if proved { PairRefused::Used } else { PairRefused::Over };
                refuse(connection, &mut to, why).await;
                return if proved { Tried::Used } else { Tried::Nothing };
            }
            Turn::Nothing => {
                refuse(connection, &mut to, PairRefused::Over).await;
                return Tried::Nothing;
            }
        };
        let tried = self.check(connection, &mut to, &mut from, &spake, name, keep).await;
        // Before the phone hears that it failed, so that it can't be quicker than the count.
        if started >= TRIES {
            self.end();
        }
        match tried {
            Ok(phone) => {
                if say(&mut to, &PairFromMachine::Kept).await {
                    goodbye(connection, &mut to).await;
                }
                Tried::Paired(phone)
            }
            Err(Failed::Wrong) => {
                refuse(connection, &mut to, PairRefused::Wrong).await;
                Tried::Wrong { left: TRIES - started }
            }
            Err(Failed::Refused(why)) => {
                refuse(connection, &mut to, why).await;
                Tried::Nothing
            }
            Err(Failed::Broken) => Tried::Nothing,
        }
    }

    fn turn_of(&self, phone: EndpointId) -> Turn {
        let expired = self.time_left().is_zero();
        let mut tries = self.tries();
        match tries.used_by {
            _ if expired => Turn::Nothing,
            // The phone that has the code already is nobody to warn of.
            Some(used_by) if used_by != phone => Turn::Late,
            Some(_) => Turn::Nothing,
            None if tries.over || tries.started >= TRIES => Turn::Nothing,
            None => {
                tries.started += 1;
                Turn::Try(tries.started)
            }
        }
    }

    /// Both sides' halves of the key exchange, and the phone's proof that it knows the code.
    async fn exchange(
        &self,
        connection: &Connection,
        to: &mut SendStream,
        from: &mut Frames,
        spake: &[u8],
    ) -> Result<Proofs, Failed> {
        let phone = connection.remote_id();
        let label = self.code.label();
        let exchange = Exchange { label, phone, machine: self.machine };
        let half = exchange.machine_half(self.code.secret());
        let start = PairFromMachine::Start { spake: half.message.clone() };
        if !say(to, &start).await {
            return Err(Failed::Broken);
        }
        let proofs = half.finish(spake).ok_or(Failed::Wrong)?;
        let Some(PairFromPhone::Confirm { mac }) = hear(from).await else {
            return Err(Failed::Broken);
        };
        if !proofs.phone_is_right(&mac) {
            return Err(Failed::Wrong);
        }
        Ok(proofs)
    }

    async fn check(
        &self,
        connection: &Connection,
        to: &mut SendStream,
        from: &mut Frames,
        spake: &[u8],
        name: &str,
        keep: impl FnOnce(&NewPhone) -> bool + Send,
    ) -> Result<NewPhone, Failed> {
        let proofs = self.exchange(connection, to, from, spake).await?;
        let pairing = new_pairing();
        let confirm = PairFromMachine::Confirm {
            mac: proofs.of_machine(),
            pairing: pairing.clone(),
            name: name.to_owned(),
        };
        if !say(to, &confirm).await {
            return Err(Failed::Broken);
        }
        let Some(PairFromPhone::Keep { name, system }) = hear(from).await else {
            return Err(Failed::Broken);
        };
        // Still alive: `kr pair` may have closed, or the five minutes passed.
        if self.is_over() {
            return Err(Failed::Refused(PairRefused::Over));
        }
        let phone = NewPhone {
            key: connection.remote_id(),
            pairing,
            name: plain_name(&name, "Phone"),
            system: plain_name(&system, ""),
        };
        if !keep(&phone) {
            return Err(Failed::Refused(PairRefused::Other));
        }
        // The code is used up in the same step as the phone is kept: no other try runs now.
        self.end();
        self.tries().used_by = Some(phone.key);
        Ok(phone)
    }
}

/// Why a try didn't pair.
enum Failed {
    /// The phone doesn't know the code.
    Wrong,
    Refused(PairRefused),
    /// The connection broke or the phone stopped talking.
    Broken,
}

async fn hear(from: &mut Frames) -> Option<PairFromPhone> {
    timeout(ANSWER, from.next_within(kr_wire::MAX_PAIR_FRAME)).await.ok()?.ok()?
}

/// Sends, unless the other side takes nothing: it can't hold a try for ever.
async fn say(to: &mut SendStream, what: &PairFromMachine) -> bool {
    matches!(timeout(ANSWER, send(to, what)).await, Ok(Ok(())))
}

async fn refuse(connection: &Connection, to: &mut SendStream, why: PairRefused) {
    if say(to, &PairFromMachine::No { why }).await {
        goodbye(connection, to).await;
    }
}

/// Closing a connection drops what hasn't arrived, so the phone gets to read and close first.
async fn goodbye(connection: &Connection, to: &mut SendStream) {
    let _ = to.finish();
    let _ = timeout(Duration::from_secs(3), connection.closed()).await;
}

/// A new random id for a pairing.
pub fn new_pairing() -> String {
    let mut id = [0; 16];
    SystemRandom::new().fill(&mut id).expect("the system has random numbers");
    HEXLOWER.encode(&id)
}
