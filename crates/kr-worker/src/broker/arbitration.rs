//! One arbitration for every pending resource, and exactly one resolution each.
//!
//! Section 11: "The host resolves each pending resource once through the encode, recheck, claim
//! and dispatch transaction... Reconnect reconciles upstream IDs and receipts; it does not reissue
//! an uncertain response."
//!
//! The order of the four steps is what makes the rule hold. Encoding happens *outside* the claim,
//! because encoding can be slow and a native answer that arrives during it must win. The recheck
//! and the claim happen together, so between deciding that the request is still answerable and
//! taking it nothing can move. The dispatch marker is committed before the answer is written to
//! the upstream, so a crash in the middle leaves a record that says an answer may already have
//! gone. And an answer whose outcome nobody can establish leaves the resource `uncertain` rather
//! than pending, because a pending resource is one a later answer could still claim.
//!
//! Every state change here is *planned* before it is *committed*. A plan validates and produces
//! the record as it would be; the caller writes that record durably and only then commits the plan
//! to memory. That split is what keeps a failed or racing write from leaving memory ahead of the
//! ledger.

use std::collections::BTreeMap;

use kr_protocol::gateway::{
    ArbitrationError, DownstreamRequestId, PendingResource, PendingState, check_transition,
};
use kr_protocol::ids::{ActorId, ApplicationInstanceId, BrokerBindingId, PendingResourceId};
use kr_protocol::scalars::{TimestampMs, Uuid};
use kr_protocol::session::Durability;

use crate::broker::error::{BrokerError, Result};

/// One pending resource and what has happened to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    /// The resource as clients see it.
    pub resource: PendingResource,
    /// The claim currently held, while one is.
    pub claim: Option<Claim>,
    /// True once an answer has left this host for the upstream.
    ///
    /// This is the flag that decides what a reconciliation does. A resource that was never
    /// dispatched is settled by what its upstream still holds; one that was dispatched and never
    /// confirmed is uncertain, and an uncertain resource is never answered a second time.
    pub dispatched: bool,
    /// Which writer holds the one admission to transmit an answer, once one does.
    ///
    /// A resource has three possible writers: the rich answer a component encoded, the native
    /// client's own answer travelling the forwarding path, and this host's own answer to a request
    /// it performs itself. Each consumes this, and there is one, so the second one to arrive is
    /// refused *before* its bytes go, or its operation runs, rather than recorded as a competing
    /// answer afterwards.
    pub transmitter: Option<Transmitter>,
    /// The binding whose decoder produced it, where one did.
    pub decoder: Option<BrokerBindingId>,
    /// The source event this request was recorded from.
    ///
    /// An interpretation must be of *this* frame. Without the link a decoder could interpret one
    /// request from another's bytes, and the ledger would record the wrong original beside the
    /// wrong identifier.
    pub source: Option<kr_protocol::ids::SourceEventHandle>,
    /// True when privacy mode stood when the broker recorded this request, or when a component
    /// decoded it: what a component is handed of it again, to observe it or to encode the answer, is
    /// made in privacy mode too. Once true it stays true.
    pub made_in_privacy: bool,
    /// The place this resource has in the order the broker recorded its resources in: unique, and
    /// higher for a later record. A resource's identifier says nothing of the order, and this does.
    pub recorded: u64,
}

impl Pending {
    /// Returns true while nobody's answer to the request may have gone, so that a component that
    /// starts again is still to be given it: the request is pending, or a rich answer holds it under
    /// a claim and nothing marks the answer as sent. Such a claim can still go back, and the request
    /// is then pending. A request the native client or this host answers, one whose marker is
    /// written, and one claimed by nobody are not.
    #[must_use]
    pub fn is_unanswered(&self) -> bool {
        match self.resource.state {
            PendingState::Pending => true,
            // Only a rich answer holds a claim: the native client's answer and this host's own are
            // admitted with none, so a claim here is a rich one (admitted or not yet).
            PendingState::Claimed => self.claim.is_some() && !self.dispatched,
            _ => false,
        }
    }
}

/// Which writer holds the one admission to transmit an answer for a pending resource.
///
/// Section 11 gives every pending resource one resolution, and a resolution is bytes reaching the
/// upstream. Three writers can produce those bytes, so the admission is exclusive and named: a
/// rich answer is admitted under the claim that encoded it, the native client's own answer is
/// admitted on the forwarding path it travels, and this host's own answer to a request it
/// performs itself is admitted with the request's record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transmitter {
    /// A rich answer, admitted under the claim named.
    Rich(Uuid),
    /// The native client's own answer, admitted as it was forwarded.
    Native,
    /// This host's answer to a reverse request, admitted before the operation ran.
    Host,
    /// An answer that went before this process started, read back from the dispatch marker.
    ///
    /// Which writer sent it is not recorded, because nothing needs it: what the marker says is
    /// that the one admission is spent, and that is what stops any writer taking it again.
    Spent,
}

impl Transmitter {
    /// Returns what a refusal calls this writer.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rich(_) => "a rich answer",
            Self::Native => "the native client's own answer",
            Self::Host => "this host's own answer to a request it performs",
            Self::Spent => "an answer this host had already sent",
        }
    }
}

/// What a transition does to a resource's dispatch marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Marker {
    /// Leaves the marker as it is.
    Keep,
    /// Sets the marker: an answer may have gone.
    Set,
    /// Clears the marker: an answer that was marked is proven not to have gone, so the resource
    /// is one nobody has answered.
    Clear,
}

impl Marker {
    /// Returns the marker a transition keeps for a resource whose marker is `set`: set when it is,
    /// and untouched when it is not.
    #[must_use]
    pub const fn kept(set: bool) -> Self {
        if set { Self::Set } else { Self::Keep }
    }
}

/// What a claim gives its holder.
///
/// The identifier is the point. Checking only the actor would let a claim that was released
/// resolve the *next* claim the same actor takes, which is two answers under one authority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claim {
    /// This claim, distinct from every other claim on this resource.
    pub claim_id: Uuid,
    /// The resource claimed.
    pub resource_id: PendingResourceId,
    /// The actor holding it.
    pub actor_id: ActorId,
    /// When the claim was taken.
    pub claimed_at: TimestampMs,
}

/// A validated state change that has not been applied yet.
///
/// The caller writes [`Transition::resource`] durably, then calls [`Arbitration::commit`]. Nothing
/// between those two points changes what the transition will do, because the arbitration is held
/// under the broker's one lock for both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transition {
    /// The resource as it will be.
    pub resource: PendingResource,
    /// The state it is in now, which the durable write is conditional on.
    pub from: PendingState,
    /// The claim this transition establishes or discharges.
    claim: Option<Claim>,
    /// Whether the transition takes the claim or gives it up.
    holds_claim: bool,
    /// What this transition does to the dispatch marker.
    marker: Marker,
    /// The writer this transition admits to transmit, when it admits one.
    transmitter: Option<Transmitter>,
    /// True when this transition gives the resource's transmission admission back.
    releases_transmitter: bool,
}

impl Transition {
    /// Returns the claim this transition establishes, for a caller that took one.
    #[must_use]
    pub fn claim(&self) -> Option<&Claim> {
        self.claim.as_ref()
    }

    /// Returns what this transition does to the dispatch marker.
    #[must_use]
    pub const fn marker(&self) -> Marker {
        self.marker
    }
}

