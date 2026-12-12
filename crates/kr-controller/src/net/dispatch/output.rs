//! The write boundary: every frame this connection sends, and the latch a withdrawal sets.

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use kr_protocol::envelope::{ControlFrame, Outcome, Response};
use kr_protocol::error::ProtocolError;
use kr_protocol::ids::{ConnectionId, DeviceId, RequestId, SessionId};
use kr_transport::listener::{AuthorisedSession, ControlSender};

use crate::grants::policy::{BoundIdentity, BoundSnapshot, HeldBound, Stands};
use crate::service::{Ask, Controller, Footing};

/// The QUIC application error code a withdrawn connection is closed with.
pub const WITHDRAWN: u32 = 4;

/// How often a waiting write asks whether the authority behind it still stands.
///
/// It bounds how long a frame can sit waiting for a peer after the authority that admitted it went
/// away. Nothing polls while nothing is waiting.
pub const AUTHORITY_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// How many times one relayed batch is decided before the relay gives up on it.
///
/// A decision stops holding before the batch's first byte goes when this host's policy or rights
/// ceiling changed while the batch waited, and the batch is then decided again. A change that
/// lands on every attempt is not one a batch waits out.
pub const RELAY_DECISIONS: usize = 3;

/// One connection's write boundary, and the latch a withdrawal sets.
///
/// Deciding what to send and sending it are one step, and a withdrawal is the other side of the
/// same step. Without that, a notification that had passed its authority check could sit waiting
/// for the peer, have its authority withdrawn, and then be delivered.
#[derive(Debug)]
pub struct RemoteOutput {
    /// Whose turn it is to write. Exactly one frame is in flight at a time.
    turn: tokio::sync::Mutex<()>,
    /// Set once nothing more may go on this connection: by [`Self::withdraw`], and by the
    /// connection's registration going, which sets it in the critical section that removes the
    /// registration ([`Controller::latch_registration`]). The control stream's output and the
    /// output of each data stream share it, because the authority is the connection's.
    withdrawn: Arc<AtomicBool>,
    /// How many writes have begun to wait for the turn. Read by this host's own tests, to know a
    /// write is queued behind another.
    #[cfg(test)]
    queued: std::sync::atomic::AtomicUsize,
    /// Who is waiting to hear that one answer reached the device, by the request it answers.
    ///
    /// A close is the reason this exists: the worker holds the session's termination until the
    /// acceptance has been delivered, and whatever released that hold has to know the device
    /// actually has the acceptance. A waiter whose connection goes learns it from the sender being
    /// dropped with the connection.
    delivery:
        std::sync::Mutex<std::collections::BTreeMap<RequestId, tokio::sync::oneshot::Sender<()>>>,
    /// Where the frames go: the connection's control stream.
    sink: Box<dyn FrameSink>,
    /// What the device said it can receive, as the hello negotiated it. The connection's links to a
    /// worker are opened with the same limits, so a worker never answers the device with a frame it
    /// must discard, and the bound below is drawn from them: one reading of the session serves both.
    receive: kr_protocol::hello::ReceiveLimits,
    /// The most bytes of one frame the control stream carries, as `receive` bounds it. Every
    /// connection has one; an output built for a case that has no peer carries the largest number.
    max_payload: usize,
    /// The authority this connection writes under, read inside the turn.
    ///
    /// The latch above is set by whatever removes the registration, in the same critical section,
    /// so a frame that begins after a withdrawal finds it. The authority is read here as well, for
    /// the grant's own expiry and for a registration this connection never held: either way, no
    /// frame begins on a connection whose authority has gone.
    pub(super) authority: Arc<Authorisation>,
}

/// Where one connection's frames go.
///
/// The control stream, for every connection this host serves. It is a seam so the write boundary
/// can be exercised against a writer that is held and a peer that stops reading, which a real
/// stream does not let a test arrange on demand.
pub(super) trait FrameSink: Send + Sync + std::fmt::Debug {
    /// Sends one frame for as long as `admits` holds, making each attempt to hand bytes over inside
    /// it, as [`ControlSender::send_while`] does.
    fn send_while<'a>(
        &'a self,
        frame: &'a ControlFrame,
        admits: kr_transport::codec::Admission<'a>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = kr_transport::Result<bool>> + Send + 'a>>;

    /// Ends the connection, which is what stops a write that is still waiting on it.
    fn close(&self);
}

/// A connection's control stream, and the connection it closes.
#[derive(Debug)]
struct ControlStream {
    sender: ControlSender,
    connection: iroh::endpoint::Connection,
}

impl FrameSink for ControlStream {
    fn send_while<'a>(
        &'a self,
        frame: &'a ControlFrame,
        admits: kr_transport::codec::Admission<'a>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = kr_transport::Result<bool>> + Send + 'a>>
    {
        Box::pin(self.sender.send_while(frame, admits))
    }

    fn close(&self) {
        self.connection.close(
            WITHDRAWN.into(),
            b"this connection's authority was withdrawn",
        );
    }
}

