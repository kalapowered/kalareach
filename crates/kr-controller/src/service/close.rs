//! Closing a session, and recording how it ended, once.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use kr_ipc::client::BoundLink;
use kr_protocol::envelope::{MutationRequest, ParamsValue};
use kr_protocol::error::ErrorCode;
use kr_protocol::identity::WorkerProfile;
use kr_protocol::ids::{SessionEpoch, SessionId};
use kr_protocol::scalars::{CanonicalSet, Nullable, U64};
use kr_protocol::session::{
    CLOSURE_BUDGET_BYTES, ClosureReason, ClosureRecord, Durability, SessionCloseParams,
    SessionCloseResult, SessionState,
};
use kr_protocol::worker::ReservationId;
use kr_transport::window::AcceptedDeadline;
use kr_worker::ownership::EXTERNAL;

use crate::error::{ControllerError, Result};
use crate::given::{Given, Recorded};
use crate::supervision::JobRetirement;

use super::admission::remaining_deadline;
use super::authority_changes::reservation_is_open;
use super::net::lifetimes::GrantStanding;
use super::workers::UNACCOUNTED_WORKER;
use super::{Controller, encode, parse};

/// How long a closing worker is watched before the controller stops waiting for it to end.
pub const CLOSURE_WATCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// How often the one slow watcher of a closure looks, once the closure has outlasted
/// [`CLOSURE_WATCH_TIMEOUT`]. A worker that is held by a stalled store can take longer than that to
/// end, and nothing is lost by looking rarely: the closure is recorded at the first look after the
/// worker has ended.
const SLOW_CLOSURE_LOOK: std::time::Duration = std::time::Duration::from_secs(5);

/// The place of the one slow watcher of a session's closure, given back when that watcher ends,
/// however it ends.
struct SlowWatch {
    watches: Arc<std::sync::Mutex<BTreeSet<SessionId>>>,
    session_id: SessionId,
}

impl SlowWatch {
    /// The place, or nothing where the session already has a slow watcher.
    fn take(
        watches: &Arc<std::sync::Mutex<BTreeSet<SessionId>>>,
        session_id: SessionId,
    ) -> Option<Self> {
        watches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(session_id)
            .then(|| Self {
                watches: Arc::clone(watches),
                session_id,
            })
    }
}

impl Drop for SlowWatch {
    fn drop(&mut self) {
        self.watches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.session_id);
    }
}

/// All the time a daemon that starts gives the directories its live sessions started in to open,
/// together. It bounds that one pass, not the whole start.
const SESSION_PLACE_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);

/// How soon the end of a worker whose connection is gone is looked for again.
const WORKER_ENDING_LOOK: std::time::Duration = std::time::Duration::from_millis(25);

/// Whether `error` is what a caller meets when it reaches a worker as that worker ends: the
/// endpoint is gone or refuses, or the connection ended under the exchange, closed, cut short or
/// reset. A worker that has finished its closure stops accepting, and its process ends a moment
/// later.
fn a_worker_is_on_its_way_out(error: &ControllerError) -> bool {
    use kr_ipc::IpcError;
    use std::io::ErrorKind;

    match error {
        ControllerError::Ipc(IpcError::PeerClosed | IpcError::TruncatedFrame { .. }) => true,
        ControllerError::Ipc(IpcError::Socket { source, .. }) => {
            matches!(
                source.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused
            ) || kr_ipc::error::peer_has_gone(source)
        }
        _ => false,
    }
}

/// How long a close waits for the worker that owns the session.
///
/// Section 7's own timing for a closure: five seconds for the processes to stop and two more to
/// drain their output. A worker that has not answered a close by then has taken longer than the
/// whole closure is allowed to take, so this daemon stops waiting for it rather than holding the
/// one connection it has to that worker for whoever asks next. The bound covers acquiring that
/// connection as well as the exchange over it, because a caller queueing behind a worker that
/// stopped answering waits exactly as long as one talking to it.
pub const CLOSE_EXCHANGE: std::time::Duration = std::time::Duration::from_millis(
    kr_worker::session::GRACE_PERIOD.as_millis() as u64
        + kr_worker::session::DRAIN_PERIOD.as_millis() as u64,
);

/// A closure this daemon has been told of, and what it holds of it until its registry does.
///
/// The registry is this daemon's disk, and a write to it that does not return must not hold a
/// close that already has its answer. The record is kept here before the registry is written, and
/// a close of the session is answered from it.
#[derive(Debug)]
pub(super) struct KnownClosure {
    /// The record as the registry is written with it.
    record: ClosureRecord,
    /// Whose account the record is.
    whose: Whose,
    /// Whether a task of this daemon is writing the record to the registry now.
    writing: bool,
}

impl KnownClosure {
    /// The close result that a close of the session is answered with while the registry has not
    /// the record.
    fn said(&self) -> SessionCloseResult {
        let mut said = self.record.clone();
        if self.whose == Whose::Daemon {
            said.durability = Durability::Volatile;
        }
        answer_of_record(&said)
    }
}

/// Whose account of a closure this daemon keeps until its registry has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Whose {
    /// The worker's own account, as it gave it, with the durability word it gave it. A durable
    /// one is also in the worker's journal.
    Worker,
    /// This daemon's own account of a worker that ended and left none. Nothing but the registry
    /// holds it, so until the registry has committed it a close is told that the closure is not
    /// recorded durably.
    Daemon,
}

/// The close result that a closure record answers a close with.
fn answer_of_record(record: &ClosureRecord) -> SessionCloseResult {
    SessionCloseResult {
        session_id: record.session_id,
        state: SessionState::Closed,
        durability: record.durability,
        closure: Nullable::some(record.clone()),
        session: None,
    }
}

/// Where this host's own tests stop the write that records a closure in the registry, as a disk
/// that does not answer does. Compiled away in every shipped build.
#[cfg(feature = "testing")]
#[derive(Debug, Default)]
pub(super) struct RegistryWriteStall(crate::attention::Pause);

#[cfg(feature = "testing")]
impl Controller {
    /// Stops the next write that records a closure in the registry, with the registry's lock held
    /// as the write holds it. Returns the end that says the write has arrived and the end that lets
    /// it go.
    #[must_use]
    pub fn stall_the_next_closure_write(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        self.registry_write_stall.0.arm()
    }
}

/// A worker's answer to a close, read in the shape of the worker's level and put in this build's:
/// a close result, which is returned with the answer, or the receipt a retried close is answered
/// with.
///
/// # Errors
///
/// Returns an error when the answer is neither under the level, which is then not passed on.
pub(crate) fn read_close_answer(
    level: kr_protocol::retained::Level,
    value: &ParamsValue,
) -> Result<(ParamsValue, Option<SessionCloseResult>)> {
    if let Ok(reply) = level.decode_value::<SessionCloseResult>(value) {
        return Ok((encode(&reply)?, Some(reply)));
    }
    let receipt = level
        .decode_value::<kr_protocol::receipt::ReceiptResponse>(value)
        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
    Ok((encode(&receipt)?, None))
}

/// How far a closure's reason rests on a fact that a later look can find and an earlier look could
/// not. The host's restart is the most: the worker's own record of its processes names an earlier
/// boot, which a look reads only where it can read that record. The platform's word that the
/// worker's desktop has gone is next: it is given only where the platform answers
/// (`Controller::why_a_worker_is_gone`), so the rule holds where the earlier look did not get the
/// platform's answer. Every other reason is a default: the look's own, a worker that ended without
/// its closure, or the watch's, the close that a worker accepted. Two defaults have the same rank,
/// and the first look decides between them.
const fn reason_rests_on_a_fact(reason: ClosureReason) -> u8 {
    match reason {
        ClosureReason::HostShutdown => 2,
        ClosureReason::DesktopLost => 1,
        _ => 0,
    }
}

/// What this host knows of a worker's end when it records the closure of the worker's session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Death {
    /// The kernel confirmed the worker ended. A closure the worker wrote for itself in its journal
    /// is read, and stands.
    Confirmed,
    /// The kernel confirmed the worker ended, and its published endpoint could not be removed. The
    /// worker's journal is not read for a closure of its own, and the closure written says what
    /// was not done.
    ConfirmedBeforeAFence,
    /// The kernel did not confirm it, or the closure is written over a boot that ended it.
    Unconfirmed,
}

/// What one look of the closure watcher found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Watch {
    /// The worker's session is closed, or has left this daemon's directory: nothing is left to watch.
    Over,
    /// The worker has not ended, or the session is another recovery's, or the lock could not be
    /// taken: look again.
    Waiting,
}

/// How a route that goes to a session's worker ends when it is not that worker's answer.
///
/// The closure record can answer in the worker's place, or refuse for it: those are read from a
/// record, and leave this module only as the copies they are ([`Ended::given`]).
pub(super) enum Ended {
    /// An error the route met on its own.
    Plain(ControllerError),
    /// The closure record's answer to a close of a session that is no longer in the directory.
    Answer(Recorded<Result<ParamsValue>>),
    /// The closure test's refusal: the session is closed where its closure is recorded, or the
    /// error that was met.
    Refusal(Recorded<ControllerError>),
}

impl From<ControllerError> for Ended {
    fn from(error: ControllerError) -> Self {
        Self::Plain(error)
    }
}

impl Ended {
    /// What the route gives: the whole result is a copy, because the worker's own receipts cannot
    /// be told from a first answer.
    pub(super) fn given(self) -> Given<Result<ParamsValue>> {
        match self {
            Self::Plain(error) => Given::copied(Err(error)),
            Self::Answer(record) => record.copied(),
            Self::Refusal(record) => record.copied().map(Err),
        }
    }
}

impl Controller {
    /// Tells every worker holding a close for this action that the caller has its acceptance.
    ///
    /// The worker cannot know when the daemon finished passing the reply on, and it must not
    /// signal a process group whose command is still waiting to read its own answer.
    pub(super) async fn confirm_delivery(&self, action_id: kr_protocol::ids::ActionId) {
        let links: Vec<(SessionId, Arc<tokio::sync::Mutex<Option<BoundLink>>>)> = self
            .connections
            .lock()
            .await
            .iter()
            .map(|(session_id, link)| (*session_id, Arc::clone(link)))
            .collect();
        for (session_id, slot) in links {
            // A worker with no link has nothing to be told: one is not opened for this. A link that
            // is written to is the daemon's own like any other, so one that does not take the
            // notice whole, or whose future is dropped part way, is given up with the lease.
            let Some(mut link) = self.link_in(session_id, slot.lock_owned().await) else {
                continue;
            };
            if link.client().confirm_delivery(action_id).await.is_ok() {
                link.give_back();
            }
        }
    }

    /// Proxies a close to the worker that owns the session.
    ///
    /// The caller's envelope is forwarded, not replaced. The action identifier is the durable
    /// identity of the caller's action, and rewriting it here would give the worker a different
    /// action from the one the caller asked for: a retry would then find no receipt, and the
    /// caller's own identifier would name nothing.
    ///
    /// The whole answer is a copy: the worker keeps its own receipts and the daemon cannot tell its
    /// first answer from one it gave before, and the closure record is a copy of what an earlier
    /// close left. The door tells it under the check a copy is owed.
    pub(super) async fn session_close(
        self: &Arc<Self>,
        mutation: &MutationRequest,
        actor: &kr_protocol::actor::ActorEnvelope,
        accepted: Option<AcceptedDeadline>,
        carried: crate::authority::AdmittedMutation,
    ) -> Given<Result<ParamsValue>> {
        match self
            .close_exchange(mutation, actor, accepted, carried)
            .await
        {
            Ok(answer) => Given::copied(Ok(answer)),
            Err(ended) => ended.given(),
        }
    }

