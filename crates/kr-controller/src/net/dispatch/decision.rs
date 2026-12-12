//! Deciding a request: the registry's entry, the registration, the grant through the one
//! intersection.

use kr_protocol::actor::ActorIngress;
use kr_protocol::authority::{
    EffectClass, HistoryFilter, MethodEntry, RequiredAuthority, ResourceSelectorKind,
};
use kr_protocol::envelope::{ControlFrame, MutationRequest, ParamsValue, Request};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::ids::{AuthorityRevision, GrantId, RequestId, SessionId};
use kr_protocol::method::{Method, MethodGroup};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::CanonicalSet;
use kr_transport::window::AcceptedDeadline;

use crate::config::ceilings::CeilingRefusal;
use crate::grants::policy::HeldBound;
use crate::service::Footing;
use crate::service::net::lifetimes::GrantStanding;

use super::acting::{Acting, Held};
use super::output::{Answers, RELAY_DECISIONS, ReadUnder, RemoteOutput, Written};
use super::{RemoteConnection, failure};

/// One request of this connection's as the host decided it: what was asked, and the decision,
/// which carries the time bounds the request stands on. What is cut from the decision ends by
/// them, and the answer is written under them.
#[derive(Clone, Debug)]
pub(super) struct Asked {
    session_id: Option<SessionId>,
    entry: &'static MethodEntry,
    claims_geometry: bool,
    pub(super) decision: super::super::DeviceDecision,
    /// The grant the request was decided under, which everything the answer and the forwarded
    /// request carry of a grant is read from. It is never chosen again for the same request.
    pub(super) acting: Acting,
    /// The method whose answer the frame carries, which is what decides how the answer is shown.
    ///
    /// It is the entry's own method for a request answered by what it asks for. A retained answer
    /// is decided as a read of a receipt, under `action.read`'s entry, and is still the answer to
    /// the method it was kept for, so the two differ there.
    pub(super) shown_as: Method,
    /// For an answer kept from an earlier submission of the action, which a device is shown only
    /// as a read of what that submission produced, the footing of the authority the request was
    /// admitted under. The answer is written only while the standing it was checked under holds
    /// ([`Answers::Kept`]).
    kept: Option<Footing>,
    /// For a mutation, the footing of the authority the request was admitted under. A reply that
    /// names a reused identifier is read from a record whatever door found it (the route, the
    /// door's own stores, a service), and is written only while the standing it was checked under
    /// holds ([`Answers::Conflict`]).
    admitted: Option<Footing>,
    /// For a page of retained output, an agent's retained entries, a context for a voice call, a
    /// receipt a session's worker gave, an answer a session's worker gave from its receipt for a
    /// repeated mutation, or an answer with text a model wrote, the privacy state it was read
    /// under, which the answer is released under ([`RemoteConnection::write_answer`]). A page and a
    /// snapshot read while privacy mode is on are never released; a receipt, or an answer a worker
    /// gave from its receipt, read then is released if its own session owed no removal when the
    /// read began, and is refused, or told as an outcome not shown, once the state has moved; a
    /// voice context read then is released only while that same state stands, and any change of it
    /// gives the refusal a context read that privacy mode moved under is given. A receipt the
    /// daemon keeps and an answer the daemon's own stores kept have none, because the removal does
    /// not reach those stores; nor has a close a worker answers from its receipt, because a
    /// close's result holds no text a session or a model wrote.
    pub(super) read_under: Option<ReadUnder>,
    /// For an answer with text a model wrote, the same answer without it, which is written in its
    /// place once `read_under` no longer stands.
    pub(super) withheld: Option<ParamsValue>,
}

impl Asked {
    /// Returns the same decision, for an answer that is shown as `method`'s.
    pub(super) fn answering(self, method: Method) -> Self {
        Self {
            shown_as: method,
            ..self
        }
    }

    /// Returns the same decision, for a request admitted under the authority `admitted` stands on.
    pub(super) fn admitted_under(self, admitted: Footing) -> Self {
        Self {
            admitted: Some(admitted),
            ..self
        }
    }

    /// Returns the same decision, for an answer kept from an earlier submission of the action
    /// whose request was admitted under the authority `admitted` stands on.
    pub(super) fn kept(self, admitted: Footing) -> Self {
        Self {
            kept: Some(admitted.clone()),
            admitted: Some(admitted),
            ..self
        }
    }

    /// Whether the answer is held as one kept from an earlier submission of the action, for a test
    /// that a service marks the copy it reads from its own record.
    #[cfg(test)]
    pub(super) const fn is_kept(&self) -> bool {
        self.kept.is_some()
    }

    /// What `frame`, the answer this was decided for, is the answer to.
    fn answers(&self, frame: &ControlFrame) -> Answers {
        if self.shown_as.entry().effect != EffectClass::Write {
            Answers::Read
        } else if let Some(admitted) = &self.kept {
            Answers::Kept(admitted.clone())
        } else if let Some(admitted) = &self.admitted
            && crate::given::names_a_reused_identifier(frame)
        {
            Answers::Conflict(admitted.clone())
        } else {
            Answers::Action
        }
    }
}

/// The answer to one frame from the device, with the decision its request was taken under when the
/// request got that far ([`RemoteConnection::write_answer`]).
#[derive(Debug)]
pub struct Answered {
    pub(super) frame: ControlFrame,
    pub(super) asked: Option<Asked>,
}

impl Answered {
    /// The frame this answers with.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub const fn frame(&self) -> &ControlFrame {
        &self.frame
    }
}

/// What a device is told when privacy mode moved while a page of a session's images was read.
const IMAGE_LIST_MOVED: &str =
    "this list was read under a privacy state that has since changed, so it is not shown";

/// A page of retained output, or a snapshot of an agent's retained entries, answered with none of
/// its text and the range it covered said to be gone, as privacy mode left it; a context for a
/// voice call or a page of a session's images answered with the refusal a read that privacy mode
/// moved under is given; any other result, a receipt's among them, refused as one that cannot be
/// shown; and a refusal as it is.
///
/// An answer that is not one this host can read is not passed on in its place.
fn without_its_output(frame: &ControlFrame, method: Method) -> ControlFrame {
    use kr_protocol::envelope::{Outcome, Response};

    let ControlFrame::Response(Response {
        request_id,
        outcome: Outcome::Ok(value),
    }) = frame
    else {
        return frame.clone();
    };
    if method == Method::VoiceContext {
        return failure(
            *request_id,
            ProtocolError::new(ErrorCode::ResourceUnavailable, crate::voice::CONTEXT_MOVED),
        );
    }
    if method == Method::SessionImages {
        return failure(
            *request_id,
            ProtocolError::new(ErrorCode::ResourceUnavailable, IMAGE_LIST_MOVED),
        );
    }
    let withheld = match method {
        Method::AgentSnapshot => value
            .to_typed::<kr_protocol::agent::AgentSnapshotResult>()
            .ok()
            .and_then(|snapshot| ParamsValue::from_typed(&withheld_snapshot(snapshot)).ok()),
        Method::HistoryPage => value
            .to_typed::<kr_protocol::recovery::HistoryPageResult>()
            .ok()
            .and_then(|page| ParamsValue::from_typed(&crate::service::withheld_page(&page)).ok()),
        _ => None,
    };
    match withheld {
        Some(value) => ControlFrame::Response(Response {
            request_id: *request_id,
            outcome: Outcome::Ok(value),
        }),
        None => failure(
            *request_id,
            ProtocolError::new(
                ErrorCode::ResourceUnavailable,
                "this retained output cannot be shown",
            ),
        ),
    }
}

