//! The workers this daemon knows: the directory, the one connection to each, a read from one.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use kr_ipc::client::BoundLink;
use kr_protocol::actor::ActorEnvelope;
use kr_protocol::envelope::ParamsValue;
use kr_protocol::error::ProtocolError;
use kr_protocol::grant::HistoryScope;
use kr_protocol::ids::SessionId;
use kr_protocol::method::Method;
use kr_protocol::scalars::{Nullable, U64};
use kr_protocol::session::{SessionReadParams, SessionReadResult, SessionSummary};
use kr_protocol::wire::WireMessage;
use kr_transport::lease::WorkerBinding;

use crate::directory::{KnownWorker, Reconnect};
use crate::error::{ControllerError, Result};
use crate::service::net::proxy::{Purpose, WorkerProxy};

use super::Controller;
use super::recovery::ReservationHold;

/// The resource kind a closure uses to say its worker was never confirmed gone.
///
/// A closure removes the registry's worker row and retires the published descriptor, so after it
/// is written those two can no longer say whether anything is still there. This is what does: a
/// session closed on a boot record the platform would not corroborate lists its worker here
/// rather than among the processes it terminated, and every read and migration asks for it.
pub(super) const UNACCOUNTED_WORKER: &str = "unaccounted_worker";

/// How long the daemon waits for one worker to answer before it reports that worker as pending.
///
/// Section 9: waiting is not completion. A worker that will not answer is `pending`, and the only
/// way to make it complete is an acknowledgement or a confirmed ending, so the wait has a bound and
/// the report goes out without it.
pub(super) const WORKER_EXCHANGE: std::time::Duration = std::time::Duration::from_secs(5);

/// How long a read of a session waits for its worker over the daemon's read link, from the wait
/// for the link's slot to the end of the answer.
///
/// The read link is a proxy of its own, so no exchange of the authority link holds it up; what
/// the bound covers is the worker's own wait: a presentation it decides at a dispatch boundary
/// that a close holds, or an answer it does not give. A first value, which holds until the bounds
/// are measured.
pub(super) const READ_LINK_BOUND: std::time::Duration = WORKER_EXCHANGE;

/// How long making a worker known waits for it to be told what the host's local owner may do. A
/// worker this daemon launched holds its local owner to the lease until it is told, so waiting
/// longer protects nothing; the publisher tells it when it can.
const TELL_BEFORE_PUBLISHING: std::time::Duration = std::time::Duration::from_secs(2);

/// A read the host admitted for a caller, as it goes to one worker over the read link
/// ([`Controller::forwarded_over_the_read_link`]): the method and its parameters, and what the
/// worker needs to answer as that caller and no one else.
pub(crate) struct ForwardedCall<'a, P: ?Sized> {
    /// The method asked.
    pub(crate) method: Method,
    /// Its parameters, written under the level of the link the read goes over.
    pub(crate) params: &'a P,
    /// The actor the host verified, with the ingress it arrived on.
    pub(crate) actor: &'a ActorEnvelope,
    /// When the actor's authority runs out, on the machine's own continuous clock; null for one
    /// that does not expire.
    pub(crate) authority_deadline_boot_ms: Nullable<U64>,
    /// The history scope of the grant the read was decided under.
    pub(crate) history: Option<&'a HistoryScope>,
}

impl<P: serde::Serialize + Sync + ?Sized> ForwardedCall<'_, P> {
    async fn send_over(
        &self,
        link: &mut BoundLink,
    ) -> kr_ipc::Result<std::result::Result<ParamsValue, ProtocolError>> {
        link.forwarded_read(
            self.method,
            self.params,
            self.actor,
            self.authority_deadline_boot_ms,
            self.history,
        )
        .await
    }
}

/// The methods that go over the forwarded read path. A method is listed only after its worker's
/// handler was read: a second arrival of it changes nothing and leaves nothing on the connection.
pub(crate) const FORWARDED_READS: &[Method] = &[Method::SessionGlance];

/// Whether an exchange over a read link ended with an error after which a read that used a kept
/// link is sent once more on a fresh one: the peer closed, a frame was cut short, or the client
/// gave a socket error (a failure of the stream; its bound on held frames; a refusal of the
/// caller's account that a socket error carries). A refusal of the link, an answer to another
/// request and a frame that cannot be read are the worker's words, and a read is not sent again
/// for them.
fn failed_in_transport(error: &kr_ipc::IpcError) -> bool {
    matches!(
        error,
        kr_ipc::IpcError::PeerClosed
            | kr_ipc::IpcError::TruncatedFrame { .. }
            | kr_ipc::IpcError::Socket { .. }
    )
}