    /// Asks the admission a close arrived under, inside the exchange's budget: this daemon is
    /// holding the worker's link while it asks, and a registry another operation is holding must
    /// not let that link be held past what a closure is allowed to take.
    ///
    /// A deadline that ran out is let through, because the worker is the only thing that knows
    /// whether it already holds this action's receipt; the authority half refuses outright.
    async fn ask_the_admission_of_a_close(
        &self,
        budget: tokio::time::Instant,
        carried: &crate::authority::AdmittedMutation,
    ) -> Result<()> {
        let registry = tokio::time::timeout_at(budget, self.registry.lock())
            .await
            .map_err(|_| {
                ControllerError::supervision(
                    "this daemon could not read its own authority in time, so nothing was closed",
                )
            })?;
        match self.check_admission(&registry, carried) {
            Err(ControllerError::WindowExpired { .. }) | Ok(()) => Ok(()),
            Err(error) => Err(error),
        }
    }

    async fn close_exchange(
        self: &Arc<Self>,
        mutation: &MutationRequest,
        actor: &kr_protocol::actor::ActorEnvelope,
        accepted: Option<AcceptedDeadline>,
        carried: crate::authority::AdmittedMutation,
    ) -> std::result::Result<ParamsValue, Ended> {
        let params: SessionCloseParams = parse(&mutation.params)?;
        // One budget for the whole exchange, started before the first wait of it. Section 7
        // gives a closure five seconds to stop its processes and two more to drain them, and this
        // daemon holds one connection per worker: a worker that stops answering would otherwise
        // hold that connection for every later caller, and the wait for it would be unbounded on
        // both sides of the handover.
        let budget = tokio::time::Instant::now() + CLOSE_EXCHANGE;
        // A closure this daemon already knows is the answer, before anything is asked of the
        // directory, the worker or the registry: the registry is this daemon's disk, and a write
        // to it that has not returned is no reason to hold a close that has its answer.
        if self.knows_how_it_ended(params.session_id) {
            return Err(Ended::Answer(
                self.answer_from_the_closure(params.session_id, budget)
                    .await,
            ));
        }
        let Ok(directory) = tokio::time::timeout_at(budget, self.directory.lock()).await else {
            // Nothing was dispatched: whoever holds the directory has held it past what a closure
            // is allowed to take, and this close never reached the worker.
            return Err(ControllerError::supervision(
                "the connection to the worker that owns this session did not come free in time, \
                 so nothing was closed",
            )
            .into());
        };
        let worker = directory.get(params.session_id).cloned();
        drop(directory);
        let Some(worker) = worker else {
            // A duplicate close returns the existing state rather than closing anything again.
            return Err(Ended::Answer(
                self.answer_from_the_closure(params.session_id, budget)
                    .await,
            ));
        };
        #[cfg(test)]
        self.before_a_close_asks_for_its_link.wait().await;
        let result = {
            // The connection comes first. Waiting for it can take as long as whatever else is using
            // it, and a deadline computed before that wait would hand the worker time that had
            // already been spent queueing.
            let mut link = match tokio::time::timeout_at(budget, self.worker_client(&worker)).await
            {
                Ok(Ok(link)) => link,
                // The worker was in the directory when this close read it and is not now: its
                // closure was recorded in between, and the record is the answer, as it is to a
                // close that came after the closure.
                Ok(Err(ControllerError::UnknownSession { .. })) => {
                    return Err(Ended::Answer(
                        self.answer_from_the_closure(params.session_id, budget)
                            .await,
                    ));
                }
                Ok(Err(error)) => return Err(error.into()),
                // Nothing was dispatched: this close never reached the worker, and the link it
                // was queueing for belongs to whoever is holding it. The caller can ask again.
                Err(_) => {
                    return Err(ControllerError::supervision(
                        "the connection to the worker that owns this session did not come free in \
                         time, so nothing was closed",
                    )
                    .into());
                }
            };
            // The admission is checked here rather than before the wait, because this is where
            // the wait was. A deadline that ran out while this close queued does not stop it
            // reaching the worker, because the worker is the only thing that knows whether it
            // already holds this action's receipt; what a spent deadline stops is a *first*
            // admission, and the worker refuses that for the same reason this daemon would have.
            // The authority half is different: it refuses outright, because disclosing anything
            // under authority that has been withdrawn is what the contract forbids. A refusal
            // here is no exchange, so the link goes back as it came.
            let checked: std::result::Result<_, ControllerError> = async {
                self.ask_the_admission_of_a_close(budget, &carried).await?;
                // Remote dispatch additionally needs a live lease, taken at the moment the
                // dispatch runs rather than one that was valid when the request arrived. Its own
                // remaining time then bounds the deadline the worker is given.
                Ok(self
                    .dispatch_lease(params.session_id, actor)
                    .await?
                    .map(|lease| lease.deadline))
            }
            .await;
            let lease_deadline = match checked {
                Ok(lease_deadline) => lease_deadline,
                Err(error) => {
                    link.give_back();
                    return Err(error.into());
                }
            };
            // The lease's reading takes locks of its own, so the admission is asked once more now,
            // after the last of them, and nothing but the clocks' reads stands between that ask and
            // the exchange.
            if let Err(error) = self.ask_the_admission_of_a_close(budget, &carried).await {
                link.give_back();
                return Err(error.into());
            }
            // What the worker is told is the accepted deadline itself, on the machine's own
            // continuous clock: the same clock the worker reads, so the deadline does not restart
            // on arrival and nothing has to guess at what the journey cost. A deadline already
            // spent is forwarded as spent - nought is in every boot's past - rather than as a
            // refusal, so the worker answers from what it holds and admits nothing new.
            let accepted_deadline_boot_ms = accepted
                .and_then(|accepted| {
                    remaining_deadline(
                        &*self.shared_clock,
                        &*self.clock,
                        accepted.deadline,
                        lease_deadline,
                    )
                })
                .unwrap_or_else(|| U64::new(0));
            match tokio::time::timeout_at(
                budget,
                link.client().forward(
                    mutation,
                    actor,
                    // A local caller acts under the operating-system identity the listener
                    // authenticated rather than under a grant, so there are no rights to narrow
                    // what it asked for.
                    &CanonicalSet::new(),
                    accepted_deadline_boot_ms,
                    // A local caller's close does not depend on the remote lease.
                    None,
                ),
            )
            .await
            {
                Ok(Ok(result)) => {
                    link.give_back();
                    result
                }
                // The path this daemon announces authority revisions over is gone, whether it
                // ended or stopped answering. Renewal stops with it: section 9 lets a remote
                // dispatch lease be renewed only after the worker has acknowledged the revision,
                // and this daemon can no longer hear an acknowledgement from that worker. The link
                // is closed and the path given up as it goes out of scope.
                Ok(Err(error)) => return Err(ControllerError::from(error).into()),
                // The close was written and no answer came back inside the time a closure is
                // allowed to take. The client is retired rather than returned to the shared slot:
                // its exchange was abandoned part way through, so the next caller to pick it up
                // would read this close's reply as the answer to its own request. Whether the
                // worker acted on it is not known, which is what the caller is told: section 9
                // does not let an interrupted dispatch be reported as a refusal.
                Err(_) => {
                    return Err(ControllerError::Uncertain {
                        detail:
                            "the worker did not answer this close within the time a closure is \
                                 given, so whether the session is stopping is not known"
                                .to_owned(),
                    }
                    .into());
                }
            }
        };
        match result {
            Ok(value) => {
                // A retry of an action this worker settled without closing anything answers with
                // its receipt rather than a close result. That is the right answer to the caller's
                // retry, so it is passed on: reading it as a close result would turn the receipt
                // the caller asked for into a decoding failure.
                let (answer, closed) = read_close_answer(worker.level, &value)?;
                if let Some(reply) = closed {
                    self.settle_close_answer(params.session_id, &reply).await;
                }
                Ok(answer)
            }
            // The worker could not say what became of this action. That is its own answer, not a
            // refusal of the request: section 9 does not let it be reported as one, and the caller
            // needs the code to name the action and read it back.
            Err(error) if error.code == ErrorCode::OutcomeUnknown => {
                Err(ControllerError::Uncertain {
                    detail: error.message,
                }
                .into())
            }
            Err(error) => Err(ControllerError::InvalidArgument(error.to_string()).into()),
        }
    }

    /// The answer to a close of a session this daemon holds no worker for: the closure record, if
    /// one is known or recorded. The record is the answer, and no worker is left to describe the
    /// session.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::UnknownSession`] when no closure is known or recorded, and
    /// [`ControllerError::Uncertain`] when no closure is known and the registry's record cannot be
    /// read: the registry does not answer before `budget`, the instant the close this answers
    /// must be over by, or its read fails, or the thread that made it is lost, or this daemon is
    /// being let go.
    pub(super) async fn answer_from_the_closure(
        &self,
        session_id: SessionId,
        budget: tokio::time::Instant,
    ) -> Recorded<Result<ParamsValue>> {
        Recorded::read(self.closure_answer(session_id, budget).await)
    }

    /// What a close of `session_id` is answered with where no worker is left to ask: the closure
    /// this daemon knows, then the registry's, read inside the time a close is given. A registry
    /// that does not answer in that time has not said that no closure is recorded, so the answer
    /// is that it is not known, and never that the session is unknown.
    async fn closure_answer(
        &self,
        session_id: SessionId,
        budget: tokio::time::Instant,
    ) -> Result<ParamsValue> {
        if let Some(known) = self.known_closure(session_id) {
            return encode(&known);
        }
        let unreadable = || ControllerError::Uncertain {
            detail: "The host could not read its record of this session. This request closed \
                     nothing, and whether an earlier request closed the session is not known."
                .to_owned(),
        };
        // The read is a storage call that may not return, so it runs on a thread of its own and
        // is waited for inside the close's budget: a disk that does not answer holds neither the
        // close nor a thread of the runtime past it.
        let Some(daemon) = self.me.upgrade() else {
            return Err(unreadable());
        };
        let read = tokio::time::timeout_at(
            budget,
            tokio::task::spawn_blocking(move || {
                daemon.registry.blocking_lock().closure(session_id)
            }),
        )
        .await;
        let closure = match read {
            Ok(Ok(Ok(closure))) => closure,
            // Another close can have had a worker's answer while this read waited, and that
            // answer is kept before it is written: what this daemon knows now is the answer, and
            // not that how an earlier request ended is not known.
            Ok(Ok(Err(_)) | Err(_)) | Err(_) => {
                return match self.known_closure(session_id) {
                    Some(known) => encode(&known),
                    None => Err(unreadable()),
                };
            }
        };
        match closure {
            Some(closure) => encode(&answer_of_record(&closure)),
            // A read that found no record can have waited while one was kept: the account of a
            // worker's answer, or this daemon's own record of a worker that ended, which the
            // registry then refused. What this daemon knows now is the answer, and not that the
            // session is unknown.
            None => match self.known_closure(session_id) {
                Some(known) => encode(&known),
                None => Err(ControllerError::UnknownSession {
                    session: session_id.to_string(),
                }),
            },
        }
    }

