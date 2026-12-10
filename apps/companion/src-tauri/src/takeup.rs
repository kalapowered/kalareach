//! The one decision that takes a paired phone's connection up.
//!
//! A phone that pairs with a computer is to talk to it without a second step, and to go on talking
//! to it after the application ends and starts again. Which computer a phone talks to is decided in
//! one place, from the device's own records, and never from what a single event told: the list of
//! paired computers, the file that keeps the choice (`device::usefile`) and the attempt that may
//! still be waiting. Each read can fail, and a failed read is never taken for an answer.
//!
//! A pairing is OWED when it is listed, the file has not seen it and no attempt stands for it: the
//! pairing's end, the application's start and a return each ask whether one is. Only the last owed
//! pairing is taken; the older ones are seen by the same write, so a pairing that the person left
//! is never taken later.
//!
//! One task for the device waits on a [`Slot`]. Every wake that arrives while it decides gives one
//! more decision, and a decision that fails (a read or a write error, or a list that changed three
//! times while it was read) is tried again at the pace of the keeper's own ladder, which a return
//! cuts once. The decision runs as the first step of one hold of the choice gate, so a take-up, a
//! choice by hand and a forget are made one after the other, and the file has one writer at a time.
//!
//! A computer that reaches a host of its own is not a phone: it takes a pairing only while none is
//! in use and nothing is reached, and otherwise marks what is owed as seen, so a computer whose own
//! host goes down later never takes a pairing that it refused. A phone's start and a return run the
//! decision; the pairing's end and the end of a keeper wake it, on a phone and on a computer alike.
//!
//! Two desktop instances on one data folder are not covered: the gate and the records' lock that
//! order the writes are the ones of one process.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use kr_client::pairing::checkpoint::PairingId;
use kr_client::pairing::paired::{PairedHost, PendingAttempt};
use kr_client::reconnect::ReconnectLoop;
use tauri::{AppHandle, Manager as _, Runtime};
use tokio::sync::{Notify, watch};
use tokio::time::Instant;

use crate::device::Device;
use crate::device::usefile::{Mark, UseRead, UseState};
use crate::error::{CommandError, Result};
use crate::state::{AppState, Started};

/// What the choice that a take-up makes tells the person.
const WORDS: &str = "this application is reaching the computer you paired with";

/// How many times one decision reads the records again when they changed under it.
const ATTEMPTS: usize = 3;

/// How long a keeper stands before the ladder that paces its restarts starts over.
const KEEPER_STANDS: Duration = Duration::from_secs(30);

/// How long a failure that goes on is left unsaid in the log.
const SAID_AGAIN: Duration = Duration::from_secs(60 * 60);

/// What asks for a decision, and how many have been made.
#[derive(Debug)]
pub struct Slot {
    /// A wake from the pairing, the start or the end of a keeper.
    wake: Notify,
    /// A return: it cuts the wait between two tries once.
    returned: Notify,
    /// The number of the last decision that began.
    begun: AtomicU64,
    /// The number of the last decision that ended.
    ended: watch::Sender<u64>,
    /// Whether the task that decides runs.
    open: AtomicBool,
}

impl Slot {
    /// A slot with no task and no wake.
    #[must_use]
    pub fn new() -> Self {
        Self {
            wake: Notify::new(),
            returned: Notify::new(),
            begun: AtomicU64::new(0),
            ended: watch::channel(0).0,
            open: AtomicBool::new(false),
        }
    }

    /// Asks for a decision. It reads nothing and takes no lock, and wakes that arrive together are
    /// one: a wake while a decision runs gives one more.
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    /// Asks for a decision as a return does, and answers when a decision that began after this
    /// call has ended, not when the retries end. A slot that no task serves answers at once.
    pub async fn take_up_now(&self) {
        if !self.open.load(Ordering::Acquire) {
            return;
        }
        let wanted = self.begun.load(Ordering::Acquire) + 1;
        let mut ended = self.ended.subscribe();
        self.returned.notify_one();
        self.wake.notify_one();
        let _ = ended.wait_for(|number| *number >= wanted).await;
    }

    /// Waits `delay`, or less when a return comes.
    async fn pace(&self, delay: Duration) {
        tokio::select! {
            () = tokio::time::sleep(delay) => {}
            () = self.returned.notified() => {}
        }
    }
}

impl Default for Slot {
    fn default() -> Self {
        Self::new()
    }
}

/// Wakes the slot when it is dropped, so a keeper that ends, is aborted or panics is looked for.
#[derive(Debug)]
pub struct WakeOnDrop(Arc<Slot>);

impl WakeOnDrop {
    /// A guard for the slot of `state`.
    #[must_use]
    pub fn of(state: &AppState) -> Self {
        Self(Arc::clone(state.takeup()))
    }
}

impl Drop for WakeOnDrop {
    fn drop(&mut self) {
        self.0.wake();
    }
}