/// This daemon's link to one worker, taken out of its slot for the work its holder does over it.
///
/// The link goes back into the slot only when that work ended whole ([`Self::give_back`]), which is
/// when no answer is still on its way over it and the worker's control path is as it was. Dropped
/// any other way, because opening it failed, an exchange over it failed or ran out of time, or the
/// future that held it was abandoned part way, it is closed instead, and the worker's lease stops
/// renewing with it: an answer may still be on its way, the next caller would read it as its own,
/// and the control path the lease rests on is not one this daemon can vouch for. That is done while
/// the slot is still held, so the next caller finds the path given up already.
///
/// It is the path in force when the link was taken that is given up. A path bound since, by an
/// announcement of an authority revision that waited for the slot, is not this link's to lose; one
/// bound before, by an announcement that queued for the slot behind this link's holder, is given up
/// with it, and that announcement's acknowledgement is then refused, so the worker stays pending
/// until the next one.
///
/// A wait for the slot that runs out holds nothing and so gives nothing up: it is not a failure of
/// the link, only of the wait. The daemon is held only weakly, so a daemon let go while a link is
/// out is not kept alive by it.
pub(crate) struct WorkerLink {
    daemon: Weak<Controller>,
    session_id: SessionId,
    /// The control path the worker was on when the slot was taken.
    binding: WorkerBinding,
    /// The link, out of the slot. It is declared before `slot`, so it is closed before the slot is
    /// released.
    client: Option<BoundLink>,
    /// Whether the link went back whole, or was never put at risk.
    returned: bool,
    /// The slot, held from taking the link until the link is dropped.
    slot: tokio::sync::OwnedMutexGuard<Option<BoundLink>>,
}

/// The opening of this daemon's link to one worker, which outlives the caller that began it.
#[derive(Default)]
pub(crate) struct Opening {
    /// The task that opens the link, while it is under way and after it has ended until a caller
    /// has taken what it came to.
    task: tokio::sync::Mutex<Option<OpenTask>>,
    /// Whether the task is still running: from the presentation, through the worker's decision of
    /// it, to the end of what the task does with the connection after (the description of the
    /// session, or the first exchange of a link).
    running: Arc<AtomicBool>,
}

/// What a worker answered to a challenge against the key this daemon holds for it: its proof, its
/// own description of its session where it gave one, the level it speaks at and the release it states. Recovery adopts a
/// worker on it.
pub(super) type Challenged = (
    kr_protocol::worker::WorkerVerifyProof,
    Option<SessionSummary>,
    kr_protocol::retained::Level,
    Option<kr_protocol::update::ReleaseName>,
);

/// What the task of an opening came to.
enum Opened {
    /// This daemon's link to the worker, presented and told what the host's local owner may do.
    Link(BoundLink),
    /// The worker's answer to a recovery's challenge, which presents the generation as a link does.
    Challenged(Challenged),
}

/// What an opening's task presents to the worker.
enum Presentation {
    /// A link to a worker the directory lists.
    Link(KnownWorker),
    /// A challenge against the key this daemon holds, for a worker it has not reached.
    Challenge {
        endpoint: kr_ipc::paths::Endpoint,
        worker_public_key: kr_protocol::scalars::AuthorisationKey,
        session_id: SessionId,
    },
}

/// The task that opens a link, or challenges a worker, ended with the opening that owns it. One
/// opening has one such task at a time, whichever of the two it is, so the doors that go through
/// the table of openings (a link, an ask, a recovery's challenge) never present to one worker
/// twice at once. What presents outside the table (the start's reading of the published
/// descriptors, and the connections that take a role of their own) is not counted by it.
struct OpenTask {
    handle: tokio::task::JoinHandle<Result<Opened>>,
    /// Whether it is a recovery's challenge, whose answer a caller that wants a link has no use for.
    challenge: bool,
}

impl Drop for OpenTask {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// Says the task that opens a link has ended, however it ended.
struct OpeningEnds(Arc<AtomicBool>);

impl Drop for OpeningEnds {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl WorkerLink {
    /// The link, for the exchange. It was opened when the slot was empty.
    pub(crate) fn client(&mut self) -> &mut BoundLink {
        self.client.as_mut().expect("the link is out of its slot")
    }

    /// Whether this link still holds the connection it was taken with, which is so until it goes
    /// back into the slot.
    #[cfg(test)]
    pub(crate) const fn holds_the_connection(&self) -> bool {
        self.client.is_some()
    }

    /// Puts the link back into the slot, because the work it was taken for ended whole: an
    /// answer, including a refusal, that was read to its end. The slot stays held, so what the
    /// holder still has to do in order, such as recording what the worker said, is done before the
    /// next caller has the link; and the link is no longer at risk, so a holder dropped from here
    /// gives nothing up.
    pub(crate) fn give_back(&mut self) {
        *self.slot = self.client.take();
        self.returned = true;
    }
}

impl Drop for WorkerLink {
    fn drop(&mut self) {
        if self.returned {
            return;
        }
        if let Some(daemon) = self.daemon.upgrade() {
            daemon.leases.stop_renewal(self.session_id, self.binding);
        }
    }
}

impl std::fmt::Debug for WorkerLink {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WorkerLink")
            .field("session_id", &self.session_id)
            .field("binding", &self.binding)
            .field("returned", &self.returned)
            .finish_non_exhaustive()
    }
}

impl Controller {
    /// Returns what a worker needs to accept this daemon's authority.
    pub(super) fn reconnect(&self) -> Reconnect<'_> {
        Reconnect {
            identity: &self.identity,
            generation: self.generation,
            boot_identity: &self.boot_identity,
            build_id: &self.build_id,
        }
    }