/// The privacy state a read was made under: what the read carries is released only while that
/// state stands, and the state is held while the bytes are handed to the stream.
///
/// A read made with [`ReadUnder::now`] stands while privacy mode is off in the generation it was
/// read in. One made while privacy mode is on is never released by it: the daemon publishes the mode
/// before it tells a worker to remove what it retained, so a worker can still answer with output
/// that is about to go. [`ReadUnder::now_settled`] releases a read of a session's own content made
/// while the mode is on when that session owed no removal at the read's start, and
/// [`ReadUnder::now_carrying_none_while_private`] releases one whose own code carries nothing the
/// removal takes while the mode is on. Both stand only while the state they began under stands.
/// Output a worker read before privacy mode started is not sent after it, however long the answer
/// waited to be written.
#[derive(Clone, Debug)]
pub(super) struct ReadUnder {
    state: crate::privacy::PrivacyState,
    decided: crate::privacy::Published,
    /// Set for a read that began while privacy mode was on and is released while that same state
    /// stands ([`Self::now_settled`], [`Self::now_carrying_none_while_private`]).
    settled: bool,
}

impl ReadUnder {
    /// Takes the privacy state as it stands, before the worker is asked.
    ///
    /// It is read under the state's read side, which waits behind a change of privacy mode, so on
    /// a thread that may wait.
    pub(super) async fn now(
        controller: &Controller,
    ) -> Result<Self, kr_protocol::error::ProtocolError> {
        let state = controller.privacy.state().clone();
        let read = state.clone();
        let decided = tokio::task::spawn_blocking(move || read.now())
            .await
            .map_err(|_| {
                kr_protocol::error::ProtocolError::new(
                    kr_protocol::error::ErrorCode::ResourceUnavailable,
                    "privacy mode's state could not be read",
                )
            })?;
        Ok(Self {
            state,
            decided,
            settled: false,
        })
    }

    /// As [`Self::now`], for a read of what `session_id` retained that is answered while privacy
    /// mode is on when that session owed no removal at the read's start.
    ///
    /// The generation and the session's debt are taken at the start of the read: the generation
    /// comes first from the published state, and the record's lock then confirms it and gives the
    /// debt, which the session's worker clears by saying that it applied the generation and that its
    /// cleanup is complete. A read that began while the session still
    /// owed its removal is never released, even if the removal finishes while the answer waits, and
    /// one that began after is released for as long as the state it began under stands. Another
    /// session's debt does not hold it. A read that names no session is not released.
    pub(super) async fn now_settled(
        controller: &Controller,
        session_id: Option<SessionId>,
    ) -> Result<Self, kr_protocol::error::ProtocolError> {
        let mut read_under = Self::now(controller).await?;
        if let (true, Some(session_id)) = (read_under.decided.private, session_id) {
            let privacy = std::sync::Arc::clone(&controller.privacy);
            let generation = read_under.decided.generation;
            read_under.settled = tokio::task::spawn_blocking(move || {
                privacy.session_is_settled(session_id, generation)
            })
            .await
            .map_err(|_| {
                kr_protocol::error::ProtocolError::new(
                    kr_protocol::error::ErrorCode::ResourceUnavailable,
                    "privacy mode's state could not be read",
                )
            })?;
        }
        Ok(read_under)
    }

    /// As [`Self::now`], for a read whose own code carries none of the text privacy mode removes
    /// while the mode is on: one that began with the mode on is released while that same state
    /// stands.
    ///
    /// Generations only go up, so a state at the write that equals the state at the start says the
    /// mode stayed on for the whole read, and a read made under the mode carries no such text. Any
    /// change, an off and an on again among them, leaves the read not standing.
    pub(super) async fn now_carrying_none_while_private(
        controller: &Controller,
    ) -> Result<Self, kr_protocol::error::ProtocolError> {
        let mut read_under = Self::now(controller).await?;
        read_under.settled = read_under.decided.private;
        Ok(read_under)
    }

    /// The privacy state this read was made under: its generation, whether privacy mode was on and
    /// the moment from which that state holds.
    pub(super) const fn published(&self) -> &crate::privacy::Published {
        &self.decided
    }

    /// Takes the state the read was made under, held, when it still stands and either privacy mode
    /// was off when the read began or the read is settled for the mode being on. A change of state
    /// waits until the reading is dropped.
    ///
    /// It waits for nothing, so it can be asked in the poll that hands bytes to the stream: a
    /// change of state being made, or waiting to be, counts as the state having moved.
    pub(super) fn holding(&self) -> Option<crate::privacy::Reading<'_>> {
        if self.decided.private && !self.settled {
            return None;
        }
        self.state
            .try_reading()
            .filter(|reading| reading.published() == self.decided)
    }

    /// Answers whether the state the read was made under still stands, for a decision that is not
    /// the write of a byte.
    pub(super) fn stands(&self) -> bool {
        self.holding().is_some()
    }
}