/// A snapshot of an agent's retained entries as a read made after privacy mode removed them is
/// answered: no entry, nowhere to continue from, none counted as withheld by the history filter,
/// and the range said to be gone. The binding is as it was read.
fn withheld_snapshot(
    snapshot: kr_protocol::agent::AgentSnapshotResult,
) -> kr_protocol::agent::AgentSnapshotResult {
    kr_protocol::agent::AgentSnapshotResult {
        entries: Vec::new(),
        continuation: kr_protocol::scalars::Nullable::null(),
        history_gap: true,
        withheld_entries: kr_protocol::scalars::U64::ZERO,
        ..snapshot
    }
}

impl RemoteConnection {
    /// Writes one answer to `output` under the time bounds its request was decided under, and
    /// returns whether the stream it is written on goes on.
    ///
    /// `output` is the control stream's, or a data stream's when the request arrived on one: both
    /// are held to this connection's one authority.
    ///
    /// Each bound is read from its cell as it stands when the answer is written, so a renewal
    /// published while the answer waited lets it go. When one has ended before any of the answer
    /// went, a membership lease or an offline bound that ran out, the request is decided again as
    /// things stand and its refusal is the answer: once a lease has lapsed every
    /// organisation-mediated response is refused, while the transport stays connected. The
    /// refusal is the decision's own, so a lapse the clock decided is stated only once the floor
    /// it stood on is on record.
    pub async fn write_answer(&self, output: &RemoteOutput, answered: Answered) -> bool {
        let Answered { frame, asked } = answered;
        let Some(mut asked) = asked else {
            return output.send(&frame).await;
        };
        let Some(request_id) = answered_request(&frame) else {
            return output.send(&frame).await;
        };
        for _ in 0..RELAY_DECISIONS {
            // What the answer shows is the decision's it is written under, as its bounds are.
            let shown = super::super::answer_shown(
                &frame,
                asked.shown_as,
                &asked.decision.decided.permitted.rights,
                &asked.acting.grant.history,
            );
            // A page of retained output, an agent's retained entries, a receipt a session's worker
            // gave, a context for a voice call or an answer a session's worker gave from its
            // receipt for a repeated mutation goes only under the privacy state it was read under.
            // Once that has moved, a page or a snapshot goes with none of its text and says the
            // range it covered is gone, as privacy mode left it; an answer with text a model wrote
            // is replaced by the answer without that text; a successful context is replaced by the
            // refusal a read that privacy mode moved under is given; a receipt's result is refused
            // as one that cannot be shown; and an answer from a worker's receipt for a repeated
            // mutation is told as an outcome not shown. A receipt the daemon keeps, an answer the
            // daemon's own stores kept and a close a worker answers from its receipt have no such
            // state: the removal does not reach those stores, and a close's result holds no text a
            // session or a model wrote.
            let (shown, read_under) = match asked.read_under.as_ref() {
                Some(read_under) if !read_under.stands() => {
                    let held_back = match asked.withheld.as_ref() {
                        Some(withheld) => super::super::answer_shown(
                            &ControlFrame::Response(kr_protocol::envelope::Response {
                                request_id,
                                outcome: kr_protocol::envelope::Outcome::Ok(withheld.clone()),
                            }),
                            asked.shown_as,
                            &asked.decision.decided.permitted.rights,
                            &asked.acting.grant.history,
                        )
                        .into_owned(),
                        // An answer kept from an earlier submission carries the result of an
                        // action. A device that is not shown it is told that the outcome is not
                        // shown, as every refusal of a kept answer is ([`Answers::refusing`]): a
                        // page's refusal names a read the device did not make.
                        None => match asked.answers(&frame) {
                            Answers::Kept(_) => failure(request_id, super::outcome_not_shown()),
                            _ => without_its_output(&shown, asked.shown_as),
                        },
                    };
                    (std::borrow::Cow::Owned(held_back), None)
                }
                other => (shown, other),
            };
            match output
                .write_held(
                    &shown,
                    &asked.decision.bounds(),
                    None,
                    asked.answers(&frame),
                    read_under,
                )
                .await
            {
                Written::Sent => return true,
                Written::Withdrawn => return false,
                Written::Undecided => {}
            }
            // An answer kept from an earlier submission, or a conflict read from a record, that
            // the standing it was checked under no longer holds for is not decided again: the
            // decision can stand while the fence or the registration it was asked under does not.
            // A kept answer is told as not shown, because an earlier submission had an effect that
            // the device may not be shown. A reused identifier has no effect of its own, so the
            // device is told the refusal of the check that failed.
            match asked.answers(&frame) {
                Answers::Kept(admitted) if self.admitted_to_answer_under(&admitted).is_err() => {
                    return output
                        .send(&failure(request_id, super::outcome_not_shown()))
                        .await;
                }
                Answers::Conflict(admitted) => {
                    if let Err(refusal) = self.admitted_to_answer_under(&admitted) {
                        return output.send(&failure(request_id, refusal)).await;
                    }
                }
                _ => {}
            }
            match self.ask_under(
                asked.acting.clone(),
                asked.session_id,
                asked.entry,
                asked.claims_geometry,
            ) {
                Ok(again) => {
                    let (read_under, withheld) = (asked.read_under.take(), asked.withheld.take());
                    let (kept, admitted) = (asked.kept, asked.admitted);
                    asked = again.answering(asked.shown_as);
                    asked.read_under = read_under;
                    asked.withheld = withheld;
                    asked.kept = kept;
                    asked.admitted = admitted;
                }
                // The decision made again refuses what the answer was cut for. An action the
                // worker carried out is not refused for that: its answer is not shown, and the
                // device is told the outcome is unknown. So is a device refused an answer kept
                // from an earlier submission, whatever the answer was: that it was a refusal is
                // not for a device that may not read it.
                Err(error) => {
                    let error = asked.answers(&frame).refusing(&frame, error);
                    return output.send(&failure(request_id, error)).await;
                }
            }
        }
        // The decision held every time it was asked and was lost before each write: the answer is
        // not written, and what the device is told follows what the answer leaves open, as for a
        // decision that refuses.
        let error = asked
            .answers(&frame)
            .refusing(&frame, authority_kept_moving());
        output.send(&failure(request_id, error)).await
    }

    /// The session a read is decided over: the one it names, or, for an `action.read` that names an
    /// action only, the one this host recorded the action's route to.
    pub(super) fn read_session(
        &self,
        request: &Request,
        entry: &'static MethodEntry,
    ) -> Option<SessionId> {
        session_of(&request.params, entry).ok().or_else(|| {
            (entry.method == Method::ActionRead)
                .then(|| self.receipt_session(request))
                .flatten()
        })
    }