/// Starts the one task that decides, for the device that is now stored.
pub(crate) fn start<R: Runtime>(app: &AppHandle<R>) {
    let slot = Arc::clone(app.state::<AppState>().takeup());
    slot.open.store(true, Ordering::Release);
    let app = app.clone();
    tauri::async_runtime::spawn(async move { run(&slot, app).await });
}

/// What one decision came to.
enum Answer {
    /// Nothing was left to do.
    Done,
    /// A keeper was started.
    Started,
    /// A read or a write failed, or the list kept changing; the words say why.
    Failed(String),
}

/// What the log says about a failure that goes on: the first once, a count at most once an hour,
/// and the recovery once.
#[derive(Default)]
struct Failing {
    count: u64,
    said_at: Option<Instant>,
}

impl Failing {
    fn failed(&mut self, words: &str) {
        self.count += 1;
        if self.said_at.is_none_or(|at| at.elapsed() >= SAID_AGAIN) {
            tracing::error!(
                %words,
                failures = self.count,
                "the decision of which computer to use failed"
            );
            self.said_at = Some(Instant::now());
        }
    }

    fn recovered(&mut self) {
        if self.count > 0 {
            tracing::info!(
                failures = self.count,
                "the decision of which computer to use works again"
            );
            *self = Self::default();
        }
    }
}

/// The task that decides, one decision after another.
async fn run<R: Runtime>(slot: &Slot, app: AppHandle<R>) {
    let mut ladder = ReconnectLoop::spreading_first_wait();
    let mut keeper_started: Option<Instant> = None;
    let mut failing = Failing::default();
    loop {
        slot.wake.notified().await;
        loop {
            let number = slot.begun.fetch_add(1, Ordering::AcqRel) + 1;
            let answer = decide(&app).await;
            slot.ended.send_replace(number);
            match answer {
                Answer::Done => {
                    failing.recovered();
                    ladder = ReconnectLoop::spreading_first_wait();
                    break;
                }
                Answer::Started => {
                    failing.recovered();
                    // A keeper that stood long enough starts the ladder over; one that ended
                    // soon after its start is restarted at the ladder's pace.
                    let soon = keeper_started.is_some_and(|at| at.elapsed() < KEEPER_STANDS);
                    keeper_started = Some(Instant::now());
                    if soon {
                        slot.pace(ladder.disconnected()).await;
                    } else {
                        ladder = ReconnectLoop::spreading_first_wait();
                    }
                    break;
                }
                Answer::Failed(words) => {
                    failing.failed(&words);
                    slot.pace(ladder.disconnected()).await;
                }
            }
        }
    }
}

/// One decision, on a thread that may wait for the choice gate.
async fn decide<R: Runtime>(app: &AppHandle<R>) -> Answer {
    let handle = app.clone();
    match tauri::async_runtime::spawn_blocking(move || decide_blocking(&handle)).await {
        Ok(answer) => answer,
        Err(error) => {
            tracing::error!(%error, "the decision of which computer to use stopped part of the way");
            Answer::Failed(
                "the decision of which computer to use stopped part of the way".to_owned(),
            )
        }
    }
}

/// What a read of the records and the decision from it left to say.
enum Step {
    /// The decision is made and what it needed is written.
    Settled,
    /// The records changed while they were read: read them again.
    Changed,
    /// A read or a write failed.
    Failed(String),
}

fn decide_blocking<R: Runtime>(app: &AppHandle<R>) -> Answer {
    let state = app.state::<AppState>();
    let Ok(device) = state.device() else {
        return Answer::Done;
    };
    for _ in 0..ATTEMPTS {
        let mut step = Step::Settled;
        let chosen = state.choose_host_with(|| read_and_decide(app, &device, &mut step));
        match step {
            Step::Settled if chosen.is_ok() => return Answer::Started,
            Step::Settled => return Answer::Done,
            Step::Failed(words) => return Answer::Failed(words),
            Step::Changed => {}
        }
    }
    Answer::Failed("the list of computers changed while it was read".to_owned())
}

/// The refusal that a decision gives when it starts no keeper: `choose_host_with` treats it as
/// nothing changed.
fn nothing_to_start() -> CommandError {
    CommandError::refused("no computer is to be taken up")
}

/// Records why a decision failed and gives the refusal that starts no keeper.
fn failed(step: &mut Step, words: String) -> CommandError {
    *step = Step::Failed(words);
    nothing_to_start()
}

/// The state of a file that is absent: no host in use, and every listed pairing seen.
fn absent(marks: &BTreeSet<Mark>) -> UseState {
    UseState {
        in_use: None,
        seen: marks.clone(),
    }
}

/// Whether the attempt that waits, live or stopped, is for the pairing `id`: it names the host and
/// its endpoint.
fn stands_for(attempt: Option<&PendingAttempt>, id: &PairingId) -> bool {
    attempt.is_some_and(|attempt| {
        attempt.host_device_id == id.host_device_id
            && attempt.host_endpoint_id == id.host_endpoint_id
    })
}