    /// Publishes a verified worker's descriptor and makes this daemon hold the worker: it goes in
    /// the directory, with its own description of its session where this daemon has one
    /// (`Directory::insert`), in the set of workers the plugin admissions wait for, and its
    /// attention sources and its description are read. Nothing is done for a worker whose session
    /// has closed.
    ///
    /// The one place a running daemon makes a worker known (a start restores the workers it finds
    /// from the registry's rows and the descriptors on disk), and what this daemon holds of it is
    /// made in a section that holds the registry's lock and has found no closure. That is the lock
    /// a closure is recorded under, and the closure's own tidying takes the worker out of all of
    /// this after it, so a worker is either made known before its closure and removed by it, or the
    /// closure is seen here and nothing is made: a closure that lands between a worker's row being
    /// written and its publication cannot leave a closed session's worker in the directory, on the
    /// disk or in the admissions' set for as long as the daemon runs.
    ///
    /// The descriptor is written before that section, not in it. The write is a durable one that
    /// waits for the disk, and where a rename is refused for a moment it is tried again for seconds,
    /// while every request that is admitted waits for the registry's lock. A closure that lands
    /// while it is written has its own tidying remove a descriptor that may not yet be there, so the
    /// section that finds the closure removes it again. All of it runs on a task of its own that the
    /// caller awaits, as a closure's tidying does: a request that stops waiting after the descriptor
    /// is written must not leave one for a session whose closure has finished, and nothing would
    /// remove it.
    ///
    /// The reservation the worker was started for (`held`, which the caller holds) is shared with
    /// that task, and is given back when the last of the two lets go of it: the publication's end,
    /// where the request stopped waiting before. A look at the reservation presents a generation
    /// token to the worker, and one presented while the worker is being made known fences the
    /// connections it begins to open, so a look that came after a request stopped waiting would
    /// otherwise overlap the publication that request left running.
    ///
    /// # Errors
    ///
    /// Returns an error when the registry cannot be read or the descriptor cannot be published.
    pub(super) async fn publish_worker(
        &self,
        worker: KnownWorker,
        described: Option<SessionSummary>,
        held: &ReservationHold,
    ) -> Result<()> {
        let Some(daemon) = self.me.upgrade() else {
            return self.make_worker_known(worker, described).await;
        };
        let held = held.clone();
        match tokio::spawn(async move {
            let _held = held;
            daemon.make_worker_known(worker, described).await
        })
        .await
        {
            Ok(published) => published,
            Err(ended) if ended.is_panic() => std::panic::resume_unwind(ended.into_panic()),
            Err(_) => Err(ControllerError::supervision(
                "this daemon stopped before it finished making a worker known",
            )),
        }
    }

    async fn make_worker_known(
        &self,
        worker: KnownWorker,
        described: Option<SessionSummary>,
    ) -> Result<()> {
        let session_id = worker.descriptor.session_id;
        // Told what the host's local owner may do before anything can find it. The worker has a
        // registry row by now, so every barrier from here on counts it; opening the link tells it
        // and tells it again until what it acknowledged is what is in force, so a worker is not
        // visible on a bound a restriction that committed meanwhile has already replaced. A
        // restriction that commits after this reaches it through the barrier. A worker that
        // cannot be reached yet is published all the same: one this daemon launched holds its
        // local owner to the lease until it is told, and the publisher tells it when it can.
        let _ = tokio::time::timeout(TELL_BEFORE_PUBLISHING, self.open_worker(&worker)).await;
        #[cfg(test)]
        self.before_a_worker_is_made_known.wait().await;
        // Whether it was written is looked at once the closure has been: a write that fails after
        // the file has its name (the directory's flush) leaves a descriptor all the same.
        let published = self.write_descriptor(&worker).await;
        #[cfg(test)]
        if self.stops_at(super::StopPoint::AfterADescriptorIsWritten) {
            return Err(Self::stopped(super::StopPoint::AfterADescriptorIsWritten));
        }
        let registry = self.registry.lock().await;
        if registry.closure(session_id)?.is_some() {
            drop(registry);
            self.forget_opening(session_id);
            self.retire_descriptor(session_id)?;
            return Ok(());
        }
        published?;
        // A recorded or adopted worker answers rounds of plugin admissions on its own endpoint from
        // here on, and is sent one at once.
        self.plugin_bridge.recorded(
            worker.descriptor.session_id,
            worker.descriptor.process_start_identity.clone(),
        );
        self.directory
            .lock()
            .await
            .insert(worker.clone(), described);
        // A worker that has joined the directory is owed what the host's local owner may do, and
        // the publisher, which waits for long once every worker has it, is told so.
        self.local_access.wake();
        // Still in the section: a closure's tidying stops what these start, and it begins only once
        // the registry is let go, so none of it can be begun after it has been stopped.
        self.attention.watch(self.attention_reach(), worker.clone());
        self.describe_worker(&worker);
        self.admissions_due();
        drop(registry);
        Ok(())
    }

    /// Writes a worker's descriptor, on a thread that may block: the write waits for the disk twice
    /// and, where a rename is refused for a moment, tries again for seconds, which a thread that
    /// serves every other client of this daemon must not spend.
    ///
    /// The thread keeps the daemon until the write has ended. A write that was begun is finished
    /// whatever becomes of the task that waits for it, and the environment's lock goes with the
    /// daemon: a write that went on after the daemon had let the environment go could leave a
    /// descriptor beside a closure after the next daemon's start had looked for one. A daemon that
    /// is already being let go writes on the thread it is on, which it keeps until the write ends.
    pub(super) async fn write_descriptor(&self, worker: &KnownWorker) -> Result<()> {
        let Some(daemon) = self.me.upgrade() else {
            return Ok(kr_ipc::descriptor::publish_for(
                worker.level,
                &self.paths,
                &worker.descriptor,
            )?);
        };
        let descriptor = worker.descriptor.clone();
        let level = worker.level;
        tokio::task::spawn_blocking(move || {
            #[cfg(test)]
            daemon.before_a_descriptor_is_written.wait();
            kr_ipc::descriptor::publish_for(level, &daemon.paths, &descriptor)
        })
        .await
        .map_err(|_| {
            ControllerError::supervision("the thread that writes a descriptor did not finish")
        })?
        .map_err(ControllerError::from)
    }