    /// The closure this daemon knows of `session_id` and its registry may not hold yet.
    fn known_closure(&self, session_id: SessionId) -> Option<SessionCloseResult> {
        self.known_closures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&session_id)
            .map(KnownClosure::said)
    }

    /// Whether this daemon knows how `session_id` ended, from a closure that its registry may not
    /// hold yet. Where it does, the write of that closure is started if no task of this daemon is
    /// writing it, and a close is answered from the known closure.
    pub(crate) fn knows_how_it_ended(self: &Arc<Self>, session_id: SessionId) -> bool {
        let known = self
            .known_closures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&session_id);
        if known {
            self.record_known_closure_soon(session_id);
        }
        known
    }

    /// The record of `session_id` that this daemon holds and its registry has not yet recorded,
    /// and whose it is: what a write that failed or has not returned leaves.
    fn known_record(&self, session_id: SessionId) -> Option<(ClosureRecord, Whose)> {
        self.known_closures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&session_id)
            .map(|known| (known.record.clone(), known.whose))
    }

    /// Keeps `record` as what a close of its session is answered with, until the registry holds a
    /// record of the session. This daemon's own record never replaces the account a worker gave:
    /// where that write fails, the account is what the next look writes.
    fn keep_known_closure(&self, record: &ClosureRecord, whose: Whose) {
        let mut known = self
            .known_closures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = known.entry(record.session_id).or_insert(KnownClosure {
            record: record.clone(),
            whose,
            writing: false,
        });
        if entry.whose == Whose::Worker && whose == Whose::Daemon {
            return;
        }
        entry.record = record.clone();
        entry.whose = whose;
    }

    /// Forgets what this daemon kept of a closure its registry now holds.
    fn forget_known_closure(&self, session_id: SessionId) {
        self.known_closures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&session_id);
    }

    /// Starts the write of a final closure that this daemon knows and has not recorded, unless a
    /// task of its own is writing it. A write that fails is tried again by the next close of the
    /// session, and by the watch over the worker's end.
    ///
    /// A worker's account is written as it is. A record of this daemon's own is tried again
    /// through a look at the worker's end, [`Self::reconcile_session`], which is the look that a
    /// list makes (the watch's look is [`Self::watch_closure_once`], and takes the same path
    /// through [`Self::crash_flight`]), and not written directly. A look that can take the
    /// session's ownership, which needs the worker's endpoint removed, reads the worker's journal
    /// before it writes anything of this daemon's own. Where the journal gives no closure, and for
    /// a look that cannot remove the endpoint and reads no journal, the record is built from that
    /// look's own pass, and its reason is the kept record's, unless that pass establishes a reason
    /// from a fact that the earlier look could not have ([`reason_rests_on_a_fact`]). A look that
    /// ends with nothing recorded starts the watch, as a write that failed does: another recovery
    /// holds the session or its lock cannot be made or taken, the kernel does not say that the
    /// worker ended, or no worker row is left.
    fn record_known_closure_soon(self: &Arc<Self>, session_id: SessionId) {
        let (record, whose) = {
            let mut known = self
                .known_closures
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(entry) = known.get_mut(&session_id) else {
                return;
            };
            if entry.writing {
                return;
            }
            entry.writing = true;
            (entry.record.clone(), entry.whose)
        };
        let me = Arc::clone(self);
        tokio::spawn(async move {
            let (written, recorded) = match whose {
                Whose::Worker => (me.retire_as(&record, whose).await, true),
                Whose::Daemon => {
                    let looked = me.reconcile_session(record.session_id).await;
                    let recorded = matches!(looked, Ok(Some(_)));
                    if recorded {
                        // A closure is recorded, by this look or by another path first, and
                        // what was kept is no longer what a close is answered from.
                        me.forget_known_closure(record.session_id);
                        me.review_power_soon();
                    }
                    (looked.map(|_| ()), recorded)
                }
            };
            if let Some(entry) = me
                .known_closures
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_mut(&record.session_id)
            {
                entry.writing = false;
            }
            #[cfg(feature = "testing")]
            if written.is_ok() && !recorded {
                me.retries_that_recorded_nothing
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(record.session_id);
            }
            if let Err(error) = written {
                eprintln!(
                    "kr-controller: the closure of session {} was answered and could not be \
                     recorded in full: {error}; it is tried again when the worker ends, when the \
                     session is closed again and at the next start",
                    record.session_id
                );
                me.watch_closure(record.session_id, record.reason).await;
            } else if !recorded {
                // The look ended with nothing recorded: the watch looks again.
                me.watch_closure(record.session_id, record.reason).await;
            }
        });
    }

    /// The refusal for a request that found no worker for a session: that the session closed,
    /// where its closure is recorded, and otherwise `error`, which says the session is unknown.
    ///
    /// A session whose closure is recorded is not unknown, and the record is what says so. A
    /// registry that cannot be read is the refusal, since it cannot be said which of the two it is.
    pub(super) async fn closed_or(
        &self,
        session_id: SessionId,
        error: ControllerError,
    ) -> Recorded<ControllerError> {
        Recorded::read(match self.registry.lock().await.closure(session_id) {
            Ok(Some(_)) => ControllerError::SessionClosed {
                session: session_id.to_string(),
            },
            Ok(None) => error,
            Err(failed) => failed,
        })
    }

    /// Settles a worker's answer to a close of `session_id` that this daemon passes on, whether
    /// the worker gave it now or from its journal, and on either door: every answer a close gets
    /// is settled here, before it goes, so none reaches its caller without this daemon knowing
    /// what it said.
    ///
    /// An answer with the worker's own account of how its session ended is kept, as the worker
    /// gave it and with the durability word it gave it, and its record is written on a task of its
    /// own, through the same boundary as every other closure so that nothing this daemon writes
    /// afterwards can replace it: the answer is the worker's, and the registry's write is not what
    /// the caller waits for. One without a closure is the worker's acceptance: the session is
    /// closing, as the worker's description in it says, until its closure is recorded
    /// ([`Self::close_accepted`]). The answer itself is not changed.
    pub(crate) async fn settle_close_answer(
        self: &Arc<Self>,
        session_id: SessionId,
        answer: &SessionCloseResult,
    ) {
        match answer.closure.as_ref() {
            Some(record) => {
                self.keep_known_closure(record, Whose::Worker);
                self.record_known_closure_soon(session_id);
            }
            None => {
                self.close_accepted(session_id, answer.session.as_ref())
                    .await;
            }
        }
    }

    /// Settles what follows a worker's acceptance of a close this daemon passed to it.
    ///
    /// The session is closing from here until its closure is recorded, which is what a read that
    /// meets the worker on its way out is answered with (`Directory::ending`), from the worker's
    /// own description of the session where the acceptance carries one. Nothing is asked of the
    /// worker here: the link the acceptance came over is the one the worker is holding its close
    /// on until the caller has the acceptance, and an exchange that ended that link would start
    /// the close early. Something also has to notice when the worker finishes, so the tombstone is
    /// written and the descriptor removed rather than left pointing at a process that has gone.
    async fn close_accepted(
        self: &Arc<Self>,
        session_id: SessionId,
        described: Option<&kr_protocol::session::SessionSummary>,
    ) {
        self.directory
            .lock()
            .await
            .accepted_close(session_id, described);
        tokio::spawn(Arc::clone(self).watch_closure(session_id, ClosureReason::CloseRequested));
    }

    /// Waits for a closing worker to end, then records its closure and retires it.
    ///
    /// The worker's acceptance says `closing`, because section 7 gives the requester its answer
    /// before anything is signalled. Something still has to notice when the closure finishes, and
    /// that is this: it watches the process identity the registry holds, and writes the record once
    /// the kernel agrees the worker is gone.
    ///
    /// A worker that has not ended after [`CLOSURE_WATCH_TIMEOUT`] is not given up: a close whose
    /// worker waits on a stalled store can take longer than that to end, and a closure that nobody
    /// looks for after it would be recorded only at the next start. The watch goes on, looking
    /// every `SLOW_CLOSURE_LOOK`, until the closure is recorded or this daemon has gone. It
    /// holds the daemon only weakly from there, so that it keeps no daemon alive for a worker that
    /// never ends, and it is the one watcher a session has in that phase: a second watch of the
    /// session ends at its own [`CLOSURE_WATCH_TIMEOUT`], as a watch ended before.
    pub async fn watch_closure(self: Arc<Self>, session_id: SessionId, reason: ClosureReason) {
        let (timeout, slow_look) = self.closure_watch_bounds();
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if self.watch_closure_once(session_id, reason).await == Watch::Over {
                return;
            }
            if std::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        let Some(_place) = SlowWatch::take(&self.slow_closure_watches, session_id) else {
            return;
        };
        let daemon = Arc::downgrade(&self);
        drop(self);
        loop {
            tokio::time::sleep(slow_look).await;
            let Some(daemon) = daemon.upgrade() else {
                return;
            };
            if daemon.watch_closure_once(session_id, reason).await == Watch::Over {
                return;
            }
        }
    }

    /// How long a closure is watched closely, and how often it is looked at after that. A case
    /// can set both shorter, so that it need not wait out a minute.
    fn closure_watch_bounds(&self) -> (std::time::Duration, std::time::Duration) {
        #[cfg(any(test, feature = "testing"))]
        if let Some(bounds) = *self
            .closure_watch_bounds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            return bounds;
        }
        (CLOSURE_WATCH_TIMEOUT, SLOW_CLOSURE_LOOK)
    }

    /// Sets how long a closure is watched closely and how often it is looked at after that, for
    /// tests.
    #[cfg(any(test, feature = "testing"))]
    pub fn set_closure_watch_bounds(
        &self,
        timeout: std::time::Duration,
        slow_look: std::time::Duration,
    ) {
        *self
            .closure_watch_bounds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((timeout, slow_look));
    }

    /// One look of [`Self::watch_closure`] at the session's worker.
    ///
    /// A worker the kernel says has ended is closed through [`Self::crash_flight`], whether or not
    /// it handed its own closure over: the session's recovery lock is taken and its endpoint
    /// fenced before its journal is opened, so a closure is never recorded from under another
    /// recovery of the session. Where another holds it, or the lock cannot be taken, nothing is
    /// recorded and the look is `Waiting`.
    pub(super) async fn watch_closure_once(
        self: &Arc<Self>,
        session_id: SessionId,
        reason: ClosureReason,
    ) -> Watch {
        let worker = {
            let registry = self.registry.lock().await;
            registry.workers().ok().and_then(|workers| {
                workers
                    .into_iter()
                    .find(|record| record.session_id == session_id)
            })
        };
        let Some(worker) = worker else {
            // The session has left this daemon's directory, which is what recording a closure
            // does, so something else finished what this watcher was waiting for.
            self.review_power_soon();
            return Watch::Over;
        };
        if matches!(
            kr_ipc::identity::process_state(&worker.process_identity),
            kr_ipc::identity::ProcessState::Ended
        ) {
            let finished = self
                .crash_flight(
                    session_id,
                    worker.display_number,
                    &worker.process_identity,
                    reason,
                )
                .await;
            if matches!(finished, Ok(Some(_))) {
                // The closure this watcher was waiting on has finished, so what it was counted as
                // is over. Whoever asked for it is not waiting for this.
                self.review_power_soon();
                return Watch::Over;
            }
        }
        Watch::Waiting
    }

    /// Reconciles a session whose worker cannot be reached.
    ///
    /// If the recorded process is gone the session is closed and recorded as an abnormal closure,
    /// which is what section 24 requires when the controller detects a worker's death. If the
    /// process is still running, or the kernel will not say, nothing is recorded: a controller that
    /// cannot reach a worker has not established that the worker is dead.
    ///
    /// # Errors
    ///
    /// Returns an error when the registry cannot be read or written.
    pub async fn reconcile(&self, session_id: SessionId) -> Result<Option<ClosureRecord>> {
        match self.reconcile_soon(session_id) {
            Some(task) => match task.await {
                Ok(outcome) => outcome,
                Err(ended) if ended.is_panic() => std::panic::resume_unwind(ended.into_panic()),
                Err(_) => Err(ControllerError::supervision(
                    "this daemon stopped before it finished closing a session whose worker had gone",
                )),
            },
            None => self.reconcile_session(session_id).await,
        }
    }

    /// The closure of a session whose worker could not be reached, for a caller that is owed the
    /// session's state: the closure recorded, or the closure of a worker the kernel says has ended
    /// ([`Self::recorded_or_established_closure`]). `None` where neither is established.
    ///
    /// A worker that has finished its closure stops accepting connections, and takes its endpoint
    /// away, before the kernel says its process has ended, and a command that ends at once takes
    /// its worker with it before this daemon has asked anything of it. A caller that met such a
    /// worker (`error` is the failure of a connection that never was made or ended under the
    /// exchange) is owed the closure a moment later, not the failure. So for that failure the
    /// worker's end is looked for every [`WORKER_ENDING_LOOK`] until
    /// [`super::workers::WORKER_EXCHANGE`] has passed, which ends the wait for a worker that is
    /// neither answering nor ending, not the worker. Any other failure is looked at once, as a
    /// read looks.
    ///
    /// # Errors
    ///
    /// Returns an error when the registry cannot be read or written, when the descriptor of a
    /// closed session cannot be removed, or when this daemon stops before it has finished a closure
    /// it started.
    pub(super) async fn closure_after_a_worker_could_not_be_reached(
        self: &Arc<Self>,
        session_id: SessionId,
        error: &ControllerError,
    ) -> Result<Option<ClosureRecord>> {
        let deadline = tokio::time::Instant::now() + super::workers::WORKER_EXCHANGE;
        loop {
            if let Some(closure) = self.recorded_or_established_closure(session_id).await? {
                return Ok(Some(closure));
            }
            if !a_worker_is_on_its_way_out(error) || tokio::time::Instant::now() >= deadline {
                return Ok(None);
            }
            #[cfg(test)]
            self.after_a_worker_is_looked_for_in_vain.wait().await;
            tokio::time::sleep(WORKER_ENDING_LOOK).await;
        }
    }

    /// Starts [`Self::reconcile`] on a task this daemon owns, so a caller that stops waiting does
    /// not stop what a dead worker's session is owed, and so several sessions can be reconciled at
    /// once. `None` once this daemon is being let go.
    pub(super) fn reconcile_soon(
        &self,
        session_id: SessionId,
    ) -> Option<tokio::task::JoinHandle<Result<Option<ClosureRecord>>>> {
        let me = self.me.upgrade()?;
        Some(tokio::spawn(async move {
            me.reconcile_session(session_id).await
        }))
    }

    /// Starts [`Self::crash_flight`] on a task this daemon owns, for the same reasons
    /// [`Self::reconcile_soon`] does. `None` once this daemon is being let go.
    pub(super) fn crash_flight_soon(
        &self,
        session_id: SessionId,
        display_number: kr_protocol::session::DisplayNumber,
        identity: kr_protocol::identity::ProcessStartIdentity,
        reason: ClosureReason,
    ) -> Option<tokio::task::JoinHandle<Result<Option<ClosureRecord>>>> {
        let me = self.me.upgrade()?;
        Some(tokio::spawn(async move {
            me.crash_flight(session_id, display_number, &identity, reason)
                .await
        }))
    }

    /// The body of [`Self::reconcile`].
    async fn reconcile_session(&self, session_id: SessionId) -> Result<Option<ClosureRecord>> {
        #[cfg(feature = "testing")]
        self.reconciliations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(session_id);
        let (record, desktop) = {
            let registry = self.registry.lock().await;
            let record = registry
                .workers()?
                .into_iter()
                .find(|record| record.session_id == session_id);
            // A binding that cannot be read is not a reason to leave a gone worker's session open:
            // the reason is then the one given for any worker whose desktop is not known.
            (record, registry.desktop_of(session_id).ok().flatten())
        };
        let Some(record) = record else {
            return Ok(None);
        };
        let reason = Self::why_a_worker_is_gone(record.profile, desktop.as_ref());
        self.crash_flight(
            session_id,
            record.display_number,
            &record.process_identity,
            reason,
        )
        .await
    }

    /// Closes the session of a worker the kernel confirms is gone, once, after stopping what the
    /// session still owned.
    ///
    /// The archive takes exclusive recovery ownership, and only on its own terms: the kernel is
    /// asked whether the recorded process is the process that was recorded, and only then is the
    /// endpoint fenced. A query the platform declines is not death, and leaves the session alone
    /// (`None`). Nothing here creates a worker.
    ///
    /// Section 9's recovery rules are the worker's, and a worker that crashed never ran them. They
    /// run once here instead, before anything is served: a dispatch marker with no authoritative
    /// outcome becomes `unknown`, and an accepted intent with no marker is rejected. A failure is
    /// not a reason to leave the session open, so the closure is still written. So is a worker
    /// confirmed gone whose published endpoint cannot be removed: ownership is refused, nothing is
    /// recovered, no store is opened and nothing the session owned is stopped, and the closure
    /// records the worker's end and lists the refusal among what could not be accounted for.
    ///
    /// Section 7's second half comes before the session identity is released: whatever the session
    /// still owns is stopped, and what this host cannot account for is recorded. A closure written
    /// before that would be a closure a crash between the two could not lead back to. A worker that
    /// wrote its own closure before it went has stopped what it owned, and its account stands,
    /// except where its endpoint cannot be removed: the closure is then this host's, and the
    /// worker's journal is not read for it.
    ///
    /// The reason is the host's restart for a worker that went with an earlier boot, whoever asks
    /// and whatever reason they give: a session this daemon's start could not close yet is
    /// remembered as one, and a daemon that started again finds the same fact in the worker's own
    /// record of its processes, which names the boot the worker ran in. Where neither says so, the
    /// reason given stands.
    ///
    /// One flight per session at a time: the second caller waits, and finds the closure.
    pub(super) async fn crash_flight(
        &self,
        session_id: SessionId,
        display_number: kr_protocol::session::DisplayNumber,
        identity: &kr_protocol::identity::ProcessStartIdentity,
        reason: ClosureReason,
    ) -> Result<Option<ClosureRecord>> {
        let flight = Arc::clone(
            self.crash_flights
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entry(session_id)
                .or_default(),
        );
        let _alone = flight.lock().await;
        let outcome = self
            .crash_flight_alone(session_id, display_number, identity, reason)
            .await;
        // The entry goes once the session has a closure, which is what the next caller will find.
        if matches!(self.registry.lock().await.closure(session_id), Ok(Some(_))) {
            self.crash_flights
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&session_id);
            self.left_by_an_earlier_boot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&session_id);
        }
        outcome
    }

    async fn crash_flight_alone(
        &self,
        session_id: SessionId,
        display_number: kr_protocol::session::DisplayNumber,
        identity: &kr_protocol::identity::ProcessStartIdentity,
        reason: ClosureReason,
    ) -> Result<Option<ClosureRecord>> {
        if let Some(existing) = self.registry.lock().await.closure(session_id)? {
            return Ok(Some(existing));
        }
        let archive = self.archive();
        let from_an_earlier_boot = self
            .left_by_an_earlier_boot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&session_id);
        // A worker of a session this daemon's start found in an earlier boot and could not close
        // yet went with that boot, whatever its profile and whoever asks for its closure.
        let reason = if from_an_earlier_boot {
            ClosureReason::HostShutdown
        } else {
            reason
        };
        let ownership = match archive.take_ownership(session_id, display_number, identity) {
            Ok(ownership) => ownership,
            // The kernel confirmed the worker is gone, and the endpoint it published could not be
            // removed. Nothing is recovered, nothing the session owned is looked for or stopped,
            // and the worker's journal is not read for a closure of its own, because the fence
            // that opens the stores to this host has not been made. The session does not stay
            // open for it: the closure says that this host saw the worker end and lists what it
            // did not do among what it could not account for, and the session stays registered as
            // a writer, as one whose processes were not accounted for is, until the daemon next
            // starts. The descriptor beside the closure is retired at every start. A worker of an
            // earlier boot owned nothing that outlived the boot, and has nothing to list.
            Err(crate::archive::OwnershipRefusal::Unfenced { detail, .. }) => {
                let fenced = if from_an_earlier_boot {
                    crate::archive::Fenced::nothing(session_id)
                } else {
                    // At a start, this runs before the sessions found alive are registered, and
                    // a closed session is not among them.
                    let holds = Arc::clone(self.project().service().holds());
                    if !holds.has_session(session_id) {
                        holds.adopt_session(session_id, kr_project::holds::SessionPlace::Unknown);
                    }
                    crate::archive::Fenced::unfenced(session_id, &detail)
                };
                let written = self
                    .record_final(
                        session_id,
                        reason,
                        identity,
                        &fenced,
                        Death::ConfirmedBeforeAFence,
                    )
                    .await;
                return match written {
                    Ok(closure) => Ok(Some(closure)),
                    // The tail of a closure retires the descriptor, which is the file that could
                    // not be removed. The closure is recorded before the tail, and stands.
                    Err(error) => match self.registry.lock().await.closure(session_id)? {
                        Some(closure) => {
                            eprintln!(
                                "kr-controller: the descriptor of the closed session {session_id} \
                                 could not be removed: {error}; the next start removes it"
                            );
                            Ok(Some(closure))
                        }
                        None => Err(error),
                    },
                };
            }
            // Another recovery holds the session, the worker may be running, or the lock could not
            // be taken: the session is left for the next look at it.
            Err(_) => return Ok(None),
        };
        // After ownership is taken, so a worker that wrote its closure in its last moments is read.
        // The store is brought forward first, under the ownership just taken: every read below
        // finds it at the current version and needs no hold of its own.
        archive.bring_forward_owned(&ownership);
        let own_closure = self.recovered_closure(session_id).is_some();
        let _ = archive.recover_journal(&ownership);
        // A worker of an earlier boot went with it, and so did everything it owned: there is
        // nothing to stop, as at the start that found it.
        let fenced = if own_closure || from_an_earlier_boot {
            crate::archive::Fenced::nothing(session_id)
        } else {
            let unit = self
                .registry
                .lock()
                .await
                .reservation_for_session(session_id)
                .ok()
                .flatten()
                .map(|reservation| crate::supervision::worker_label(reservation.reservation_id));
            archive.fence_owned(&ownership, unit.as_deref()).await
        };
        // The worker's own record of its processes may name an earlier boot than this one: a
        // daemon that started again in this boot has forgotten that it left the session, but the
        // worker has not forgotten which boot it ran in, and a worker confirmed gone that ran in
        // another boot went with it.
        let reason = if fenced.earlier_boot {
            ClosureReason::HostShutdown
        } else {
            reason
        };
        let closure = self
            .record_final(session_id, reason, identity, &fenced, Death::Confirmed)
            .await?;
        Ok(Some(closure))
    }

    /// Returns the reason a worker that is confirmed gone ended, where this host can establish
    /// one, apart from the host's restart, which [`Self::crash_flight_alone`] decides.
    ///
    /// A desktop-bound worker whose desktop has gone went with it: the platform ended the job with
    /// the login session it was in, which is what a logout does, and the worker had no chance to
    /// write its own record. The desktop the session was created on is what the worker reported
    /// when it came up, and the registry keeps it with the worker's row, so the platform can be
    /// asked about that login session by name without opening the worker's journal. That is an
    /// answer rather than a guess even after the person has logged in again, and it is an answer
    /// about the right session on a host where one user holds several at once: the desktop this
    /// daemon itself is in says nothing about another login's.
    ///
    /// Everything else is a worker that ended for reasons this host does not know, including a
    /// desktop it could not read: an unreadable platform is not a logout.
    fn why_a_worker_is_gone(
        profile: WorkerProfile,
        desktop: Option<&kr_protocol::identity::DesktopBinding>,
    ) -> ClosureReason {
        if profile != WorkerProfile::DesktopBound {
            return ClosureReason::WorkerCrash;
        }
        let Some(recorded) = desktop else {
            return ClosureReason::WorkerCrash;
        };
        match kr_worker::desktop::recorded_presence(recorded) {
            // The login session this session was created on is not there any more.
            kr_worker::desktop::Presence::Ended => ClosureReason::DesktopLost,
            kr_worker::desktop::Presence::Present | kr_worker::desktop::Presence::Unknown => {
                ClosureReason::WorkerCrash
            }
        }
    }

    /// Records how a session ended, once.
    ///
    /// The whole of it is one transaction: the closure already recorded is the answer where there
    /// is one, and where there is not, the record written here is the only one written. Four paths
    /// reach a closure for the same session, because the closure watcher, this daemon's own
    /// reconciliation, a worker handing over its own account and the answer a worker gives a paired
    /// device all produce one, and a second record would replace the first rather than adding to
    /// it.
    pub(super) async fn record_final(
        &self,
        session_id: SessionId,
        reason: ClosureReason,
        identity: &kr_protocol::identity::ProcessStartIdentity,
        fenced: &crate::archive::Fenced,
        death: Death,
    ) -> Result<ClosureRecord> {
        let death_validated = death != Death::Unconfirmed;
        let _finalising = self.finalising.lock().await;
        if let Some(existing) = self.registry.lock().await.closure(session_id)? {
            return Ok(existing);
        }
        // The order of what is written, in one place:
        //
        // 1. What the worker said of its closure when this daemon asked it to close is its own
        //    account, as it gave it, and it stands whatever this host finds at the worker's end:
        //    an endpoint that cannot be removed, a journal that holds nothing, or a write of it
        //    that failed before. This daemon's own record of a worker that left nothing is never
        //    written over it.
        // 2. The worker's own journal is the authority on how its session ended. It recorded the
        //    root's exit status, what it stopped and how much of that it could account for; a
        //    record written from outside knows none of those. It is read only where the caller
        //    established that the worker ended and has not been told to leave it
        //    ([`Death::Confirmed`]). Writing this closure removes both the registry's worker row
        //    and the published descriptor, which are the two things a later read asks about, so a
        //    closure written over an unconfirmed death has to carry that fact itself - see
        //    `surviving` below - and must not open the store on the way. A journal that could not
        //    be read at an earlier look may be read at this one, so it comes before the record
        //    that the earlier look kept.
        // 3. A record of this daemon's own that an earlier look could not write gives its reason
        //    alone. What a record says of the journal, the endpoint and the session's processes
        //    is what the look that built it could read, remove and stop, and this look has made
        //    its own pass: no look writes an item that its own pass made false. The one reason
        //    that does not stay is a reason that this look's own pass establishes from a fact
        //    that the earlier look could not have ([`reason_rests_on_a_fact`]): the worker's own
        //    record names an earlier boot, or the platform now says that the worker's desktop has
        //    gone. That reason is given first, unless the kept record's reason rests on a fact of
        //    a higher rank (the host's restart outranks the lost desktop), which then comes before
        //    it; then the kept record's reason; then this look's default.
        // 4. A new record, built from this look's own pass, below.
        let kept = self.known_record(session_id);
        if let Some((account, Whose::Worker)) = &kept {
            self.write_closure(account, Whose::Worker).await?;
            return Ok(account.clone());
        }
        if death == Death::Confirmed
            && let Some(recovered) = self.recovered_closure(session_id)
        {
            self.write_closure(&recovered, Whose::Worker).await?;
            return Ok(recovered);
        }
        let reason = match kept {
            Some((own, Whose::Daemon))
                if reason_rests_on_a_fact(reason) <= reason_rests_on_a_fact(own.reason) =>
            {
                own.reason
            }
            _ => reason,
        };
        // Nothing authoritative survived. What is written instead says so: the coverage is
        // incomplete and the root's result is absent rather than invented.
        // A worker this host saw end is terminated; one it did not is not, whatever else is true
        // of the session. Saying otherwise in the record would be the record claiming the one
        // thing this host could not establish.
        //
        // The worker that was not confirmed ended comes first in `surviving`, ahead of whatever the
        // fence found: the record is held to a budget below, and a budget keeps the first entry
        // whatever it is, so the entry that keeps the session's registration open is never the one
        // that is left out.
        let mut terminated = Vec::new();
        let mut surviving = Vec::with_capacity(fenced.surviving.len() + 1);
        if death_validated {
            terminated.push(kr_protocol::session::TerminatedProcess {
                identity: identity.clone(),
                name: Nullable::some("the session's worker".to_owned()),
                forced: false,
            });
        } else {
            surviving.push(kr_protocol::session::SurvivingResource {
                kind: UNACCOUNTED_WORKER.to_owned(),
                detail: format!(
                    "this host closed the session without confirming that its worker, {}, ended",
                    identity.pid.get()
                ),
            });
        }
        surviving.extend(fenced.surviving.iter().cloned());
        // Whatever the fence saw end, recorded where a later reader is served it rather than only
        // where this daemon can see it.
        terminated.extend(fenced.ended.iter().map(|ended| {
            kr_protocol::session::TerminatedProcess {
                identity: ended.identity.clone(),
                name: Nullable::some(if ended.root {
                    "the session's root shell".to_owned()
                } else {
                    "a process this session owned".to_owned()
                }),
                forced: ended.forced,
            }
        }));
        let record = ClosureRecord {
            session_id,
            session_epoch: SessionEpoch::V1,
            reason,
            root_exit_code: Nullable::null(),
            root_signal: Nullable::null(),
            terminated,
            surviving,
            // What the fence could confirm, and only when this host saw the worker end: a closure
            // written over a death nobody confirmed claims nothing. The controller never claims to
            // have discovered every application the worker may have started, and a recovery or a
            // fence that could not finish is another thing it cannot account for.
            ownership_coverage: if death_validated {
                fenced.coverage
            } else {
                kr_protocol::session::OwnershipCoverage::Incomplete
            },
            // Section 23 defines this as whether the *record* was written durably, which is what
            // `write_closure` below does or fails doing. It says nothing about whether the
            // session's own store was reconciled: a recovery pass that was skipped or failed is
            // reported by the archive, which reads the store rather than this record.
            durability: kr_protocol::session::Durability::Durable,
            closed_at_ms: kr_ipc::now_ms(),
        }
        // The same bound as the worker's own record, so a fence that found thousands of processes
        // writes a record that a connection can carry. The coverage above stands as it is.
        .bounded(CLOSURE_BUDGET_BYTES);
        self.write_closure(&record, Whose::Daemon).await?;
        Ok(record)
    }

    /// Records a closure from outside this daemon's own bookkeeping, unless one is already
    /// recorded, and looks at the sleep setting afterwards.
    ///
    /// This is the entry point for a closure a worker hands over in its answer to a close, on
    /// either door (`Self::settle_close_answer`). It holds the same lock across its check and
    /// its write as `Self::record_final`, so a worker's own account of how its session ended can
    /// never be replaced by a later record, whichever path carried it. A session that has ended is
    /// work that has ended, so the setting is looked at once the record is written; the caller's
    /// own answer never waits for that.
    ///
    /// # Errors
    ///
    /// Returns an error when the registry cannot be read or written.
    #[cfg(any(test, feature = "testing"))]
    pub async fn retire(self: &Arc<Self>, record: &ClosureRecord) -> Result<()> {
        self.retire_as(record, Whose::Worker).await
    }

    /// [`Self::retire`] for a record that is `whose`.
    async fn retire_as(self: &Arc<Self>, record: &ClosureRecord, whose: Whose) -> Result<()> {
        let written = {
            let _finalising = self.finalising.lock().await;
            if self
                .registry
                .lock()
                .await
                .closure(record.session_id)?
                .is_some()
            {
                // Somebody else recorded this closure first. That it is recorded at all is what
                // the setting is about, so the look below happens either way.
                self.forget_known_closure(record.session_id);
                Ok(())
            } else {
                self.write_closure(record, whose).await
            }
        };
        // Outside the lock, and before the result is returned: the registry row is written before
        // the descriptor is removed, so a failure after that point is a closure that counts as
        // finished with an error to report about the tidying.
        self.review_power_soon();
        written
    }

    /// Records a closed session, removes its descriptor and forgets its key.
    ///
    /// The caller holds `finalising` and has found that no closure is recorded yet. Nothing else
    /// may write one: two writers without that hold would let this daemon's own account of a
    /// worker it found gone replace the worker's own.
    ///
    /// The record is written, and the barrier told, in one section under the registry's lock. What
    /// follows ([`Self::finish_closure`]) runs on a task of its own: a closure that is recorded is
    /// the answer to every later ask, so nothing would repeat that tail for a request that stopped
    /// waiting part way through it, and the worker would stay in the directory, the connection
    /// table, the plugin admissions' set and the descriptors for as long as the daemon runs.
    ///
    /// # Errors
    ///
    /// Returns an error when the registry cannot be written.
    pub(super) async fn write_closure(&self, record: &ClosureRecord, whose: Whose) -> Result<()> {
        // Known before the registry is written: a close of this session is answered from what is
        // kept here while the write stands, and the registry answers once it has the record. A
        // record that only this daemon holds is not said to be durable until it is.
        self.keep_known_closure(record, whose);
        let mut registry = self.registry.lock().await;
        #[cfg(feature = "testing")]
        self.registry_write_stall.0.wait();
        registry.record_closure(record)?;
        self.forget_known_closure(record.session_id);
        // The barrier is told in the section that records the closure, under the registry's lock
        // and before anything is awaited. A worker that has ended satisfies the barrier, and the
        // barrier keeps a participant it has ever heard of: a retired worker left to stay pending
        // for every later revocation, because nothing would be left to say that it ended, is what
        // a request dropped at one of the waits below would otherwise leave.
        self.leases.worker_ended(record.session_id);
        // The reservation outlives the closure, and it names the job the worker was started as and
        // the process that job ran. A read that fails here costs that job nothing but time: the next
        // start of this daemon looks at every job it has defined.
        let reservation = registry
            .reservation_for_session(record.session_id)
            .ok()
            .flatten();
        drop(registry);
        self.end_session_hold(
            record,
            reservation
                .as_ref()
                .and_then(|reservation| reservation.launcher_identity.clone()),
        );
        if let Some(reservation) = reservation {
            self.retire_job_when_ended(reservation.reservation_id, reservation.launcher_identity);
        }
        let Some(daemon) = self.me.upgrade() else {
            return self.finish_closure(record).await;
        };
        let record = record.clone();
        match tokio::spawn(async move { daemon.finish_closure(&record).await }).await {
            Ok(finished) => finished,
            Err(ended) if ended.is_panic() => std::panic::resume_unwind(ended.into_panic()),
            Err(_) => Err(ControllerError::supervision(
                "this daemon stopped before it finished tidying a closed session",
            )),
        }
    }

    /// Ends a closed session's registration as a writer, when nothing it ran can still write.
    ///
    /// A capture holds a repository still only while no live session started in it, and a session
    /// is live until its closure says that nothing it started is left. A closure that records a
    /// process the session left running keeps the registration until the daemon restarts, which
    /// forgets it: this host has no way to follow that process. A closure that could not confirm
    /// its worker ended keeps it until the kernel says the worker's process has ended and the
    /// worker's own journal shows nothing it left running. A program started outside the session's
    /// job at the owner's request is not the session's: it holds no registration, and a closure
    /// that lists only such programs releases it as one that lists nothing does.
    ///
    /// A record that is held to a budget may count entries it does not list. Ended processes that
    /// it does not list left nothing running, so they change nothing here; survivors that it does
    /// not list may be anything, so they keep the registration as a listed survivor would.
    pub(super) fn end_session_hold(
        &self,
        record: &ClosureRecord,
        launched: Option<kr_protocol::identity::ProcessStartIdentity>,
    ) {
        let holds = Arc::clone(self.project().service().holds());
        let session_id = record.session_id;
        match HoldAfter::of(record) {
            HoldAfter::Ends => holds.end_session(session_id),
            HoldAfter::UntilTheDaemonRestarts => {}
            HoldAfter::UntilTheWorkerEnds => {
                let Some(identity) = launched else {
                    return;
                };
                self.end_session_when_ended(session_id, identity, false, WatchEnd::AtTheBound);
            }
        }
    }

    /// Registers, as writers, the sessions this daemon found alive when it started.
    ///
    /// Nothing about a registration is stored, so a daemon that starts knows the live sessions
    /// from the registry alone: every reservation that may have a process, each placed by the
    /// directory its recorded request named (a reservation with no readable request is placed
    /// nowhere, which every hold waits for), and every closure that could not confirm its worker
    /// ended while that worker still runs. This runs before anything is served, so nothing can
    /// hold a repository yet.
    ///
    /// Every session is registered at once, unplaced, under the registry's lock, which is held
    /// from the reading of the reservations to the last registration and no longer: a closure
    /// written meanwhile waits for it and ends the session this has registered, instead of
    /// ending nothing and leaving the registration behind. The directories the sessions started
    /// in are opened after the lock is let go, since a directory on a network mount that does not
    /// answer holds whatever waits for it. They are opened together, each on a thread of its own,
    /// and [`SESSION_PLACE_BUDGET`] is all the time this gives them. A session is placed where its
    /// directory answered, and only if it is still registered; one whose directory did not answer
    /// stays unplaced, which every hold waits for, until it ends.
    ///
    /// Returns what the daemon is to say about the sessions it could not place, if anything
    /// ([`unplaced_notice`]); the caller says it.
    ///
    /// # Errors
    ///
    /// Returns an error when the registry cannot be read.
    pub(super) async fn register_the_sessions_found_alive(&self) -> Result<Option<String>> {
        use crate::registry::LaunchPhase;
        let project = Arc::clone(self.project().service());
        let (to_place, unreadable) = {
            let registry = self.registry.lock().await;
            let mut open = Vec::new();
            let mut unaccounted = Vec::new();
            for phase in [
                LaunchPhase::Spawned,
                LaunchPhase::Claimed,
                LaunchPhase::Live,
                LaunchPhase::Fenced,
            ] {
                open.extend(registry.reservations_in(phase)?);
            }
            for (session_id, closure) in registry.closures()? {
                if !closure
                    .surviving
                    .iter()
                    .any(|resource| resource.kind == UNACCOUNTED_WORKER)
                {
                    continue;
                }
                if let Some(reservation) = registry.reservation_for_session(session_id)?
                    && let Some(identity) = reservation.launcher_identity.clone()
                    && !matches!(
                        kr_ipc::identity::process_state(&identity),
                        kr_ipc::identity::ProcessState::Ended
                    )
                {
                    unaccounted.push((reservation, identity));
                }
            }
            // The sessions found alive, the open ones and then the unaccounted ones: one list for
            // the registration and for the directories they ask for, so the two cannot differ.
            let live: Vec<&crate::registry::Reservation> = open
                .iter()
                .chain(unaccounted.iter().map(|(reservation, _)| reservation))
                .collect();
            for reservation in &live {
                project.holds().adopt_session(
                    reservation.session_id,
                    kr_project::holds::SessionPlace::Unknown,
                );
            }
            let asked = directories_asked_for(live.iter().copied());
            for (reservation, identity) in unaccounted {
                self.end_session_when_ended(
                    reservation.session_id,
                    identity,
                    false,
                    WatchEnd::AtTheBound,
                );
            }
            asked
        };
        let directories: BTreeSet<Option<String>> = to_place
            .iter()
            .map(|(_, directory)| directory.clone())
            .collect();
        let places =
            places_within(project.environment_id(), &directories, SESSION_PLACE_BUDGET).await;
        for (session_id, directory) in to_place {
            if let Some(place) = places.get(&directory) {
                project.holds().place_session(session_id, place.clone());
            }
        }
        Ok(unplaced_notice(
            &directories,
            &places,
            unreadable,
            SESSION_PLACE_BUDGET,
        ))
    }

    /// Takes a closed session out of what this daemon holds of its workers.
    ///
    /// Everything here waits for a lock of its own, and none of it needs the request that recorded
    /// the closure, so [`Self::write_closure`] runs it on a task that no request ends.
    ///
    /// # Errors
    ///
    /// Returns an error when the session's published descriptor cannot be removed.
    async fn finish_closure(&self, record: &ClosureRecord) -> Result<()> {
        #[cfg(test)]
        if self.stops_at(super::StopPoint::InAClosuresTail) {
            return Err(Self::stopped(super::StopPoint::InAClosuresTail));
        }
        // This daemon's own view of the session goes as soon as the closure is recorded, before
        // the published descriptor is removed and whether or not that succeeds. The closure is
        // the fact; a worker kept in the directory after it would be a session this daemon still
        // asked about, still counted as work outstanding, and still answered for.
        self.directory.lock().await.remove(record.session_id);
        // The links remote connections hold to it end with it, and are told. They are ended after
        // the worker is out of the directory, so a link opened since is refused rather than missed.
        self.end_proxies_of(record.session_id);
        self.connections.lock().await.remove(&record.session_id);
        self.read_links
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&record.session_id);
        self.forget_opening(record.session_id);
        // The invitations still waiting over the session can never be redeemed, so they are
        // withdrawn with it and its issuer is told so. A withdrawal that fails does not hold up
        // the rest of the tidying: the next start withdraws what is left.
        if let Some(controller) = self.me.upgrade() {
            let session_id = record.session_id;
            let withdrawn = tokio::task::spawn_blocking(move || {
                controller.withdraw_waiting_invitations(&BTreeSet::from([session_id]))
            })
            .await;
            if !matches!(withdrawn, Ok(Ok(_))) {
                eprintln!(
                    "kr-controller: the invitations waiting over a closed session could not be \
                     withdrawn; the next start withdraws them"
                );
            }
        }
        // The attention store reads what is left of the session's sources from its journal and
        // then ends its live conditions, on a task of its own: a closure is not held up by it.
        {
            let module = Arc::clone(&self.attention);
            let reach = self.attention_reach();
            let session_id = record.session_id;
            tokio::spawn(async move {
                module.session_closed(reach.as_ref(), session_id).await;
            });
        }
        // The descriptions stop tracking it, and its facts are no longer read.
        self.describe_session_closed(record.session_id);
        // What the session's agent was offered and never confirmed ends with its worker, on a task
        // of its own: a closure is not held up by it. The write holds the daemon weakly until its
        // turn and strongly while it works, as a sweep does, and a write that does not happen or
        // fails is made up by the transfer sweep and by the next start.
        let ending = self.transfer().session_ended(&self.me, record.session_id);
        tokio::spawn(async move {
            let _ = ending.await;
        });
        // A closed session has no window to report on, and a create token that replays one is
        // answered from the closure record.
        self.presentations.lock().await.remove(&record.session_id);
        // The worker leaves the plugin admissions' set with its session: at once where the
        // closure confirms its end, and otherwise once the kernel says its process ended.
        let unaccounted = record
            .surviving
            .iter()
            .any(|resource| resource.kind == UNACCOUNTED_WORKER);
        self.plugin_bridge.closed(record.session_id, !unaccounted);
        // The session has stopped being work this host counts, and this is the line where that
        // became true of everything the counting reads: the record is written and the session has
        // left the directory a demand scan takes its list from. Every path that records a closure
        // reaches here, so the look at the setting happens here rather than at each of them, and
        // it happens before the tidying below, which can fail.
        if let Some(controller) = self.me.upgrade() {
            controller.review_power_soon();
        }
        // The directory the worker ran in goes with the session. It holds nothing the closure
        // record needs, and one per session that nothing removes would outlive every session this
        // host has ever run. A worker still on its way out may be holding it; on the platforms
        // where that refuses the removal, the next start writes the directory again.
        let _ = std::fs::remove_dir_all(self.paths.worker_dir(record.session_id));
        self.retire_descriptor(record.session_id)
    }

    /// Withdraws the invitations waiting over `sessions`, which have closed, as their issuer would
    /// withdraw them: the grant is revoked and the invitation says it was withdrawn. Returns how
    /// many it withdrew.
    ///
    /// Nothing of a waiting invitation was ever in force, so the withdrawal fences nothing and
    /// advances no revision. An issuer who withdraws one this has withdrawn is answered as for any
    /// withdrawal that finds its work done: the revision in force and where the workers stand.
    ///
    /// # Errors
    ///
    /// Returns an error when the grant store cannot be read or written.
    pub(crate) fn withdraw_waiting_invitations(
        &self,
        sessions: &BTreeSet<SessionId>,
    ) -> Result<usize> {
        if sessions.is_empty() {
            return Ok(0);
        }
        let now_ms = self.settled_now_ms();
        let grants = self.sharing.grants();
        // An invitation whose end has come on either clock ended by itself, and is left as it
        // ended: the host keeps telling a device that redeems it that it ran out. So is one the
        // host cannot show in force now, because its clock is not trusted or an end is owed its
        // record; the next start looks at it again. The store asks again, inside the transaction
        // that withdraws, whether a request has found its end since, written down or owed.
        let mut in_force = Vec::new();
        for record in grants.waiting_invitations(sessions, now_ms)? {
            if matches!(
                self.lifetimes().stored_standing(grants, &record)?,
                GrantStanding::InForce
            ) {
                in_force.push(record.grant.grant_id);
            }
        }
        Ok(grants.withdraw_waiting_grants(&in_force, now_ms)?.len())
    }

    /// Withdraws the invitations still waiting over every session that has closed or whose launch
    /// failed, before the daemon serves: a closure recorded by a daemon that stopped before it
    /// withdrew them, and an invitation written for a session while it was still launching. A
    /// session the registry holds no reservation for is not one that ended, and is left alone.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::RegistryUnavailable`] when the grant store or the registry cannot
    /// be read, or the store cannot be written. The start goes on then and tries again at the next.
    pub async fn withdraw_the_invitations_of_closed_sessions(self: &Arc<Self>) -> Result<usize> {
        let owner = Arc::clone(self);
        let now_ms = self.settled_now_ms();
        let waiting = tokio::task::spawn_blocking(move || {
            owner
                .sharing
                .grants()
                .sessions_with_waiting_invitations(now_ms)
        })
        .await
        .map_err(|_| stopped_before_withdrawing())??;
        let mut closed = BTreeSet::new();
        {
            let registry = self.registry.lock().await;
            for session_id in waiting {
                let has_ended = registry
                    .reservation_for_session(session_id)?
                    .is_some_and(|reservation| !reservation_is_open(&reservation));
                if has_ended {
                    closed.insert(session_id);
                }
            }
        }
        let owner = Arc::clone(self);
        tokio::task::spawn_blocking(move || owner.withdraw_waiting_invitations(&closed))
            .await
            .map_err(|_| stopped_before_withdrawing())?
    }

    /// Removes the job a worker was started as, once that worker has ended.
    ///
    /// The job goes when its process has ended, not when the session's closure is recorded: a
    /// worker hands its closure over before it exits, and removing a job whose process is still
    /// running would end that process part way through its own closure. The kernel is asked first
    /// where the launch recorded a process, because asking it starts nothing; launchd is then asked
    /// until it lets the job go, because it collects an ended process a moment after the kernel
    /// says the process has ended, and a launch that recorded no process may still have one
    /// running. A job still running after [`CLOSURE_WATCH_TIMEOUT`] keeps its job until the next
    /// start of this daemon looks again.
    ///
    /// Nothing is waited for where this environment defined no job for the worker, which is every
    /// worker a platform other than macOS starts.
    pub(super) fn retire_job_when_ended(
        &self,
        reservation_id: ReservationId,
        launched: Option<kr_protocol::identity::ProcessStartIdentity>,
    ) {
        let jobs = self.paths.jobs_dir();
        if !crate::supervision::defines_worker_job(&jobs, reservation_id) {
            return;
        }
        tokio::spawn(async move {
            let deadline = tokio::time::Instant::now() + CLOSURE_WATCH_TIMEOUT;
            if let Some(identity) = launched {
                while !matches!(
                    kr_ipc::identity::process_state(&identity),
                    kr_ipc::identity::ProcessState::Ended
                ) && tokio::time::Instant::now() < deadline
                {
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                }
            }
            // One look whatever the kernel said, then one each second, and none begun once the
            // bound has passed, however long a look waits for a thread to run on.
            let Some(mut left) = retire_worker_job_aside(jobs.clone(), reservation_id, None).await
            else {
                return;
            };
            loop {
                if matches!(left, JobRetirement::Gone) {
                    return;
                }
                let now = tokio::time::Instant::now();
                if now >= deadline {
                    break;
                }
                tokio::time::sleep(
                    std::time::Duration::from_secs(1).min(deadline.saturating_duration_since(now)),
                )
                .await;
                if tokio::time::Instant::now() >= deadline {
                    break;
                }
                let Some(next) = retire_worker_job_aside(
                    jobs.clone(),
                    reservation_id,
                    Some(deadline.into_std()),
                )
                .await
                else {
                    break;
                };
                left = next;
            }
            if let JobRetirement::Unsettled(detail) = left {
                eprintln!(
                    "kr-controller: the job of the worker started for reservation {reservation_id} \
                     could not be removed: {detail}"
                );
            }
        });
    }
}