/// The decision a batch a subscription carries is written under, for as long as it holds.
///
/// Every part is read in the poll that hands bytes to the stream, so each is an atomic or a clock
/// reading that never waits: the authority epoch the decision was taken at, which any change to
/// this host's policy or rights ceiling moves; the offline bound as the host anchored it on the
/// continuous clock, which a wall clock wound back cannot lengthen; and the moment in UTC the
/// decision stops holding, against this host's reading of UTC, so a clock stepped forward or a
/// floor another decision raised ends it at once.
///
/// What the poll reads of time, it keeps. Its reading of UTC raises the floor every later decision
/// stands on, and a lapse it finds is owed its record: by UTC, the floor it read; on the continuous
/// clock, the time the offline bound has spent. Both are written outside the poll, by the relay,
/// the next decision or the network's record task. A clock wound back after the poll refused
/// therefore gives nothing back: not to the batch decided again, and not to a connection that comes
/// after this one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RelayGrant {
    pub(super) epoch: u64,
    pub(super) until: Option<kr_transport::clock::ContinuousInstant>,
    pub(super) lapses_at_ms: Option<u64>,
    /// The bounds the decision loaded, each with its cell: the batch holds only while every cell
    /// still publishes the snapshot it was decided under, and neither of that snapshot's deadlines
    /// has passed. A renewal publishes a new snapshot, so the batch is decided again under it.
    pub(super) under: Vec<HeldBound>,
    /// The privacy generation that a link relaying the rows above the live screen was made under,
    /// or `None` for a link that relays none. The batch holds only while the generation published
    /// is that one: a change of privacy mode in either direction ends such a link, so a frame
    /// that was read, queued or half written before the change is never written after it.
    pub(super) privacy_generation: Option<u64>,
}

impl RelayGrant {
    /// Returns whether the decision still holds at this instant, by `copies` of the cells of its
    /// bounds, one for each of [`Self::under`] in order, which the caller took before it read a
    /// clock ([`Copied`]).
    fn holds(&self, controller: &Controller, copies: &[BoundSnapshot]) -> bool {
        if controller.authority_epoch() != self.epoch {
            return false;
        }
        // One word, read without waiting for a change of privacy mode.
        if self
            .privacy_generation
            .is_some_and(|made_under| controller.privacy.generation_now() != made_under)
        {
            return false;
        }
        if self
            .until
            .is_some_and(|until| controller.clock.now() >= until)
        {
            controller.lifetimes().owe_offline_time();
            return false;
        }
        if let Some(lapses_at_ms) = self.lapses_at_ms {
            let settled = controller.settled_utc_now();
            if settled >= lapses_at_ms {
                controller.keep_lapse(settled);
                return false;
            }
        }
        copied_bounds_hold(
            controller,
            &self.under,
            copies,
            HeldBound::holds_as_decided_in,
        )
    }
}

/// Whether every bound in `under` still holds by `judge`, reading each clock once. A bound that
/// holds is passed with no lock and no call to a store; a bound found ended owes only what a lapse
/// owes today, which the next step outside the poll writes: in UTC, the floor the reading raised;
/// on the continuous clock, for the offline bound, the time it has spent. A share's debt is noted
/// under a mutex of its own and the offline bound's by one atomic store ([`held_by`]), on the
/// refusal's branch alone, which no landing follows.
///
/// It loads each bound's cell after its first clock read, so it is for a check outside a poll. The
/// writer's own standing is asked by [`copied_bounds_hold`].
pub(super) fn bounds_hold(
    controller: &Controller,
    under: &[HeldBound],
    judge: impl Fn(&HeldBound, kr_transport::clock::ContinuousInstant, u64) -> Stands,
) -> bool {
    if under.is_empty() {
        return true;
    }
    let now = controller.clock.now();
    let settled = controller.settled_utc_now();
    under
        .iter()
        .all(|held| held_by(controller, held, judge(held, now, settled), settled))
}

/// [`bounds_hold`], by `copies` of the cells of `under`, one for each in order, that the caller
/// took before it read a clock: where every bound holds only comparisons stand after the reads, so
/// nothing in them loads a cell, allocates, frees, takes a lock or waits. A bound found ended notes
/// its debt in [`held_by`], which can take a mutex and allocate; the check then refuses, and no
/// landing follows a refusal.
fn copied_bounds_hold(
    controller: &Controller,
    under: &[HeldBound],
    copies: &[BoundSnapshot],
    judge: impl Fn(&HeldBound, &BoundSnapshot, kr_transport::clock::ContinuousInstant, u64) -> Stands,
) -> bool {
    debug_assert_eq!(under.len(), copies.len(), "a copy for every bound");
    if under.is_empty() {
        return true;
    }
    let now = controller.clock.now();
    let settled = controller.settled_utc_now();
    under
        .iter()
        .zip(copies)
        .all(|(held, copy)| held_by(controller, held, judge(held, copy, now, settled), settled))
}

/// Whether a bound holds as `stands` says, owing what its end owes.
fn held_by(controller: &Controller, held: &HeldBound, stands: Stands, settled: u64) -> bool {
    match stands {
        Stands::Holds => true,
        Stands::Moved => false,
        Stands::EndedInUtc => {
            controller.keep_lapse(settled);
            false
        }
        Stands::EndedOnTheContinuousClock => {
            match held.snapshot().identity {
                BoundIdentity::Offline { .. } => controller.lifetimes().owe_offline_time(),
                // A share that ran out on the clock that cannot be wound back stays run out:
                // its end is owed to the grant store, which the host's record task writes.
                BoundIdentity::Share { grant_id } => {
                    controller.lifetimes().owe_stored_expiry(grant_id);
                }
                BoundIdentity::Lease(_) | BoundIdentity::Unbounded => {}
            }
            false
        }
    }
}

/// Every bound's cell that one standing compares, the answer's and the relayed batch's, copied out
/// whole.
///
/// Loading a cell can allocate, on the first use of a thread, and lets go of a reference, and
/// either can wait in the allocator for as long as a lease or an offline bound has left. So the
/// writer takes the copies before the first read of a clock that its comparisons use, compares
/// them after it, and keeps them until the attempt has handed its bytes over, so that nothing is
/// freed between its last question and the write.
struct Copied {
    answer: Vec<BoundSnapshot>,
    relayed: Vec<BoundSnapshot>,
}

