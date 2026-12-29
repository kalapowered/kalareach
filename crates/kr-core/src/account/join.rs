// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Comparing digits: adding a computer of the account, letting a new phone in, and being let in.
//! The person taps the number that the other screen shows among three.

use super::{Signed, sync};
use crate::mailbox::{Mailbox, News};
use crate::pairing::{self, Connect};
use crate::push;
use crate::shared::Shared;
use crate::store::random;
use kr_net::iroh::endpoint::{Connection, VarInt};
use kr_net::iroh::{Endpoint, EndpointId};
use kr_net::{Comparison, JoinError, Me, Paired, Stream, address, answer, dial, plain_name};
use kr_wire::{JOIN_ALPN, Join, JoinRefused};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::task::AbortHandle;
use tokio::time::timeout;

/// A comparison ends after this long, whatever happens.
const LONGEST: Duration = Duration::from_secs(5 * 60);
const CONNECT: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, PartialEq, uniffi::Enum)]
pub enum JoinStep {
    Connecting,
    /// Show `numbers`; the person taps the one that the other screen shows.
    Pick {
        numbers: Vec<String>,
    },
    /// This side said yes. The other side has to as well.
    Confirming,
    /// Adding a computer: the right number was tapped. Show these two digits, for the person to
    /// type there.
    Digits {
        digits: String,
    },
    Done {
        name: String,
    },
    Failed {
        text: String,
        /// Not after a wrong number: a second guess must not be one tap away.
        again: bool,
    },
}

#[uniffi::export(with_foreign)]
pub trait JoinListener: Send + Sync {
    fn step(&self, step: JoinStep);
}

struct JoinNews(JoinStep);

impl News for JoinNews {
    fn absorb(&mut self, next: JoinNews) -> Option<JoinNews> {
        Some(next)
    }
}

/// One comparison. It goes on until it is done, stopped or dropped.
#[derive(uniffi::Object)]
pub struct Joining {
    pick: Mutex<Option<oneshot::Sender<String>>>,
    task: AbortHandle,
}

#[uniffi::export]
impl Joining {
    /// The number that the person tapped.
    pub fn pick(&self, number: String) {
        if let Some(pick) = self.pick.lock().unwrap_or_else(|p| p.into_inner()).take() {
            let _ = pick.send(number);
        }
    }

    pub fn stop(&self) {
        self.task.abort();
    }
}

impl Drop for Joining {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Steps {
    mailbox: Mailbox<JoinNews>,
    /// The person tapped a number that the other screen doesn't show.
    wrong: AtomicBool,
}

impl Steps {
    fn say(&self, step: JoinStep) {
        self.mailbox.post(JoinNews(step));
    }
}

/// What a comparison is for.
pub(crate) enum With {
    Computer(String),
    NewPhone(String),
    /// This phone waits to be let in.
    Waiting,
}

pub(crate) fn start(
    shared: Arc<Shared>,
    with: With,
    listener: Arc<dyn JoinListener>,
) -> Arc<Joining> {
    let mailbox = Mailbox::new(move |JoinNews(step)| listener.step(step));
    let steps = Steps { mailbox, wrong: AtomicBool::new(false) };
    let (pick, picked) = oneshot::channel();
    let handle = shared.handle.clone();
    let task = handle.spawn(async move {
        steps.say(JoinStep::Connecting);
        let ended = timeout(LONGEST, run(&shared, with, picked, &steps)).await;
        let again = !steps.wrong.load(Ordering::Relaxed);
        steps.say(match ended {
            Ok(Ok(name)) => JoinStep::Done { name },
            Ok(Err(text)) => JoinStep::Failed { text, again },
            Err(_) => JoinStep::Failed { text: "That took too long. Try again.".into(), again },
        });
        // The mailbox delivers from its own thread, so it stays until the step is taken.
        tokio::time::sleep(Duration::from_secs(1)).await;
    });
    Arc::new(Joining { pick: Mutex::new(Some(pick)), task: task.abort_handle() })
}

async fn run(
    shared: &Arc<Shared>,
    with: With,
    picked: oneshot::Receiver<String>,
    steps: &Steps,
) -> Result<String, String> {
    let signed = shared.account.signed().ok_or("Sign in first.")?;
    // A change of network must not end a comparison half way.
    let _hold = shared.net.hold().await;
    let endpoint = shared.net.endpoint().await.map_err(|trouble| trouble.to_string())?;
    match with {
        With::Computer(id) => computer(shared, &signed, &endpoint, &id, picked, steps).await,
        With::NewPhone(id) => new_phone(shared, &signed, &endpoint, &id, picked, steps).await,
        With::Waiting => {
            endpoint.set_alpns(vec![JOIN_ALPN.to_vec()]);
            let _closed = Closed(&endpoint);
            wait(shared, &signed, &endpoint, picked, steps).await
        }
    }
}

/// Takes connections only while this phone waits.
struct Closed<'a>(&'a Endpoint);