    /// Decides one mutation of this device's, under the grant it acts under.
    ///
    /// A delegation acts under the share it delegates from, which its parameters name, and a
    /// revocation of one acts under the nearest live share its device holds above the revoked
    /// grant, which no parameter names: the grants say. Every other mutation acts under the grant
    /// it names in its envelope, or the one the session selects ([`Self::ask_naming`]).
    pub(super) fn ask_mutation(
        &self,
        mutation: &MutationRequest,
        entry: &'static MethodEntry,
    ) -> std::result::Result<Asked, ProtocolError> {
        let (session_id, named) = mutation_subject(mutation);
        let claims_geometry = claims_geometry(mutation);
        let invalid = |error: kr_cbor::CborError| {
            ProtocolError::new(ErrorCode::InvalidArgument, error.to_string())
        };
        match entry.method {
            Method::GrantCreate => {
                let parent = mutation
                    .params
                    .to_typed::<kr_protocol::sharing::GrantCreateParams>()
                    .map_err(invalid)?
                    .parent_grant_id
                    .0;
                self.ask_naming(session_id, entry, claims_geometry, named.or(parent))
            }
            Method::GrantRevoke => {
                let params = mutation
                    .params
                    .to_typed::<kr_protocol::sharing::GrantRevokeParams>()
                    .map_err(invalid)?;
                let ancestor = self
                    .controller
                    .require_delegating_ancestor(self.device.device_id, params.grant_id)
                    .map_err(|error| error.to_protocol_error())?;
                let acting = self.acting_as_share(ancestor)?;
                self.ask_under(acting, session_id, entry, claims_geometry)
            }
            _ => self.ask_naming(session_id, entry, claims_geometry, named),
        }
    }

    /// Decides this device's request through the one intersection ([`Self::check_grant`]), under
    /// the grant it acts under for the session ([`Self::acting_for`]), and keeps what was asked
    /// with the decision.
    pub(super) fn ask(
        &self,
        session_id: Option<SessionId>,
        entry: &'static MethodEntry,
        claims_geometry: bool,
    ) -> std::result::Result<Asked, ProtocolError> {
        self.ask_naming(session_id, entry, claims_geometry, None)
    }

    /// As [`Self::ask`], for a request that names the grant it acts under.
    pub(super) fn ask_naming(
        &self,
        session_id: Option<SessionId>,
        entry: &'static MethodEntry,
        claims_geometry: bool,
        named: Option<kr_protocol::ids::GrantId>,
    ) -> std::result::Result<Asked, ProtocolError> {
        // Voice acts under the voice grant the device holds, which the voice coordinator selects
        // for itself, and never under a share.
        let acting = if crate::voice::VoiceModule::serves(entry.method) {
            self.acting_for(None, named)?
        } else {
            self.acting_for(session_id, named)?
        };
        self.ask_under(acting, session_id, entry, claims_geometry)
    }

    /// As [`Self::ask`], under a grant that was already chosen: a request decided again, or an
    /// answer that is a read of what an earlier request produced.
    pub(super) fn ask_under(
        &self,
        acting: Acting,
        session_id: Option<SessionId>,
        entry: &'static MethodEntry,
        claims_geometry: bool,
    ) -> std::result::Result<Asked, ProtocolError> {
        let decision = self.check_grant(session_id, entry, claims_geometry, &acting)?;
        Ok(Asked {
            session_id,
            entry,
            claims_geometry,
            decision,
            acting,
            shown_as: entry.method,
            kept: None,
            admitted: None,
            read_under: None,
            withheld: None,
        })
    }

    /// When the authority `asked` was decided under runs out on the continuous clock: the earliest
    /// of the grant's anchored deadline, its expiry in UTC, and both deadlines of every bound the
    /// decision loaded, each UTC deadline converted at this host's reading of UTC through its
    /// floor, the reading raising it. A copy cut from the decision ends by this.
    ///
    /// # Errors
    ///
    /// When one of them has passed already, the request is decided again and this is that
    /// decision's refusal, so a lapse is stated only as a decision states it. A decision that
    /// holds again, because a renewal was published while this waited, is asked again.
    pub(super) fn authority_until(
        &self,
        asked: &Asked,
    ) -> std::result::Result<Option<kr_transport::clock::ContinuousInstant>, ProtocolError> {
        let now = self.controller.clock.now();
        let settled = self.controller.settled_utc_now();
        let bounds = asked.decision.bounds();
        // The pairing grant's expiry bounds everything this device does, whichever grant a request
        // acts under; a share's own end is among the bounds the decision loaded.
        let grant_expiry = match self.device.grant.expiry {
            kr_protocol::grant::GrantExpiry::At { expires_at_ms } => Some(expires_at_ms.get()),
            kr_protocol::grant::GrantExpiry::Never => None,
        };
        let mut until: Option<kr_transport::clock::ContinuousInstant> = None;
        // The refusal the authority feed puts on remote grants is a bound that has passed: a read
        // or raw input that waited for the worker's link is forwarded after the wait, and the
        // refusal moves no revision for the worker to find. Decided again, it is refused as the
        // decision refuses.
        let mut passed = self
            .controller
            .feed_refusal_on(self.connection_id)
            .is_some();
        let mut bound_by = |deadline: kr_transport::clock::ContinuousInstant| {
            passed |= now >= deadline;
            until = Some(until.map_or(deadline, |earliest| earliest.min(deadline)));
        };
        for deadline in self
            .authority
            .grant_deadline
            .into_iter()
            .chain(bounds.iter().filter_map(HeldBound::continuous_deadline))
        {
            bound_by(deadline);
        }
        for end in grant_expiry
            .into_iter()
            .chain(bounds.iter().filter_map(HeldBound::utc_deadline_ms))
        {
            // A deadline beyond what the continuous clock can represent bounds nothing it can
            // measure; one at or before the reading has passed.
            let left = end.saturating_sub(settled);
            match now.checked_add(std::time::Duration::from_millis(left)) {
                Some(deadline) => bound_by(deadline),
                None if left == 0 => bound_by(now),
                None => {}
            }
        }
        if !passed {
            return Ok(until);
        }
        match self.check_grant(
            asked.session_id,
            asked.entry,
            asked.claims_geometry,
            &asked.acting,
        ) {
            Err(refusal) => Err(refusal),
            Ok(_) => Err(authority_kept_moving()),
        }
    }

    /// The deadline a read or raw input forwarded under `asked` carries to its worker, as a
    /// remaining duration: when the authority it was decided under runs out
    /// ([`Self::authority_until`]), or null for authority that does not expire.
    ///
    /// # Errors
    ///
    /// The refusal the request is decided again to, when that authority has run out.
    pub(super) fn authority_deadline(
        &self,
        asked: &Asked,
    ) -> std::result::Result<kr_protocol::scalars::Nullable<kr_protocol::scalars::U64>, ProtocolError>
    {
        let Some(deadline) = self.authority_until(asked)? else {
            return Ok(kr_protocol::scalars::Nullable::null());
        };
        // Null means "this authority does not expire", so a deadline that has already passed can
        // never be sent as null: that would forward expired authority as unlimited authority. One
        // that passed between the two readings is decided again, and refused as that decides.
        let remaining = crate::service::remaining_deadline(
            &*self.controller.shared_clock,
            &*self.controller.clock,
            deadline,
            None,
        )
        .ok_or_else(|| {
            self.authority_until(asked)
                .err()
                .unwrap_or_else(authority_kept_moving)
        })?;
        Ok(kr_protocol::scalars::Nullable(Some(remaining)))
    }