impl Copied {
    fn of(under: &[HeldBound], relaying: Option<&Relaying<'_>>) -> Self {
        Self {
            answer: under.iter().map(HeldBound::published).collect(),
            relayed: relaying.map_or_else(Vec::new, |relaying| {
                relaying
                    .grant
                    .under
                    .iter()
                    .map(HeldBound::published)
                    .collect()
            }),
        }
    }
}

/// What a relayed batch is written under.
pub(super) struct Relaying<'a> {
    /// The decision that allowed it.
    pub(super) grant: RelayGrant,
    /// Takes the whole decision again. The watch calls it while the write waits, because a clock
    /// stepped forward ends a decision without moving the epoch or the continuous clock.
    pub(super) redecide: &'a (dyn Fn() -> bool + Send + Sync),
}

/// What a frame written under a decision is the answer to.
#[derive(Clone, Debug)]
pub(super) enum Answers {
    /// Nothing a device asked: a notification, or a batch a subscription carries.
    Nothing,
    /// A read, which carries out nothing, so a refusal made after it holds an answer says nothing
    /// of an action.
    Read,
    /// An action the device asked this host to carry out, which the worker may have carried out
    /// whatever the frame says.
    Action,
    /// The answer kept from an earlier submission of an action, which a device is shown only as a
    /// read of the receipt it is. It goes only while the standing it was checked under holds: the
    /// registration at the revision the request was admitted under, and no fence owed. The footing
    /// the door made when it admitted the request carries that standing.
    Kept(Footing),
    /// A refusal that says another request spent the identifier of this one, read from the route's
    /// record, from the door's own stores or from a service. It names no result and had no effect of
    /// its own, but it is read from a record, so it goes only while the standing it was checked
    /// under holds, as a kept answer does; where that fails the device is told the refusal of the
    /// check that failed. The footing the door made when it admitted the request carries that
    /// standing.
    Conflict(Footing),
}

impl Answers {
    /// What a device is told when this host will not write it `answer` and refuses with `refusal`
    /// instead.
    ///
    /// The one place a refusal that follows an answer is worded, so that no path can put a
    /// transient or a definite word on an action that may have been carried out: the outcome is
    /// unknown for an answer that leaves it possible that the action took effect, and for any
    /// answer kept from an earlier submission; a read, or a frame that answers nothing a device
    /// asked, carries out nothing, and is told `refusal`.
    pub(super) fn refusing(&self, answer: &ControlFrame, refusal: ProtocolError) -> ProtocolError {
        match self {
            Self::Action => super::after_the_outcome(answer, refusal),
            Self::Kept(_) => super::outcome_not_shown(),
            Self::Read | Self::Nothing | Self::Conflict(_) => refusal,
        }
    }

    /// The standing of the request an answer read from a record is written under.
    fn standing(&self) -> Option<&Footing> {
        match self {
            Self::Kept(standing) | Self::Conflict(standing) => Some(standing),
            Self::Nothing | Self::Read | Self::Action => None,
        }
    }
}

/// How one write ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Written {
    /// The frame reached the stream whole.
    Sent,
    /// The decision the batch was written under stopped holding before any of it went. Nothing is
    /// in pieces, so the batch can be decided again.
    Undecided,
    /// Nothing more goes on this connection.
    Withdrawn,
}

/// Records a grant's expiry for work that outlives the connection which admitted it.
///
/// An action can be admitted under the grant's own deadline and then wait: for a lock, for a
/// worker, for a link. The task that finds nothing left of that deadline is the one that observed
/// the grant running out, and section 9 wants that written down wherever it is seen. It is not the
/// same observation as a window or a requested lifetime running out, which say nothing about the
/// grant, so only the authority deadline reaches this.
#[derive(Clone, Debug)]
pub struct ExpiryObserver(pub(super) Arc<Authorisation>);

impl ExpiryObserver {
    /// Records this grant's expiry, when the grant has in fact run out.
    ///
    /// A deadline that could not be forwarded is not evidence about the grant: a lease that was
    /// refused, an acknowledgement that never came, a window that ran out first. The grant's own
    /// anchored deadline is the evidence, and it is the only thing consulted here.
    pub fn grant_expired(&self) {
        if !self.0.has_time_left() {
            self.0.note_expiry();
        }
    }
}