    /// Removes a session's published descriptor, which a closed session has none of.
    ///
    /// # Errors
    ///
    /// Returns an error when the file exists and cannot be removed.
    pub(super) fn retire_descriptor(&self, session_id: SessionId) -> Result<()> {
        #[cfg(test)]
        if self.stops_at(super::StopPoint::AtADescriptorsRetirement) {
            return Err(Self::stopped(super::StopPoint::AtADescriptorsRetirement));
        }
        Ok(kr_ipc::descriptor::retire(&self.paths, session_id)?)
    }

    /// The workers the directory holds.
    pub(super) async fn directory_workers(&self) -> Vec<KnownWorker> {
        self.directory.lock().await.iter().cloned().collect()
    }

    /// Keeps the workers whose sessions have no closure, for a caller that holds the registry's
    /// lock (`registry`) and begins on what it keeps before it lets that go.
    ///
    /// A closure is recorded under that lock, and its worker leaves the directory afterwards, on a
    /// task of its own. A caller that copies the directory and then acts without the lock can act on
    /// a worker that task has already tidied away. One that holds the lock acts on workers whose
    /// tidying is still to come, and that tidying undoes what the caller did.
    ///
    /// # Errors
    ///
    /// Returns an error when the registry cannot be read.
    pub(super) fn without_a_closure(
        registry: &crate::registry::Registry,
        workers: Vec<KnownWorker>,
    ) -> Result<Vec<KnownWorker>> {
        let mut open = Vec::with_capacity(workers.len());
        for worker in workers {
            if registry.closure(worker.descriptor.session_id)?.is_none() {
                open.push(worker);
            }
        }
        Ok(open)
    }

    /// Makes this daemon hold a link a remote connection has opened to a session's worker, unless
    /// the session has closed.
    ///
    /// The worker was read from the directory before the link was opened, and a closure can have
    /// landed since. The directory is read again, with its lock kept while the link is entered in
    /// the table the closure ends links from. A link entered before the closure takes the worker out
    /// of the directory is ended by the closure; one that comes after finds the worker gone, and is
    /// closed and refused. A link that carries a close is not entered ([`Purpose::Close`]) and is
    /// refused in the same way.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::UnknownSession`] when the directory no longer holds the worker.
    pub(super) async fn hold_proxy(
        &self,
        proxy: &Arc<WorkerProxy>,
        purpose: Purpose,
    ) -> Result<()> {
        let session_id = proxy.session_id();
        let directory = self.directory.lock().await;
        if directory.get(session_id).is_none() {
            drop(directory);
            proxy.close();
            return Err(ControllerError::UnknownSession {
                session: session_id.to_string(),
            });
        }
        if purpose == Purpose::Attachment {
            let mut proxies = self
                .proxies
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let held = proxies.entry(session_id).or_default();
            held.retain(|link| link.strong_count() > 0);
            held.push(Arc::downgrade(proxy));
        }
        drop(directory);
        Ok(())
    }