    /// Returns the authority revision this request is admitted at, or a refusal.
    ///
    /// The registration and the revision are read in one critical section, taking the registry
    /// lock and then the connection table — the order a revocation takes. So a request is never
    /// stamped with a revision that was installed *by* the revocation that withdrew its
    /// registration: either the registration is still there and the revision is the one it stands
    /// under, or the request is refused.
    pub(super) async fn admitted_at(
        &self,
    ) -> std::result::Result<AuthorityRevision, ProtocolError> {
        let registry = self.controller.registry.lock().await;
        let revision = registry
            .authority_revision()
            .map_err(|error| error.to_protocol_error())?;
        self.controller
            .authorised(self.connection_id)
            .map_err(|error| error.to_protocol_error())?;
        drop(registry);
        Ok(revision)
    }

    /// Asks, where a retained answer is about to go back, the admission this request arrived
    /// under.
    ///
    /// Finding the answer waited, for the registry, a blocking thread or a worker's journal, and
    /// section 23 has the host check current authority before a retained receipt goes back, so a
    /// device whose registration was withdrawn or replaced meanwhile cannot use an old action
    /// identifier to read protected information. It is the check every service asks from inside
    /// its work, asked without a deadline: section 9 keeps a receipt readable after the window that
    /// admitted it is gone.
    pub(super) fn admitted_to_answer(
        &self,
        validated: AuthorityRevision,
    ) -> std::result::Result<(), ProtocolError> {
        self.controller
            .check_retained_under(&crate::authority::AdmittedMutation {
                connection_id: self.connection_id,
                admitted_revision: validated,
                deadline: None,
            })
            .map_err(|error| error.to_protocol_error())
    }

    /// [`Self::admitted_to_answer`], asked of the footing an answer carries.
    fn admitted_to_answer_under(
        &self,
        standing: &Footing,
    ) -> std::result::Result<(), ProtocolError> {
        match standing.admitted_revision() {
            Some(admitted) => self.admitted_to_answer(admitted),
            // A footing that names no registration is refused as a registration that has gone.
            None => Err(crate::service::Lapse::Admission(
                crate::authority::AdmissionLapse::Deregistered,
            )
            .refusal()
            .to_protocol_error()),
        }
    }

    /// The footing of a request of this connection that was admitted under `admitted`: the
    /// revision it was admitted under and the latch of this connection's write boundary, which is
    /// the latch its registration holds. The boundary is built with the connection, before any
    /// request is decided on it, so the registration has its latch when the footing is made.
    pub(super) fn footing_of(&self, admitted: AuthorityRevision) -> Footing {
        self.controller.footing_of_a_network_request(
            self.connection_id,
            admitted,
            &self.authority.latch,
        )
    }