/// What a connection must still hold for a frame to be written on it.
#[derive(Debug)]
pub(super) struct Authorisation {
    pub(super) controller: Arc<Controller>,
    /// Where an observed expiry is written, so the decision outlives this connection.
    pub(super) devices: Arc<super::super::devices::DeviceDirectory>,
    /// What this host owes its directory, for an expiry whose write did not succeed here.
    pub(super) pending: Arc<super::super::devices::PendingExpiry>,
    /// The boundary every reading of this host's wall clock takes.
    pub(super) clock: Arc<super::super::devices::ClockTrust>,
    pub(super) device_id: DeviceId,
    pub(super) connection_id: ConnectionId,
    /// When this connection's grant runs out, on the continuous clock.
    ///
    /// Anchored once, when the connection was admitted, from what the wall clock then said was
    /// left. A wall clock stepped afterwards cannot lengthen it, and the continuous clock is the
    /// one every other deadline on this host is measured on.
    pub(super) grant_deadline: Option<kr_transport::clock::ContinuousInstant>,
    /// When this connection's grant ends in UTC milliseconds, its expiry, when it has one. Read
    /// against this host's reading of UTC through its floor, which the reading raises.
    pub(super) grant_expires_at_ms: Option<u64>,
    /// Set the first time the grant is found to have run out. It never comes back.
    pub(super) expired: AtomicBool,
    /// Set once the expiry above has been written down, so it is written once.
    pub(super) recorded: AtomicBool,
    /// Set once nothing more may go on this connection, on any of its streams: the latch every
    /// write boundary of the connection reads. It is tied to the registration once, by the first
    /// boundary built on this authority ([`Controller::latch_registration`]).
    pub(super) latch: Arc<AtomicBool>,
    pub(super) attached: std::sync::Once,
}

impl Authorisation {
    /// Returns whether this connection may still be served.
    async fn stands(&self) -> bool {
        if !self.has_time_left() {
            self.note_expiry();
            return false;
        }
        self.controller.authorised(self.connection_id).is_ok()
    }

    /// Records that this grant has run out, and writes it down.
    ///
    /// For a caller that established the expiry some other way than by reading the deadline here:
    /// the latch is what makes it an observation rather than a fence for another reason.
    pub(super) fn expire(&self) {
        self.expired.store(true, Ordering::Release);
        self.note_expiry();
    }

    /// Returns whether this connection's grant still has time on it, on both of its clocks: its
    /// anchor on the continuous clock, and its expiry at this host's reading of UTC.
    ///
    /// Nothing but clock reads and atomics, because this is also what decides at every attempt to
    /// write a frame: a decision made inside a poll cannot wait on a lock or a database. Writing
    /// the expiry down is [`Self::note_expiry`], which the checks that can afford it call, and an
    /// expiry found in UTC also leaves the floor it was found at owed its record, which the next
    /// step that may write writes.
    pub(super) fn has_time_left(&self) -> bool {
        if self.expired.load(Ordering::Acquire) {
            return false;
        }
        if self
            .grant_deadline
            .is_some_and(|deadline| self.controller.clock.now() >= deadline)
        {
            self.expired.store(true, Ordering::Release);
            return false;
        }
        if let Some(expires_at_ms) = self.grant_expires_at_ms {
            let settled = self.controller.settled_utc_now();
            if settled >= expires_at_ms {
                self.controller.keep_lapse(settled);
                self.expired.store(true, Ordering::Release);
                return false;
            }
        }
        true
    }

    /// Hands an expiry this connection has observed to the host, and tries to write it.
    ///
    /// The record is what makes the decision outlive this connection: the grant's expiry is a UTC
    /// moment, and a later boot would read it against a wall clock that can be stepped backwards.
    /// Section 9 does not let withdrawn authority come back, so every observation is handed over,
    /// whichever check made it, against a UTC moment that never goes earlier than the latest this
    /// host has recorded. What the host holds it does not lose: a write that fails here is retried
    /// by the host's own task, which outlives this connection.
    ///
    /// Only an expiry something actually observed is written. A connection can be fenced for
    /// reasons that have nothing to do with its grant's lifetime - a device revocation, an
    /// authority revision - and writing a tombstone for one of those would end a grant that had
    /// years left on it.
    pub(super) fn note_expiry(&self) {
        if !self.expired.load(Ordering::Acquire) {
            return;
        }
        if !self.recorded.swap(true, Ordering::AcqRel) {
            // Through the boundary, like every other reading of this clock: a rollback observed
            // while writing a tombstone is the same fact as one observed anywhere else, and it
            // becomes this host's decision about its clock rather than a number nobody kept.
            let now = self
                .clock
                .observe(&self.devices)
                .unwrap_or_else(|_| kr_ipc::now_ms());
            self.pending.owe(self.device_id, now);
        }
        // Written here when it can be, so the ordinary case costs nothing but this call.
        self.pending.settle(&self.devices);
    }
}

impl RemoteOutput {
    pub(super) fn new(session: &AuthorisedSession, authority: Arc<Authorisation>) -> Self {
        Self::for_a_peer_receiving(
            Box::new(ControlStream {
                sender: session.control.sender(),
                connection: session.connection.clone(),
            }),
            authority,
            &session.selection.limits,
        )
    }

    /// An output to `sink` for a peer that said it can receive no more than `receiving`, so that a
    /// frame the host's own edits made larger than the peer's frame is refused here and not by the
    /// stream, which would end the connection.
    pub(super) fn for_a_peer_receiving(
        sink: Box<dyn FrameSink>,
        authority: Arc<Authorisation>,
        receiving: &kr_protocol::hello::ReceiveLimits,
    ) -> Self {
        Self::over(
            sink,
            authority,
            *receiving,
            usize::try_from(receiving.max_control_frame_len.get())
                .unwrap_or(usize::MAX)
                .saturating_sub(kr_protocol::frame::FRAME_LENGTH_PREFIX_LEN),
        )
    }

    /// What the device said it can receive, which the links this connection opens to a worker say
    /// too.
    pub(super) fn receive(&self) -> kr_protocol::hello::ReceiveLimits {
        self.receive
    }