/// Which resources one reconciliation is about.
///
/// A reconciliation knows what one upstream connection still has pending. It knows nothing about
/// any other, so applying its list to every resource this broker holds would cancel other
/// upstreams' requests for the crime of not being on a list that was never about them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReconcileScope {
    /// The application instance whose connection is reconciled.
    pub application_instance_id: ApplicationInstanceId,
    /// The gateway connection whose identifiers the list names.
    pub connection: kr_protocol::ids::GatewayConnectionId,
}

/// The broker's live arbitration.
#[derive(Debug, Default)]
pub struct Arbitration {
    /// The resources, by identity.
    by_id: BTreeMap<PendingResourceId, Pending>,
    by_request: BTreeMap<DownstreamRequestId, PendingResourceId>,
    /// Every resource this arbitration touched while the journal was faulted.
    ///
    /// Recovery commits all of them, whatever state they reached. Keeping only the unresolved
    /// ones would leave a request the upstream withdrew inside the gap recorded as pending for
    /// ever, because nothing would ever write its ending down.
    volatile_touched: std::collections::BTreeSet<PendingResourceId>,
    /// The place the next resource takes in the order of recording ([`Pending::recorded`]).
    next_recorded: u64,
}

impl Arbitration {
    /// An empty arbitration.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records one pending resource.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::InvalidArgument`] when the namespaced downstream identifier is
    /// already in use. Two live requests cannot share one identifier on one connection: the
    /// response correlation would be ambiguous, and an ambiguous correlation is how one answer
    /// resolves the wrong request.
    pub fn record(
        &mut self,
        resource: PendingResource,
        decoder: Option<BrokerBindingId>,
        source: Option<kr_protocol::ids::SourceEventHandle>,
    ) -> Result<()> {
        if let Some(existing) = self.by_request.get(&resource.request) {
            return Err(BrokerError::invalid(format!(
                "{} already names pending resource {existing}",
                resource.request
            )));
        }
        if resource.durability == Durability::Volatile {
            // Recorded inside a gap. Recovery commits it like everything else the gap touched;
            // without this a request that arrived while the journal was faulted would exist only
            // in memory and would be lost at the next restart.
            self.volatile_touched.insert(resource.resource_id);
        }
        self.by_request
            .insert(resource.request.clone(), resource.resource_id);
        let recorded = self.take_place();
        self.by_id.insert(
            resource.resource_id,
            Pending {
                resource,
                claim: None,
                dispatched: false,
                transmitter: None,
                decoder,
                source,
                made_in_privacy: false,
                recorded,
            },
        );
        Ok(())
    }

    /// Takes the next place in the order of recording.
    fn take_place(&mut self) -> u64 {
        let place = self.next_recorded;
        self.next_recorded = place.saturating_add(1);
        place
    }

    /// Returns the place the next resource takes in the order of recording: every resource recorded
    /// so far is before it, and every resource recorded after is at or after it.
    #[must_use]
    pub const fn next_recorded(&self) -> u64 {
        self.next_recorded
    }

    /// Returns every resource in the order the broker recorded them in, oldest first.
    #[must_use]
    pub fn in_recorded_order(&self) -> Vec<&Pending> {
        let mut all: Vec<&Pending> = self.by_id.values().collect();
        all.sort_by_key(|pending| pending.recorded);
        all
    }

    /// Replaces one resource with its verified interpretation.
    ///
    /// The resource keeps its identity and its place in the arbitration: this is the same request,
    /// now understood. Replacing it with a second resource would give one upstream request two
    /// identifiers and two answers.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when the resource has gone.
    pub fn set_interpretation(
        &mut self,
        resource_id: PendingResourceId,
        interpreted: PendingResource,
        decoder: BrokerBindingId,
    ) -> Result<()> {
        let pending = self.by_id.get_mut(&resource_id).ok_or_else(|| {
            BrokerError::unknown(format!("no pending resource {resource_id} to interpret"))
        })?;
        pending.resource = interpreted;
        pending.decoder = Some(decoder);
        Ok(())
    }

    /// Records that the request was made in privacy mode, for every component that is handed it. A
    /// request that is marked stays marked: a later attempt made outside privacy mode does not
    /// clear it.
    pub fn set_made_in_privacy(&mut self, resource_id: PendingResourceId, private: bool) {
        if let Some(pending) = self.by_id.get_mut(&resource_id) {
            pending.made_in_privacy |= private;
        }
    }

    /// Returns the source event one request was recorded from.
    #[must_use]
    pub fn source_of(
        &self,
        resource_id: PendingResourceId,
    ) -> Option<&kr_protocol::ids::SourceEventHandle> {
        self.by_id
            .get(&resource_id)
            .and_then(|pending| pending.source.as_ref())
    }

    /// Returns true when this downstream identifier already names a live resource.
    #[must_use]
    pub fn holds_request(&self, request: &DownstreamRequestId) -> bool {
        self.by_request.contains_key(request)
    }

    /// Restores a resource read back from the ledger, without the duplicate check.
    ///
    /// Recovery is not a second record: the identifiers were already unique when they were
    /// written, and refusing them now would drop what a restart is meant to recover. The claim is
    /// not restored, because the client that held it is gone; what is restored is whether an
    /// answer had already been dispatched, which is what a later reconciliation needs.
    pub fn restore(
        &mut self,
        resource: PendingResource,
        dispatched: bool,
        decoder: Option<BrokerBindingId>,
    ) {
        self.by_request
            .insert(resource.request.clone(), resource.resource_id);
        let recorded = self.take_place();
        self.by_id.insert(
            resource.resource_id,
            Pending {
                resource,
                claim: None,
                dispatched,
                // A resource whose marker was committed comes back with its one admission already
                // spent. Which writer spent it is not recorded and does not matter: what matters
                // is that neither may take it again, which is the whole of "never reissue".
                transmitter: dispatched.then_some(Transmitter::Spent),
                decoder,
                source: None,
                made_in_privacy: false,
                recorded,
            },
        );
    }

    /// Returns one resource.
    #[must_use]
    pub fn get(&self, resource_id: PendingResourceId) -> Option<&Pending> {
        self.by_id.get(&resource_id)
    }

    /// Returns the resource one downstream identifier names.
    #[must_use]
    pub fn by_request(&self, request: &DownstreamRequestId) -> Option<&Pending> {
        self.by_request
            .get(request)
            .and_then(|resource_id| self.by_id.get(resource_id))
    }

    /// Returns every resource, oldest identifier first.
    pub fn iter(&self) -> impl Iterator<Item = &Pending> {
        self.by_id.values()
    }

    /// Returns how many resources are in one state.
    #[must_use]
    pub fn count(&self, state: PendingState) -> usize {
        self.by_id
            .values()
            .filter(|pending| pending.resource.state == state)
            .count()
    }

