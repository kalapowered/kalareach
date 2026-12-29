// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The phone's side.
//!
//! Both sides or neither: the phone writes the machine down before it sends `Keep`, and only the
//! machine decides, in one step, that the phone is on its list and the code is used up. If the
//! answer to `Keep` is lost, the phone asks the machine over the protocol of paired phones.

use super::ANSWER;
use super::proof::Exchange;
use crate::{Code, Frames, Intro, address, closed_with, plain_name, send};
use iroh::endpoint::{Connection, SendStream};
use iroh::{Endpoint, EndpointId};
use kr_wire::{Event, Hello, Open, PairFromMachine, PairFromPhone, PairRefused};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};

/// Who the phone says it is.
#[derive(Clone, Debug)]
pub struct About {
    /// "Riley's iPhone"
    pub name: String,
    /// "iOS 27.2"
    pub system: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Asks our server which machine shows this code.
    Looking,
    Connecting,
    /// Both sides prove that they know the code.
    Checking,
}

/// A machine that this phone is now paired with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paired {
    pub machine: EndpointId,
    /// The id of this pairing. The machine sends it again in every `Welcome`.
    pub pairing: String,
    /// The machine's name.
    pub name: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PairError {
    /// Nothing shows a code that starts like this.
    NothingShowing,
    /// The codes differ.
    Wrong,
    /// The code was used or has expired.
    Over,
    /// Another phone is trying this code right now.
    Busy,
    /// Our server can't be reached.
    Server,
    /// The machine can't be reached.
    Unreachable,
    /// The phone couldn't write the machine down, so nothing is paired.
    NotKept,
    /// The machine may or may not have kept the phone. Keep what was written down and compare its
    /// pairing id with the next `Welcome`.
    Unsure(Paired),
}

impl std::fmt::Display for PairError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(match self {
            PairError::NothingShowing => {
                "No computer shows that code. Check it, or run kr pair again."
            }
            PairError::Wrong => "That code doesn't match. Check it and try again.",
            PairError::Over => "That code has expired. Run kr pair again.",
            PairError::Busy => "Another phone is using that code. Try again in a moment.",
            PairError::Server => "Can't reach KalaReach. Check your internet connection.",
            PairError::Unreachable => "Can't reach the computer. Check that it is online.",
            PairError::NotKept => "This phone couldn't save the computer. Try again.",
            PairError::Unsure(_) => "The connection broke. Open the computer to check.",
        })
    }
}

impl std::error::Error for PairError {}

/// Pairs with the machine that shows `code`.
///
/// `keep` writes the machine down as not yet sure, before the machine is told to keep the phone.
/// After [`PairError::Unsure`] the record stays; after any other error it has to go, and whatever
/// the phone knew about that machine before comes back.
pub async fn pair(
    endpoint: &Endpoint,
    code: &Code,
    about: &About,
    mut step: impl FnMut(Step) + Send,
    keep: impl FnOnce(&Paired) -> bool + Send,
) -> Result<Paired, PairError> {
    step(Step::Looking);
    let found = Intro::new(endpoint).lookup(code.label()).await.map_err(|_| PairError::Server)?;
    if found.is_empty() {
        return Err(PairError::NothingShowing);
    }

    step(Step::Connecting);
    // Several machines can show a code with the same label, and anybody can leave a key there, so
    // all are tried at once and the one that knows the code wins.
    let mut tries = JoinSet::new();
    let (connected, mut checking) = mpsc::channel(1);
    for machine in found {
        let (endpoint, code, connected) = (endpoint.clone(), code.clone(), connected.clone());
        tries.spawn(async move {
            let address = address(machine);
            let connection = timeout(ANSWER, endpoint.connect(address, kr_wire::PAIR_ALPN)).await;
            let connection = connection.ok()?.ok()?;
            let _ = connected.try_send(());
            // Anybody can leave a key under the label, and then say nothing at any step.
            timeout(2 * ANSWER, check(endpoint.id(), connection, &code)).await.ok()
        });
    }
    drop(connected);
    let mut failed = PairError::Unreachable;
    loop {
        tokio::select! {
            biased;
            Some(()) = checking.recv() => {
                checking.close();
                step(Step::Checking);
            }
            tried = tries.join_next() => match tried {
                Some(Ok(Some(Ok(checked)))) => return finish(endpoint, checked, about, keep).await,
                Some(Ok(Some(Err(error)))) if weight(&error) > weight(&failed) => failed = error,
                Some(_) => {}
                None => return Err(failed),
            }
        }
    }
}

/// A machine that proved that it knows the code.
struct Checked {
    connection: Connection,
    to: SendStream,
    from: Frames,
    paired: Paired,
}

