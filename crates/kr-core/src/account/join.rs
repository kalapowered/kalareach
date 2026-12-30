// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Comparing digits: adding a computer of the account, letting a new phone in, and being let in.
//! Adding a computer, the person taps the number that the computer shows among three. Letting a new
//! phone in, they tap the number that it shows among six, on the phone that is in already. Nobody
//! taps a number on the new phone, so it takes nothing before its person says Done.

use super::{Signed, sync};
use crate::mailbox::{Mailbox, News};
use crate::pairing::{self, Connect};
use crate::push;
use crate::shared::Shared;
use crate::store::random;
use kr_net::iroh::endpoint::{Connection, VarInt};
use kr_net::iroh::{Endpoint, EndpointId};
use kr_net::{JoinError, Me, Paired, Stream, address, answer, dial, plain_name};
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

const HELD: &str = "A wrong number was tapped a moment ago. Try again in ten minutes.";
const WRONG: &str = "That wasn't the number, so nothing was let in. Try again in ten minutes.";
const NOT_ME: &str = "Nothing was let in. If you didn't just sign in on another phone, somebody can \
                      read your email: change its password.";

#[derive(Clone, Debug, PartialEq, uniffi::Enum)]
pub enum JoinStep {
    Connecting,
    /// Show `numbers`; the person taps the one that the other screen shows. Three for a computer,
    /// six to let a new phone in.
    Pick {
        numbers: Vec<String>,
    },
    /// On a new phone: the number that its person taps on the other phone.
    Show {
        number: String,
    },
    /// This side said yes. The other side has to as well.
    Confirming,
    /// Adding a computer: the right number was tapped. Show these two digits, for the person to
    /// type there.
    Digits {
        digits: String,
    },
    /// On a new phone the account then says what is left to do: see `AccountCard::let_in`.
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

/// The number that the person tapped, or nothing for "Not me".
type Tap = Option<String>;

/// One comparison. It goes on until it is done, stopped or dropped.
#[derive(uniffi::Object)]
pub struct Joining {
    tap: Mutex<Option<oneshot::Sender<Tap>>>,
    task: AbortHandle,
}

#[uniffi::export]
impl Joining {
    /// The number that the person tapped.
    pub fn pick(&self, number: String) {
        self.tapped(Some(number));
    }

    /// The person says that the phone that wants in isn't theirs.
    pub fn not_me(&self) {
        self.tapped(None);
    }

    pub fn stop(&self) {
        self.task.abort();
    }
}

impl Joining {
    fn tapped(&self, tap: Tap) {
        if let Some(to) = self.tap.lock().unwrap_or_else(|p| p.into_inner()).take() {
            let _ = to.send(tap);
        }
    }
}

impl Drop for Joining {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Steps {
    mailbox: Mailbox<JoinNews>,
    /// How it ended leaves no "Try again".
    over: AtomicBool,
}

impl Steps {
    fn say(&self, step: JoinStep) {
        self.mailbox.post(JoinNews(step));
    }