    /// Plans the claim on one resource.
    ///
    /// This is the "recheck" half of the transaction. The caller has already encoded its answer;
    /// if a native answer arrived while it was encoding, the resource is no longer claimable and
    /// the caller is told the resolved state instead of dispatching over it.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when nothing has that identifier,
    /// [`BrokerError::Arbitration`] when the resource is already claimed or already resolved, and
    /// [`BrokerError::PreconditionFailed`] when its interpretation has not been verified.
    pub fn plan_claim(
        &self,
        resource_id: PendingResourceId,
        actor_id: &ActorId,
        now: TimestampMs,
    ) -> Result<Transition> {
        let pending = self
            .by_id
            .get(&resource_id)
            .ok_or_else(|| BrokerError::unknown(format!("no pending resource {resource_id}")))?;
        check_transition(pending.resource.state, PendingState::Claimed)?;
        // The one admission to transmit is already held, so there is no answer left to encode.
        // Without this a native answer on the wire would still leave the resource claimable, and
        // the claim would end in a second set of bytes for one request.
        if let Some(held) = pending.transmitter {
            return Err(BrokerError::denied(format!(
                "{} has already been admitted to transmit for {resource_id}",
                held.as_str()
            )));
        }
        if !pending.resource.interpretation_verified {
            return Err(BrokerError::PreconditionFailed {
                detail: format!(
                    "pending resource {resource_id} has not been interpreted by a granted decoder"
                ),
            });
        }
        if let Some(deadline) = pending.resource.deadline_ms.as_ref()
            && deadline.get() <= now.get()
        {
            return Err(BrokerError::PreconditionFailed {
                detail: format!("the upstream's deadline for {resource_id} has passed"),
            });
        }
        let mut resource = pending.resource.clone();
        resource.state = PendingState::Claimed;
        Ok(Transition {
            resource,
            from: pending.resource.state,
            claim: Some(Claim {
                claim_id: Uuid::from_bytes(*kr_ipc::new_uuid().as_bytes()),
                resource_id,
                actor_id: actor_id.clone(),
                claimed_at: now,
            }),
            holds_claim: true,
            marker: Marker::Keep,
            transmitter: None,
            releases_transmitter: false,
        })
    }

    /// Plans one claim taking the resource's exclusive transmission admission.
    ///
    /// The marker is **not** set here. Reserving and marking are two moments: an admission that is
    /// abandoned before its bytes — because a receipt marker could not be written, or because the
    /// caller gave it up — must leave the resource answerable, and a marker says an answer may
    /// already have gone. [`Arbitration::plan_dispatched`] is the second moment, immediately
    /// before the bytes.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] or [`BrokerError::PermissionDenied`] as the claim
    /// requires, and [`BrokerError::Arbitration`] when the admission is already held, because a
    /// second admission to dispatch is a second answer.
    pub fn plan_dispatch(&self, claim: &Claim) -> Result<Transition> {
        let pending = self.claimed_by(claim)?;
        if pending.dispatched || pending.transmitter.is_some() {
            return Err(BrokerError::Arbitration(ArbitrationError::AlreadyClaimed));
        }
        Ok(Transition {
            resource: pending.resource.clone(),
            from: pending.resource.state,
            claim: Some(claim.clone()),
            holds_claim: true,
            marker: Marker::Keep,
            transmitter: Some(Transmitter::Rich(claim.claim_id)),
            releases_transmitter: false,
        })
    }

    /// Plans the dispatch marker for the claim that holds the admission.
    ///
    /// This is what says an answer may already have gone, so it is committed immediately before
    /// the bytes and never earlier.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] or [`BrokerError::PermissionDenied`] as the claim
    /// requires, and [`BrokerError::Arbitration`] when this claim does not hold the resource's
    /// transmission admission.
    pub fn plan_dispatched(&self, claim: &Claim) -> Result<Transition> {
        // A claim that has been discharged since the admission was overtaken: a native answer took
        // the resource's transmission, or the server cleared the request. Nothing of this answer
        // has gone, and the caller is told where the resource stands.
        if let Some(pending) = self.by_id.get(&claim.resource_id)
            && pending.claim.is_none()
        {
            return Err(BrokerError::AnswerOvertaken {
                state: pending.resource.state,
            });
        }
        let pending = self.claimed_by(claim)?;
        if pending.transmitter != Some(Transmitter::Rich(claim.claim_id)) {
            return Err(BrokerError::Arbitration(ArbitrationError::AlreadyClaimed));
        }
        Ok(Transition {
            resource: pending.resource.clone(),
            from: pending.resource.state,
            claim: Some(claim.clone()),
            holds_claim: true,
            marker: Marker::Set,
            transmitter: Some(Transmitter::Rich(claim.claim_id)),
            releases_transmitter: false,
        })
    }

    /// Plans the exclusive admission of a writer that answers on the forwarding path.
    ///
    /// This is the other half of section 11's one resolution per resource. Two writers take the
    /// admission here rather than under a claim: the native client's own answer as it is
    /// forwarded, and this host's own answer to a request it performs itself, which is admitted
    /// with the request's record and before the operation runs.
    ///
    /// A native answer that arrives while a rich answer is still encoding wins: the claim it beats
    /// has not taken the admission, so this takes it and the rich answer is told the resolved
    /// state at its recheck. A writer that arrives after another has been admitted is refused
    /// **here**, before anything is forwarded or performed, because that would be the second
    /// answer to one request.
    ///
    /// The marker is set in the same transition. For these writers nothing sits between the
    /// admission and the bytes that a caller could abandon: the admission is taken immediately
    /// before the forwarding, or before the operation whose outcome the answer reports.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when nothing has that identifier,
    /// [`BrokerError::Arbitration`] when the resource has already ended, and
    /// [`BrokerError::PermissionDenied`] when the one admission is already held. A rich answer is
    /// admitted by [`Arbitration::plan_dispatch`] under its claim, never here.
    pub fn plan_writer_dispatch(
        &self,
        request: &DownstreamRequestId,
        writer: Transmitter,
    ) -> Result<Transition> {
        if !matches!(writer, Transmitter::Native | Transmitter::Host) {
            return Err(BrokerError::denied(format!(
                "{} is admitted under its own claim, not on the forwarding path",
                writer.as_str()
            )));
        }
        let pending = self.require_request(request)?;
        if pending.resource.state.is_terminal() {
            return Err(BrokerError::Arbitration(
                ArbitrationError::AlreadyResolved {
                    state: pending.resource.state,
                },
            ));
        }
        if let Some(held) = pending.transmitter {
            // A native answer arriving while a rich answer is only reserved takes the transmission
            // from it: the rich answer's marker is not written, so nothing of it has gone and its
            // holder can still be told it lost. Once the marker is written an answer may already
            // have gone, and a second one is refused here, before anything is forwarded.
            let reserved_only = writer == Transmitter::Native
                && matches!(held, Transmitter::Rich(_))
                && !pending.dispatched;
            if !reserved_only {
                return Err(BrokerError::denied(format!(
                    "{} has already been admitted to transmit for {}",
                    held.as_str(),
                    pending.resource.resource_id
                )));
            }
        }
        // The writer takes the resource's one claim, which is what the state machine already
        // means by `claimed`: one answer is on its way and no other may start. A rich claim this
        // beats is discharged, because its holder has nothing left to dispatch and the recheck
        // tells it so.
        let mut resource = pending.resource.clone();
        resource.state = PendingState::Claimed;
        Ok(Transition {
            resource,
            from: pending.resource.state,
            claim: None,
            holds_claim: false,
            marker: Marker::Set,
            transmitter: Some(writer),
            releases_transmitter: false,
        })
    }