impl Controller {
    /// Ends the registration of a session as a writer once the kernel says its worker's process
    /// has ended, looking until [`CLOSURE_WATCH_TIMEOUT`] has passed. This is the one way a
    /// registration ends on a worker's end alone, whether the create did not come to a session or
    /// the daemon closed a session over a death it could not confirm.
    ///
    /// A worker that was sent no specification (`sent_no_specification`: no claim took its launch,
    /// or its claim was refused before the specification) started no session, so its registration
    /// ends with its process. One that was sent one closes whatever it started before it ends and
    /// keeps its own record of
    /// how it ended, so when it ended the record is read, and the registration ends only if the
    /// journal shows a closure with nothing left running. A worker still running after the bound
    /// keeps the registration until its closure or until the daemon restarts, and so does one that
    /// left a process behind or whose record shows nothing; with [`WatchEnd::WhenTheWorkerEnds`]
    /// the watch has no bound and the registration ends when the worker's process has.
    pub(super) fn end_session_when_ended(
        &self,
        session_id: SessionId,
        identity: kr_protocol::identity::ProcessStartIdentity,
        sent_no_specification: bool,
        end: WatchEnd,
    ) {
        drop(self.watch_for_a_worker_to_end(session_id, identity, sent_no_specification, end));
    }

    /// The watch [`Self::end_session_when_ended`] starts, which finishes when it has ended the
    /// registration or decided not to.
    ///
    /// It looks every 200 milliseconds until the first bound of [`Self::closure_watch_bounds`].
    /// From there [`WatchEnd::AtTheBound`] gives up, and [`WatchEnd::WhenTheWorkerEnds`] goes on
    /// looking at the slow look until the kernel says the process has ended: a look that cannot
    /// tell is not an end. The task holds only the holds, the archive and the identity, so it
    /// keeps no daemon alive, and one for a worker that never ends costs one look at each slow
    /// look.
    pub(super) fn watch_for_a_worker_to_end(
        &self,
        session_id: SessionId,
        identity: kr_protocol::identity::ProcessStartIdentity,
        sent_no_specification: bool,
        end: WatchEnd,
    ) -> tokio::task::JoinHandle<()> {
        let holds = Arc::clone(self.project().service().holds());
        let (timeout, slow_look) = self.closure_watch_bounds();
        #[cfg(feature = "testing")]
        let counted = WatchCounted::begin(Arc::clone(&self.watches_over_a_worker_end));
        // The kernel says this worker's process has ended before the journal is read, so the
        // store is not a live worker's and the daemon's evidence is not asked: this look is the
        // only one, and a store held back for a busy registry would keep the registration for
        // good.
        let archive = crate::archive::ArchiveService::new(self.paths.clone());
        tokio::spawn(async move {
            #[cfg(feature = "testing")]
            let mut counted = counted;
            let deadline = tokio::time::Instant::now() + timeout;
            loop {
                let now = tokio::time::Instant::now();
                if now >= deadline {
                    if end == WatchEnd::AtTheBound {
                        return;
                    }
                    #[cfg(feature = "testing")]
                    counted.past_the_first_bound();
                }
                if matches!(
                    kr_ipc::identity::process_state(&identity),
                    kr_ipc::identity::ProcessState::Ended
                ) {
                    let left_nothing = tokio::task::spawn_blocking(move || {
                        worker_left_nothing(&archive, session_id, sent_no_specification)
                    })
                    .await
                    .unwrap_or(false);
                    if left_nothing {
                        holds.end_session(session_id);
                    }
                    return;
                }
                tokio::time::sleep(if now < deadline {
                    std::time::Duration::from_millis(200)
                } else {
                    slow_look
                })
                .await;
            }
        })
    }