    /// An output whose frames are held to no bound, for a case that has no peer. A connection always
    /// has one, so only [`Self::for_a_peer_receiving`] builds an output outside a case.
    #[cfg(test)]
    pub(super) fn writing_to(sink: Box<dyn FrameSink>, authority: Arc<Authorisation>) -> Self {
        Self::over(
            sink,
            authority,
            kr_protocol::hello::ReceiveLimits::default(),
            usize::MAX,
        )
    }

    fn over(
        sink: Box<dyn FrameSink>,
        authority: Arc<Authorisation>,
        receive: kr_protocol::hello::ReceiveLimits,
        max_payload: usize,
    ) -> Self {
        // Tied to the registration before anything can be sent: a withdrawal that removes the
        // registration sets the latch with it, so the fence below needs no read of the connection
        // table, which a poll may not take.
        let withdrawn = Arc::clone(&authority.latch);
        authority.attached.call_once(|| {
            authority
                .controller
                .latch_registration(authority.connection_id, &withdrawn);
        });
        Self {
            turn: tokio::sync::Mutex::new(()),
            withdrawn,
            #[cfg(test)]
            queued: std::sync::atomic::AtomicUsize::new(0),
            delivery: std::sync::Mutex::new(std::collections::BTreeMap::new()),
            sink,
            receive,
            max_payload,
            authority,
        }
    }

    /// Sends one frame, and returns whether it was sent.
    ///
    /// The authority is read at every attempt to put bytes on the stream, not once before the
    /// wait for one:
    ///
    /// * The turn keeps this connection's frames in order, one at a time.
    /// * The writer is shared with the keepalive and the window renewal, so a frame can wait for
    ///   it. The fence is read after it has been taken.
    /// * A frame that has the writer can still wait for the peer to make room. The fence is read
    ///   in the same poll as each attempt to hand bytes over, so no byte goes under authority that
    ///   went while the frame waited. An abandoned frame leaves the stream in pieces, which is
    ///   exactly right for a connection being fenced: the connection is closed with it.
    /// * The registration cannot be read from a poll, so what removes it sets the latch the poll
    ///   reads, and the watch below reads it as well. A revocation that withdraws one closes the
    ///   connection itself, which is what stops a frame that is already waiting.
    pub async fn send(&self, frame: &ControlFrame) -> bool {
        self.write(frame, &[], None).await == Written::Sent
    }

    /// Writes one frame under the time bounds it was decided under, `under`, and, for a batch a
    /// subscription carries, the decision that allowed it.
    ///
    /// A response answers a request that was decided when it arrived, under the connection's own
    /// authority and the bounds its decision loaded, each read from its cell as it stands when the
    /// response is written: a renewal published meanwhile lets it go, and a bound that has ended
    /// stops it. A relayed batch is written under its decision as well. Both are read at every
    /// point [`Self::send`] reads the connection's authority: after the turn, after the writer, at
    /// every attempt to hand bytes over, and in the watch while the write waits, which also takes
    /// a batch's whole decision again. A decision or a bound that stops holding before the first
    /// byte goes leaves nothing in pieces, so the frame is answered again; once bytes are moving the
    /// connection ends with it.
    pub(super) async fn write(
        &self,
        frame: &ControlFrame,
        under: &[HeldBound],
        relaying: Option<Relaying<'_>>,
    ) -> Written {
        self.write_held(frame, under, relaying, Answers::Nothing, None)
            .await
    }