    /// Resolves one method against the registry at this connection's ingress.
    pub(super) fn admit(
        &self,
        method: &str,
        version: kr_protocol::method::MethodVersion,
    ) -> std::result::Result<&'static MethodEntry, ProtocolError> {
        self.actor.admit(method, version)
    }

    /// Refuses a request on a connection whose registration has been withdrawn.
    pub(super) async fn authorised(&self) -> std::result::Result<(), ProtocolError> {
        self.controller
            .authorised(self.connection_id)
            .map(|_| ())
            .map_err(|error| error.to_protocol_error())
    }

    /// Checks the envelope of one mutation, apart from the window it carries, and returns the time
    /// the authority the request was decided under ends at, which bounds the deadline
    /// [`Self::accept_in_window`] gives it.
    ///
    /// A repeat of a transfer action that an earlier connection began is owed what its claim says
    /// whatever window it carries, so the window's question is asked apart from the rest.
    pub(super) fn check_envelope(
        &self,
        mutation: &MutationRequest,
        entry: &'static MethodEntry,
        asked: &Asked,
    ) -> std::result::Result<Option<kr_transport::clock::ContinuousInstant>, ProtocolError> {
        mutation
            .target
            .validate()
            .map_err(|error| ProtocolError::new(ErrorCode::InvalidArgument, error.to_string()))?;
        if mutation.target.environment_id != self.controller.paths().environment_id() {
            return Err(ProtocolError::new(
                ErrorCode::InvalidArgument,
                format!(
                    "this daemon owns environment {}",
                    self.controller.paths().environment_id()
                ),
            ));
        }
        // A project acts on a repository or a working copy. Its own subject check is the one the
        // local ingress makes: a target naming a session or an application is refused rather than
        // producing a receipt against something the effect never touched, and a destination
        // environment in the parameters has to be the one the target names.
        if crate::project::ProjectModule::serves(entry.method) {
            crate::project::ProjectModule::check_subject(entry.method, mutation)
                .map_err(|error| error.to_protocol_error())?;
        }
        if crate::changeset::ChangeSetModule::serves(entry.method) {
            crate::changeset::ChangeSetModule::check_subject(entry.method, mutation)
                .map_err(|error| error.to_protocol_error())?;
        }
        // A workflow belongs to this environment rather than to a session or an application, and
        // its own subject check is the one the local ingress makes.
        if crate::automation::AutomationModule::serves(entry.method) {
            crate::automation::AutomationModule::check_subject(entry.method, mutation)
                .map_err(|error| error.to_protocol_error())?;
        }
        // A catalogue mutation acts on a catalogue or on an installed package, both of which belong
        // to the environment. A target naming a session or an application is refused rather than
        // producing a receipt against something the effect never touched, and the environment in
        // the parameters has to be the one the target names. Its own subject check is the one the
        // local ingress makes.
        if entry.method == Method::PluginSetup && !self.setup_negotiated {
            return Err(ProtocolError::new(
                ErrorCode::PermissionDenied,
                "this connection did not negotiate plugin setup",
            ));
        }
        if crate::catalogue::CatalogueModule::serves(entry.method) {
            crate::catalogue::CatalogueModule::check_subject(entry.method, mutation)
                .map_err(|error| error.to_protocol_error())?;
        }
        // A machine group step changes this environment's own record. A target naming a session is
        // refused rather than producing a receipt against something the step never touched, and
        // the parameters are the ones the local ingress reads.
        if matches!(
            entry.method,
            Method::MachineJoin | Method::MachineMerge | Method::MachineSplit
        ) {
            if mutation.target.session_id.as_ref().is_some() {
                return Err(ProtocolError::new(
                    ErrorCode::InvalidArgument,
                    "a machine group belongs to this environment, not to one session",
                ));
            }
            crate::service::machine_group::check_step(entry.method, &mutation.params)
                .map_err(|error| error.to_protocol_error())?;
        }
        // A redemption acts on an invitation, which belongs to this host rather than to a session:
        // the grant it activates names the session, and the caller learns which from the answer.
        if entry.method == Method::GrantRedeem {
            if mutation.target.session_id.as_ref().is_some() {
                return Err(ProtocolError::new(
                    ErrorCode::InvalidArgument,
                    "an invitation belongs to this host, not to one session",
                ));
            }
            mutation
                .params
                .to_typed::<kr_protocol::sharing::GrantRedeemParams>()
                .map_err(|error| {
                    ProtocolError::new(ErrorCode::InvalidArgument, error.to_string())
                })?;
        }
        // A delegation names the session it shares, which the generic check below holds to its
        // parameters. A revocation acts on a grant, which belongs to this host rather than to a
        // session: a target naming one is refused rather than producing a receipt against
        // something the revocation never touched.
        if entry.method == Method::GrantRevoke && mutation.target.session_id.as_ref().is_some() {
            return Err(ProtocolError::new(
                ErrorCode::InvalidArgument,
                "a grant belongs to this host, not to one session",
            ));
        }
        // A voice mutation's subject is this host. A voice session is not a shell session, so the
        // target names none, and the session a delegation acts on is read by the coordinator from
        // the words in the parameters and checked against what that voice session may reach. Its
        // own subject check is the one the local ingress makes.
        let voice = crate::voice::VoiceModule::serves(entry.method);
        if voice {
            crate::voice::VoiceModule::check_subject(entry.method, mutation)
                .map_err(|error| error.to_protocol_error())?;
        }
        // A draft write names its draft in its parameters, which an action target cannot carry:
        // the environment and the session a draft is made for have to be the ones the target
        // names, as at the local ingress, and the service compares the stored subject with the
        // target once it has looked the draft up. The device a draft or an upload is labelled with
        // is recorded as the service finds it, so it is this device or none: a device does not
        // label what it makes as another's.
        if crate::transfer::TransferModule::serves(entry.method) {
            crate::transfer::TransferModule::check_subject(entry.method, mutation)
                .map_err(|error| error.to_protocol_error())?;
            let invalid = |error: kr_cbor::CborError| {
                ProtocolError::new(ErrorCode::InvalidArgument, error.to_string())
            };
            let label = match entry.method {
                Method::DraftCreate => {
                    let params = mutation
                        .params
                        .to_typed::<kr_protocol::transfer::DraftCreateParams>()
                        .map_err(invalid)?;
                    // A device holds a bounded number of drafts that no prompt has sent and whose
                    // session has not ended, so its draft names the session it is for: one with
                    // none would keep its place until a prompt sends it. The person at this
                    // machine has no bound and may make one with none.
                    if params.session_id.0.is_none() {
                        return Err(ProtocolError::new(
                            ErrorCode::InvalidArgument,
                            "a draft a device makes names the session it is for",
                        ));
                    }
                    Some(("a draft", params.device_id.0))
                }
                Method::UploadBegin => Some((
                    "an upload",
                    mutation
                        .params
                        .to_typed::<kr_protocol::transfer::UploadBeginParams>()
                        .map_err(invalid)?
                        .device_id
                        .0,
                )),
                _ => None,
            };
            if let Some((made, Some(label))) = label
                && label != self.device.device_id
            {
                return Err(ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    format!(
                        "{made} carries the identity of the device that makes it, and this \
                         connection is another device's"
                    ),
                ));
            }
        }
        // The target and the parameters have to name the same subject. One that pointed at a
        // session the grant admits and carried another in its parameters would act on the one
        // nobody addressed, and the grant check above would have looked at the wrong one.
        let names_session = !voice
            && entry
                .resource_selectors
                .contains(&ResourceSelectorKind::Session);
        match (
            mutation.target.session_id.as_ref().copied(),
            if voice {
                None
            } else {
                session_of(&mutation.params, entry).ok()
            },
        ) {
            (Some(named), Some(carried)) if named != carried => {
                return Err(ProtocolError::new(
                    ErrorCode::InvalidArgument,
                    "the request's target and its parameters name different sessions",
                ));
            }
            (None, Some(_)) => {
                return Err(ProtocolError::new(
                    ErrorCode::InvalidArgument,
                    format!("{} names the session it acts on in its target", entry.name),
                ));
            }
            (None, None) if names_session && entry.method != Method::SessionCreate => {
                return Err(ProtocolError::new(
                    ErrorCode::InvalidArgument,
                    format!("{} names the session it acts on", entry.name),
                ));
            }
            // A create allocates the session it is for, so it names none.
            (Some(_), None) if entry.method == Method::SessionCreate => {
                return Err(ProtocolError::new(
                    ErrorCode::InvalidArgument,
                    "a create allocates the session it is for, so it names none",
                ));
            }
            // Pairing and owner confirmation act on this host rather than on a session, as they
            // do at the local door, so the target names none.
            (Some(_), None) if super::super::methods::serves(entry.method) => {
                return Err(ProtocolError::new(
                    ErrorCode::InvalidArgument,
                    format!("{} acts on this host and names no session", entry.name),
                ));
            }
            _ => {}
        }
        // The caller states the grant it is acting under. It may only be a grant this device
        // holds, and it is the one the request was decided under: the host records the grant it
        // checked rather than the one the request claimed.
        if let Some(claimed) = mutation.grant_id.as_ref()
            && *claimed != asked.acting.grant.grant_id
        {
            return Err(ProtocolError::new(
                ErrorCode::PermissionDenied,
                "that grant is not the one this request was decided under",
            ));
        }
        // The requested lifetime is the caller's request, not its decision.
        if mutation.requested_ttl_ms.get() > kr_protocol::limits::MAX_MUTATION_TTL.get() {
            return Err(ProtocolError::new(
                ErrorCode::InvalidArgument,
                format!(
                    "a mutation lifetime is at most {} milliseconds",
                    kr_protocol::limits::MAX_MUTATION_TTL.get()
                ),
            ));
        }
        // Preconditions belong to the subject, and are forwarded unchanged. What is checked here is
        // that the field is a map at all, so a malformed envelope is refused before anything acts.
        if !matches!(
            mutation.expected.as_value(),
            kr_cbor::CanonicalValue::Map(_)
        ) {
            return Err(ProtocolError::new(
                ErrorCode::InvalidArgument,
                "the subject preconditions are a map of the facts the caller depends on",
            ));
        }
        // The authority the request was decided under bounds the deadline it is accepted with, on
        // both of each bound's clocks.
        self.authority_until(asked)
    }

    /// Accepts the window the mutation carries, which is this connection's own and live, and gives
    /// the deadline it is admitted under.
    ///
    /// The window is issued by the transport when the connection was authorised and replaced on the
    /// live connection at half its validity. A window from another connection, or from before a
    /// restart, first-admits nothing.
    pub(super) fn accept_in_window(
        &self,
        mutation: &MutationRequest,
        received_at: kr_transport::clock::ContinuousInstant,
        authority: Option<kr_transport::clock::ContinuousInstant>,
    ) -> std::result::Result<AcceptedDeadline, ProtocolError> {
        self.windows
            .accept_at(
                &mutation.action_window_id,
                self.connection_id,
                self.controller.boot_epoch,
                received_at,
                mutation.requested_ttl_ms,
                authority,
            )
            .map_err(|refusal| {
                ProtocolError::new(ErrorCode::PermissionDenied, window_refusal_detail(refusal))
            })
    }

    /// Decides this device's request through the one intersection, and returns the rights it was
    /// decided with.
    ///
    /// Checked here first is what only this connection knows: whether the grant's own deadline,
    /// anchored on the continuous clock when the connection was admitted, has passed. Everything a
    /// grant, this host's policy and this host's configuration decide is then
    /// [`Controller::decide_for_device`]'s, which is [`crate::config::ceilings::decide_with_ceiling`]:
    /// the method's reachability, the grant's standing and expiry, the policy's organisation
    /// leases and offline bound, the environment and session its selectors admit, and every right
    /// the method requires under the conditions this request meets, taken from the grant as the
    /// policy and the configured rights ceiling leave it. A right the configuration removed is
    /// refused by name, and the pairing grant that decision finds expired ends this connection
    /// exactly as its own deadline passing would; a share found expired refuses the request and
    /// writes nothing on the device's record. Last comes the history scope. A requirement that
    /// depends on the resolved subject - resource ownership, a local caller's token - is the
    /// subject's to answer, and the worker answers it inside its own dispatch barrier where the
    /// subject cannot move.
    pub(super) fn check_grant(
        &self,
        session_id: Option<SessionId>,
        entry: &'static MethodEntry,
        claims_geometry: bool,
        acting: &Acting,
    ) -> std::result::Result<super::super::DeviceDecision, ProtocolError> {
        // The pairing grant is what lets this device in at all, whichever grant a request acts
        // under, so its own end is checked first and ends the connection as it always did.
        if !self.grant_is_current() {
            return Err(ProtocolError::new(
                ErrorCode::PermissionDenied,
                "this device's grant has expired",
            ));
        }
        // A connection opened for something holds every request to it, whichever way the request
        // reached this decision.
        self.check_scope(session_id, acting)?;
        let request = crate::grants::AccessRequest {
            method: entry.method,
            ingress: ActorIngress::PairedDevice,
            environment_id: self.controller.paths().environment_id(),
            session_id,
            claims_geometry,
            own_subject: None,
            now_ms: self.controller.wall_now_ms(),
            continuous_now: self.controller.clock.now(),
        };
        let decision = match acting.held {
            Held::Pairing => {
                let grant = self.decided_grant(entry)?;
                // The device's record is where its grant's standing is written: when it was
                // committed, which is when its invitation was redeemed, and when it was revoked.
                let record = self.pairing_record(&grant);
                self.controller
                    .decide_for_device(&grant, &record, request)
                    .map_err(|refusal| match refusal {
                        CeilingRefusal::Refused(crate::grants::Refusal::MissingRight {
                            right: ActionRight::VoiceUse,
                        }) => ProtocolError::new(
                            ErrorCode::PermissionDenied,
                            "this device holds no voice grant on this host",
                        ),
                        // The grant ran out by this host's wall clock, or by the floor under it,
                        // while the deadline this connection anchored still has time on it: a
                        // clock stepped forward, or a floor another decision raised. It is the
                        // same observation the deadline makes, so it goes where that one goes: the
                        // latch stops every frame this connection would write next, its
                        // subscription's output among them, and the record keeps the device from
                        // coming back on another connection.
                        expired @ CeilingRefusal::Refused(
                            crate::grants::Refusal::Expired { .. }
                            | crate::grants::Refusal::ExpiryUnrecorded { .. },
                        ) => {
                            self.authority.expire();
                            expired.to_protocol_error()
                        }
                        other => other.to_protocol_error(),
                    })?
            }
            Held::Share => self.decide_share(&acting.grant, request)?,
        };
        self.check_history(entry, &acting.grant)?;
        Ok(decision)
    }

    /// The record of this device's pairing grant, as its device record states it.
    fn pairing_record(&self, grant: &kr_protocol::grant::Grant) -> crate::grants::GrantRecord {
        crate::grants::GrantRecord {
            grant: grant.clone(),
            session_id: None,
            issued_at_ms: self.device.paired_at_ms.get(),
            activated_at_ms: Some(self.device.paired_at_ms.get()),
            revoked_at_ms: self.device.revoked_at_ms.map(|at| at.get()),
            revoked_by_parent: None,
        }
    }

    /// Decides a request under a share this device was given, through the same intersection.
    ///
    /// The share is read from the grant store as it stands now, so one revoked since the last
    /// request is refused as revoked, and its standing is read on both clocks. The device's pairing
    /// grant has to stand under this host's policy as well: a share is something a device holds
    /// while it is paired, and a member whose organisation lease lapsed does not keep working
    /// through a grant that names none. The lease and the offline validity that pairing grant
    /// stands under bound the request as they bound one decided under it. A share's end is not the
    /// pairing grant's end, so it is refused here and written nowhere on the device's record, and
    /// it is held as a bound of its own, which the write boundary keeps a response or a relayed
    /// batch to.
    fn decide_share(
        &self,
        acting: &kr_protocol::grant::Grant,
        request: crate::grants::AccessRequest,
    ) -> std::result::Result<super::super::DeviceDecision, ProtocolError> {
        let pairing = self.pairing_record(&self.device.grant);
        let standing = self
            .controller
            .decide_pairing_standing(&pairing, request.now_ms, request.continuous_now)
            .map_err(|refusal| match refusal {
                // A floor this host could not write down says nothing about the grant.
                kr_automation::AutomationError::AuthorityUnavailable(detail) => {
                    ProtocolError::new(ErrorCode::StorageUnavailable, detail)
                }
                other => ProtocolError::new(ErrorCode::PermissionDenied, other.to_string()),
            })?;
        let record = self.noted_share_record(acting.grant_id)?;
        let decided = self
            .controller
            .decide_for_device(&record.grant, &record, request)
            .map_err(|refusal| refusal.to_protocol_error())?;
        // The share's end also ends this connection, though the request is only a read and the
        // connection opens no link under it.
        let bound = self.share_bound(&record)?;
        self.hold_share_bound(acting.grant_id, bound.clone());
        let mut beside = vec![bound];
        beside.extend(standing.lease);
        beside.extend(standing.offline);
        Ok(super::super::DeviceDecision { beside, ..decided })
    }

    /// The grant this device's requests are decided against ([`decided_with_voice`]).
    ///
    /// # Errors
    ///
    /// Refuses a method that needs a voice grant while this host cannot say whether the device's
    /// voice grant has run out, because the clock floor an end of it was found on is not on
    /// record yet ([`Self::voice_standing`]).
    fn decided_grant(
        &self,
        entry: &'static MethodEntry,
    ) -> std::result::Result<kr_protocol::grant::Grant, ProtocolError> {
        decided_with_voice(&self.device.grant, entry, || self.voice_standing())
    }

    /// Whether this device holds a voice grant that stands now on this host.
    ///
    /// Read from the host's one authority store at the moment of the question, because a voice
    /// grant is written, replaced and withdrawn while a connection stands. Each live record is
    /// decided as every stored grant is: on both clocks, with the UTC one read through this host's
    /// floor, which the reading raises, so a wall clock wound back does not bring a lapsed grant
    /// back to life. A lapse the floor decided is stated only once the floor is on record, and
    /// until then the answer is neither ([`VoiceStanding::Unrecorded`]): a daemon started in a new
    /// boot could decide the other way. A record this host cannot read leaves the device without
    /// a voice grant.
    fn voice_standing(&self) -> VoiceStanding {
        let grants = self.controller.sharing().grants();
        let Ok(records) = grants.records_for_device(self.device.device_id) else {
            return VoiceStanding::Lacks;
        };
        let mut unrecorded = false;
        for record in records {
            if record.revoked_at_ms.is_some()
                || !record.is_active()
                || !record.grant.permits(ActionRight::VoiceUse)
            {
                continue;
            }
            match self.controller.lifetimes().stored_standing(grants, &record) {
                Ok(GrantStanding::InForce) => return VoiceStanding::Holds,
                Ok(GrantStanding::OutOfForce) | Err(_) => {}
                Ok(GrantStanding::Unrecorded) => unrecorded = true,
            }
        }
        if unrecorded {
            VoiceStanding::Unrecorded
        } else {
            VoiceStanding::Lacks
        }
    }

    /// Refuses a read whose content is outside the grant's history scope.
    fn check_history(
        &self,
        entry: &'static MethodEntry,
        acting: &kr_protocol::grant::Grant,
    ) -> std::result::Result<(), ProtocolError> {
        let scope = &acting.history;
        match entry.method {
            // The only method that returns *retained* history. A page is a byte range and the
            // grant's scope is a moment in time, so the session's worker narrows the range to the
            // moment through the record of when each part of the output was produced, from the
            // scope this connection forwards with the read. What is decided here is whether the
            // grant reaches retained output at all: a grant with no history bound reaches none, and
            // is refused by name rather than answered with a page that is empty.
            Method::HistoryPage => {
                let reaches = kr_worker::history_filter::HistoryFilter::new(
                    kr_worker::history_filter::ViewerScope::from_history(scope, true),
                )
                .first_moment(kr_worker::history_filter::Surface::EventPage)
                .is_some();
                if reaches {
                    Ok(())
                } else {
                    Err(ProtocolError::new(
                        ErrorCode::PermissionDenied,
                        "this device's grant does not reach the session's retained output",
                    ))
                }
            }
            // The images a session's prompts carried are listed from the moment the grant's history
            // reaches back to, by the moment of each prompt. A grant with no history bound reaches
            // none, and is refused by name rather than answered with a list that is empty.
            Method::SessionImages => attachments_reached_from(scope).map(|_| ()),
            // These return the session's current screen and the stream that follows it, which is
            // the live view the scope either includes or does not.
            Method::EventsSubscribe | Method::EventsSnapshot | Method::SessionAttach
                if !scope.include_live_screen =>
            {
                Err(ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    "this device's grant does not include the session's live screen",
                ))
            }
            // The attention inbox and the changed-since-last-visit view of a device are decided
            // where they are read, by the attention store: each is narrowed to the moment the
            // grant's history reaches back to, from when the host first saw the condition or
            // recorded the change. A paired device is served the host's own record and no item
            // or change text, whatever its history reaches. Review state is narrowed to the
            // sessions the grant admits and to the moment its current version was recorded: a
            // subject whose version was recorded before the grant's history reaches is answered
            // as one the host does not hold.
            Method::AttentionRead | Method::VisitChanged | Method::ReviewRead => Ok(()),
            // Everything else returns metadata or an effect rather than session content, or
            // content the session's worker holds to the scope this connection sends with the read:
            // an agent's snapshot and an approval's record. The registry's filter is recorded here
            // so a method added later is decided rather than admitted by omission.
            _ => match entry.history_filter {
                HistoryFilter::NotApplicable
                | HistoryFilter::GrantLowerBound
                | HistoryFilter::LiveViewOnly
                | HistoryFilter::NamedCurrentResources => Ok(()),
            },
        }
    }

    /// Refuses the five repository operations to a device on a host that cannot confine what the
    /// Git program reads, and says why in one sentence.
    ///
    /// Section 14 paragraph 5 puts filesystem authority in opened directory handles: a grant
    /// reaches the objects the owner authorised and nothing else. This host holds that rule over
    /// every name **it** resolves. It holds it over the Git program only where it has proved it
    /// can: on Linux, inside one boundary that confines what Git reads to the directories the
    /// owner authorised and a support set named for this host's Git, which the project service
    /// builds for a caller bounded by a grant and the daemon proves at its start and at each
    /// `host.doctor`. Anywhere else, and on a Linux host that could not prove it, an operation
    /// that runs Git for a device would give that device reach the owner never named, and this
    /// host does not start one.
    ///
    /// The local owner is unaffected: the owner's own authority runs the owner's own program,
    /// which is the posture this product has always had. The metadata methods are unaffected too:
    /// they answer from this host's own store and start nothing.
    pub(super) fn check_project_authority(
        &self,
        method: Method,
        _mutation: &MutationRequest,
    ) -> std::result::Result<(), ProtocolError> {
        if matches!(
            method,
            Method::ProjectInit
                | Method::ProjectClone
                | Method::ProjectAdopt
                | Method::WorkspaceCreate
                | Method::WorkspaceRemove
        ) && !self.controller.qualification().qualifies()
        {
            return Err(refuses_to_run_git());
        }
        Ok(())
    }

    /// Refuses a change-set method that runs the Git program on a working tree for a device, on a
    /// host that cannot confine what that program reads.
    ///
    /// Capture, apply, revert and a diff of a working copy each run Git on a working tree, so they
    /// are held to the rule the five repository operations are: served to a device where this host
    /// has proved the boundary, with every read bounded to the location the owner authorised for
    /// the device's grant ([`kr_project::ProjectService::open_workspace_repository_for`]), and
    /// refused with the one sentence everywhere else.
    ///
    /// # Errors
    ///
    /// Returns [`refuses_to_run_git`] when this host has not proved the boundary.
    pub(super) fn check_working_tree_authority(&self) -> std::result::Result<(), ProtocolError> {
        if self.controller.qualification().qualifies() {
            Ok(())
        } else {
            Err(refuses_to_run_git())
        }
    }
}