/// The choice of a host that a take-up makes ready: its keeper starts when the choice has its number.
fn started<R: Runtime>(app: &AppHandle<R>, host: PairedHost) -> (Started, String) {
    let handle = app.clone();
    (
        Started {
            target: crate::hosts::target_of(&host),
            spawn: Box::new(move |choice| {
                tauri::async_runtime::spawn(crate::hosts::keep(handle, host, choice, None))
            }),
        },
        WORDS.to_owned(),
    )
}

/// Writes `next` as the file, and turns what that came to into a step: written, or why not.
fn write(
    device: &Device,
    listed: &[PairedHost],
    next: &UseState,
    in_use: Option<PairingId>,
    step: &mut Step,
) -> bool {
    match device.write_use_if(listed, next, in_use) {
        Ok(true) => true,
        Ok(false) => {
            *step = Step::Changed;
            false
        }
        Err(error) => {
            *step = Step::Failed(error.message);
            false
        }
    }
}

/// Reads the records and decides, inside the choice gate. It answers a keeper to start, or the
/// refusal that says nothing changed; `step` says whether it settled, the records changed or a read
/// or a write failed.
fn read_and_decide<R: Runtime>(
    app: &AppHandle<R>,
    device: &Arc<Device>,
    step: &mut Step,
) -> Result<(Started, String)> {
    if let Err(error) = device.migrate() {
        return Err(failed(step, error.message));
    }
    let listed = match device.pairing().hosts.list() {
        Ok(listed) => listed,
        Err(failure) => return Err(failed(step, failure.to_string())),
    };
    let ids: Vec<PairingId> = listed.iter().map(PairingId::of).collect();
    let marks: BTreeSet<Mark> = ids.iter().map(Mark::of).collect();
    let file = match device.use_read() {
        UseRead::State(file) => file,
        UseRead::Absent => absent(&marks),
        UseRead::Unreadable(words) | UseRead::Invalid(words) => return Err(failed(step, words)),
        UseRead::Old(_) => {
            return Err(failed(
                step,
                "the file that keeps the choice of computer is of an older shape".to_owned(),
            ));
        }
    };
    let attempt = match device.pairing().hosts.waiting_attempt() {
        Ok(attempt) => attempt,
        Err(failure) => return Err(failed(step, failure.to_string())),
    };

    // A pairing that no record names is cut from what was seen before anything is decided, whatever
    // else this decision does: a host that gives the same identities again is a new pairing.
    let seen: BTreeSet<Mark> = file.seen.intersection(&marks).copied().collect();
    let cut = seen.len() != file.seen.len();
    let in_use = file
        .in_use
        .and_then(|mark| ids.iter().position(|id| Mark::of(id) == mark));
    let owed: Vec<usize> = (0..ids.len())
        .filter(|&at| {
            !seen.contains(&Mark::of(&ids[at])) && !stands_for(attempt.as_ref(), &ids[at])
        })
        .collect();
    let mut seen_with_owed = seen.clone();
    seen_with_owed.extend(owed.iter().map(|&at| Mark::of(&ids[at])));

    let state = app.state::<AppState>();
    let contact = Arc::clone(state.contact_owner());
    let reaches_own_host = contact.keeps_own_host();

    if let Some(at) = in_use {
        let id = ids[at];
        device.remember_in_use(Some(id));
        let needs_keeper = !reaches_own_host && !contact.keeps_pairing(&id);
        if cut || !owed.is_empty() {
            let next = UseState {
                in_use: file.in_use,
                seen: seen_with_owed,
            };
            if !write(device, &listed, &next, Some(id), step) && matches!(step, Step::Changed) {
                return Err(nothing_to_start());
            }
        }
        // A failed write is a failure of the decision, and the keeper stays.
        return if needs_keeper {
            Ok(started(app, listed[at].clone()))
        } else {
            Err(nothing_to_start())
        };
    }

    device.remember_in_use(None);
    if reaches_own_host || state.connection_state().connected {
        if cut || !owed.is_empty() {
            let next = UseState {
                in_use: None,
                seen: seen_with_owed,
            };
            write(device, &listed, &next, None, step);
        }
        return Err(nothing_to_start());
    }
    if let Some(&at) = owed.last() {
        // Every listed pairing is seen by the same write: an older pairing is never taken.
        let next = UseState {
            in_use: Some(Mark::of(&ids[at])),
            seen: seen.union(&marks).copied().collect(),
        };
        return if write(device, &listed, &next, Some(ids[at]), step) {
            Ok(started(app, listed[at].clone()))
        } else {
            Err(nothing_to_start())
        };
    }
    if cut {
        let next = UseState { in_use: None, seen };
        write(device, &listed, &next, None, step);
    }
    Err(nothing_to_start())
}