    /// Plans the end of an answer [`Arbitration::plan_writer_dispatch`] admitted.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when nothing has that identifier,
    /// [`BrokerError::PermissionDenied`] when `writer` does not hold the admission, and
    /// [`BrokerError::Arbitration`] when the state cannot reach the one asked for.
    pub fn plan_writer_settled(
        &self,
        request: &DownstreamRequestId,
        writer: Transmitter,
        to: PendingState,
    ) -> Result<Transition> {
        let pending = self.require_request(request)?;
        if pending.transmitter != Some(writer) {
            return Err(BrokerError::denied(format!(
                "{} does not hold the admission on {}",
                writer.as_str(),
                pending.resource.resource_id
            )));
        }
        check_transition(pending.resource.state, to)?;
        let mut resource = pending.resource.clone();
        resource.state = to;
        Ok(Transition {
            resource,
            from: pending.resource.state,
            claim: None,
            holds_claim: false,
            marker: Marker::Set,
            transmitter: None,
            releases_transmitter: false,
        })
    }

    /// Plans giving a claim back, because nothing was dispatched under it.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::PermissionDenied`] when another claim holds the resource, and
    /// [`BrokerError::Arbitration`] when an answer has already gone, because a resource an answer
    /// went for is never handed back to somebody else.
    pub fn plan_release(&self, claim: &Claim) -> Result<Transition> {
        let pending = self.claimed_by(claim)?;
        if pending.dispatched {
            return Err(BrokerError::Arbitration(ArbitrationError::AlreadyClaimed));
        }
        // The reservation goes back with the claim. A resource whose transmission admission was
        // still held by a writer that sent nothing would be answerable by nobody.
        let mut transition = self.plan_from_claim(claim, PendingState::Pending, false)?;
        transition.releases_transmitter = true;
        Ok(transition)
    }

    /// Plans giving a claim back after its marker, because the transport proves that nothing went:
    /// no byte of the answer was queued.
    ///
    /// The marker is cleared with the claim and the transmission admission goes back, so the
    /// resource is one nobody has answered. On a connection that is still open it is answerable
    /// again; on one that has closed it is cancelled, as a closing connection settles a resource
    /// no answer went for. Only the claim that holds the admission can do this, and only after its
    /// marker: before it, [`Arbitration::plan_release`] is the way back.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::PermissionDenied`] when another claim holds the resource,
    /// [`BrokerError::Arbitration`] when this claim holds no marked admission, and the contract's
    /// own refusal when the resource has already ended.
    pub fn plan_unsent(
        &self,
        claim: &Claim,
        connection_open: impl Fn(kr_protocol::ids::GatewayConnectionId) -> bool,
    ) -> Result<Transition> {
        let pending = self.claimed_by(claim)?;
        if !pending.dispatched || pending.transmitter != Some(Transmitter::Rich(claim.claim_id)) {
            return Err(BrokerError::Arbitration(ArbitrationError::AlreadyClaimed));
        }
        let to = if connection_open(pending.resource.request.connection) {
            PendingState::Pending
        } else {
            PendingState::Cancelled
        };
        let mut transition = self.plan_from_claim(claim, to, false)?;
        transition.marker = Marker::Clear;
        transition.releases_transmitter = true;
        Ok(transition)
    }

    /// Plans the resolution of a claimed resource: the upstream confirmed the answer.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`], [`BrokerError::PermissionDenied`] or
    /// [`BrokerError::Arbitration`] as the claim, the actor or the state requires.
    pub fn plan_resolve(&self, claim: &Claim) -> Result<Transition> {
        self.require_dispatched(claim)?;
        self.plan_from_claim(claim, PendingState::Resolved, true)
    }

    /// Plans leaving a claimed resource uncertain: an answer went and nothing confirmed it.
    ///
    /// # Errors
    ///
    /// Returns the same failures [`Arbitration::plan_resolve`] does.
    pub fn plan_uncertain(&self, claim: &Claim) -> Result<Transition> {
        self.require_dispatched(claim)?;
        self.plan_from_claim(claim, PendingState::Uncertain, true)
    }

    /// Plans the record of the upstream answering or withdrawing the request itself.
    ///
    /// A native answer that arrives while a rich answer is encoding wins. The claim it beats is
    /// released as the upstream's own resolution rather than as a second dispatch, and the rich
    /// caller is later told the resolved state.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when nothing has that identifier, and
    /// [`BrokerError::Arbitration`] when the resource has already reached a terminal state.
    pub fn plan_upstream_resolved(&self, request: &DownstreamRequestId) -> Result<Transition> {
        let resource_id = *self
            .by_request
            .get(request)
            .ok_or_else(|| BrokerError::unknown(format!("no pending resource for {request}")))?;
        let pending = self
            .by_id
            .get(&resource_id)
            .ok_or_else(|| BrokerError::unknown(format!("no pending resource {resource_id}")))?;
        // An answer of this host's has already gone for it. The upstream answering as well does
        // not make that answer un-sent, and the outcome is genuinely unknown: the two may be the
        // same decision or they may not, and nothing here can tell. `Cancelled` would say the
        // upstream decided alone, which is the one thing that is certainly untrue.
        let to = if pending.dispatched {
            PendingState::Uncertain
        } else {
            PendingState::Cancelled
        };
        check_transition(pending.resource.state, to)?;
        let mut resource = pending.resource.clone();
        resource.state = to;
        Ok(Transition {
            resource,
            from: pending.resource.state,
            claim: None,
            holds_claim: false,
            marker: Marker::kept(pending.dispatched),
            transmitter: None,
            releases_transmitter: false,
        })
    }

    /// Applies a planned transition.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] when the resource has gone since the plan was made,
    /// which cannot happen while both are under the broker's lock and is reported rather than
    /// ignored if it ever does.
    pub fn commit(&mut self, transition: Transition) -> Result<PendingResource> {
        let resource_id = transition.resource.resource_id;
        if transition.resource.durability == Durability::Volatile {
            self.volatile_touched.insert(resource_id);
        }
        let pending = self.by_id.get_mut(&resource_id).ok_or_else(|| {
            BrokerError::unknown(format!("no pending resource {resource_id} to commit"))
        })?;
        pending.resource = transition.resource;
        pending.claim = if transition.holds_claim {
            transition.claim
        } else {
            None
        };
        pending.dispatched = match transition.marker {
            Marker::Keep => pending.dispatched,
            Marker::Set => true,
            Marker::Clear => false,
        };
        if transition.releases_transmitter {
            pending.transmitter = None;
        } else if let Some(admitted) = transition.transmitter {
            pending.transmitter = Some(admitted);
        }
        Ok(pending.resource.clone())
    }

    /// Expires every pending resource whose upstream deadline has passed.
    ///
    /// A claimed resource is never expired out from under its answer: the claim is what decides
    /// its outcome, and the deadline the upstream stated is about how long it will wait, not about
    /// what this host has already done.
    pub fn expire(&mut self, now: TimestampMs) -> Vec<PendingResource> {
        let mut expired = Vec::new();
        for pending in self.by_id.values_mut() {
            if pending.resource.state != PendingState::Pending {
                continue;
            }
            let Some(deadline) = pending.resource.deadline_ms.as_ref() else {
                continue;
            };
            if deadline.get() <= now.get() {
                pending.resource.state = PendingState::Expired;
                expired.push(pending.resource.clone());
            }
        }
        expired
    }