impl Drop for Closed<'_> {
    fn drop(&mut self) {
        self.0.set_alpns(Vec::new());
    }
}

fn me(shared: &Shared, signed: &Signed) -> Me {
    Me {
        account: signed.at.account.clone(),
        name: plain_name(&shared.setup.phone, "Phone"),
        system: shared.setup.system.clone(),
    }
}

async fn connect(endpoint: &Endpoint, id: &str) -> Option<Connection> {
    let id: EndpointId = id.parse().ok()?;
    let connection = timeout(CONNECT, endpoint.connect(address(id), JOIN_ALPN)).await;
    connection.ok()?.ok()
}

/// The digits and two other numbers, in any order.
fn three(digits: &str) -> Vec<String> {
    let shown = |digits: &str| format!("{} {}", &digits[..3], &digits[3..]);
    let mut numbers = vec![shown(digits)];
    while numbers.len() < 3 {
        let other = format!("{:06}", u32::from_be_bytes(random()) % 1_000_000);
        if !numbers.contains(&shown(&other)) {
            numbers.push(shown(&other));
        }
    }
    let at = usize::from(random::<1>()[0]) % 3;
    numbers.swap(0, at);
    numbers
}

/// Whether the number that the person tapped is the one of this comparison.
async fn right(picked: oneshot::Receiver<String>, digits: String, steps: &Steps) -> bool {
    let picked = picked.await.unwrap_or_default();
    let right = picked.chars().filter(char::is_ascii_digit).collect::<String>() == digits;
    if !right {
        steps.wrong.store(true, Ordering::Relaxed);
    }
    right
}

fn failed(error: JoinError, name: &str) -> String {
    match error {
        JoinError::No => "That isn't the number on the other screen, so nothing was added.".into(),
        JoinError::Declined => format!("{name} said no."),
        _ => "The connection broke. Try again.".into(),
    }
}

async fn computer(
    shared: &Arc<Shared>,
    signed: &Signed,
    endpoint: &Endpoint,
    id: &str,
    picked: oneshot::Receiver<String>,
    steps: &Steps,
) -> Result<String, String> {
    let name = super::card::card(shared)
        .devices
        .into_iter()
        .find(|device| device.id == id)
        .map_or_else(|| "the computer".to_owned(), |device| device.name);
    let ask = format!("Type kr pair on {name}, then tap Add again.");
    let Some(connection) = connect(endpoint, id).await else {
        return Err(format!("Can't reach {name}. Check that it is on. {ask}"));
    };
    let mut comparison = match dial(&connection, endpoint.id(), &me(shared, signed)).await {
        Ok(comparison) => comparison,
        Err(JoinError::NotWaiting) => return Err(ask),
        Err(error) => return Err(failed(error, &name)),
    };
    if comparison.pairing.is_empty() {
        return Err(ask);
    }
    let paired = Paired {
        machine: comparison.their_key,
        pairing: comparison.pairing.clone(),
        name: comparison.their_name.clone(),
    };
    steps.say(JoinStep::Pick { numbers: three(&comparison.digits) });
    let right = right(picked, comparison.digits.clone(), steps);
    let (asks, check) = (comparison.their_check, comparison.check.clone());
    // Written down before the computer hears yes, so that it is never in without this phone
    // knowing. What was there comes back if it says no. If this stops half way, also by Cancel,
    // the computer's first words settle it.
    let mut written = None;
    let mut full = false;
    let mut connect = Connect { shared, kept: None };
    let mine = async {
        if !right.await {
            return false;
        }
        let (before, saved) = pairing::keep(shared, &paired);
        written = Some(before);
        full = !saved;
        if full {
            return false;
        }
        connect.kept = Some((id.to_owned(), paired.name.clone()));
        // No name beside the digits: the other side writes its name, and could put digits in it.
        steps.say(match asks {
            true => JoinStep::Digits { digits: check },
            false => JoinStep::Confirming,
        });
        true
    };
    let agreed = comparison.agree(mine).await;
    match agreed {
        Ok(()) => {
            let kept = matches!(comparison.stream.next().await, Ok(Join::Kept { .. }));
            connection.close(0u32.into(), b"");
            if kept {
                shared.update(|model| {
                    if let Some(record) = model.machine(id) {
                        record.unsure = false;
                    }
                });
            }
            drop(connect);
            super::let_in_again(shared, id);
            // The computer is in the list now, so notifications are set up for it too.
            push::retry(shared);
            refresh_soon(shared);
            if !kept {
                let name = &paired.name;
                return Err(format!(
                    "{name} didn't confirm it. If it doesn't show up, tap Add again."
                ));
            }
            Ok(paired.name)
        }
        Err(error) => {
            // A broken line may have come after the computer's yes, so what was written stays.
            if let Some(before) = written
                && error != JoinError::Broken
            {
                connect.kept = None;
                shared.update(|model| {
                    model.machines.retain(|record| record.machine.id != id);
                    model.machines.extend(before);
                });
            }
            Err(match error {
                _ if full => {
                    "This phone couldn't save it. Free some space, then tap Add again.".into()
                }
                JoinError::Declined if asks => format!(
                    "The digits typed on {} didn't match. Type kr pair there, then tap Add again.",
                    paired.name
                ),
                error => failed(error, &paired.name),
            })
        }
    }
}

