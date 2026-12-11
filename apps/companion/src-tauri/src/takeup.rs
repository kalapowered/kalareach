//! The one decision that takes a paired phone's connection up.
//!
//! A phone that pairs with a computer is to talk to it without a second step, and to go on talking
//! to it after the application ends and starts again. Which computer a phone talks to is decided in
//! one place, from the device's own records, and never from what a single event told: the list of
//! paired computers, the file that keeps the choice (`device::usefile`) and the attempt that may
//! still be waiting. Each read can fail, and a failed read is never taken for an answer.
//!
//! A pairing is OWED when it is listed, the file has not seen it and no attempt stands for it: the
//! pairing's end and the application's start each ask whether one is. Only the last owed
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
//! host goes down later never takes a pairing that it refused. A phone's start runs the decision;
//! the pairing's end and the end of a keeper wake it, on a phone and on a computer alike.
//! A decision runs at a pairing's end and at the application's start. [`Slot::take_up_now`] asks
//! for one at a return, and nothing calls it for a return yet.
//!
//! Two desktop instances on one data folder are not covered: the gate and the records' lock that
//! order the writes are the ones of one process.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use kr_client::pairing::checkpoint::PairingId;
use kr_client::pairing::owner::shown_host;
use kr_client::pairing::paired::{PairedHost, PendingAttempt};
use kr_client::reconnect::ReconnectLoop;
use tauri::{AppHandle, Manager as _, Runtime};
use tokio::sync::{Notify, watch};
use tokio::time::Instant;

use crate::device::usefile::{Mark, UseRead, UseState};
use crate::device::{Device, NotMigrated, UseWrite};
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

/// The longest a host's name is in a sentence, as in the other texts that name a host.
const NAME_CHARS: usize = 40;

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
    /// The task that decides, kept so that a suite can end it.
    #[cfg(feature = "testing")]
    task: std::sync::Mutex<Option<tauri::async_runtime::JoinHandle<()>>>,
    /// The blocking task of the last decision, kept so that a suite can join it: ending the task
    /// that waits for it does not end it.
    #[cfg(feature = "testing")]
    blocking: std::sync::Mutex<Option<tauri::async_runtime::JoinHandle<()>>>,
    /// What a suite runs where the end of a keeper wakes the decision.
    #[cfg(feature = "testing")]
    at_wake: WakeHook,
}

/// The work a suite sets to run in [`WakeOnDrop`]'s drop, before the wake.
#[cfg(feature = "testing")]
#[derive(Default)]
struct WakeHook(std::sync::Mutex<Option<Arc<dyn Fn() + Send + Sync>>>);

#[cfg(feature = "testing")]
impl std::fmt::Debug for WakeHook {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("WakeHook")
    }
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
            #[cfg(feature = "testing")]
            task: std::sync::Mutex::new(None),
            #[cfg(feature = "testing")]
            blocking: std::sync::Mutex::new(None),
            #[cfg(feature = "testing")]
            at_wake: WakeHook::default(),
        }
    }

    /// Sets `hook` to run where the end of a keeper wakes the decision, just before the wake, in
    /// the task that ends. A suite reads there what the decision that the wake gives will find.
    #[cfg(feature = "testing")]
    pub fn run_at_wake(&self, hook: impl Fn() + Send + Sync + 'static) {
        *self
            .at_wake
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(hook));
    }

    /// Gives the blocking task of the last decision back, so that a suite can wait until it is
    /// gone: ending the task that decides ends only the task that waits for the blocking one.
    #[cfg(feature = "testing")]
    pub fn blocking_task(&self) -> Option<tauri::async_runtime::JoinHandle<()>> {
        self.blocking
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    /// Ends the task that decides, as the end of the application does, and gives its handle back, so
    /// that a suite can wait until the task is gone. No decision begins after this, and a return
    /// is answered at once.
    #[cfg(feature = "testing")]
    pub fn end_task(&self) -> Option<tauri::async_runtime::JoinHandle<()>> {
        let task = self
            .task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()?;
        task.abort();
        self.open.store(false, Ordering::Release);
        Some(task)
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
        #[cfg(feature = "testing")]
        {
            let hook = self
                .0
                .at_wake
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if let Some(hook) = hook {
                hook();
            }
        }
        self.0.wake();
    }
}