    /// Plans the reconciliation of one connection's records with what its upstream still has
    /// pending.
    ///
    /// The three outcomes are the whole contract:
    ///
    /// * The upstream still has it and this host never dispatched: nothing changes.
    /// * The upstream no longer has it: the upstream resolved it, and so does this host.
    /// * This host dispatched an answer and cannot tell whether it landed: uncertain, for ever.
    ///   Asking again is the one thing that must not happen, because the answer may already have
    ///   been applied.
    ///
    /// Only resources inside `scope` are considered. A reconciliation speaks for one upstream on
    /// one connection and for nothing else. A connection whose upstream is gone lists nothing.
    ///
    /// Nothing is applied here. The caller writes each transition durably and commits it, the
    /// same way it does for a single resource.
    #[must_use]
    pub fn plan_reconcile(
        &self,
        scope: ReconcileScope,
        still_open: &[DownstreamRequestId],
    ) -> Vec<Transition> {
        let open: std::collections::BTreeSet<&DownstreamRequestId> = still_open.iter().collect();
        let mut transitions = Vec::new();
        for pending in self.by_id.values() {
            if pending.resource.state.is_terminal() {
                continue;
            }
            if pending.resource.application_instance_id != scope.application_instance_id
                || pending.resource.request.connection != scope.connection
            {
                continue;
            }
            let to = if pending.dispatched {
                PendingState::Uncertain
            } else if open.contains(&pending.resource.request) {
                continue;
            } else {
                PendingState::Cancelled
            };
            let mut resource = pending.resource.clone();
            resource.state = to;
            transitions.push(Transition {
                resource,
                from: pending.resource.state,
                claim: None,
                holds_claim: false,
                marker: Marker::kept(pending.dispatched),
                transmitter: None,
                releases_transmitter: false,
            });
        }
        transitions
    }

    /// Marks every unresolved resource volatile, and returns the records that changed.
    ///
    /// The returned count of already-claimed identifiers is what the evidence gap carries: these
    /// are the ones a second response must never be emitted for, and they are carried across the
    /// gap rather than forgotten.
    pub fn enter_volatile(&mut self) -> (u64, Vec<PendingResource>) {
        let mut carried = 0;
        let mut changed = Vec::new();
        let mut touched = Vec::new();
        for (resource_id, pending) in &mut self.by_id {
            if pending.resource.state.is_terminal() {
                continue;
            }
            pending.resource.durability = Durability::Volatile;
            changed.push(pending.resource.clone());
            touched.push(*resource_id);
            if pending.resource.state == PendingState::Claimed || pending.dispatched {
                carried += 1;
            }
        }
        self.volatile_touched.extend(touched);
        (carried, changed)
    }

    /// Returns every resource that was touched while the journal was faulted.
    ///
    /// This is what recovery commits: the resources that lived inside a gap, in whatever state
    /// they actually reached, rather than a replay of the operations that produced them. A
    /// resource the upstream withdrew inside the gap is here too, so its ending is written down.
    #[must_use]
    pub fn volatile_records(&self) -> Vec<(PendingResource, Option<BrokerBindingId>, bool)> {
        self.volatile_touched
            .iter()
            .filter_map(|resource_id| self.by_id.get(resource_id))
            .map(|pending| {
                (
                    pending.resource.clone(),
                    pending.decoder,
                    pending.dispatched,
                )
            })
            .collect()
    }

    /// Forgets the record of what the gap touched, because it has been committed.
    pub fn clear_volatile_records(&mut self) {
        self.volatile_touched.clear();
    }

    /// Forgets every settled resource whose settlement is final, and returns how many it forgot.
    ///
    /// The ledger keeps every record; this is the live map, and it holds a settled resource only
    /// while something can still name it. Its own connection can: a second answer, the upstream's
    /// response and a request that reuses its identifier all arrive there, and the live record is
    /// what refuses each of them without a store read. So a resource is forgotten once it has
    /// reached a terminal state and its connection is not `open`. The one exception is a resource
    /// the open gap touched while `gap_open`: its state is written only when the recovery commits
    /// the gap, and the recovery reads it from here.
    pub fn forget_resolved(
        &mut self,
        open: impl Fn(kr_protocol::ids::GatewayConnectionId) -> bool,
        gap_open: bool,
    ) -> usize {
        let settled: Vec<PendingResourceId> = self
            .by_id
            .iter()
            .filter(|(resource_id, pending)| {
                pending.resource.state.is_terminal()
                    && !open(pending.resource.request.connection)
                    && !(gap_open && self.volatile_touched.contains(resource_id))
            })
            .map(|(resource_id, _)| *resource_id)
            .collect();
        for resource_id in &settled {
            if let Some(pending) = self.by_id.remove(resource_id) {
                self.by_request.remove(&pending.resource.request);
            }
            // Outside a gap the set holds nothing a recovery still owes, and inside one a resource
            // it holds is not forgotten.
            self.volatile_touched.remove(resource_id);
        }
        settled.len()
    }

    /// Refuses a settlement for a claim whose answer was never dispatched.
    ///
    /// Resolved and uncertain are both statements about an answer that went. A claim with no
    /// marker has sent nothing, so it has nothing to settle and the resource stays answerable.
    fn require_dispatched(&self, claim: &Claim) -> Result<()> {
        let pending = self.claimed_by(claim)?;
        if pending.dispatched {
            Ok(())
        } else {
            Err(BrokerError::Arbitration(
                ArbitrationError::ForbiddenTransition {
                    from: pending.resource.state,
                    to: PendingState::Resolved,
                },
            ))
        }
    }

    fn plan_from_claim(
        &self,
        claim: &Claim,
        to: PendingState,
        dispatched: bool,
    ) -> Result<Transition> {
        let pending = self.claimed_by(claim)?;
        check_transition(pending.resource.state, to)?;
        let mut resource = pending.resource.clone();
        resource.state = to;
        Ok(Transition {
            resource,
            from: pending.resource.state,
            claim: Some(claim.clone()),
            holds_claim: false,
            marker: Marker::kept(dispatched),
            transmitter: None,
            releases_transmitter: false,
        })
    }

    fn require_request(&self, request: &DownstreamRequestId) -> Result<&Pending> {
        let resource_id = *self
            .by_request
            .get(request)
            .ok_or_else(|| BrokerError::unknown(format!("no pending resource for {request}")))?;
        self.by_id
            .get(&resource_id)
            .ok_or_else(|| BrokerError::unknown(format!("no pending resource {resource_id}")))
    }

    fn claimed_by(&self, claim: &Claim) -> Result<&Pending> {
        let pending = self.by_id.get(&claim.resource_id).ok_or_else(|| {
            BrokerError::unknown(format!("no pending resource {}", claim.resource_id))
        })?;
        match pending.claim.as_ref() {
            Some(held) if held.claim_id == claim.claim_id => Ok(pending),
            Some(_) => Err(BrokerError::denied(format!(
                "another answer holds the claim on {}",
                claim.resource_id
            ))),
            None => Err(BrokerError::Arbitration(
                ArbitrationError::ForbiddenTransition {
                    from: pending.resource.state,
                    to: PendingState::Resolved,
                },
            )),
        }
    }
}

#[cfg(test)]
pub(in crate::broker) mod tests {
    use super::*;
    use kr_protocol::gateway::{NativeClassification, NativeMethodClass, PendingKind};
    use kr_protocol::ids::{
        GatewayConnectionId, SourceGeneration, UpstreamMethod, UpstreamRequestId,
    };
    use kr_protocol::scalars::Nullable;

    fn actor(name: &str) -> ActorId {
        ActorId::new(name).expect("valid")
    }

    fn instance() -> ApplicationInstanceId {
        ApplicationInstanceId::new(Uuid::from_bytes([2; 16]))
    }