    /// Ends every link remote connections hold to a closed session's worker. Called once the
    /// closure has taken the worker out of the directory, which is what makes the links entered
    /// before it all the links there will be ([`Self::hold_proxy`]).
    pub(super) fn end_proxies_of(&self, session_id: SessionId) {
        let held = self
            .proxies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&session_id)
            .unwrap_or_default();
        for proxy in held.iter().filter_map(std::sync::Weak::upgrade) {
            proxy.close();
        }
    }

    /// Reads a session from its worker, optionally giving the worker a bounded moment to answer.
    ///
    /// The bound belongs here rather than around the call. A request abandoned from outside would
    /// leave this connection with an answer nobody read, and the next caller to use it would take
    /// that answer for its own; ending the connection is the only way to abandon a request on it,
    /// and that can only be done from inside, while its guard is still held.
    ///
    /// One deadline covers both halves. Waiting for the connection and waiting for the answer are
    /// two waits on one worker, and giving each the whole patience would let a worker take twice
    /// what its caller allowed, which is what a caller dividing a budget between workers is
    /// counting on it not doing.
    pub(super) async fn read_from_worker_within(
        &self,
        worker: &KnownWorker,
        patience: Option<std::time::Duration>,
    ) -> Result<SessionReadResult> {
        let deadline = patience.map(|patience| tokio::time::Instant::now() + patience);
        let mut link = match deadline {
            Some(deadline) => tokio::time::timeout_at(deadline, self.worker_client(worker))
                .await
                .map_err(|_| {
                    ControllerError::supervision("the worker's connection was busy for too long")
                })??,
            None => self.worker_client(worker).await?,
        };
        let params = SessionReadParams {
            session_id: worker.descriptor.session_id,
        };
        let asked = link.client().request(Method::SessionRead, &params);
        let result = match deadline {
            Some(deadline) => match tokio::time::timeout_at(deadline, asked).await {
                Ok(result) => result,
                // The request was abandoned, so this connection has an answer nobody will read.
                // The link goes with it, not back to the slot: the next call opens a new one.
                Err(_) => {
                    return Err(ControllerError::supervision(
                        "the worker did not answer in time",
                    ));
                }
            },
            None => asked.await,
        };
        // A transport failure ends this connection. The next call opens a new one and presents the
        // generation again rather than writing into a socket that is gone, and renewal stops with
        // the path rather than outliving it: the link is dropped, which does both. An answer
        // that is a refusal is a whole exchange, and the link goes back.
        let result = result?;
        let level = link.client().level();
        link.give_back();
        let read = match result {
            Ok(value) => level
                .decode_value::<SessionReadResult>(&value)
                .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?,
            Err(error) => return Err(ControllerError::InvalidArgument(error.to_string())),
        };
        // Kept for the moment this worker can no longer be asked (`Directory::ending`), while the
        // slot is still held: every exchange with this worker runs over it in turn, so what the
        // worker said is kept in the order it said it.
        self.directory
            .lock()
            .await
            .heard(worker.descriptor.session_id, &read.session);
        drop(link);
        Ok(read)
    }

    /// Reads a session from its worker over this daemon's read link, within `patience` in all.
    ///
    /// The read link is a proxy of its own, in a slot of its own ([`Controller::read_links`]): a
    /// close, a write or any other exchange over the authority link holds that link's slot and the
    /// worker's dispatch boundary, and a read that waited for either would wait as long as the
    /// close does. This one waits for neither, and the worker answers it at once with the state
    /// its domain holds. It sends no frame that tells the worker what its local owner may do: that
    /// is the authority link's, and the worker refuses it from a proxy.
    ///
    /// One deadline covers the wait for the slot, the opening of the link and the exchange, which
    /// are waits on one worker. The link is taken out of its slot for the exchange and goes back
    /// only when an answer was read to its end, so a read that ran out of time, or whose future was
    /// dropped, leaves the slot empty and the link closed: an answer still on its way would be
    /// taken for the next read's own. A link that came out of the slot and fails with an error that
    /// `failed_in_transport` names is closed, and one fresh link is opened for the read inside the
    /// same deadline. Any other failure of the exchange ends the link and is the read's.
    pub(super) async fn read_over_the_read_link(
        self: &Arc<Self>,
        worker: &KnownWorker,
        patience: std::time::Duration,
    ) -> Result<SessionReadResult> {
        let session_id = worker.descriptor.session_id;
        let deadline = tokio::time::Instant::now() + patience;
        tokio::time::timeout_at(deadline, async {
            let mut slot = self.read_slot_of(session_id).await?.lock_owned().await;
            let params = SessionReadParams { session_id };
            let (mut link, from_slot) = match slot.take() {
                Some(link) => (link, true),
                None => (self.open_read_link(worker).await?, false),
            };
            let mut answered = link.request(Method::SessionRead, &params).await;
            if from_slot && answered.as_ref().is_err_and(failed_in_transport) {
                // The old link is closed before the new one is opened.
                drop(link);
                link = self.open_read_link(worker).await?;
                answered = link.request(Method::SessionRead, &params).await;
            }
            // A transport failure ends the link, and so does a refusal: it is dropped here, and the
            // next read opens another and presents the generation again.
            let value =
                answered?.map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
            let read = link
                .level()
                .decode_value::<SessionReadResult>(&value)
                .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
            // Kept for the moment this worker can no longer be asked (`Directory::ending`), while
            // the slot is still held, so that what the worker said is kept in the order it said it.
            self.directory.lock().await.heard(session_id, &read.session);
            *slot = Some(link);
            Ok(read)
        })
        .await
        .map_err(|_| ControllerError::supervision("the worker did not answer the read in time"))?
    }

    /// Passes a read the host admitted for a caller to a worker over this daemon's read link, within
    /// `patience` in all, and returns what the worker answered as the type `R`.
    ///
    /// It is [`Self::read_over_the_read_link`] for a read that is the caller's own: the frame
    /// carries the actor, the instant the actor's authority runs out and the history scope of the
    /// grant the read was decided under, and the worker answers as that caller and no one else.
    /// The link is taken out of its slot for the exchange under one deadline, which covers the wait
    /// for the slot, the opening of the link and the exchange.
    ///
    /// Only the methods that `FORWARDED_READS` lists go over this path, because a worker can be
    /// sent one request twice (after a cut answer, after a peer that closed once it had read the
    /// request, after a socket error that came after the write), and a second arrival must change
    /// nothing. A call whose method is not listed is refused first, with no slot, no link and no
    /// write. The deadline ends the read with no second send.
    ///
    /// The level comes next: a worker whose level cannot read the parameters is sent nothing, and
    /// takes no slot and no link. `still_admitted` is asked immediately before each write, the
    /// retry on an old link included, and its refusal is the read's: nothing is sent after it. It
    /// is a saving. It stops a request from leaving after the caller's authority moved; the guards
    /// are the worker's own test of the authority's deadline, the host's decision after the answer
    /// and the write of the answer to the caller.
    ///
    /// What the link does after each end:
    ///
    /// - An answer read to its end, a worker's refusal among them, is a whole exchange: the link
    ///   goes back to its slot.
    /// - A time-out, or the future dropped part way, leaves the slot empty and the link closed, so
    ///   that an answer still on its way can never be taken for the next read's own.
    /// - A transport error (the peer closed, a frame cut short, a failed socket) ends the link.
    ///   Only when the link came from the slot, so that the worker or the path may have ended it
    ///   since, the old link is closed, one fresh link is opened and the read is sent again, inside
    ///   the same deadline. A fresh link that fails is not tried again.
    /// - Any other failure of the exchange (the refusal of a fenced link, an answer to another
    ///   request, a frame that cannot be read) ends the link and is the read's failure, with no
    ///   second link and no second write.
    /// - An answer that does not read as `R` ends the link.
    pub(crate) async fn forwarded_over_the_read_link<P, R>(
        self: &Arc<Self>,
        worker: &KnownWorker,
        call: &ForwardedCall<'_, P>,
        still_admitted: &(dyn Fn() -> Result<()> + Sync),
        patience: std::time::Duration,
    ) -> Result<R>
    where
        P: serde::Serialize + Sync + ?Sized,
        R: WireMessage,
    {
        // A worker can be sent one forwarded request twice: after an answer that was cut, after a
        // peer that closed once it had read the request, and after a socket error that came after
        // the write. So only a listed method goes over this path, and any other call is refused
        // before a link is opened or a byte is written.
        if !FORWARDED_READS.contains(&call.method) {
            return Err(ControllerError::InvalidArgument(format!(
                "{} does not go over the read link",
                call.method.entry().name
            )));
        }
        worker
            .level
            .encode_params(call.method, call.params)
            .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        let session_id = worker.descriptor.session_id;
        let deadline = tokio::time::Instant::now() + patience;
        tokio::time::timeout_at(deadline, async {
            let mut slot = self.read_slot_of(session_id).await?.lock_owned().await;
            let (mut link, from_slot) = match slot.take() {
                Some(link) => (link, true),
                None => (self.open_read_link(worker).await?, false),
            };
            still_admitted()?;
            let mut answered = call.send_over(&mut link).await;
            if from_slot && answered.as_ref().is_err_and(failed_in_transport) {
                // The old link is closed before the new one is opened.
                drop(link);
                link = self.open_read_link(worker).await?;
                still_admitted()?;
                answered = call.send_over(&mut link).await;
            }
            // A transport failure ends the link: it is dropped here, with the slot empty.
            let value = match answered? {
                Ok(value) => value,
                // A refusal read to its end is a whole exchange, and the link goes back.
                Err(refusal) => {
                    *slot = Some(link);
                    return Err(ControllerError::InvalidArgument(refusal.to_string()));
                }
            };
            let read = link
                .level()
                .decode_value::<R>(&value)
                .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
            *slot = Some(link);
            Ok(read)
        })
        .await
        .map_err(|_| ControllerError::supervision("the worker did not answer the read in time"))?
    }

    /// The worker this daemon holds for a session, as the directory has it now.
    pub(crate) async fn known_worker(&self, session_id: SessionId) -> Option<KnownWorker> {
        self.directory.lock().await.get(session_id).cloned()
    }

    /// The slot of this daemon's read link to a worker, made for a worker the directory holds, with
    /// the directory's lock kept while it is made, as for the authority link
    /// ([`Self::worker_client`]): a closure takes the worker out of the directory and then out of
    /// the table, so a read that found the directory without the worker makes no slot.
    async fn read_slot_of(
        &self,
        session_id: SessionId,
    ) -> Result<Arc<tokio::sync::Mutex<Option<BoundLink>>>> {
        let directory = self.directory.lock().await;
        if directory.get(session_id).is_none() {
            return Err(ControllerError::UnknownSession {
                session: session_id.to_string(),
            });
        }
        let slot = Arc::clone(
            self.read_links
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entry(session_id)
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(None))),
        );
        drop(directory);
        Ok(slot)
    }

    /// Opens this daemon's read link to a worker.
    ///
    /// The one retry below, for a worker that says a later connection of the role holds its
    /// place, as `open_worker_displaced_once` does for the authority link, cannot run today. The
    /// worker keeps no order record for the proxy role, so it never answers a proxy's presentation
    /// with that text, and two reads never open this link at once, because a read holds the slot
    /// across the open.
    async fn open_read_link(self: &Arc<Self>, worker: &KnownWorker) -> Result<BoundLink> {
        match WorkerProxy::open_read_link(self, worker).await {
            Err(error) if is_displaced_by_a_later_connection(&error) => {
                WorkerProxy::open_read_link(self, worker).await
            }
            opened => opened,
        }
    }

    /// Returns this daemon's one connection to a worker, opening it if there is none.
    ///
    /// The slot is held for as long as the link is, so two operations against one worker run in
    /// order rather than racing each other's authority. A wait for the slot is the caller's to
    /// bound, and one that runs out gives up nothing ([`WorkerLink`]); a link that cannot be opened
    /// is a failure of the path, and the worker's lease stops renewing with it.
    pub(super) async fn worker_client(&self, worker: &KnownWorker) -> Result<WorkerLink> {
        let session_id = worker.descriptor.session_id;
        let slot = {
            // A slot is made only for a worker the directory holds, with the directory's lock kept
            // while it is made. A closure takes the worker out of the directory and then out of the
            // table, so a caller that took the worker before the closure and asks for its
            // connection after it finds the directory without it and makes no slot, and one that
            // is before it has its slot taken out with the worker.
            let directory = self.directory.lock().await;
            if directory.get(session_id).is_none() {
                return Err(ControllerError::UnknownSession {
                    session: session_id.to_string(),
                });
            }
            let mut connections = self.connections.lock().await;
            Arc::clone(
                connections
                    .entry(session_id)
                    .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(None))),
            )
        }
        .lock_owned()
        .await;
        let mut slot = slot;
        let mut link = WorkerLink {
            daemon: self.me.clone(),
            session_id,
            binding: self.leases.binding(session_id),
            client: slot.take(),
            returned: false,
            slot,
        };
        if link.client.is_none() {
            link.client = Some(self.open_worker(worker).await?);
        }
        Ok(link)
    }

    /// Returns this daemon's connection to a worker as it stands in `slot`, for a caller that
    /// writes over a link that exists and would not open one: nothing when the slot holds none.
    ///
    /// The slot is the one `slot` holds, taken by the caller, and the link carries the binding the
    /// worker's control path is on now, so what is given up with it is that path.
    pub(super) fn link_in(
        &self,
        session_id: SessionId,
        mut slot: tokio::sync::OwnedMutexGuard<Option<BoundLink>>,
    ) -> Option<WorkerLink> {
        let client = slot.take()?;
        Some(WorkerLink {
            daemon: self.me.clone(),
            session_id,
            binding: self.leases.binding(session_id),
            client: Some(client),
            returned: false,
            slot,
        })
    }

    /// Returns this daemon's one connection to the worker of one session.
    ///
    /// The directory is what says where that worker is. A session the directory does not list has
    /// no connection to open, which is a worker this daemon has not reached rather than an error
    /// about the session.
    pub(super) async fn worker_client_of(&self, session_id: SessionId) -> Result<WorkerLink> {
        let worker = self.directory.lock().await.get(session_id).cloned();
        let worker = worker.ok_or_else(|| ControllerError::UnknownSession {
            session: session_id.to_string(),
        })?;
        self.worker_client(&worker).await
    }

    /// Opens this daemon's link to a worker, or waits for the opening that is already under way.
    ///
    /// A worker decides the presentation of a generation at its dispatch boundary, so a
    /// presentation that arrives while the boundary is held waits there for the whole hold, on a
    /// thread of the worker's and with one of its connections. The opening is therefore a task of
    /// its own that keeps the connection until the worker has decided the presentation: the worker
    /// answered it, refused it, or the connection ended, which is how this daemon knows that the
    /// presentation is over. A caller whose time runs out leaves the task running, and the caller
    /// after it waits for the same task instead of beginning another presentation. One that comes
    /// after the task has ended takes the link it opened, or, when it ended in a failure that
    /// nobody was told of, opens once more.
    async fn open_worker(&self, worker: &KnownWorker) -> Result<BoundLink> {
        let opening = self.opening_of(worker.descriptor.session_id);
        let mut task = opening.task.lock().await;
        let mut begun_here = task.is_none();
        loop {
            let open = task.get_or_insert_with(|| {
                self.begin_opening(Presentation::Link(worker.clone()), &opening.running)
            });
            // A recovery's challenge that is under way is waited for like any other opening, so
            // that no second presentation is made beside it; what it came to is of no use here.
            let challenge = open.challenge;
            let ended_before = !begun_here && open.handle.is_finished();
            // Waiting for a task that is not finished is safe to give up: the task stays in its
            // place, and the next caller waits for it.
            let result = (&mut open.handle).await;
            *task = None;
            match result {
                Ok(Ok(Opened::Link(link))) => return Ok(link),
                Ok(_) if challenge => begun_here = true,
                Ok(Ok(Opened::Challenged(_))) => begun_here = true,
                Ok(Err(_)) if ended_before => begun_here = true,
                Ok(Err(error)) => return Err(error),
                Err(_) => {
                    return Err(ControllerError::supervision(
                        "the task that opens a worker's link did not finish",
                    ));
                }
            }
        }
    }

    /// Challenges the worker of `session_id` against the key this daemon holds for it, which a
    /// recovery does for a worker it has not reached, and waits for its answer for the bound a
    /// start waits for any worker ([`crate::directory::RECONNECT_TIMEOUT`]).
    ///
    /// The challenge presents the generation, which a worker decides at its dispatch boundary, so
    /// one that arrives while the boundary is held waits there for the whole hold, with one of the
    /// worker's connections. It is therefore a task of the worker's opening, which keeps the
    /// connection until the worker has decided, and a wait that runs out leaves the task running
    /// and abandons only the wait. Another look at the same worker while the task runs presents
    /// nothing and says so with `None`. A look after the task ended takes the answer it came to.
    pub(super) async fn challenge(
        &self,
        endpoint: &kr_ipc::paths::Endpoint,
        worker_public_key: &kr_protocol::scalars::AuthorisationKey,
        session_id: SessionId,
    ) -> Result<Option<Challenged>> {
        let opening = self.opening_of(session_id);
        // An opening that is taken, or whose task still runs, has a presentation under way.
        let Ok(mut task) = opening.task.try_lock() else {
            return Ok(None);
        };
        if task.as_ref().is_some_and(|open| !open.handle.is_finished()) {
            return Ok(None);
        }
        // What an earlier opening left that is not a challenge's answer is for no caller here: the
        // session is not in the directory, so nothing takes a link.
        if task.as_ref().is_some_and(|open| !open.challenge) {
            *task = None;
        }
        let open = task.get_or_insert_with(|| {
            self.begin_opening(
                Presentation::Challenge {
                    endpoint: endpoint.clone(),
                    worker_public_key: *worker_public_key,
                    session_id,
                },
                &opening.running,
            )
        });
        let Ok(joined) =
            tokio::time::timeout(crate::directory::RECONNECT_TIMEOUT, &mut open.handle).await
        else {
            // The task stays in its place, with the presentation it holds.
            return Err(ControllerError::supervision(
                "the worker did not answer its challenge in time",
            ));
        };
        *task = None;
        match joined {
            Ok(Ok(Opened::Challenged(answer))) => Ok(Some(answer)),
            Ok(Ok(Opened::Link(_))) => Err(ControllerError::supervision(
                "the task that challenges a worker opened a link",
            )),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(ControllerError::supervision(
                "the task that challenges a worker did not finish",
            )),
        }
    }

    /// Starts the presentation to a worker on a task that holds this daemon only while something
    /// else does ([`super::barrier::while_held`]).
    fn begin_opening(&self, presentation: Presentation, running: &Arc<AtomicBool>) -> OpenTask {
        running.store(true, Ordering::SeqCst);
        let ends = OpeningEnds(Arc::clone(running));
        let daemon = self.me.clone();
        let challenge = matches!(presentation, Presentation::Challenge { .. });
        #[cfg(feature = "testing")]
        if challenge {
            self.challenges_presented.fetch_add(1, Ordering::SeqCst);
        }
        OpenTask {
            challenge,
            handle: tokio::spawn(async move {
                let _ends = ends;
                super::barrier::while_held(&daemon, async |controller: &Arc<Controller>| {
                    match presentation {
                        Presentation::Link(worker) => controller
                            .open_worker_displaced_once(&worker)
                            .await
                            .map(Opened::Link),
                        Presentation::Challenge {
                            endpoint,
                            worker_public_key,
                            session_id,
                        } => controller
                            .challenge_once(&endpoint, &worker_public_key, session_id)
                            .await
                            .map(Opened::Challenged),
                    }
                })
                .await
                .unwrap_or_else(|| {
                    Err(ControllerError::supervision(
                        "this daemon stopped before it presented itself to a worker",
                    ))
                })
            }),
        }
    }

    /// The opening of the link to a worker's session, made when there is none.
    fn opening_of(&self, session_id: SessionId) -> Arc<Opening> {
        Arc::clone(
            self.openings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entry(session_id)
                .or_default(),
        )
    }

    /// Lets go of what is held of a session's opening, which a closed session's worker never
    /// completes: the task ends with its connection.
    pub(super) fn forget_opening(&self, session_id: SessionId) {
        self.openings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&session_id);
    }

    /// Whether the task of the opening of `session_id`'s worker is running: a presentation it made
    /// may not be decided yet, so that another one would leave a second behind it.
    pub(super) fn presentation_in_flight(&self, session_id: SessionId) -> bool {
        self.openings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&session_id)
            .is_some_and(|opening| opening.running.load(Ordering::SeqCst))
    }

    /// What answers whether the task of the session's opening is still running, for this host's
    /// own tests. It goes on answering after the opening has been taken away, which is when the
    /// task ends if the opening was all that held it.
    #[cfg(feature = "testing")]
    pub fn presentation_task_running_for_tests(
        &self,
        session_id: SessionId,
    ) -> impl Fn() -> bool + Send + Sync + use<> {
        let running = self
            .openings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&session_id)
            .map(|opening| Arc::clone(&opening.running));
        move || {
            running
                .as_ref()
                .is_some_and(|running| running.load(Ordering::SeqCst))
        }
    }

    /// Opens this daemon's link to a worker, and one more where the worker says that a later
    /// connection of this daemon holds its authority.
    ///
    /// A worker of an earlier build gives a role to the connection whose presentation it decides
    /// last, so a link this daemon opened and gave up on can take the authority from the new link
    /// before its first exchange. A worker of this build refuses the older link instead. It refuses
    /// a new link only when it answered that link's hello before the hello of a link it had already
    /// accepted, which needs two openers of the same role at the same time, or when a higher
    /// generation has replaced this daemon. A request whose link is displaced is not refused for
    /// that: one further link is opened inside the time the request has, and a second refusal is
    /// the answer, which is how a replaced daemon's request ends.
    async fn open_worker_displaced_once(&self, worker: &KnownWorker) -> Result<BoundLink> {
        match self.open_worker_once(worker).await {
            Err(error) if is_displaced_by_a_later_connection(&error) => {
                self.open_worker_once(worker).await
            }
            opened => opened,
        }
    }

    async fn open_worker_once(&self, worker: &KnownWorker) -> Result<BoundLink> {
        let mut client = BoundLink::connect(&worker.endpoint, self.build_id.clone()).await?;
        // Two proofs, both required: the worker proves it is the one the descriptor names, and
        // this daemon proves which generation it speaks for.
        client.verify_worker(&worker.descriptor).await?;
        let identity = &self.identity;
        let generation = self.generation;
        let boot = self.boot_identity.clone();
        client
            .present_generation(move |nonce| {
                identity
                    .generation_token(generation, &boot, nonce)
                    .map_err(kr_ipc::IpcError::from)
            })
            .await?;
        // The first thing the worker is told on a link of the generation it has just accepted:
        // what the host's local owner may do. Nothing else is held up for it, but a bound that
        // carries a lease did not survive the generation, and the worker is told its successor.
        self.tell_link(worker.descriptor.session_id, &mut client)
            .await?;
        Ok(client)
    }
}

/// Whether opening a link failed because the worker said that a later connection holds its
/// authority: in answer to the presentation of the generation, or to the first thing the link was
/// asked.
fn is_displaced_by_a_later_connection(error: &ControllerError) -> bool {
    matches!(
        error,
        ControllerError::Ipc(kr_ipc::IpcError::IdentityUnavailable { detail, .. })
            if detail.contains(kr_worker::service::LATER_CONNECTION_HOLDS_AUTHORITY)
    )
}