/// Starts the one task that decides, for the device that is now stored.
pub(crate) fn start<R: Runtime>(app: &AppHandle<R>) {
    let slot = Arc::clone(app.state::<AppState>().takeup());
    slot.open.store(true, Ordering::Release);
    let app = app.clone();
    #[cfg(feature = "testing")]
    let kept = Arc::clone(&slot);
    let task = tauri::async_runtime::spawn(async move { run(&slot, app).await });
    #[cfg(feature = "testing")]
    {
        *kept
            .task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(task);
    }
    #[cfg(not(feature = "testing"))]
    drop(task);
}

/// What one decision came to.
enum Answer {
    /// Nothing was left to do.
    Done,
    /// A keeper was started.
    Started,
    /// A read or a write failed, or the list kept changing.
    Failed(Failure),
}

/// Why a decision could not be made: the store's own words, which go to the log, and what the
/// person is told, which names no path and no number of the system.
struct Failure {
    words: String,
    told: Option<Told>,
}

/// What the person is told while the decision cannot be made, one sentence for each cause. The
/// sentence says the true state and the next step in plain words: a status line is read tens of
/// times a day, so it blames nothing and moves nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Told {
    /// The file that keeps the choice could not be brought to its shape, or a choice could not be
    /// written where no pairing is to be named.
    NotSaved,
    /// The list of paired computers could not be read.
    ListUnread,
    /// The file that keeps which computer is used could not be read.
    ChoiceUnread,
    /// The file that keeps which computer is used holds what no build wrote: a choice by hand
    /// mends it, so the sentence names no retry.
    ChoiceDamaged,
    /// The attempt that may still wait could not be read.
    LastPairingUnread,
    /// A pairing is to be chosen, and the file that keeps the choice could not be written.
    ChoiceNotKept { name: String },
    /// The choice stands as the file holds it, and the file could not be written with the pairings
    /// that were seen.
    SeenNotKept { name: String },
}

impl Told {
    /// The sentence, for a phone or for a computer that says `subject`. The clause that says a
    /// retry follows is in each sentence that a retry follows, and in none that waits for the
    /// person.
    fn sentence(&self, subject: &str) -> String {
        match self {
            Self::NotSaved => {
                format!("{subject} could not save its settings and will try again by itself.")
            }
            Self::ListUnread => format!(
                "{subject} could not read its list of computers and will try again by itself."
            ),
            Self::ChoiceUnread => format!(
                "{subject} could not read which computer it uses and will try again by itself."
            ),
            Self::ChoiceDamaged => format!(
                "{subject}'s saved choice of computer is damaged: pick the computer in your list to use it."
            ),
            Self::LastPairingUnread => {
                format!("{subject} could not read its last pairing and will try again by itself.")
            }
            Self::ChoiceNotKept { name } => format!(
                "{subject} is paired with {name} but could not save its choice of computer, and will try again by itself."
            ),
            Self::SeenNotKept { name } => format!(
                "{subject} keeps using {name} but could not save which pairings it has seen, and will try again by itself."
            ),
        }
    }
}

/// What a phone calls itself in these sentences, and what a computer does.
const fn subject() -> &'static str {
    if cfg!(mobile) {
        "This phone"
    } else {
        "This device"
    }
}

/// A paired host's name as a sentence shows it: cleaned and bounded as every other text that names
/// a host cleans and bounds it, and the unnamed host's where nothing is left to show.
fn name_of(name: Option<&str>) -> String {
    shown_host(name.unwrap_or(""), NAME_CHARS)
}

/// Puts what a decision came to in the words of the connection's state: why it could not be made,
/// or nothing when it could. A failure that has no sentence leaves the words as they are.
fn tell<R: Runtime>(app: &AppHandle<R>, answer: &Answer) {
    let words = match answer {
        Answer::Failed(Failure {
            told: Some(told), ..
        }) => Some(told.sentence(subject())),
        Answer::Failed(_) => return,
        Answer::Done | Answer::Started => None,
    };
    app.state::<AppState>()
        .contact_owner()
        .say_takeup(words.as_deref());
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
            let answer = decide(slot, &app).await;
            // The words are in the connection's state before an asker hears that the decision
            // ended.
            tell(&app, &answer);
            slot.ended.send_replace(number);
            match answer {
                Answer::Done => {
                    failing.recovered();
                    ladder.reset();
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
                        ladder.reset();
                    }
                    break;
                }
                Answer::Failed(failure) => {
                    failing.failed(&failure.words);
                    slot.pace(ladder.disconnected()).await;
                }
            }
        }
    }
}