    fn scope() -> ReconcileScope {
        ReconcileScope {
            application_instance_id: instance(),
            connection: GatewayConnectionId::new(1),
        }
    }

    pub(in crate::broker) fn resource(byte: u8, request: &str) -> PendingResource {
        PendingResource {
            resource_id: PendingResourceId::new(Uuid::from_bytes([byte; 16])),
            application_instance_id: instance(),
            request: DownstreamRequestId::new(
                GatewayConnectionId::new(1),
                UpstreamRequestId::new(request).expect("valid"),
            ),
            kind: PendingKind::Approval,
            method: UpstreamMethod::new("session/request_permission").expect("valid"),
            classification: NativeClassification::declared(NativeMethodClass::Mutation),
            source_generation: SourceGeneration::new(1),
            state: PendingState::Pending,
            durability: Durability::Durable,
            deadline_ms: Nullable::null(),
            recorded_at: TimestampMs::new(1),
            interpretation_verified: true,
        }
    }

    /// Reconciles and applies, the way the broker does under its lock.
    fn reconcile(
        arbitration: &mut Arbitration,
        scope: ReconcileScope,
        still_open: &[DownstreamRequestId],
    ) {
        for transition in arbitration.plan_reconcile(scope, still_open) {
            arbitration.commit(transition).expect("committed");
        }
    }

    fn state_of(arbitration: &Arbitration, resource_id: PendingResourceId) -> PendingState {
        arbitration
            .get(resource_id)
            .expect("recorded")
            .resource
            .state
    }

    /// Takes a claim and applies it, the way the broker does under its lock.
    fn claim(
        arbitration: &mut Arbitration,
        resource_id: PendingResourceId,
        who: &str,
        now: u64,
    ) -> Result<Claim> {
        let transition = arbitration.plan_claim(resource_id, &actor(who), TimestampMs::new(now))?;
        let claim = transition.claim().cloned().expect("a claim was planned");
        arbitration.commit(transition)?;
        Ok(claim)
    }

    #[test]
    fn resources_are_listed_in_the_order_they_were_recorded_whatever_their_identifiers() {
        let mut arbitration = Arbitration::new();
        for (byte, request) in [(9, "1"), (3, "2"), (7, "3"), (1, "4"), (8, "5")] {
            arbitration
                .record(resource(byte, request), None, None)
                .expect("recorded");
        }
        let recorded: Vec<&str> = arbitration
            .in_recorded_order()
            .into_iter()
            .map(|pending| pending.resource.request.upstream.as_str())
            .collect();
        assert_eq!(recorded, ["1", "2", "3", "4", "5"]);
        // The identifiers run the other way for these five, so the order is not theirs.
        let by_identifier: Vec<&str> = arbitration
            .iter()
            .map(|pending| pending.resource.request.upstream.as_str())
            .collect();
        assert_ne!(by_identifier, recorded);
    }

    #[test]
    fn the_recording_boundary_separates_what_was_recorded_before_from_what_comes_after() {
        let mut arbitration = Arbitration::new();
        arbitration
            .record(resource(5, "1"), None, None)
            .expect("recorded");
        arbitration
            .record(resource(2, "2"), None, None)
            .expect("recorded");
        let boundary = arbitration.next_recorded();
        arbitration
            .record(resource(9, "3"), None, None)
            .expect("recorded");
        let place = |byte: u8| {
            arbitration
                .get(PendingResourceId::new(Uuid::from_bytes([byte; 16])))
                .expect("recorded")
                .recorded
        };
        assert!(place(5) < boundary && place(2) < boundary);
        assert!(place(9) >= boundary);
        assert!(place(5) < place(2) && place(2) < place(9));
    }

    #[test]
    fn a_resource_read_back_from_the_ledger_takes_its_place_after_those_before_it() {
        let mut arbitration = Arbitration::new();
        arbitration
            .record(resource(5, "1"), None, None)
            .expect("recorded");
        arbitration.restore(resource(2, "2"), false, None);
        arbitration
            .record(resource(1, "3"), None, None)
            .expect("recorded");
        let order: Vec<&str> = arbitration
            .in_recorded_order()
            .into_iter()
            .map(|pending| pending.resource.request.upstream.as_str())
            .collect();
        assert_eq!(order, ["1", "2", "3"]);
    }

    #[test]
    fn one_resource_takes_one_claim() {
        let mut arbitration = Arbitration::new();
        let resource = resource(7, "11");
        let resource_id = resource.resource_id;
        arbitration.record(resource, None, None).expect("recorded");
        let held = claim(&mut arbitration, resource_id, "device-1", 2).expect("claimed");
        assert!(
            claim(&mut arbitration, resource_id, "device-2", 3).is_err(),
            "a second answer cannot claim a resource that is already claimed"
        );
        let reserved = arbitration.plan_dispatch(&held).expect("reserved");
        arbitration.commit(reserved).expect("committed");
        let marked = arbitration.plan_dispatched(&held).expect("marked");
        arbitration.commit(marked).expect("committed");
        let resolve = arbitration.plan_resolve(&held).expect("planned");
        arbitration.commit(resolve).expect("committed");
        assert!(
            claim(&mut arbitration, resource_id, "device-2", 4).is_err(),
            "a resolved resource takes no further claim"
        );
    }

    /// A marked claim whose answer the transport proves was never queued goes back with its
    /// marker. The resource is answerable again while its connection is open, and cancelled once
    /// it has closed; an answer that went is still never undone.
    #[test]
    fn a_marked_claim_proven_unsent_goes_back_on_an_open_connection_and_cancels_on_a_closed_one() {
        let marked_claim = |arbitration: &mut Arbitration, resource_id| {
            let held = claim(arbitration, resource_id, "device-1", 2).expect("claimed");
            let reserved = arbitration.plan_dispatch(&held).expect("reserved");
            arbitration.commit(reserved).expect("committed");
            let marked = arbitration.plan_dispatched(&held).expect("marked");
            arbitration.commit(marked).expect("committed");
            held
        };
        for open in [true, false] {
            let mut arbitration = Arbitration::new();
            let resource = resource(7, "11");
            let resource_id = resource.resource_id;
            arbitration.record(resource, None, None).expect("recorded");
            let held = marked_claim(&mut arbitration, resource_id);
            assert!(
                arbitration.get(resource_id).expect("held").dispatched,
                "the marker is set"
            );
            assert!(
                arbitration.plan_release(&held).is_err(),
                "a plain release refuses a marked claim: the marker says an answer may have gone"
            );

            let unsent = arbitration
                .plan_unsent(&held, |_| open)
                .expect("the marked claim is given back");
            assert_eq!(unsent.marker(), Marker::Clear);
            arbitration.commit(unsent).expect("committed");

            let after = arbitration.get(resource_id).expect("held");
            assert!(!after.dispatched, "the marker is cleared with the claim");
            assert_eq!(after.claim, None);
            assert_eq!(after.transmitter, None);
            if open {
                assert_eq!(after.resource.state, PendingState::Pending);
                let again = marked_claim(&mut arbitration, resource_id);
                let resolve = arbitration.plan_resolve(&again).expect("planned");
                arbitration.commit(resolve).expect("committed");
                assert_eq!(
                    state_of(&arbitration, resource_id),
                    PendingState::Resolved,
                    "the next answer is admitted and settles it"
                );
            } else {
                assert_eq!(after.resource.state, PendingState::Cancelled);
            }
            assert!(
                arbitration.plan_unsent(&held, |_| open).is_err(),
                "a claim that was given back gives nothing back twice"
            );
        }

        // A claim that holds no marker has nothing to undo: it is released the plain way.
        let mut arbitration = Arbitration::new();
        let resource = resource(8, "12");
        let resource_id = resource.resource_id;
        arbitration.record(resource, None, None).expect("recorded");
        let held = claim(&mut arbitration, resource_id, "device-1", 2).expect("claimed");
        let reserved = arbitration.plan_dispatch(&held).expect("reserved");
        arbitration.commit(reserved).expect("committed");
        assert!(arbitration.plan_unsent(&held, |_| true).is_err());
    }