/// The one refusal every method that would start the Git program for a device is given where this
/// host cannot confine what that program reads.
///
/// It says no more than that: what stopped the host from proving it is in the doctor and in the
/// daemon's own log, and a caller is not told which of this host's libraries or mounts did.
pub(super) fn refuses_to_run_git() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::PermissionDenied,
        "this host cannot confine what the Git program reads to the directories the owner \
         authorised, so it does not run that program for a paired device",
    )
}

/// The refusal a device is given for a change-set method this host does not serve to one.
///
/// Every change-set method the registry lists is served, so this is what a method added to the
/// group without a route is given instead of a worker's proxy.
pub(super) fn unserved_change_set_method(method: Method) -> ProtocolError {
    ProtocolError::new(
        ErrorCode::UnsupportedCapability,
        format!("{} is not served to a paired device", method.as_str()),
    )
}

/// Returns whether one request claims or adds a geometry claim.
///
/// The condition on `terminal.geometry` is "when the request claims or adds a geometry claim", so
/// the request is what decides it: `claim_geometry` is the field that registers one, and
/// `session.attach` and `attachment.configure` both carry it.
///
/// A *requested capability* is not a claim. Section 8 makes an attachment's granted capabilities
/// the requested ones intersected with the actor's rights, so asking for `geometry` in a grant
/// that does not carry `terminal.geometry` yields an attachment without it rather than a refusal,
/// and the summary the caller is given says which it got. Refusing here instead would mean a
/// client that asks for everything it can use gets nothing, which is the opposite of what an
/// intersection is for. What it may still never do is register the claim: `claim_geometry` needs
/// the right here, and every later operation is checked against the capability the attachment was
/// actually granted.
pub(super) fn claims_geometry(mutation: &MutationRequest) -> bool {
    let kr_cbor::CanonicalValue::Map(map) = mutation.params.as_value() else {
        return false;
    };
    matches!(
        map.get("claim_geometry"),
        Some(kr_cbor::CanonicalValue::Bool(true))
    )
}