/// One decision, on a thread that may wait for the choice gate.
async fn decide<R: Runtime>(slot: &Slot, app: &AppHandle<R>) -> Answer {
    let handle = app.clone();
    let (told, heard) = tokio::sync::oneshot::channel();
    let task = tauri::async_runtime::spawn_blocking(move || {
        let _ = told.send(decide_blocking(&handle));
    });
    // The answer comes through the channel, so the task itself is not waited for here, and a suite
    // that ends this task can still join the blocking one.
    #[cfg(feature = "testing")]
    {
        *slot
            .blocking
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(task);
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = slot;
        drop(task);
    }
    match heard.await {
        Ok(answer) => answer,
        Err(error) => {
            tracing::error!(%error, "the decision of which computer to use stopped part of the way");
            Answer::Failed(Failure {
                words: "the decision of which computer to use stopped part of the way".to_owned(),
                told: None,
            })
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
    Failed(Failure),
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
            Step::Failed(failure) => return Answer::Failed(failure),
            Step::Changed => {}
        }
    }
    // A list that changes for a moment is no state to tell: the decision is made again at the
    // ladder's pace, and the log counts it.
    Answer::Failed(Failure {
        words: "the list of computers changed while it was read".to_owned(),
        told: None,
    })
}

/// The refusal that a decision gives when it starts no keeper: `choose_host_with` treats it as
/// nothing changed.
fn nothing_to_start() -> CommandError {
    CommandError::refused("no computer is to be taken up")
}