    fn over(&self) {
        self.over.store(true, Ordering::Relaxed);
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
    let steps = Steps { mailbox, over: AtomicBool::new(false) };
    let (tap, tapped) = oneshot::channel();
    let handle = shared.handle.clone();
    let task = handle.spawn(async move {
        steps.say(JoinStep::Connecting);
        let ended = timeout(LONGEST, run(&shared, with, tapped, &steps)).await;
        let again = !steps.over.load(Ordering::Relaxed);
        steps.say(match ended {
            Ok(Ok(name)) => JoinStep::Done { name },
            Ok(Err(text)) => JoinStep::Failed { text, again },
            Err(_) => JoinStep::Failed { text: "That took too long. Try again.".into(), again },
        });
        // The mailbox delivers from its own thread, so it stays until the step is taken.
        tokio::time::sleep(Duration::from_secs(1)).await;
    });
    Arc::new(Joining { tap: Mutex::new(Some(tap)), task: task.abort_handle() })
}

async fn run(
    shared: &Arc<Shared>,
    with: With,
    tapped: oneshot::Receiver<Tap>,
    steps: &Steps,
) -> Result<String, String> {
    let signed = shared.account.signed().ok_or("Sign in first.")?;
    // A change of network must not end a comparison half way.
    let _hold = shared.net.hold().await;
    let endpoint = shared.net.endpoint().await.map_err(|trouble| trouble.to_string())?;
    match with {
        With::Computer(id) => computer(shared, &signed, &endpoint, &id, tapped, steps).await,
        With::NewPhone(id) => new_phone(shared, &signed, &endpoint, &id, tapped, steps).await,
        With::Waiting => {
            let _open = Open::new(&shared.account.waiting, &endpoint);
            wait(shared, &signed, &endpoint, steps).await
        }
    }
}

/// Takes connections only while this phone waits. Counted, because a comparison that was stopped
/// can end after the next one has begun, and must not shut the door on it.
struct Open<'a> {
    waiting: &'a Mutex<u32>,
    endpoint: &'a Endpoint,
}

impl<'a> Open<'a> {
    fn new(waiting: &'a Mutex<u32>, endpoint: &'a Endpoint) -> Open<'a> {
        let mut count = super::lock(waiting);
        *count += 1;
        endpoint.set_alpns(vec![JOIN_ALPN.to_vec()]);
        drop(count);
        Open { waiting, endpoint }
    }
}

impl Drop for Open<'_> {
    fn drop(&mut self) {
        let mut count = super::lock(self.waiting);
        *count -= 1;
        if *count == 0 {
            self.endpoint.set_alpns(Vec::new());
        }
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

fn shown(digits: &str) -> String {
    format!("{} {}", &digits[..3], &digits[3..])
}

/// The digits among other numbers, `count` in all, in any order.
fn numbers(digits: &str, count: usize) -> Vec<String> {
    let mut numbers = vec![shown(digits)];
    while numbers.len() < count {
        let other = shown(&format!("{:06}", u32::from_be_bytes(random()) % 1_000_000));
        if !numbers.contains(&other) {
            numbers.push(other);
        }
    }
    let at = u32::from_be_bytes(random()) as usize % count;
    numbers.swap(0, at);
    numbers
}

/// Whether the number that the person tapped is the one of this comparison.
fn is(tapped: &str, digits: &str) -> bool {
    tapped.chars().filter(char::is_ascii_digit).collect::<String>() == digits
}

async fn right(tapped: oneshot::Receiver<Tap>, digits: String, steps: &Steps) -> bool {
    let right = tapped.await.ok().flatten().is_some_and(|number| is(&number, &digits));
    if !right {
        steps.over();
    }
    right
}

fn failed(error: JoinError, name: &str) -> String {
    match error {
        JoinError::No => "That isn't the number on the other screen, so nothing was added.".into(),
        JoinError::Declined => format!("{name} said no."),
        JoinError::Wrong => WRONG.into(),
        _ => "The connection broke. Try again.".into(),
    }
}

async fn computer(
    shared: &Arc<Shared>,
    signed: &Signed,
    endpoint: &Endpoint,
    id: &str,
    tapped: oneshot::Receiver<Tap>,
    steps: &Steps,
) -> Result<String, String> {
    let name = super::card::card(shared)
        .devices
        .into_iter()
        .find(|device| device.id == id)
        .map_or_else(|| "the computer".to_owned(), |device| device.name);
    let ask = format!("Type kr pair on {name}, then tap Try again.");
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
    steps.say(JoinStep::Pick { numbers: numbers(&comparison.digits, 3) });
    let right = right(tapped, comparison.digits.clone(), steps);
    let (asks, check) = (comparison.their_check, comparison.check.clone());
    // Written down before the computer hears yes, so that it is never in without this phone
    // knowing. What was there comes back if it says no. If this stops half way, also by Cancel,
    // the computer's first words settle it.
    let mut written = None;
    let mut full = false;
    let mut connect = Connect { shared, kept: None };
    let mine = async {
        if !right.await {
            return Err(JoinRefused::Declined);
        }
        let (before, saved) = pairing::keep(shared, &paired);
        written = Some(before);
        full = !saved;
        if full {
            return Err(JoinRefused::Declined);
        }
        connect.kept = Some((id.to_owned(), paired.name.clone()));
        // No name beside the digits: the other side writes its name, and could put digits in it.
        steps.say(match asks {
            true => JoinStep::Digits { digits: check },
            false => JoinStep::Confirming,
        });
        Ok(())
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
                super::tell(shared);
            }
            drop(connect);
            super::let_in_again(shared, id);
            // The computer is in the list now, so notifications are set up for it too.
            push::retry(shared);
            refresh_soon(shared);
            if !kept {
                let name = &paired.name;
                return Err(format!(
                    "{name} didn't confirm it. If it doesn't show up, tap Try again."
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
                super::tell(shared);
            }
            Err(match error {
                _ if full => {
                    "This phone couldn't save it. Free some space, then tap Try again.".into()
                }
                JoinError::Declined if asks => format!(
                    "The digits typed on {} didn't match. Type kr pair there, then tap Try again.",
                    paired.name
                ),
                error => failed(error, &paired.name),
            })
        }
    }
}

/// This phone is in, and lets a new one in with one tap. After both said yes, each signs for the
/// other what it can get into, and counts the other as its own: the new one only once its person
/// says so.
async fn new_phone(
    shared: &Arc<Shared>,
    signed: &Signed,
    endpoint: &Endpoint,
    id: &str,
    mut tapped: oneshot::Receiver<Tap>,
    steps: &Steps,
) -> Result<String, String> {
    if super::held_back(shared) {
        steps.over();
        return Err(HELD.into());
    }
    // The name as the person saw it before anything was dialled, so that the other side can't make
    // one up that has the number in it.
    let name = super::card::card(shared)
        .devices
        .into_iter()
        .find(|device| device.id == id)
        .map_or_else(|| "the new phone".to_owned(), |device| device.name);
    let dialled = async {
        let ask = format!(
            "On {name}, open KalaReach and tap Ask your other phone to add this one, under Account."
        );
        let Some(connection) = connect(endpoint, id).await else {
            return Err(format!("Can't reach {name}. {ask}"));
        };
        match dial(&connection, endpoint.id(), &me(shared, signed)).await {
            Ok(comparison) => Ok((connection, comparison)),
            Err(JoinError::NotWaiting) => Err(ask),
            Err(error) => Err(failed(error, &name)),
        }
    };
    let (connection, mut comparison) = tokio::select! {
        biased;
        // Before the numbers show there is only Not me to tap.
        _ = &mut tapped => {
            steps.over();
            return Err(NOT_ME.into());
        }
        dialled = dialled => dialled?,
    };
    let digits = comparison.digits.clone();
    let key = comparison.their_key.to_string();
    steps.say(JoinStep::Pick { numbers: numbers(&digits, 6) });
    let mut refused = None;
    let mine = async {
        let why = match tapped.await.ok().flatten() {
            Some(number) if is(&number, &digits) => {
                steps.say(JoinStep::Confirming);
                return Ok(());
            }
            Some(_) => {
                // Before the other side hears of it, so that no next try can be quicker.
                super::hold_back(shared);
                JoinRefused::Wrong
            }
            None => JoinRefused::Declined,
        };
        refused = Some(why);
        Err(why)
    };
    if let Err(error) = comparison.agree(mine).await {
        // Only this phone knows whether a number was wrong: the other one saying so is no sign.
        let error = match error {
            JoinError::Wrong => JoinError::Broken,
            error => error,
        };
        if refused.is_some() {
            steps.over();
        }
        return Err(match refused {
            Some(JoinRefused::Wrong) => WRONG.into(),
            Some(_) => NOT_ME.into(),
            None => failed(error, &name),
        });
    }
    let broke = |error| failed(error, &name);
    let give = Join::Give { grants: sync::grants_for(shared, &key, &name) };
    comparison.stream.send(&give).await.map_err(broke)?;
    // It answers once it has kept what it was sent. Without that answer this phone doesn't count
    // it as its own, but it may have everything already.
    let Ok(Join::Give { .. }) = comparison.stream.next().await else {
        return Err(format!("The connection broke. If {name} asks you to tap Done, it is let in."));
    };
    comparison.stream.finish().await;
    connection.close(0u32.into(), b"");
    super::met(shared, &key, &name);
    refresh_soon(shared);
    Ok(name)
}

/// Waits for one comparison: a `start` for this account, counted as it arrives.
async fn wait(
    shared: &Arc<Shared>,
    signed: &Signed,
    endpoint: &Endpoint,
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
        let mut ours =
            matches!(&first, Join::Start { account, .. } if *account == signed.at.account);
        if ours {
            let dialler = connection.remote_id().to_string();
            if !super::older_phone(shared, &dialler) {
                // The list may not have come yet.
                let _ = sync::refresh(shared).await;
                ours = super::older_phone(shared, &dialler);
            }
        }
        if !ours {
            stream.refuse(JoinRefused::NotWaiting).await;
            continue;
        }
        let broke = |error| failed(error, "Your other phone");
        let mine = me(shared, signed);
        let mut comparison =
            answer(stream, first, endpoint.id(), &mine, "").await.map_err(broke)?;
        let name = comparison.their_name.clone();
        let key = comparison.their_key.to_string();
        steps.say(JoinStep::Show { number: shown(&comparison.digits) });
        // The other phone says yes once its person tapped that number there.
        if let Err(error) = comparison.theirs().await {
            if matches!(error, JoinError::Declined | JoinError::Wrong) {
                steps.over();
            }
            // Its word, not something seen here.
            if matches!(error, JoinError::Wrong) {
                return Err(format!("Your other phone says: {WRONG}"));
            }
            return Err(broke(error));
        }
        comparison.agree(async { Ok(()) }).await.map_err(broke)?;
        let Join::Give { grants } = comparison.stream.next().await.map_err(broke)? else {
            return Err(broke(JoinError::Broken));
        };
        // Kept, and nothing of it used: the other side may be anybody who got into the account, so
        // this phone takes nothing and gives nothing before its person says Done.
        super::keep_let_in(shared, &key, &name, grants);
        comparison.stream.send(&Join::Give { grants: Vec::new() }).await.map_err(broke)?;
        comparison.stream.finish().await;
        // The other side closes: it has everything then.
        let _ = timeout(Duration::from_secs(3), connection.closed()).await;
        return Ok(name);
    }
}

fn refresh_soon(shared: &Arc<Shared>) {
    let shared = shared.clone();
    shared.handle.clone().spawn(async move {
        let _ = sync::refresh(&shared).await;
    });
}