/// The session a mutation names in its target and the grant it names in its envelope, which is
/// what the decision of an ordinary mutation is made over ([`RemoteConnection::ask_mutation`]; a
/// delegation is decided under the grant its envelope names, or else the one its parameters
/// name, and a revocation under a share the grants select).
///
/// The parameters are not read: [`RemoteConnection::check_envelope`] compares them with the target
/// only after the decision, so a decision that has noted a share has already been made by then.
pub(super) fn mutation_subject(mutation: &MutationRequest) -> (Option<SessionId>, Option<GrantId>) {
    (
        mutation.target.session_id.as_ref().copied(),
        mutation.grant_id.as_ref().copied(),
    )
}

/// Returns the session a request names, from the encoded parameters.
///
/// It is read out of the encoded parameters rather than through a typed shape of its own, because
/// the typed shape belongs to the subject: the daemon needs one field to decide which worker a
/// request goes to and which session its grant is checked against, and parsing the whole thing
/// here would mean two places that have to agree on every parameter of every method.
///
/// A request names its session at the top of its parameters, except the agent-state reads, which
/// name the exact instance they are about as a subject that carries its session. That session is
/// the one the worker answers for, so it is the one the grant is checked against and the request
/// routed by; a read whose session was looked for anywhere else would be decided without one.
pub(super) fn session_of(
    params: &ParamsValue,
    entry: &'static MethodEntry,
) -> std::result::Result<SessionId, ProtocolError> {
    let named = || {
        ProtocolError::new(
            ErrorCode::InvalidArgument,
            format!("{} names the session it acts on", entry.name),
        )
    };
    let kr_cbor::CanonicalValue::Map(map) = params.as_value() else {
        return Err(named());
    };
    let carried = if entry.group == MethodGroup::AgentState {
        match map.get("subject") {
            Some(kr_cbor::CanonicalValue::Map(subject)) => subject.get("session_id"),
            _ => None,
        }
    } else {
        map.get("session_id")
    };
    let Some(kr_cbor::CanonicalValue::Bytes(bytes)) = carried else {
        return Err(named());
    };
    let bytes = <[u8; 16]>::try_from(bytes.as_slice()).map_err(|_| named())?;
    Ok(SessionId::new(kr_protocol::scalars::Uuid::from_bytes(
        bytes,
    )))
}