    /// How many watches over a worker's end have started, how many of them have gone past their
    /// first bound, and how many have finished, so that a case waits for a state and not for a
    /// time.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn watch_phases(&self) -> WatchPhases {
        let counts = &self.watches_over_a_worker_end;
        WatchPhases {
            started: counts.started.load(std::sync::atomic::Ordering::SeqCst),
            past_the_first_bound: counts
                .past_the_first_bound
                .load(std::sync::atomic::Ordering::SeqCst),
            finished: counts.finished.load(std::sync::atomic::Ordering::SeqCst),
        }
    }
}

/// Where a watch over a worker's end stops looking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WatchEnd {
    /// At the first bound: a worker that has not ended by then keeps its registration until its
    /// closure or until the daemon restarts.
    AtTheBound,
    /// Not before the worker's process has ended: past the first bound the watch looks at the slow
    /// look, for a worker that was sent no specification and so leaves no closure behind.
    WhenTheWorkerEnds,
}

/// What [`Controller::watch_phases`] counts.
#[cfg(feature = "testing")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WatchPhases {
    /// The watches that have started.
    pub started: usize,
    /// The watches that have gone past their first bound and look at the slow look.
    pub past_the_first_bound: usize,
    /// The watches that have finished, however they ended.
    pub finished: usize,
}

