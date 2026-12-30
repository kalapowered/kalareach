// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The phone's side.
//!
//! Both sides or neither: the phone writes the machine down before it sends `Keep`, and only the
//! machine decides, in one step, that the phone is on its list and the code is used up. If the
//! answer to `Keep` is lost, the phone asks the machine over the protocol of paired phones.

use super::ANSWER;
use super::proof::{Exchange, Proofs};
use crate::{Code, Frames, Intro, IntroError, address, closed_with, plain_name, send};
use iroh::endpoint::{Connection, SendStream};
use iroh::{Endpoint, EndpointId};
use kr_wire::{Event, Hello, Open, PairFromMachine, PairFromPhone, PairRefused};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, sleep_until, timeout};

/// How long our server's answer may take before it is asked beside that once more. It takes five
/// round trips.
const LATE: Duration = Duration::from_secs(2);
/// How long older keys under a label have to answer, once a newer one has.
const PATIENCE: Duration = Duration::from_secs(5);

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
    /// Another phone was paired with this code a moment ago.
    Used,
    /// Another phone is trying this code right now.
    Busy,
    /// Our server can't be reached.
    Server,
    /// Our server has had too much from this network in the last minute.
    TooMany,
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
            // Capitals are part of a code, and three wrong ones end it.
            PairError::NothingShowing => {
                "No computer shows that code. Check the capital letters too, or run kr pair again."
            }
            PairError::Wrong => "That code doesn't match. Check the capital letters too.",
            PairError::Over => "That code has expired. Run kr pair again.",
            PairError::Used => {
                "Another phone has used this code. If that wasn't you, type kr remove on your computer."
            }
            PairError::Busy => "Another phone is using that code. Try again in a moment.",
            PairError::Server => "Can't reach KalaReach. Check your internet connection.",
            PairError::TooMany => {
                "Too many people are pairing from this network. Try again in a minute."
            }
            PairError::Unreachable => "Can't reach the computer. Check that it is online.",
            PairError::NotKept => "This phone couldn't save the computer. Try again.",
            PairError::Unsure(_) => "The connection broke. Check your computer list.",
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
    let found = look_up(endpoint, code.label()).await?;
    if found.is_empty() {
        return Err(PairError::NothingShowing);
    }

    step(Step::Connecting);
    // Several machines can show a code with the same label, and anybody can leave a key there. All
    // are greeted at once, which gives nothing away, and then one of them gets the phone's proof.
    // Whoever gets that has had a guess at the code, so a try of the phone is one guess. It goes to
    // the oldest key that answers: one that is left after the code showed comes after the real one.
    let mut tries = JoinSet::new();
    let (connected, checking) = mpsc::channel(1);
    // The server lists the newest first.
    for (age, machine) in found.into_iter().rev().enumerate() {
        let (endpoint, code, connected) = (endpoint.clone(), code.clone(), connected.clone());
        tries.spawn(async move {
            let greeting = async {
                let connection = endpoint.connect(address(machine), kr_wire::PAIR_ALPN).await;
                let connection = connection.map_err(|_| PairError::Unreachable)?;
                let _ = connected.try_send(());
                greet(endpoint.id(), connection, &code).await
            };
            // Anybody can leave a key under the label, and then say nothing at any step.
            let greeted = timeout(2 * ANSWER, greeting).await;
            (age, greeted.unwrap_or(Err(PairError::Unreachable)))
        });
    }
    drop(connected);
    let greeted = oldest(tries, checking, &mut step).await?;
    let checked = prove(greeted).await?;
    finish(endpoint, checked, about, keep).await
}

/// Asks our server a second time, over a connection of its own, when the first answer is late: on a
/// bad network one lost packet holds up a connection for seconds.
async fn look_up(endpoint: &Endpoint, label: &str) -> Result<Vec<EndpointId>, PairError> {
    let ask = async || Intro::new(endpoint).lookup(label).await;
    let first = ask();
    tokio::pin!(first);
    let found = match timeout(LATE, &mut first).await {
        Ok(answer) => answer,
        // The first list wins. Where one ask fails, the other one has the last word.
        Err(_) => {
            let second = ask();
            tokio::pin!(second);
            tokio::select! {
                answer = &mut first => match answer {
                    Ok(found) => Ok(found),
                    Err(_) => second.await,
                },
                answer = &mut second => match answer {
                    Ok(found) => Ok(found),
                    Err(_) => first.await,
                },
            }
        }
    };
    found.map_err(|error| match error {
        IntroError::Refused(429) => PairError::TooMany,
        _ => PairError::Server,
    })
}

/// A machine that answered, and so far knows nothing of the code from us.
struct Greeted {
    connection: Connection,
    to: SendStream,
    from: Frames,
    proofs: Proofs,
}

/// A machine that proved that it knows the code.
struct Checked {
    connection: Connection,
    to: SendStream,
    from: Frames,
    paired: Paired,
}

async fn greet(me: EndpointId, connection: Connection, code: &Code) -> Result<Greeted, PairError> {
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
    Ok(Greeted { connection, to, from, proofs })
}

/// The oldest of the keys under the label that answers. `tries` are numbered by age, from 0.
async fn oldest(
    mut tries: JoinSet<(usize, Result<Greeted, PairError>)>,
    mut checking: mpsc::Receiver<()>,
    step: &mut impl FnMut(Step),
) -> Result<Greeted, PairError> {
    let mut out: BTreeSet<usize> = (0..tries.len()).collect();
    let mut answered = BTreeMap::new();
    let mut failed = PairError::Unreachable;
    let mut until = None;
    // Until there is an answer with no older key still out.
    while answered.keys().next().is_none_or(|first| out.first().is_some_and(|older| older < first))
    {
        tokio::select! {
            biased;
            Some(()) = checking.recv() => {
                checking.close();
                step(Step::Checking);
            }
            tried = tries.join_next() => {
                let Some(tried) = tried else { break };
                let Ok((age, tried)) = tried else { continue };
                out.remove(&age);
                match tried {
                    Ok(greeted) => {
                        answered.insert(age, greeted);
                        until.get_or_insert_with(|| Instant::now() + PATIENCE);
                    }
                    Err(error) if weight(&error) > weight(&failed) => failed = error,
                    Err(_) => {}
                }
            }
            () = at(until) => break,
        }
    }
    answered.pop_first().map(|(_, greeted)| greeted).ok_or(failed)
}

/// Sleeps until `until`, or for ever without it.
async fn at(until: Option<Instant>) {
    match until {
        Some(until) => sleep_until(until).await,
        None => std::future::pending().await,
    }
}

/// Shows the machine that the phone knows the code, and has it show the same. Whatever it says to
/// that is the answer: no other machine gets the proof in this try.
async fn prove(greeted: Greeted) -> Result<Checked, PairError> {
    let Greeted { connection, mut to, mut from, proofs } = greeted;
    say(&mut to, &PairFromPhone::Confirm { mac: proofs.of_phone() }).await?;
    let PairFromMachine::Confirm { mac, pairing, name } = hear(&mut from).await? else {
        return Err(PairError::Unreachable);
    };
    if !proofs.machine_is_right(&mac) || pairing.is_empty() || pairing.len() > 64 {
        return Err(PairError::Wrong);
    }
    let machine = connection.remote_id();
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
            PairRefused::Used => PairError::Used,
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