/// The earliest moment a grant's history reaches the attachments a session's prompts carried: the
/// one place the bound of `session.images` is read from, for the check at the decision and for the
/// floor of the list. A grant with no history bound reaches none, and is refused by name.
pub(super) fn attachments_reached_from(
    history: &kr_protocol::grant::HistoryScope,
) -> std::result::Result<u64, ProtocolError> {
    kr_worker::history_filter::HistoryFilter::new(
        kr_worker::history_filter::ViewerScope::from_history(history, true),
    )
    .first_moment(kr_worker::history_filter::Surface::AttachmentReference)
    .ok_or_else(|| {
        ProtocolError::new(
            ErrorCode::PermissionDenied,
            "this device's grant does not reach the session's attachments",
        )
    })
}

/// The request an answer answers, when it answers one.
const fn answered_request(frame: &ControlFrame) -> Option<RequestId> {
    match frame {
        ControlFrame::Response(response) => Some(response.request_id),
        ControlFrame::Receipt(receipt) => Some(receipt.request_id),
        _ => None,
    }
}

/// What a request is told when the time bounds it was decided under ran out and came back while it
/// waited, a renewal published after a lapse: it is asked again. The code is a transient one, which
/// says nothing took effect, so it is for a request that has not been dispatched; a request whose
/// action may have been carried out is told what its answer leaves open instead
/// ([`Answers::refusing`]).
fn authority_kept_moving() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::ResourceUnavailable,
        "the authority this request was decided under changed while it waited; ask again",
    )
}

/// Returns the sentence a caller is given when a window cannot first-admit a request.
const fn window_refusal_detail(refusal: kr_transport::window::WindowRefusal) -> &'static str {
    use kr_transport::window::WindowRefusal;
    match refusal {
        WindowRefusal::Unknown => {
            "this action window is not the one this connection holds, so the request cannot be \
             admitted for the first time"
        }
        WindowRefusal::WrongConnection => {
            "this action window belongs to another connection, so it admits nothing here"
        }
        WindowRefusal::StaleBoot => {
            "this action window was issued in another boot of this host, so it admits nothing"
        }
        WindowRefusal::Expired => {
            "this action window has expired; the host has already replaced it, so submit a new \
             request rather than replaying this one"
        }
    }
}

/// The grant a paired device's request for `entry` is decided against: the one its pairing
/// committed (`paired`), with one right resolved elsewhere.
///
/// `voice.use` lives in the separate voice grant section 15 paragraph 7 intersects with this one,
/// not in the grant a connection was admitted under: a person holds their ordinary authority and
/// chooses separately how much of it voice may use. So it is taken out of the pairing grant and
/// put back only for a method that needs it, when the device holds a live voice grant carrying it
/// (`voice_standing`, asked only then). The policy and the configured ceiling then apply to it
/// like any other right, and the coordinator takes the intersection again at the moment of each
/// decision.
///
/// Every method that needs it is a voice method this daemon serves itself, so the rights a
/// forwarded mutation carries to a worker, which its decision cut from this grant, never include
/// it: a voice grant's withdrawal owes a fence only while a close forwarded under it can still run.
fn decided_with_voice(
    paired: &kr_protocol::grant::Grant,
    entry: &MethodEntry,
    voice_standing: impl FnOnce() -> VoiceStanding,
) -> std::result::Result<kr_protocol::grant::Grant, ProtocolError> {
    let needs_voice = entry.required_rights.iter().any(|required| {
        matches!(
            required.authority,
            RequiredAuthority::Right {
                right: ActionRight::VoiceUse
            }
        )
    });
    let mut actions: CanonicalSet<ActionRight> = paired
        .actions
        .iter()
        .copied()
        .filter(|right| *right != ActionRight::VoiceUse)
        .collect();
    if needs_voice {
        match voice_standing() {
            VoiceStanding::Holds => {
                actions.insert(ActionRight::VoiceUse);
            }
            VoiceStanding::Lacks => {}
            VoiceStanding::Unrecorded => {
                return Err(
                    CeilingRefusal::Refused(crate::grants::Refusal::FloorUnrecorded)
                        .to_protocol_error(),
                );
            }
        }
    }
    Ok(kr_protocol::grant::Grant {
        actions,
        ..paired.clone()
    })
}

/// Whether a device holds a voice grant that stands now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VoiceStanding {
    /// A live voice grant stands on both clocks.
    Holds,
    /// None does.
    Lacks,
    /// None stands, and the end that decides it is not written down yet.
    Unrecorded,
}