/// The counts behind [`WatchPhases`].
#[cfg(feature = "testing")]
#[derive(Debug, Default)]
pub(super) struct WatchCounts {
    started: std::sync::atomic::AtomicUsize,
    past_the_first_bound: std::sync::atomic::AtomicUsize,
    finished: std::sync::atomic::AtomicUsize,
}

/// One watch's place in the counts, which it gives back as finished when it ends, however it
/// ends.
#[cfg(feature = "testing")]
struct WatchCounted {
    counts: Arc<WatchCounts>,
    past_the_first_bound: bool,
}

#[cfg(feature = "testing")]
impl WatchCounted {
    fn begin(counts: Arc<WatchCounts>) -> Self {
        counts
            .started
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self {
            counts,
            past_the_first_bound: false,
        }
    }

    /// Counts the watch once as past its first bound.
    fn past_the_first_bound(&mut self) {
        if !self.past_the_first_bound {
            self.past_the_first_bound = true;
            self.counts
                .past_the_first_bound
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

#[cfg(feature = "testing")]
impl Drop for WatchCounted {
    fn drop(&mut self) {
        self.counts
            .finished
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The session of a reservation with the directory its recorded request asks it to start in, where
/// the request can be read: no directory is the worker's own default, the root. `None` where the
/// request cannot be read, so the session cannot be placed.
fn directory_of(reservation: &crate::registry::Reservation) -> Option<(SessionId, Option<String>)> {
    let create = super::create::recorded_create(reservation.create_intent.as_deref()?).ok()?;
    Some((reservation.session_id, create.cwd.as_ref().cloned()))
}

/// The directories that live sessions ask to start in, by session, and how many of those sessions
/// have none: a session whose recorded request cannot be read is registered and has no directory
/// to be placed by.
fn directories_asked_for<'a>(
    reservations: impl IntoIterator<Item = &'a crate::registry::Reservation>,
) -> (Vec<(SessionId, Option<String>)>, usize) {
    let mut asked = Vec::new();
    let mut unreadable = 0_usize;
    for reservation in reservations {
        match directory_of(reservation) {
            Some(found) => asked.push(found),
            None => unreadable += 1,
        }
    }
    (asked, unreadable)
}

/// What the daemon says at its start about the directories that live sessions started in and that
/// it did not place, and about the live sessions whose recorded request could not be read, which
/// have no directory to be placed by (`unreadable` of them). `None` when it placed them all and
/// every request could be read.
fn unplaced_notice(
    directories: &BTreeSet<Option<String>>,
    places: &std::collections::BTreeMap<Option<String>, kr_project::holds::SessionPlace>,
    unreadable: usize,
    budget: std::time::Duration,
) -> Option<String> {
    let placed = places
        .values()
        .filter(|place| matches!(place, kr_project::holds::SessionPlace::Chain(_)))
        .count();
    let unplaced = directories.len() - placed;
    let directories_notice = (unplaced > 0).then(|| {
        format!(
            "kr-controller: {unplaced} of {} directories that live sessions started in were not \
             placed, because they did not answer within {} seconds or answered with no place, so \
             the sessions that started in them count against every capture until they close or \
             their workers end, or a later start places them",
            directories.len(),
            budget.as_secs()
        )
    });
    let requests_notice = (unreadable > 0).then(|| {
        let (sessions, they_count, they_close) = if unreadable == 1 {
            ("session", "it counts", "it closes or its worker ends")
        } else {
            ("sessions", "they count", "they close or their workers end")
        };
        format!(
            "kr-controller: {unreadable} live {sessions} with no readable request could not be \
             placed, so {they_count} against every capture until {they_close}"
        )
    });
    match (directories_notice, requests_notice) {
        (Some(directories), Some(requests)) => Some(format!("{directories}\n{requests}")),
        (notice, None) | (None, notice) => notice,
    }
}

/// Opens each of `directories` as a session's start directory and returns the place of every one
/// that answered within `budget`, which is all the time the whole set is given.
///
/// Each directory is opened on a thread of its own that nothing waits for: a thread stuck on a
/// mount that never answers is left there, so it holds neither the other directories nor the end
/// of this daemon's runtime. It holds the environment's identity and nothing else. A thread that
/// cannot be started leaves its directory without an answer. A call into a mount that does not
/// stop on a fatal signal can still keep the process from finishing its exit.
async fn places_within(
    environment_id: kr_protocol::ids::EnvironmentId,
    directories: &BTreeSet<Option<String>>,
    budget: std::time::Duration,
) -> std::collections::BTreeMap<Option<String>, kr_project::holds::SessionPlace> {
    let deadline = tokio::time::Instant::now() + budget;
    let (answers, mut arrivals) = tokio::sync::mpsc::unbounded_channel();
    let mut asked = 0_usize;
    for directory in directories {
        let (directory, answers) = (directory.clone(), answers.clone());
        let started = std::thread::Builder::new()
            .name("kr-session-place".to_owned())
            .spawn(move || {
                let place =
                    kr_project::holds::session_place_in(environment_id, directory.as_deref());
                let _ = answers.send((directory, place));
            });
        if started.is_ok() {
            asked += 1;
        }
    }
    drop(answers);
    let mut places = std::collections::BTreeMap::new();
    while places.len() < asked {
        match tokio::time::timeout_at(deadline, arrivals.recv()).await {
            Ok(Some((directory, place))) => {
                places.insert(directory, place);
            }
            Ok(None) | Err(_) => break,
        }
    }
    places
}

/// How long a closed session's registration as a writer lasts, by what its closure lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HoldAfter {
    /// The closure lists and counts nothing the session left, or only programs it started outside
    /// its job.
    Ends,
    /// It lists a process the session left running or a reason its processes were not accounted
    /// for, or counts survivors it does not list, which this host cannot follow.
    UntilTheDaemonRestarts,
    /// It lists only a worker it could not confirm ended, whom the kernel will say has.
    UntilTheWorkerEnds,
}

impl HoldAfter {
    /// What a closure record decides: survivors it counts and does not list may be anything, so
    /// they keep the registration as a listed process would.
    fn of(record: &ClosureRecord) -> Self {
        let survivors = record.survivors();
        if record.omitted().is_some_and(|omitted| omitted.other > 0)
            || survivors
                .iter()
                .any(|resource| resource.kind != UNACCOUNTED_WORKER && resource.kind != EXTERNAL)
        {
            Self::UntilTheDaemonRestarts
        } else if survivors.iter().all(|resource| resource.kind == EXTERNAL) {
            Self::Ends
        } else {
            Self::UntilTheWorkerEnds
        }
    }
}

/// Whether a worker that has ended shows that its session left nothing running: it was sent no
/// specification (`sent_no_specification`), so it started no session, or its journal holds a
/// closure that lists and counts no survivor. A worker that was sent one and kept no journal (it
/// starts its shell even when it cannot open one), a journal with no closure in it, and one that
/// cannot be looked for or read show nothing. A program the session's worker started outside the session's job is not what the
/// session left.
///
/// A journal an earlier release wrote is brought forward first, which the archive does only once
/// the kernel has said that the worker which owned it ended.
pub(super) fn worker_left_nothing(
    archive: &crate::archive::ArchiveService,
    session_id: SessionId,
    sent_no_specification: bool,
) -> bool {
    if sent_no_specification {
        return true;
    }
    archive.bring_forward(session_id);
    let journal = archive.paths().journal_database(session_id);
    if !journal.try_exists().unwrap_or(false) {
        return false;
    }
    kr_worker::journal::Journal::open_read_only(&journal)
        .ok()
        .and_then(|journal| journal.read_closure(session_id).ok().flatten())
        .is_some_and(|closure| HoldAfter::of(&closure) == HoldAfter::Ends)
}

/// Removes a worker's job on a thread that may block, since the platform is asked with commands
/// of its own, and says what it found.
///
/// `None` where the removal was not begun, because the thread it waited for ran only after
/// `not_after`, or where that thread ended without saying.
async fn retire_worker_job_aside(
    jobs: PathBuf,
    reservation_id: ReservationId,
    not_after: Option<std::time::Instant>,
) -> Option<JobRetirement> {
    tokio::task::spawn_blocking(move || {
        if not_after.is_some_and(|not_after| std::time::Instant::now() >= not_after) {
            return None;
        }
        Some(crate::supervision::retire_worker_job(&jobs, reservation_id))
    })
    .await
    .ok()
    .flatten()
}

/// The refusal for a withdrawal whose thread stopped before it answered.
fn stopped_before_withdrawing() -> ControllerError {
    ControllerError::RegistryUnavailable {
        detail: "this daemon stopped before it withdrew the invitations of a closed session"
            .to_owned(),
    }
}

/// What the daemon says at its start about the directories it did not place.
#[cfg(all(test, unix))]
mod the_notice_of_directories_that_were_not_placed {
    use std::collections::{BTreeMap, BTreeSet};

    use kr_project::holds::{SessionPlace, session_place_in};
    use kr_protocol::scalars::Nullable;
    use kr_protocol::session::SessionCreateParams;

    use super::{directories_asked_for, unplaced_notice};
    use crate::service::a_create_that_launches_nothing::create_params;

    /// A reservation of a live session that recorded `intent` as its request, and nothing else.
    fn reservation_recording(intent: Option<Vec<u8>>) -> crate::registry::Reservation {
        crate::registry::Reservation {
            reservation_id: kr_protocol::worker::ReservationId::new(kr_ipc::new_uuid()),
            actor_id: kr_protocol::ids::ActorId::new("local:1000").expect("a principal"),
            create_token: kr_ipc::new_uuid(),
            payload_digest: kr_protocol::scalars::Digest256::from_bytes([1; 32]),
            create_intent: intent,
            session_id: kr_protocol::ids::SessionId::new(kr_ipc::new_uuid()),
            display_number: kr_protocol::session::DisplayNumber::new(1),
            phase: crate::registry::LaunchPhase::Live,
            launcher_identity: None,
            claimed_key: None,
            created_at_ms: kr_protocol::scalars::TimestampMs::new(1),
        }
    }

    /// KR-REQ-14.32: of the sessions found alive at the daemon's start, those whose recorded
    /// request is missing or cannot be read are counted, since they have no directory to be
    /// placed by, and the others are asked for the directory their request names, in the order
    /// they came, with no directory for a request that names none.
    #[test]
    fn the_sessions_with_no_readable_request_are_counted_and_the_others_ask_for_their_directory() {
        let environment = kr_protocol::ids::EnvironmentId::new(kr_ipc::new_uuid());
        let recorded = |directory: Option<&str>| {
            kr_cbor::to_canonical_vec(&SessionCreateParams {
                cwd: directory.map_or_else(Nullable::null, |directory| {
                    Nullable::some(directory.to_owned())
                }),
                ..create_params(environment)
            })
            .expect("encodes")
        };
        let named = reservation_recording(Some(recorded(Some("/a/directory"))));
        let unnamed = reservation_recording(Some(recorded(None)));
        let nothing_recorded = reservation_recording(None);
        let not_a_record = reservation_recording(Some(b"not a record".to_vec()));

        let (asked, unreadable) =
            directories_asked_for([&named, &nothing_recorded, &unnamed, &not_a_record]);
        assert_eq!(unreadable, 2, "the two requests that cannot be read");
        assert_eq!(
            asked,
            [
                (named.session_id, Some("/a/directory".to_owned())),
                (unnamed.session_id, None)
            ],
            "the others, as they came"
        );

        let (asked, unreadable) = directories_asked_for([&named]);
        assert_eq!(
            (asked.len(), unreadable),
            (1, 0),
            "a readable one is not counted"
        );
        let (asked, unreadable) = directories_asked_for([&not_a_record]);
        assert_eq!(
            (asked.len(), unreadable),
            (0, 1),
            "one that cannot be read is"
        );
    }

    /// KR-REQ-14.32: a directory that answers at once without a place, as one that cannot be looked
    /// at does, is counted beside one that does not answer within the budget, and the notice is not
    /// made when every directory was placed.
    #[test]
    fn a_directory_that_answers_at_once_without_a_place_is_counted_as_one_that_does_not_answer() {
        let environment = kr_protocol::ids::EnvironmentId::new(kr_ipc::new_uuid());
        let placed = Some("/".to_owned());
        let unplaceable = Some("a/path/that/is/not/absolute".to_owned());
        let silent = Some("/a/directory/that/never/answered".to_owned());
        let answers: BTreeMap<Option<String>, SessionPlace> = [&placed, &unplaceable]
            .into_iter()
            .map(|directory| {
                (
                    directory.clone(),
                    session_place_in(environment, directory.as_deref()),
                )
            })
            .collect();
        assert!(matches!(answers[&placed], SessionPlace::Chain(_)));
        assert_eq!(answers[&unplaceable], SessionPlace::Unknown);

        let everything: BTreeSet<Option<String>> =
            [placed.clone(), unplaceable, silent].into_iter().collect();
        let budget = std::time::Duration::from_secs(5);
        let notice = unplaced_notice(&everything, &answers, 0, budget)
            .expect("two of the three directories were not placed");
        assert!(notice.contains("2 of 3"), "{notice}");
        assert!(
            notice.ends_with(
                "the sessions that started in them count against every capture until they close \
                 or their workers end, or a later start places them"
            ),
            "the words say when the count ends, for an open session and for one whose worker may \
             still run: {notice}"
        );

        let only_placed: BTreeSet<Option<String>> = [placed].into_iter().collect();
        let answers: BTreeMap<Option<String>, SessionPlace> = answers
            .into_iter()
            .filter(|(directory, _)| only_placed.contains(directory))
            .collect();
        assert_eq!(unplaced_notice(&only_placed, &answers, 0, budget), None);
    }

    /// KR-REQ-14.32: a live session whose recorded request cannot be read has no directory to be
    /// placed by and counts against every capture, so the notice counts it beside the directories
    /// that were not placed, and is made when it is the only one.
    #[test]
    fn a_session_with_no_readable_request_is_counted_in_the_notice() {
        let environment = kr_protocol::ids::EnvironmentId::new(kr_ipc::new_uuid());
        let budget = std::time::Duration::from_secs(5);
        let placed = Some("/".to_owned());
        let unplaceable = Some("a/path/that/is/not/absolute".to_owned());
        let answers: BTreeMap<Option<String>, SessionPlace> = [&placed, &unplaceable]
            .into_iter()
            .map(|directory| {
                (
                    directory.clone(),
                    session_place_in(environment, directory.as_deref()),
                )
            })
            .collect();

        let only_placed: BTreeSet<Option<String>> = [placed.clone()].into_iter().collect();
        let placed_answers: BTreeMap<Option<String>, SessionPlace> = answers
            .iter()
            .filter(|(directory, _)| only_placed.contains(*directory))
            .map(|(directory, place)| (directory.clone(), place.clone()))
            .collect();
        let Some(alone) = unplaced_notice(&only_placed, &placed_answers, 1, budget) else {
            panic!("one session has no readable request, though every directory was placed");
        };
        assert_eq!(
            alone,
            "kr-controller: 1 live session with no readable request could not be placed, so it \
             counts against every capture until it closes or its worker ends",
            "one session, and no directory was left unplaced"
        );

        let both: BTreeSet<Option<String>> = [placed, unplaceable].into_iter().collect();
        let notice = unplaced_notice(&both, &answers, 2, budget)
            .expect("a directory was not placed and two sessions have no request");
        assert!(notice.contains("1 of 2"), "{notice}");
        assert_eq!(
            notice.lines().last(),
            Some(
                "kr-controller: 2 live sessions with no readable request could not be placed, so \
                 they count against every capture until they close or their workers end"
            ),
            "the many sessions are told after the directories: {notice}"
        );
        assert_eq!(
            unplaced_notice(&only_placed, &placed_answers, 0, budget),
            None,
            "nothing is left that counts against a capture without being said"
        );
    }
}

/// Which closures release a session's registration: the decision, apart from the registry it acts
/// on.
#[cfg(test)]
mod a_closure_that_lists_an_external_program {
    use kr_protocol::ids::SessionId;
    use kr_protocol::session::{ClosureOmission, ClosureRecord, OmissionReason, SurvivingResource};

    use super::{EXTERNAL, HoldAfter, UNACCOUNTED_WORKER};
    use crate::service::a_migration_and_a_recovery_of_one_session::closure_of;

    fn listing(kinds: &[&str]) -> ClosureRecord {
        ClosureRecord {
            surviving: kinds
                .iter()
                .map(|kind| SurvivingResource {
                    kind: (*kind).to_owned(),
                    detail: "a detail".to_owned(),
                })
                .collect(),
            ..closure_of(SessionId::new(kr_ipc::new_uuid()))
        }
    }

    /// KR-REQ-07.63: a program started outside the session's job is not the session's, so a closure
    /// that lists only such programs releases the registration as one that lists nothing does, and
    /// one that lists another survivor, or counts survivors it does not list, keeps what that
    /// survivor keeps.
    #[test]
    fn an_external_program_alone_keeps_no_registration_and_beside_another_survivor_changes_nothing()
    {
        assert_eq!(HoldAfter::of(&listing(&[])), HoldAfter::Ends);
        assert_eq!(HoldAfter::of(&listing(&[EXTERNAL])), HoldAfter::Ends);
        assert_eq!(
            HoldAfter::of(&listing(&[EXTERNAL, EXTERNAL])),
            HoldAfter::Ends
        );
        assert_eq!(
            HoldAfter::of(&listing(&[EXTERNAL, UNACCOUNTED_WORKER])),
            HoldAfter::UntilTheWorkerEnds,
            "a worker that was not confirmed gone is still waited for"
        );
        assert_eq!(
            HoldAfter::of(&listing(&[EXTERNAL, "process"])),
            HoldAfter::UntilTheDaemonRestarts,
            "a process the session left running is still held"
        );
        assert_eq!(
            HoldAfter::of(&listing(&["left_for_a_daemon"])),
            HoldAfter::UntilTheDaemonRestarts
        );
        let mut counting = listing(&[EXTERNAL]);
        counting.surviving.push(
            ClosureOmission {
                ended: 0,
                other: 1,
                reason: OmissionReason::Budget,
            }
            .entry(),
        );
        assert_eq!(
            HoldAfter::of(&counting),
            HoldAfter::UntilTheDaemonRestarts,
            "a survivor the record counts and does not list may be anything"
        );
    }
}