    #[test]
    fn a_released_claim_cannot_resolve_the_claim_that_replaced_it() {
        let mut arbitration = Arbitration::new();
        let resource = resource(7, "11");
        let resource_id = resource.resource_id;
        arbitration.record(resource, None, None).expect("recorded");
        let released = claim(&mut arbitration, resource_id, "device-1", 2).expect("claimed");
        let gives_back = arbitration.plan_release(&released).expect("planned");
        arbitration.commit(gives_back).expect("committed");
        // The same actor claims again. The old claim names an older attempt and must not resolve
        // the new one.
        let fresh = claim(&mut arbitration, resource_id, "device-1", 3).expect("claimed again");
        assert_ne!(released.claim_id, fresh.claim_id);
        assert!(arbitration.plan_resolve(&released).is_err());
        let reserved = arbitration.plan_dispatch(&fresh).expect("reserved");
        arbitration.commit(reserved).expect("committed");
        let marked = arbitration.plan_dispatched(&fresh).expect("marked");
        arbitration.commit(marked).expect("committed");
        arbitration
            .plan_resolve(&fresh)
            .expect("the claim in force resolves it");
    }

    #[test]
    fn a_duplicate_downstream_identifier_is_refused() {
        let mut arbitration = Arbitration::new();
        arbitration
            .record(resource(7, "11"), None, None)
            .expect("recorded");
        assert!(arbitration.record(resource(8, "11"), None, None).is_err());
        // The same identifier on another connection is a different resource.
        let mut other = resource(8, "11");
        other.request =
            DownstreamRequestId::new(GatewayConnectionId::new(2), other.request.upstream.clone());
        arbitration.record(other, None, None).expect("recorded");
    }

    #[test]
    fn a_native_answer_that_lands_before_the_recheck_wins() {
        let mut arbitration = Arbitration::new();
        let resource = resource(7, "11");
        let resource_id = resource.resource_id;
        let request = resource.request.clone();
        arbitration.record(resource, None, None).expect("recorded");

        // The rich answer has been encoded by its component and has not reached the recheck yet;
        // the encoding itself happens outside this type, which is the point of the order. The
        // upstream answers itself in that window.
        let native = arbitration
            .plan_upstream_resolved(&request)
            .expect("the upstream answered itself");
        arbitration.commit(native).expect("committed");

        // Now the rich answer reaches the recheck, and there is nothing left to claim.
        assert!(
            arbitration
                .plan_claim(resource_id, &actor("device-1"), TimestampMs::new(5))
                .is_err(),
            "the encoded answer must not be dispatched over the native one"
        );
        assert_eq!(
            arbitration
                .get(resource_id)
                .expect("recorded")
                .resource
                .state,
            PendingState::Cancelled
        );
    }

    #[test]
    fn a_reconciliation_never_reissues_an_uncertain_answer() {
        let mut arbitration = Arbitration::new();
        let dispatched = resource(7, "11");
        let dispatched_id = dispatched.resource_id;
        let dispatched_request = dispatched.request.clone();
        let untouched = resource(8, "12");
        let untouched_id = untouched.resource_id;
        let untouched_request = untouched.request.clone();
        let withdrawn = resource(9, "13");
        let withdrawn_id = withdrawn.resource_id;
        arbitration
            .record(dispatched, None, None)
            .expect("recorded");
        arbitration.record(untouched, None, None).expect("recorded");
        arbitration.record(withdrawn, None, None).expect("recorded");

        let held = claim(&mut arbitration, dispatched_id, "device-1", 2).expect("claimed");
        let reserved = arbitration.plan_dispatch(&held).expect("reserved");
        arbitration
            .commit(reserved)
            .expect("the reservation is taken");
        let marker = arbitration.plan_dispatched(&held).expect("planned");
        arbitration.commit(marker).expect("the marker is committed");

        reconcile(
            &mut arbitration,
            scope(),
            &[dispatched_request, untouched_request],
        );
        assert_eq!(
            state_of(&arbitration, dispatched_id),
            PendingState::Uncertain
        );
        assert_eq!(state_of(&arbitration, untouched_id), PendingState::Pending);
        assert_eq!(
            state_of(&arbitration, withdrawn_id),
            PendingState::Cancelled
        );
        assert!(
            claim(&mut arbitration, dispatched_id, "device-1", 5).is_err(),
            "an uncertain resource is never answered again"
        );
    }

    #[test]
    fn a_reconciliation_touches_only_the_connection_it_speaks_for() {
        let mut arbitration = Arbitration::new();
        let mine = resource(7, "11");
        let mine_id = mine.resource_id;
        arbitration.record(mine, None, None).expect("recorded");

        let mut another_instance = resource(8, "21");
        another_instance.application_instance_id =
            ApplicationInstanceId::new(Uuid::from_bytes([3; 16]));
        let another_instance_id = another_instance.resource_id;
        arbitration
            .record(another_instance, None, None)
            .expect("recorded");

        let mut another_connection = resource(9, "31");
        another_connection.request = DownstreamRequestId::new(
            GatewayConnectionId::new(2),
            UpstreamRequestId::new("31").expect("valid"),
        );
        let another_connection_id = another_connection.resource_id;
        arbitration
            .record(another_connection, None, None)
            .expect("recorded");

        // The connection lists nothing. Only its own resource is withdrawn.
        reconcile(&mut arbitration, scope(), &[]);
        assert_eq!(state_of(&arbitration, mine_id), PendingState::Cancelled);
        assert_eq!(
            arbitration
                .get(another_instance_id)
                .expect("recorded")
                .resource
                .state,
            PendingState::Pending
        );
        assert_eq!(
            arbitration
                .get(another_connection_id)
                .expect("recorded")
                .resource
                .state,
            PendingState::Pending
        );
    }

    /// KR-REQ-11.33: a rich answer to a pending approval whose interpretation no granted decoder
    /// verified is refused at the claim, with a precondition failure that says the resource was
    /// not interpreted. This is the claim step the broker takes under its lock; it does not show
    /// the wire or what a page offers a person.
    #[test]
    fn an_uninterpreted_resource_is_not_an_answerable_approval() {
        let mut arbitration = Arbitration::new();
        let mut resource = resource(7, "11");
        resource.interpretation_verified = false;
        let resource_id = resource.resource_id;
        arbitration.record(resource, None, None).expect("recorded");
        let refused = claim(&mut arbitration, resource_id, "device-1", 2);
        assert!(
            matches!(refused, Err(BrokerError::PreconditionFailed { ref detail })
                if detail.contains("has not been interpreted")),
            "{refused:?}"
        );
    }