async fn new_phone(
    shared: &Arc<Shared>,
    signed: &Signed,
    endpoint: &Endpoint,
    id: &str,
    picked: oneshot::Receiver<String>,
    steps: &Steps,
) -> Result<String, String> {
    let ask = "Open KalaReach on the new phone and keep it in front.";
    let Some(connection) = connect(endpoint, id).await else {
        return Err(format!("Can't reach the new phone. {ask}"));
    };
    let mut comparison = match dial(&connection, endpoint.id(), &me(shared, signed)).await {
        Ok(comparison) => comparison,
        Err(JoinError::NotWaiting) => return Err(ask.to_owned()),
        Err(error) => return Err(failed(error, "The other phone")),
    };
    compare_phones(shared, endpoint, &mut comparison, picked, steps).await?;
    connection.close(0u32.into(), b"");
    Ok(comparison.their_name)
}

/// Waits for one comparison: a `start` for this account, counted as it arrives.
async fn wait(
    shared: &Arc<Shared>,
    signed: &Signed,
    endpoint: &Endpoint,
    picked: oneshot::Receiver<String>,
    steps: &Steps,
) -> Result<String, String> {
    loop {
        let Some(incoming) = endpoint.accept().await else {
            return Err("The connection closed. Try again.".into());
        };
        let Ok(Ok(connection)) = timeout(CONNECT, incoming).await else { continue };
        if connection.alpn() != JOIN_ALPN {
            continue;
        }
        // Whoever this is isn't trusted yet: one stream, and little room for what isn't read.
        connection.set_max_concurrent_bi_streams(VarInt::from_u32(1));
        connection.set_receive_window(VarInt::from_u32(64 * 1024));
        let first = async {
            let mut stream = Stream::accept(&connection).await?;
            let first = stream.next().await?;
            Ok::<_, JoinError>((stream, first))
        };
        let Ok(Ok((mut stream, first))) = timeout(CONNECT, first).await else { continue };
        let ours = matches!(&first, Join::Start { account, .. } if *account == signed.at.account);
        if !ours {
            stream.refuse(JoinRefused::NotWaiting).await;
            continue;
        }
        let mine = me(shared, signed);
        let mut comparison = answer(stream, first, endpoint.id(), &mine, "")
            .await
            .map_err(|error| failed(error, "The other phone"))?;
        compare_phones(shared, endpoint, &mut comparison, picked, steps).await?;
        // The other side closes: it has everything then.
        let _ = timeout(Duration::from_secs(3), connection.closed()).await;
        return Ok(comparison.their_name);
    }
}

/// Two phones show three numbers each. After both said yes, each signs for the other what it can
/// get into, and from then on each counts the other as its own.
async fn compare_phones(
    shared: &Arc<Shared>,
    endpoint: &Endpoint,
    comparison: &mut Comparison,
    picked: oneshot::Receiver<String>,
    steps: &Steps,
) -> Result<(), String> {
    let name = comparison.their_name.clone();
    let key = comparison.their_key.to_string();
    steps.say(JoinStep::Pick { numbers: three(&comparison.digits) });
    let right = right(picked, comparison.digits.clone(), steps);
    let mine = async {
        let right = right.await;
        if right {
            steps.say(JoinStep::Confirming);
        }
        right
    };
    comparison.agree(mine).await.map_err(|error| failed(error, &name))?;
    let give = Join::Give { grants: sync::grants_for(shared, &key, &name) };
    let broke = |error| failed(error, &name);
    comparison.stream.send(&give).await.map_err(broke)?;
    let Join::Give { grants } = comparison.stream.next().await.map_err(broke)? else {
        return Err(broke(JoinError::Broken));
    };
    comparison.stream.finish().await;
    super::met(shared, &key, &name);
    // The computers come by themselves: some may be off, and the comparison is over.
    let (taken, there) = (shared.clone(), endpoint.clone());
    shared.handle.spawn(async move { sync::take(&taken, &there, &grants).await });
    refresh_soon(shared);
    Ok(())
}

fn refresh_soon(shared: &Arc<Shared>) {
    let shared = shared.clone();
    shared.handle.clone().spawn(async move {
        let _ = sync::refresh(&shared).await;
    });
}