/// Records why a decision failed, and what the person is told of it, and gives the refusal that
/// starts no keeper.
fn failed(step: &mut Step, words: String, told: Told) -> CommandError {
    *step = Step::Failed(Failure {
        words,
        told: Some(told),
    });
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

/// The newest listed pairing of the host that `was` names, with its endpoint: where the list holds
/// the pairings oldest first, the last of them.
fn newest_of_host(ids: &[PairingId], was: &PairingId) -> Option<usize> {
    ids.iter().rposition(|id| {
        id.host_device_id == was.host_device_id && id.host_endpoint_id == was.host_endpoint_id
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

/// Writes `next` as the file, and turns what that came to into a step: written, or why not, and
/// what the person is told when it was not.
fn write(
    device: &Device,
    listed: &[PairedHost],
    next: &UseState,
    in_use: Option<PairingId>,
    for_what: UseWrite,
    step: &mut Step,
    told: Told,
) -> bool {
    match device.write_use_if(listed, next, in_use, for_what) {
        Ok(true) => true,
        Ok(false) => {
            *step = Step::Changed;
            false
        }
        Err(error) => {
            *step = Step::Failed(Failure {
                words: error.message,
                told: Some(told),
            });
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
        let told = match error {
            NotMigrated::ListUnread(_) => Told::ListUnread,
            NotMigrated::NotWritten(_) => Told::NotSaved,
        };
        return Err(failed(step, error.words().to_owned(), told));
    }
    let listed = match device.pairing().hosts.list() {
        Ok(listed) => listed,
        Err(failure) => return Err(failed(step, failure.to_string(), Told::ListUnread)),
    };
    let ids: Vec<PairingId> = listed.iter().map(PairingId::of).collect();
    let marks: BTreeSet<Mark> = ids.iter().map(Mark::of).collect();
    let file = match device.use_read() {
        UseRead::State(file) => file,
        UseRead::Absent => absent(&marks),
        UseRead::Unreadable(words) => return Err(failed(step, words, Told::ChoiceUnread)),
        UseRead::Invalid(words) => return Err(failed(step, words, Told::ChoiceDamaged)),
        UseRead::Old(_) => {
            return Err(failed(
                step,
                "the file that keeps the choice of computer is of an older shape".to_owned(),
                Told::ChoiceDamaged,
            ));
        }
    };
    let attempt = match device.pairing().hosts.waiting_attempt() {
        Ok(attempt) => attempt,
        Err(failure) => {
            return Err(failed(step, failure.to_string(), Told::LastPairingUnread));
        }
    };

    // What was seen is kept whatever the records list now: a pairing that no record names stays in
    // the file by its digest, so a host that gives the same identities again is not taken by
    // itself. A new pairing has identities of its own.
    let seen: BTreeSet<Mark> = file.seen.clone();
    let mut in_use = file
        .in_use
        .and_then(|mark| ids.iter().position(|id| Mark::of(id) == mark));
    // Where the saved choice names no listed pairing, this application remembers a pairing in use,
    // and the list holds another pairing of that pairing's host, the host stays in use: its newest
    // pairing takes the choice's place, and the same write sees it. The pairing flows refuse a host
    // that the records list, so only records that were changed otherwise reach this. Where there is
    // no such move, a saved choice that names no listed pairing is written as none in use.
    let mut kept = file.in_use;
    let mut moved = false;
    if in_use.is_none()
        && file.in_use.is_some()
        && let Some(at) = device
            .remembered_in_use()
            .and_then(|was| newest_of_host(&ids, &was))
    {
        in_use = Some(at);
        kept = Some(Mark::of(&ids[at]));
        moved = true;
    }
    let dangling = in_use.is_none() && file.in_use.is_some();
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
        if moved || !owed.is_empty() {
            let next = UseState {
                in_use: kept,
                seen: seen_with_owed,
            };
            // The choice is kept as the file holds it, unless the pairing moved to the newest of
            // its host: then the choice is what is written.
            let name = name_of(listed[at].name.as_deref());
            let (for_what, told) = if moved {
                (UseWrite::Choice, Told::ChoiceNotKept { name })
            } else {
                (UseWrite::Seen, Told::SeenNotKept { name })
            };
            if !write(device, &listed, &next, Some(id), for_what, step, told)
                && matches!(step, Step::Changed)
            {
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
        if dangling || !owed.is_empty() {
            let next = UseState {
                in_use: None,
                seen: seen_with_owed,
            };
            write(
                device,
                &listed,
                &next,
                None,
                UseWrite::Seen,
                step,
                Told::NotSaved,
            );
        }
        return Err(nothing_to_start());
    }
    if let Some(&at) = owed.last() {
        // Every listed pairing is seen by the same write: an older pairing is never taken.
        let next = UseState {
            in_use: Some(Mark::of(&ids[at])),
            seen: seen.union(&marks).copied().collect(),
        };
        let told = Told::ChoiceNotKept {
            name: name_of(listed[at].name.as_deref()),
        };
        return if write(
            device,
            &listed,
            &next,
            Some(ids[at]),
            UseWrite::Choice,
            step,
            told,
        ) {
            Ok(started(app, listed[at].clone()))
        } else {
            Err(nothing_to_start())
        };
    }
    if dangling {
        let next = UseState { in_use: None, seen };
        write(
            device,
            &listed,
            &next,
            None,
            UseWrite::Seen,
            step,
            Told::NotSaved,
        );
    }
    Err(nothing_to_start())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use kr_client::pairing::owner::UNNAMED_HOST;

    use super::*;

    /// The log's lines, one for each event: its level and its fields.
    #[derive(Clone, Default)]
    struct Logged(Arc<Mutex<Vec<String>>>);

    struct FieldText(String);

    impl tracing::field::Visit for FieldText {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            use std::fmt::Write;
            let _ = write!(self.0, "{}={value:?} ", field.name());
        }
    }

    impl tracing::Subscriber for Logged {
        fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            let mut fields = FieldText(String::new());
            event.record(&mut fields);
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(format!("{} {}", event.metadata().level(), fields.0));
        }

        fn enter(&self, _span: &tracing::span::Id) {}

        fn exit(&self, _span: &tracing::span::Id) {}
    }

    fn said(logged: &Logged) -> Vec<String> {
        logged
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// A read that fails pass after pass is one error line, then a count at most once an hour by
    /// the clock that the case moves, and one line when it works again.
    #[tokio::test(start_paused = true)]
    async fn a_failure_that_goes_on_is_one_error_line_and_then_a_count_each_hour() {
        let logged = Logged::default();
        let dispatch = tracing::Dispatch::new(logged.clone());
        // With one registered dispatcher the log calls' interest is read from the default of the
        // thread that rebuilds it, which drops this thread's events: a second one ends that.
        let _second = tracing::Dispatch::new(Logged::default());
        let _guard = tracing::dispatcher::set_default(&dispatch);
        let mut failing = Failing::default();

        for _ in 0..5 {
            failing.failed("the list could not be read");
        }
        let lines = said(&logged);
        assert_eq!(
            lines.len(),
            1,
            "one line for a failure that goes on: {lines:?}"
        );
        assert!(
            lines[0].starts_with("ERROR ") && lines[0].contains("failures=1"),
            "{lines:?}"
        );

        tokio::time::advance(SAID_AGAIN - Duration::from_secs(1)).await;
        failing.failed("the list could not be read");
        assert_eq!(
            said(&logged).len(),
            1,
            "nothing is said again within the hour"
        );

        tokio::time::advance(Duration::from_secs(1)).await;
        failing.failed("the list could not be read");
        let lines = said(&logged);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[1].starts_with("ERROR ") && lines[1].contains("failures=7"),
            "the count is said once the hour is out: {lines:?}"
        );

        failing.recovered();
        let lines = said(&logged);
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(
            lines[2].starts_with("INFO ") && lines[2].contains("failures=7"),
            "one line at the recovery: {lines:?}"
        );
        failing.recovered();
        assert_eq!(said(&logged).len(), 3, "a recovery is said once");

        failing.failed("the list could not be read");
        let lines = said(&logged);
        assert_eq!(
            lines.len(),
            4,
            "a new run of failures is said again: {lines:?}"
        );
        assert!(lines[3].contains("failures=1"), "{lines:?}");
    }

    /// Each cause has one sentence that says the true state and the next step in plain words. A
    /// retry is named where a retry follows, and not where the person's choice mends the state.
    #[test]
    fn each_cause_has_one_plain_sentence() {
        let named = Told::ChoiceNotKept {
            name: "Studio".to_owned(),
        };
        let sentences = [
            (
                Told::NotSaved,
                "This phone could not save its settings and will try again by itself.",
            ),
            (
                Told::ListUnread,
                "This phone could not read its list of computers and will try again by itself.",
            ),
            (
                Told::ChoiceUnread,
                "This phone could not read which computer it uses and will try again by itself.",
            ),
            (
                Told::ChoiceDamaged,
                "This phone's saved choice of computer is damaged: pick the computer in your list to use it.",
            ),
            (
                Told::LastPairingUnread,
                "This phone could not read its last pairing and will try again by itself.",
            ),
            (
                named,
                "This phone is paired with Studio but could not save its choice of computer, and will try again by itself.",
            ),
            (
                Told::SeenNotKept {
                    name: "Studio".to_owned(),
                },
                "This phone keeps using Studio but could not save which pairings it has seen, and will try again by itself.",
            ),
        ];
        for (told, words) in sentences {
            assert_eq!(told.sentence("This phone"), words, "{told:?}");
            assert!(
                !words.contains(['/', '\\']) && !words.chars().any(|each| each.is_ascii_digit()),
                "no path and no number of the system: {words}"
            );
            assert_eq!(
                told.sentence("This device"),
                words.replacen("This phone", "This device", 1),
                "a computer says its own subject"
            );
        }
        assert!(
            !Told::ChoiceDamaged.sentence("This phone").contains("again"),
            "the person's choice mends a damaged file, so no retry is named"
        );
    }

    /// A host's name is text that the host or a person chose: a sentence shows it as the dialogs and
    /// the page show it.
    #[test]
    fn a_host_name_in_a_sentence_is_cleaned_and_bounded_as_other_texts_show_it() {
        let long = "n".repeat(60);
        let cases = [
            (Some("studio"), "studio".to_owned()),
            (
                Some("stu\u{202e}dio\n\u{ad}box\u{200b}"),
                "studio box".to_owned(),
            ),
            (Some("  my   studio  "), "my studio".to_owned()),
            (Some(long.as_str()), format!("{}\u{2026}", "n".repeat(39))),
            (Some("\u{202e}\u{200b}\n"), UNNAMED_HOST.to_owned()),
            (Some(""), UNNAMED_HOST.to_owned()),
            (None, UNNAMED_HOST.to_owned()),
        ];
        for (raw, shown) in cases {
            assert_eq!(name_of(raw), shown, "{raw:?}");
        }
    }

    /// Wakes that arrive together are one, and none is lost: a wake while no one waits is kept for
    /// the next wait.
    #[tokio::test(start_paused = true)]
    async fn wakes_coalesce_and_none_is_lost() {
        let slot = Slot::new();
        slot.wake();
        slot.wake();
        slot.wake.notified().await;
        assert!(
            tokio::time::timeout(Duration::from_secs(1), slot.wake.notified())
                .await
                .is_err(),
            "two wakes that came together gave one decision"
        );
        slot.wake();
        tokio::time::timeout(Duration::from_secs(1), slot.wake.notified())
            .await
            .expect("a wake that came while nobody waited is kept");
    }

    /// A return cuts the wait between two tries once, and the next wait is whole.
    #[tokio::test(start_paused = true)]
    async fn a_return_cuts_the_pace_once() {
        let slot = Slot::new();
        slot.returned.notify_one();
        let begun = Instant::now();
        slot.pace(Duration::from_secs(30)).await;
        assert!(
            begun.elapsed() < Duration::from_secs(1),
            "the return cut the wait"
        );
        let begun = Instant::now();
        slot.pace(Duration::from_secs(30)).await;
        assert_eq!(
            begun.elapsed(),
            Duration::from_secs(30),
            "the next wait is whole"
        );
    }

    /// A slot that no task serves answers a return at once, and one that a task serves answers it
    /// when a decision that began after the call has ended: not the one that was under way, and not
    /// the retries that follow.
    #[tokio::test(start_paused = true)]
    async fn a_return_is_answered_by_the_decision_that_begins_after_it() {
        let idle = Slot::new();
        tokio::time::timeout(Duration::from_secs(1), idle.take_up_now())
            .await
            .expect("a slot with no task answers at once");

        let slot = Arc::new(Slot::new());
        slot.open.store(true, Ordering::Release);
        // The first decision is under way when the return comes.
        slot.begun.store(1, Ordering::Release);
        let asked = Arc::clone(&slot);
        let mut ask = Box::pin(async move { asked.take_up_now().await });
        assert!(
            tokio::time::timeout(Duration::from_millis(10), &mut ask)
                .await
                .is_err(),
            "the return waits for a decision"
        );
        slot.ended.send_replace(1);
        assert!(
            tokio::time::timeout(Duration::from_millis(10), &mut ask)
                .await
                .is_err(),
            "the decision that was under way does not answer it"
        );
        slot.begun.store(2, Ordering::Release);
        slot.ended.send_replace(2);
        tokio::time::timeout(Duration::from_secs(1), &mut ask)
            .await
            .expect("the decision that began after the call answers it");
    }

    /// Whether the slot holds a wake that nobody has taken, read by one poll that waits for nothing.
    /// It takes the wake it finds.
    async fn holds_a_wake(slot: &Slot) -> bool {
        let notified = slot.wake.notified();
        tokio::pin!(notified);
        std::future::poll_fn(|cx| {
            std::task::Poll::Ready(std::future::Future::poll(notified.as_mut(), cx).is_ready())
        })
        .await
    }

    /// A keeper's task that ends or is aborted wakes the slot, so the decision looks again.
    /// A task's handle answers only after the task's own values are dropped, so each wake is held by
    /// the time the end is known.
    #[tokio::test(start_paused = true)]
    async fn a_keeper_that_ends_or_is_aborted_wakes_the_slot() {
        let slot = Arc::new(Slot::new());

        let ended = Arc::clone(&slot);
        tokio::spawn(async move {
            let _wakes = WakeOnDrop(ended);
        })
        .await
        .expect("the task ends");
        assert!(holds_a_wake(&slot).await, "an end wakes the slot");

        let aborted = Arc::clone(&slot);
        let keeper = tokio::spawn(async move {
            let _wakes = WakeOnDrop(aborted);
            std::future::pending::<()>().await;
        });
        tokio::task::yield_now().await;
        keeper.abort();
        assert!(keeper.await.is_err(), "the task was aborted");
        assert!(holds_a_wake(&slot).await, "an abort wakes the slot");
    }

    /// A keeper's task that panics wakes the slot too. It is a case of its own: the task's panic
    /// prints a panic line under the case's name in every run.
    #[tokio::test(start_paused = true)]
    async fn a_keeper_that_panics_wakes_the_slot() {
        let slot = Arc::new(Slot::new());

        let panicked = Arc::clone(&slot);
        let keeper = tokio::spawn(async move {
            let _wakes = WakeOnDrop(panicked);
            panic!("a keeper that panics");
        });
        assert!(keeper.await.is_err(), "the task panicked");
        assert!(holds_a_wake(&slot).await, "a panic wakes the slot");
    }
}