    #[test]
    fn a_claim_is_refused_after_the_upstream_deadline() {
        let mut arbitration = Arbitration::new();
        let mut resource = resource(7, "11");
        resource.deadline_ms = Nullable::some(TimestampMs::new(100));
        let resource_id = resource.resource_id;
        arbitration.record(resource, None, None).expect("recorded");
        assert!(claim(&mut arbitration, resource_id, "device-1", 200).is_err());
        claim(&mut arbitration, resource_id, "device-1", 50).expect("inside the deadline");
    }

    #[test]
    fn a_request_is_unanswered_while_pending_or_held_by_a_rich_claim_with_no_marker() {
        let mut arbitration = Arbitration::new();
        let record = |arbitration: &mut Arbitration, byte: u8| {
            let resource = resource(byte, &byte.to_string());
            let id = resource.resource_id;
            arbitration.record(resource, None, None).expect("recorded");
            id
        };
        let unanswered = |arbitration: &Arbitration, id: PendingResourceId| {
            arbitration.get(id).expect("recorded").is_unanswered()
        };

        let rich = record(&mut arbitration, 1);
        assert!(unanswered(&arbitration, rich), "pending");
        let held = claim(&mut arbitration, rich, "device-1", 2).expect("claimed");
        assert!(
            unanswered(&arbitration, rich),
            "a claim is taken and its answer not yet admitted"
        );
        let admitted = arbitration.plan_dispatch(&held).expect("planned");
        arbitration.commit(admitted).expect("committed");
        assert!(
            unanswered(&arbitration, rich),
            "a rich answer is admitted and not marked"
        );
        let marked = arbitration.plan_dispatched(&held).expect("planned");
        arbitration.commit(marked).expect("committed");
        assert!(
            !unanswered(&arbitration, rich),
            "an answer that may have gone"
        );
        let unsent = arbitration.plan_unsent(&held, |_| true).expect("planned");
        arbitration.commit(unsent).expect("committed");
        assert!(
            unanswered(&arbitration, rich),
            "the answer proved unsent: the request is pending again"
        );

        for (byte, writer) in [(2, Transmitter::Native), (3, Transmitter::Host)] {
            let id = record(&mut arbitration, byte);
            let request = arbitration
                .get(id)
                .expect("recorded")
                .resource
                .request
                .clone();
            let admitted = arbitration
                .plan_writer_dispatch(&request, writer)
                .expect("planned");
            arbitration.commit(admitted).expect("committed");
            assert_eq!(state_of(&arbitration, id), PendingState::Claimed);
            assert!(
                !unanswered(&arbitration, id),
                "{writer:?} answers the request"
            );
        }

        let mut orphan = resource(4, "4");
        orphan.state = PendingState::Claimed;
        let orphan_id = orphan.resource_id;
        arbitration.restore(orphan, false, None);
        assert!(
            !unanswered(&arbitration, orphan_id),
            "a claim nobody holds cannot go back"
        );

        let settled = record(&mut arbitration, 5);
        let request = arbitration
            .get(settled)
            .expect("recorded")
            .resource
            .request
            .clone();
        let resolved = arbitration
            .plan_upstream_resolved(&request)
            .expect("planned");
        arbitration.commit(resolved).expect("committed");
        assert!(!unanswered(&arbitration, settled), "resolved");
    }

    #[test]
    fn entering_volatile_counts_what_must_never_be_answered_twice() {
        let mut arbitration = Arbitration::new();
        let claimed = resource(7, "11");
        let claimed_id = claimed.resource_id;
        arbitration.record(claimed, None, None).expect("recorded");
        arbitration
            .record(resource(8, "12"), None, None)
            .expect("recorded");
        let held = claim(&mut arbitration, claimed_id, "device-1", 2).expect("claimed");
        let marker = arbitration.plan_dispatch(&held).expect("planned");
        arbitration.commit(marker).expect("committed");
        let (carried, changed) = arbitration.enter_volatile();
        assert_eq!(carried, 1);
        assert_eq!(changed.len(), 2);
        for pending in arbitration.iter() {
            assert_eq!(pending.resource.durability, Durability::Volatile);
        }
    }

    #[test]
    fn a_deadline_expires_a_pending_resource_and_not_a_claimed_one() {
        let mut arbitration = Arbitration::new();
        let mut waiting = resource(7, "11");
        waiting.deadline_ms = Nullable::some(TimestampMs::new(100));
        let waiting_id = waiting.resource_id;
        let mut answered = resource(8, "12");
        answered.deadline_ms = Nullable::some(TimestampMs::new(100));
        let answered_id = answered.resource_id;
        arbitration.record(waiting, None, None).expect("recorded");
        arbitration.record(answered, None, None).expect("recorded");
        claim(&mut arbitration, answered_id, "device-1", 50).expect("claimed");
        let expired = arbitration.expire(TimestampMs::new(200));
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].resource_id, waiting_id);
        assert_eq!(
            arbitration
                .get(answered_id)
                .expect("recorded")
                .resource
                .state,
            PendingState::Claimed
        );
    }

    /// A settled resource is kept while its connection is open, identifier and all, and forgotten
    /// once the connection has gone; a pending one is kept either way, because a connection ending
    /// is not an answer.
    #[test]
    fn a_settled_resource_is_forgotten_once_its_connection_has_gone() {
        let mut arbitration = Arbitration::new();
        let settled = resource(7, "11");
        let settled_id = settled.resource_id;
        let waiting = resource(8, "12");
        let waiting_id = waiting.resource_id;
        arbitration
            .record(settled.clone(), None, None)
            .expect("recorded");
        arbitration.record(waiting, None, None).expect("recorded");
        let withdrawn = arbitration
            .plan_upstream_resolved(&settled.request)
            .expect("planned");
        arbitration.commit(withdrawn).expect("committed");

        assert_eq!(arbitration.forget_resolved(|_| true, false), 0);
        assert!(
            arbitration.get(settled_id).is_some(),
            "its connection is open"
        );
        assert!(
            arbitration.holds_request(&settled.request),
            "so its identifier is still taken"
        );

        assert_eq!(arbitration.forget_resolved(|_| false, false), 1);
        assert!(arbitration.get(settled_id).is_none());
        assert!(!arbitration.holds_request(&settled.request));
        assert_eq!(
            arbitration
                .get(waiting_id)
                .expect("a pending resource is kept")
                .resource
                .state,
            PendingState::Pending
        );
    }

    /// A settlement the open gap touched is kept while the gap is open, because the recovery
    /// writes it from here, and forgotten once the gap has been written.
    #[test]
    fn a_settlement_the_open_gap_touched_is_kept_until_the_gap_is_written() {
        let mut arbitration = Arbitration::new();
        let settled = resource(7, "11");
        let settled_id = settled.resource_id;
        arbitration
            .record(settled.clone(), None, None)
            .expect("recorded");
        arbitration.enter_volatile();
        let withdrawn = arbitration
            .plan_upstream_resolved(&settled.request)
            .expect("planned");
        arbitration.commit(withdrawn).expect("committed");

        assert_eq!(arbitration.forget_resolved(|_| false, true), 0);
        assert_eq!(
            arbitration.volatile_records().len(),
            1,
            "the recovery still reads it"
        );
        arbitration.clear_volatile_records();
        assert_eq!(arbitration.forget_resolved(|_| false, false), 1);
        assert!(arbitration.get(settled_id).is_none());
    }
}