async fn check(me: EndpointId, connection: Connection, code: &Code) -> Result<Checked, PairError> {
    let machine = connection.remote_id();
    let (mut to, from) = connection.open_bi().await.map_err(|_| PairError::Unreachable)?;
    let mut from = Frames::new(from);
    let exchange = Exchange { label: code.label(), phone: me, machine };
    let half = exchange.phone_half(code.secret());

    let start = PairFromPhone::Start { label: code.label().into(), spake: half.message.clone() };
    say(&mut to, &start).await?;
    let PairFromMachine::Start { spake } = hear(&mut from).await? else {
        return Err(PairError::Unreachable);
    };
    let proofs = half.finish(&spake).ok_or(PairError::Wrong)?;

    say(&mut to, &PairFromPhone::Confirm { mac: proofs.of_phone() }).await?;
    let PairFromMachine::Confirm { mac, pairing, name } = hear(&mut from).await? else {
        return Err(PairError::Unreachable);
    };
    if !proofs.machine_is_right(&mac) || pairing.is_empty() || pairing.len() > 64 {
        return Err(PairError::Wrong);
    }
    let paired = Paired { machine, pairing, name: plain_name(&name, "Computer") };
    Ok(Checked { connection, to, from, paired })
}

async fn finish(
    endpoint: &Endpoint,
    checked: Checked,
    about: &About,
    keep: impl FnOnce(&Paired) -> bool + Send,
) -> Result<Paired, PairError> {
    let Checked { connection, mut to, mut from, paired } = checked;
    if !keep(&paired) {
        connection.close(0u32.into(), b"");
        return Err(PairError::NotKept);
    }
    let kept = PairFromPhone::Keep { name: about.name.clone(), system: about.system.clone() };
    let answer = match say(&mut to, &kept).await {
        Ok(()) => hear(&mut from).await,
        Err(error) => Err(error),
    };
    connection.close(0u32.into(), b"");
    match answer {
        Ok(PairFromMachine::Kept) => Ok(paired),
        Err(error @ (PairError::Over | PairError::Wrong | PairError::Busy)) => Err(error),
        _ => match ask(endpoint, &paired, about).await {
            Some(true) => Ok(paired),
            Some(false) => Err(PairError::Unreachable),
            None => Err(PairError::Unsure(paired)),
        },
    }
}

async fn say(to: &mut SendStream, message: &PairFromPhone) -> Result<(), PairError> {
    let said = timeout(ANSWER, send(to, message)).await.map_err(|_| PairError::Unreachable)?;
    said.map_err(|_| PairError::Unreachable)
}

async fn hear(from: &mut Frames) -> Result<PairFromMachine, PairError> {
    let heard = timeout(ANSWER, from.next_within(kr_wire::MAX_PAIR_FRAME)).await;
    match heard {
        Ok(Ok(Some(PairFromMachine::No { why }))) => Err(match why {
            PairRefused::Wrong => PairError::Wrong,
            PairRefused::Over => PairError::Over,
            PairRefused::Busy => PairError::Busy,
            PairRefused::Other => PairError::Unreachable,
        }),
        Ok(Ok(Some(message))) => Ok(message),
        _ => Err(PairError::Unreachable),
    }
}

/// Which of the failures of several machines the person hears about.
fn weight(error: &PairError) -> u8 {
    match error {
        PairError::Wrong => 3,
        PairError::Over => 2,
        PairError::Busy => 1,
        _ => 0,
    }
}

/// Whether the machine kept us, if it can be asked.
async fn ask(endpoint: &Endpoint, paired: &Paired, about: &About) -> Option<bool> {
    for _ in 0..3 {
        if let Ok(Some(kept)) = timeout(ANSWER, ask_once(endpoint, paired, about)).await {
            return Some(kept);
        }
        sleep(Duration::from_secs(1)).await;
    }
    None
}

async fn ask_once(endpoint: &Endpoint, paired: &Paired, about: &About) -> Option<bool> {
    let connection = endpoint.connect(address(paired.machine), kr_wire::ALPN).await.ok()?;
    let welcome = async {
        let (mut to, from) = connection.open_bi().await.ok()?;
        let hello = Hello {
            wire: kr_wire::WIRE,
            app: String::new(),
            name: about.name.clone(),
            system: about.system.clone(),
        };
        send(&mut to, &Open::Control { hello }).await.ok()?;
        Frames::new(from).next::<Event>().await.ok()?
    };
    match welcome.await {
        Some(Event::Welcome { pairing, .. }) => {
            connection.close(0u32.into(), b"");
            Some(pairing == paired.pairing)
        }
        Some(_) => None,
        None => {
            // The machine closes at once on a phone that isn't on its list.
            let reason = timeout(Duration::from_secs(1), connection.closed()).await.ok()?;
            (closed_with(&reason) == Some(kr_wire::closed::NOT_PAIRED)).then_some(false)
        }
    }
}