    /// As [`Self::write`], and, for an answer to a request decided before this write, held to the
    /// refusal the authority feed puts on remote grants when `answers` says it is one.
    ///
    /// The refusal moves no revision and withdraws no registration, so a decision taken before it
    /// rose names nothing that has changed. It is read where the other bounds are, before the first
    /// byte, at every attempt to hand bytes over and in the watch while the write waits: an answer
    /// that no longer holds before any of it went is decided again, which gives the refusal, and
    /// once bytes are moving the connection ends. Not the epoch: it moves at every change of the
    /// policy, and an answer cut for one that touched nothing the decision stood on would end a
    /// connection for no refusal. A failure frame is not held, so the device is told why.
    ///
    /// What a read carries of a session's text is held to the privacy state it was read under,
    /// `read_under`, in the same places: a page, retained entries, a receipt a session's worker
    /// gave, a context for a voice call or an answer a session's worker gave from its receipt for a
    /// repeated mutation that no longer stands before any of it went is decided again, and the
    /// connection ends once bytes are moving. A receipt the daemon keeps, an answer the daemon's
    /// own stores kept and a close a worker answers from its receipt carry no such state.
    pub(super) async fn write_held(
        &self,
        frame: &ControlFrame,
        under: &[HeldBound],
        relaying: Option<Relaying<'_>>,
        answers: Answers,
        read_under: Option<&ReadUnder>,
    ) -> Written {
        // What this host's failures say of the host is not for a device. It is decided here, before
        // the turn is taken, for the one frame every attempt below writes.
        let shown = super::super::device_errors::frame_for_a_device(frame);
        let refusal;
        // What a kept answer, or a conflict read from a record, stands on, asked with the other
        // bounds. It is not asked of a refusal written in the answer's place: that frame carries
        // nothing the record held.
        let mut kept_standing = answers.standing();
        let frame: &ControlFrame = match &shown {
            Cow::Owned(mapped) if !super::super::device_errors::fits(mapped, self.max_payload) => {
                // The host's edits made the answer larger than the stream carries, and the stream
                // ends the connection for a frame it cannot carry. A response is refused instead,
                // unless it answers an action, which the refusal must not say did not happen.
                refusal = match super::super::device_errors::too_large_for_the_device(mapped) {
                    Some(ControlFrame::Response(Response {
                        request_id,
                        outcome: Outcome::Error(error),
                    })) => Some(super::failure(request_id, answers.refusing(frame, error))),
                    other => other,
                };
                kept_standing = None;
                match &refusal {
                    Some(refusal) => refusal,
                    None => return Written::Withdrawn,
                }
            }
            _ => &shown,
        };
        #[cfg(test)]
        self.queued.fetch_add(1, Ordering::SeqCst);
        let _turn = self.turn.lock().await;
        if self.has_withdrawn() {
            // Found withdrawn here and not by a call to [`Self::withdraw`] when its registration
            // went, so the connection is ended as that call ends it.
            self.withdraw();
            return Written::Withdrawn;
        }
        if !self.fence() {
            // Outside the poll, where a durable write belongs: the fence itself only reads the
            // clock, and an expiry it observed has to be written down by something that can.
            self.authority.note_expiry();
            self.withdraw();
            return Written::Withdrawn;
        }
        // The feed's refusal is the last read that takes a lock: the connection table's read lock
        // and the connection's shares lock, which a withdrawal or a commit can hold. What it is
        // asked of, the connection's grants, is copied under those locks and returned with the
        // refusal, so that the attempt can ask it again after its copies with no lock.
        let feed_taken = || {
            if matches!(answers, Answers::Nothing) {
                return (None, false);
            }
            let grants = self
                .authority
                .controller
                .feed_grants_on(self.authority.connection_id);
            let refuses = grants
                .as_ref()
                .is_some_and(|grants| self.authority.controller.feed_refusal_in(grants).is_some());
            (grants, refuses)
        };
        let feed_refuses = || feed_taken().1;
        // What stands at the stream, asked in one place and taking no lock: every bound the answer
        // is written under, the decision a relayed batch rides on, and last the standing a kept
        // answer or a conflict was admitted under (the fence this host owes, the revision in force
        // and the connection's latch). Reading a bound's cell can wait, so the caller copies every
        // cell BEFORE the first read of a clock ([`Copied`]) and this compares the copies: after
        // the copies nothing it reads on the path that lets the answer through allocates, frees,
        // takes a lock or waits. A bound found ended notes its debt on the refusal's branch alone,
        // which no landing follows.
        let standing = |copied: &Copied| {
            copied_bounds_hold(
                &self.authority.controller,
                under,
                &copied.answer,
                HeldBound::stands_in,
            ) && relaying.as_ref().is_none_or(|relaying| {
                relaying
                    .grant
                    .holds(&self.authority.controller, &copied.relayed)
            }) && kept_standing.is_none_or(|footing| footing.ask(Ask::KEPT_ANSWER).is_ok())
        };
        // Outside the poll: the copies live for the one question.
        let decided = || {
            !feed_refuses()
                && standing(&Copied::of(under, relaying.as_ref()))
                && read_under.is_none_or(ReadUnder::stands)
        };
        if !decided() {
            return Written::Undecided;
        }
        // Set the first time a byte may have gone. Until then the stream is whole whatever
        // happens to this frame.
        let begun = AtomicBool::new(false);
        // The privacy state a read was made under is taken for the attempt and kept until the
        // bytes of the attempt are handed over, so a change of privacy mode is published before
        // the check or after the write, and never between them.
        let admits = |attempt: &mut dyn FnMut()| {
            let _standing = match read_under {
                Some(read_under) => match read_under.holding() {
                    Some(standing) => Some(standing),
                    None => return false,
                },
                None => None,
            };
            // The first fence is the early ask. The feed's refusal takes locks and is read next,
            // and it is the last read that does; the grants it was asked of are kept. The bounds'
            // cells are copied after it, which allocates, and the feed's refusal is asked of the
            // kept grants again before anything else is asked after the copies: it reads one
            // atomic word, and a refusal that rose while the copies were taken stops the frame.
            // What stands then is asked once, reading atomics and clocks alone, and the grant's
            // own expiry, which the bounds leave out, is read after that: the last ask before the
            // bytes are handed over. The copies and the grants are kept until the attempt has
            // handed its bytes over.
            //
            // A frame of a link that relays the rows above the live screen is held to the privacy
            // state the same way: the read side is taken without waiting, before the check, and
            // kept until the attempt has handed its bytes over, so a change of privacy mode is
            // published before the check or after the write and never between them. Where the
            // read side cannot be taken, a change is being published or waits to be, and this
            // attempt writes nothing: the batch is decided again, up to three times. A change that
            // publishes moves the generation, and the batch is then refused and the link ends. A
            // change that is given up publishes nothing, so the state is what it was, the client
            // may read as before, and the batch goes. The guard is a local of this closure, which
            // is not async: it is dropped when the attempt returns and is never held across an
            // await.
            let privacy = self.authority.controller.privacy.state();
            let _privacy_standing = match relaying
                .as_ref()
                .filter(|relaying| relaying.grant.privacy_generation.is_some())
            {
                Some(_) => match privacy.try_reading() {
                    Some(standing) => Some(standing),
                    None => return false,
                },
                None => None,
            };
            let mut copied = None;
            let grants;
            let admitted = self.fence()
                && {
                    let (taken, refuses) = feed_taken();
                    grants = taken;
                    !refuses
                }
                && {
                    let taken = copied.insert(Copied::of(under, relaying.as_ref()));
                    #[cfg(feature = "testing")]
                    self.authority.controller.after_the_feed_is_read.wait();
                    grants.as_ref().is_none_or(|grants| {
                        self.authority.controller.feed_refusal_in(grants).is_none()
                    }) && standing(taken)
                }
                && self.fence();
            if admitted {
                begun.store(true, Ordering::Release);
                attempt();
            }
            admitted
        };
        let redecide = relaying.as_ref().map(|relaying| relaying.redecide);
        let written = tokio::select! {
            written = self.sink.send_while(frame, &admits) => written,
            () = self.authority_lost(&decided, redecide) => {
                if !begun.load(Ordering::Acquire)
                    && !self.has_withdrawn()
                    && self.authority.stands().await
                {
                    return Written::Undecided;
                }
                self.withdraw();
                return Written::Withdrawn;
            }
        };
        match written {
            Ok(true) => {
                self.delivered(frame);
                Written::Sent
            }
            // Refused before the first byte, and not by the connection's own authority: only the
            // decision moved, and the stream is whole.
            Ok(false) if !begun.load(Ordering::Acquire) && self.fence() => Written::Undecided,
            // Refused at the boundary: the authority this connection writes under has gone, so the
            // connection goes with it rather than waiting to be asked for something else.
            Ok(false) => {
                self.authority.note_expiry();
                self.withdraw();
                Written::Withdrawn
            }
            Err(_) => Written::Withdrawn,
        }
    }

    /// Says who wants to hear that the answer to `request_id` reached the device.
    ///
    /// The sender goes with this connection, so a waiter whose device disconnected is told at once
    /// rather than left waiting for a frame nothing is going to write.
    pub fn on_delivery(&self, request_id: RequestId, tell: tokio::sync::oneshot::Sender<()>) {
        self.delivery
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(request_id, tell);
    }

    /// Tells whoever was waiting that this frame has been written.
    ///
    /// Only an answer that carries a result counts. A refusal or an unknown outcome is not an
    /// acceptance, and whatever is waiting for one is left to its own bound rather than told that
    /// something arrived which the device cannot act on.
    fn delivered(&self, frame: &ControlFrame) {
        let request_id = match frame {
            ControlFrame::Response(Response {
                request_id,
                outcome: Outcome::Ok(_),
            }) => *request_id,
            ControlFrame::Receipt(receipt) => receipt.request_id,
            _ => return,
        };
        let waiting = self
            .delivery
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&request_id);
        if let Some(waiting) = waiting {
            let _ = waiting.send(());
        }
    }

    /// Returns whether a byte of a frame may go on this connection at this instant.
    ///
    /// Synchronous on purpose: it is evaluated inside the poll that hands bytes to the stream, so
    /// no byte is accepted without it having just held. The latch is what a device revocation sets
    /// and what a withdrawn registration sets, by being removed ([`Controller::latch_registration`])
    /// or through [`Self::withdraw`]; the grant covers its own expiry. The registration itself is
    /// never read here, because it is behind a lock: it is read by the checks that can wait, which
    /// is every request and the watch below, and its going has already set the latch.
    fn fence(&self) -> bool {
        !self.has_withdrawn() && self.authority.has_time_left()
    }

    /// Resolves once this connection stops being one this host may write to, or the decision a
    /// relayed write is under stops holding.
    ///
    /// It polls, because the daemon's own revocation path withdraws a registration without
    /// knowing which network connections hold it, and a grant runs out on a clock rather than on
    /// an event. The interval only matters while a write is waiting, which is the only time
    /// anything is watching. A relayed write's decision is taken again here too, outside the poll
    /// where a durable write belongs.
    async fn authority_lost(
        &self,
        decided: &(dyn Fn() -> bool + Send + Sync),
        redecide: Option<&(dyn Fn() -> bool + Send + Sync)>,
    ) {
        loop {
            tokio::time::sleep(AUTHORITY_POLL).await;
            if self.has_withdrawn()
                || !self.authority.stands().await
                || !decided()
                || redecide.is_some_and(|redecide| !redecide())
            {
                return;
            }
        }
    }

    /// Withdraws this connection. No write begins after this returns.
    ///
    /// It does not wait for the turn, and it must not: a peer that has stopped reading would
    /// otherwise hold a revocation up for as long as it cared to. A write that is already in
    /// progress decided its bytes while the registration stood; closing the connection is what
    /// stops it reaching a peer that is no longer authorised to receive it.
    pub fn withdraw(&self) {
        self.withdrawn.store(true, Ordering::Release);
        self.sink.close();
    }

    fn has_withdrawn(&self) -> bool {
        self.withdrawn.load(Ordering::Acquire)
    }

    /// Takes the turn, as a frame being written does, and holds it until it is dropped.
    #[cfg(test)]
    pub(super) async fn hold_the_turn(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.turn.lock().await
    }

    /// How many writes have begun to wait for the turn.
    #[cfg(test)]
    pub(super) fn writes_queued(&self) -> usize {
        self.queued.load(Ordering::SeqCst)
    }
}
