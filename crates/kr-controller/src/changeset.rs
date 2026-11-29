//! The environment's change-set service, hosted by the control daemon.
//!
//! The daemon owns the service's lifetime and its admission; `kr-changeset` owns the versions,
//! their content, their materialisations and the applies. What this module adds is the part that
//! has to be the daemon's.
//!
//! * Every method of the "Changes and diffs" group arrives through the daemon's ordinary path. A
//!   read is checked against current authority; a mutation carries an action window, is checked
//!   against the method registry and its rights, and runs on a task that a dropped connection
//!   cannot cancel part way through.
//! * The admission is checked once more immediately before the write, because everything in
//!   between can wait: for this task to be scheduled, for a blocking thread, for a journal's lock.
//! * The service's calls are synchronous and some of them are long: a capture reads a whole
//!   working tree and a materialisation writes one out. They run on blocking tasks rather than on
//!   the daemon's reactor, and the task owns the work so only the reply is lost when a connection
//!   goes.
//!
//! A change-set refusal reaches the caller under the code the service decided, not one this module
//! chose for it: `DRAFT_CONFLICT` for a destination that is not what a request expects,
//! `SOURCE_CHANGED` for a working tree that kept changing under a capture, `OUTCOME_UNKNOWN` for
//! an apply this host could not finish, and the project service's own codes for a repository it
//! refused.
//!
//! **The action record is this service's own.** A repeat of an action is answered from the reply
//! the first attempt recorded, and that reply is read back through the rule that decides which of
//! its fields are this host's own explanations and which are values the caller asked for. Only the
//! service that produced a result knows that about it, so each service keeps its own record rather
//! than handing another one bytes it cannot read.

mod numbers;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use kr_changeset::ChangeSetService;
use kr_changeset::apply::{self, ApplyOrder};
use kr_changeset::materialise;
use kr_changeset::service::{Caller, CaptureOrder};
use kr_changeset::store::RetainedOutcome;
use kr_project::ProjectService;
use kr_protocol::changeset::{
    ChangesetCaptureParams, ChangesetCaptureResult, ChangesetMaterializeParams,
    ChangesetMaterializeResult, ChangesetReadParams, ChangesetReadResult, DestinationClass,
    DiffApplyParams, DiffApplyResult, DiffReadParams, Provenance, VersionRef,
};
use kr_protocol::envelope::{
    ControlFrame, MutationRequest, Outcome, ParamsValue, Request, Response,
};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::ids::{ActionId, ActorId, RequestId};
use kr_protocol::method::{Method, MethodGroup};
use kr_protocol::scalars::Nullable;
use kr_protocol::test_report::{MAX_REPORTS_PER_ANSWER, TestReportsParams, TestReportsResult};

use crate::error::{ControllerError, Result};
use crate::given::{Given, Recorded};

pub(crate) use numbers::VersionNumbers;

/// What a change-set call answers with: the method's result, or the refusal the service decided.
pub type Answer<T> = std::result::Result<T, ProtocolError>;

/// The daemon holding one mutation's authority in force while the change-set store commits.
///
/// The store runs **every** transaction that commits an effect of this service inside this hold:
/// the claim, the clone identity a capture fixes, the change set and version it records, the row
/// a materialisation is written under, the journal an apply opens, and the deletion of a version.
/// Everything between the envelope check and those transactions can wait — a task to be
/// scheduled, a blocking thread, the journal's lock, a whole working tree being read — and a
/// mutation whose authority ran out in any of those intervals must leave nothing behind.
///
/// Asking would not be enough. The daemon's guarded operation takes the registry, which is what a
/// revocation has to take as well, checks the registration, the authority revision and the
/// deadline under it, and holds it across the closure. So a revocation that begins while an
/// effect is committing finishes after it, and a claim taken earlier carries no authority
/// forward: each effect is held again, around itself.
///
/// The store's own refusal travels back through this unchanged, under the code the store decided,
/// because only the store knows what its transaction was refusing.
struct Admission {
    controller: std::sync::Arc<crate::service::Controller>,
    carried: crate::authority::AdmittedMutation,
}

impl kr_changeset::store::StillAdmitted for Admission {
    fn hold(
        &self,
        effect: &mut dyn FnMut() -> kr_changeset::Result<()>,
    ) -> kr_changeset::Result<()> {
        // The effect runs on a blocking task of this daemon's own, so waiting here for the
        // registry blocks nothing but this mutation.
        let mut inner: Option<kr_changeset::Result<()>> = None;
        let held = tokio::runtime::Handle::current().block_on(self.controller.enter_admitted(
            &self.carried,
            |_registry| {
                inner = Some(effect());
                Ok(())
            },
        ));
        match held {
            Ok(()) => inner.unwrap_or_else(|| {
                Err(kr_changeset::ChangeSetError::NotAdmitted {
                    code: ErrorCode::PermissionDenied,
                    detail: "this host did not run the effect it was admitted for".into(),
                })
            }),
            Err(error) => {
                let refusal = error.to_protocol_error();
                Err(kr_changeset::ChangeSetError::NotAdmitted {
                    code: refusal.code,
                    detail: refusal.message.into(),
                })
            }
        }
    }
}

/// The change-set service, as the daemon holds it.
#[derive(Debug)]
pub struct ChangeSetModule {
    service: Arc<ChangeSetService>,
    /// What this host read out of the test reports a suite wrote, in a store of its own. Nothing
    /// when that store could not be used: the daemon runs without reports.
    reports: Option<Arc<crate::test_reports::Reports>>,
}

impl ChangeSetModule {
    /// Opens the environment's change-set service on top of its project service.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::RegistryUnavailable`] when the store or its directories cannot
    /// be prepared, or when recovery cannot run.
    pub async fn open(
        paths: &kr_ipc::paths::EnvironmentPaths,
        project: Arc<ProjectService>,
    ) -> Result<Self> {
        let paths = paths.clone();
        let (service, reports) = tokio::task::spawn_blocking(move || {
            // Printed on the daemon's own standard error at startup as well as answered with, and
            // it can name a state directory a caller chose, so it goes through the same rule every
            // other message from these services does.
            let unavailable = |error: kr_changeset::ChangeSetError| {
                ControllerError::registry(kr_project::git::redact(&error.to_string()))
            };
            let service = ChangeSetService::open(&paths, project).map_err(unavailable)?;
            // An apply an earlier daemon died inside is settled before anything is served, so a
            // caller never reads an apply that is open for ever.
            service.recover_before_serving().map_err(unavailable)?;
            // A report whose run the change-set store holds no result for was kept while that
            // store was replaced by an older copy of itself. Nothing serves it, so it is let go.
            let reports =
                crate::test_reports::Reports::open_for_a_daemon(paths.state_dir(), || {
                    materialise::runs_with_a_result(&service)
                        .map_err(|error| kr_project::git::redact(&error.to_string()))
                });
            Ok::<_, ControllerError>((service, reports))
        })
        .await
        .map_err(|_| ControllerError::RegistryUnavailable {
            detail: "the change-set service could not be opened".to_owned(),
        })??;
        Ok(Self {
            service: Arc::new(service),
            reports: reports.map(Arc::new),
        })
    }

    /// Returns the store of test reports, when this daemon could use it.
    #[must_use]
    pub const fn reports(&self) -> Option<&Arc<crate::test_reports::Reports>> {
        self.reports.as_ref()
    }

    /// Returns the service itself.
    #[must_use]
    pub const fn service(&self) -> &Arc<ChangeSetService> {
        &self.service
    }

    /// Returns true when this daemon serves the method.
    #[must_use]
    pub fn serves(method: Method) -> bool {
        method.group() == MethodGroup::ChangesAndDiffs
    }

    /// Checks that a change-set mutation's envelope and its parameters name the same subject.
    ///
    /// A change set acts on a repository's work rather than on a session or a foreground
    /// application, so a target that names one is refused rather than producing a receipt against
    /// something the effect never touched.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::InvalidArgument`] when the two disagree.
    pub fn check_subject(method: Method, mutation: &MutationRequest) -> Result<()> {
        if mutation.target.application_instance_id.is_present() {
            return Err(ControllerError::InvalidArgument(format!(
                "{} acts on a change set, not on an application",
                method.as_str()
            )));
        }
        match method {
            Method::ChangesetCapture => {
                let _: ChangesetCaptureParams = parse(&mutation.params)?;
            }
            Method::ChangesetMaterialize => {
                let _: ChangesetMaterializeParams = parse(&mutation.params)?;
            }
            Method::DiffApply | Method::DiffRevert => {
                let params: DiffApplyParams = parse(&mutation.params)?;
                if params.destination != DestinationClass::Proposal
                    && params.workspace_id.0.is_none()
                {
                    return Err(ControllerError::InvalidArgument(
                        "this destination class names the workspace it writes to".to_owned(),
                    ));
                }
            }
            _ => {
                return Err(ControllerError::InvalidArgument(format!(
                    "{} is not a change-set mutation this daemon serves",
                    method.as_str()
                )));
            }
        }
        Ok(())
    }

    /// Answers an action this service has already performed for this caller, if it has.
    ///
    /// This runs **before** the freshness window is considered, because a retry after a lost reply
    /// carries the window the action was first admitted under and this connection holds a newer
    /// one. Refusing it for that would deny a caller its own completed result.
    #[must_use]
    pub async fn retained(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        method: Method,
    ) -> Option<Recorded<ControlFrame>> {
        self.retained_frame(actor_id, mutation, method)
            .await
            .map(Recorded::read)
    }

    /// The frame the record gives, before it is marked as read from a record.
    pub(crate) async fn retained_frame(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        method: Method,
    ) -> Option<ControlFrame> {
        let digest = kr_protocol::digest::mutation_digest(mutation, actor_id).ok()?;
        let service = Arc::clone(&self.service);
        let actor = actor_id.clone();
        let action_id = mutation.action_id.get();
        let name = method.as_str();
        let outcome = blocking(move || kept(&service, &actor, action_id, name, digest)).await;
        match outcome {
            // The blocking task itself failed, which says nothing about the action.
            Err(error) => Some(frame(mutation.request_id, Err(error))),
            Ok(None) => None,
            Ok(Some(retained)) => Some(frame(mutation.request_id, recorded(retained))),
        }
    }

    /// Serves one change-set read and returns the frame it answers with.
    ///
    /// `caller` is the grant a paired device's request is bounded by, and none for the owner.
    #[must_use]
    pub async fn read_frame(&self, request: &Request, caller: Caller) -> ControlFrame {
        frame(request.request_id, self.read(request, caller).await)
    }

    /// Serves one change-set mutation and returns the frame it answers with.
    pub async fn write_frame(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        method: Method,
        carried: crate::authority::AdmittedMutation,
        controller: std::sync::Arc<crate::service::Controller>,
        caller: Caller,
    ) -> Given<ControlFrame> {
        self.write(actor_id, mutation, method, carried, controller, caller)
            .await
            .map(|answer| frame(mutation.request_id, answer))
    }

    /// Serves one change-set read.
    ///
    /// # Errors
    ///
    /// Returns the refusal the service decided, under the service's own code.
    pub async fn read(&self, request: &Request, caller: Caller) -> Answer<ParamsValue> {
        let Some(method) = request.method.method() else {
            return Err(ProtocolError::new(
                ErrorCode::PermissionDenied,
                "the method is not in the registry",
            ));
        };
        let service = Arc::clone(&self.service);
        let reports = self.reports.clone();
        let params = request.params.clone();
        blocking(move || match method {
            Method::ChangesetRead => {
                let params: ChangesetReadParams = typed(&params)?;
                encode(&read_change_set(&service, &params)?)
            }
            Method::ChangesetTestReports => {
                let params: TestReportsParams = typed(&params)?;
                let Some(reports) = &reports else {
                    return Err(ProtocolError::new(
                        ErrorCode::StorageUnavailable,
                        "this daemon runs without its record of test reports, which it could not \
                         use when it started and left as it was; the daemon's log names the file \
                         and the reason: move the file aside, or update to the release that wrote \
                         it, and restart the daemon",
                    ));
                };
                encode(&read_test_reports(&service, reports, &params)?)
            }
            Method::DiffRead => {
                let params: DiffReadParams = typed(&params)?;
                let version = version_of(&params)?;
                encode(&apply::read(
                    &service,
                    caller,
                    params.workspace_id.0,
                    version,
                )?)
            }
            _ => Err(ProtocolError::new(
                ErrorCode::InvalidArgument,
                format!(
                    "{} is not a change-set read this daemon serves",
                    method.as_str()
                ),
            )),
        })
        .await
    }

    /// Serves one change-set mutation, answering an exact repeat from its retained record. An
    /// answer read from that record is given as a copy, and goes back only under the authority the
    /// mutation arrived under, asked once the answer is in hand: it is found after the lookup the
    /// door made, and the places that find it (the first look, a claim another copy holds, an
    /// apply's deferred claim) each wait for a lock or a blocking thread first. The answer is
    /// read first, so a refusal replaces what the record held and not the other way round.
    ///
    /// # Errors
    ///
    /// Returns the refusal the service decided, under the service's own code.
    pub async fn write(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        method: Method,
        carried: crate::authority::AdmittedMutation,
        controller: std::sync::Arc<crate::service::Controller>,
        caller: Caller,
    ) -> Given<Answer<ParamsValue>> {
        let copied = Arc::new(AtomicBool::new(false));
        let standing = std::sync::Arc::clone(&controller);
        let answer = self
            .perform(
                actor_id, mutation, method, carried, controller, caller, &copied,
            )
            .await;
        let copied = copied.load(Ordering::Acquire);
        // The conflict of a reused identifier is no copy, and is held to the same check.
        let reused = answer
            .as_ref()
            .is_err_and(|refusal| refusal.code == ErrorCode::IdConflict);
        if (copied || reused)
            && let Err(refusal) = standing.check_retained_in_hand(&carried).await
        {
            let refusal = Err(refusal.to_protocol_error());
            return if copied {
                Given::withheld(refusal)
            } else {
                Given::fresh(refusal)
            };
        }
        Given::of(answer, copied)
    }

    /// [`Self::write`], setting `copied` when the answer is the record's.
    #[allow(clippy::too_many_arguments)]
    async fn perform(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        method: Method,
        carried: crate::authority::AdmittedMutation,
        controller: std::sync::Arc<crate::service::Controller>,
        caller: Caller,
        copied: &Arc<AtomicBool>,
    ) -> Answer<ParamsValue> {
        let digest = kr_protocol::digest::mutation_digest(mutation, actor_id)
            .map_err(|error| ProtocolError::new(ErrorCode::InvalidArgument, error.to_string()))?;
        let copied = Arc::clone(copied);
        let service = Arc::clone(&self.service);
        let actor = actor_id.clone();
        let params = mutation.params.clone();
        let action_id = mutation.action_id.get();
        let name = method.as_str();
        blocking(move || {
            if let Some(retained) = kept_noting(&service, &actor, action_id, name, digest, &copied)?
            {
                copied.store(true, Ordering::Release);
                return recorded(retained);
            }
            // The claim is taken before the effect. Two copies of one action that both found no
            // record would otherwise both capture, both materialise or both write a working tree,
            // and returning one reply to both would not undo the second effect.
            //
            // An apply takes it one moment later, through the deferred claim below. Section 14
            // says a preflight conflict returns `DRAFT_CONFLICT` **without KR writes**, and a
            // claim row written before the preflight is a KR write that a crash would leave
            // behind for the next attempt to find. So the preflight runs first, reading only, and
            // the claim is taken the instant it passes and before anything is written. A capture
            // and a materialisation have no such reading phase and claim straight away.
            // The daemon's answer travels into the store, which asks it inside the transaction
            // that commits the claim. A first admission that has lost its authority while it
            // waited leaves no claim row, so the next attempt finds nothing rather than a claim
            // nobody can settle. A retry never reaches here: the record above answered it.
            //
            // **The claim does not carry authority forward.** The same answer travels on into the
            // effect itself, which asks it again inside its own transaction: the version a
            // capture records after reading a whole working tree, the row a materialisation is
            // written under, the journal an apply opens. So authority that ran out between the
            // claim and the effect stops the effect rather than being taken as settled.
            let admitted = Admission {
                controller,
                carried,
            };
            let deferred = DeferredClaim::new(&service, &actor, action_id, name, digest, &admitted);
            if !matches!(method, Method::DiffApply | Method::DiffRevert)
                && !service.claim_action(&actor, action_id, name, digest, Some(&admitted))?
            {
                // Another copy holds it. Either it has settled, in which case its reply is the
                // answer, or it has not, in which case this host cannot say what became of the
                // action and says exactly that.
                copied.store(true, Ordering::Release);
                return answer_from_retained(&service, &actor, action_id, name, digest);
            }
            // Every arm runs inside a closure, so a refusal the service decided reaches the
            // settlement below instead of returning from the task. An action whose failure was not
            // recorded could be performed again under the same identifier and succeed.
            let outcome = (|| -> Answer<ParamsValue> {
                match method {
                    Method::ChangesetCapture => encode(&capture(
                        &service,
                        &actor,
                        &typed(&params)?,
                        &admitted,
                        caller,
                    )?),
                    Method::ChangesetMaterialize => {
                        encode(&materialise_version(&service, &typed(&params)?, &admitted)?)
                    }
                    Method::DiffApply | Method::DiffRevert => encode(&run_apply(
                        &service,
                        &actor,
                        ActionId::new(action_id),
                        &typed(&params)?,
                        method == Method::DiffRevert,
                        ApplyBy {
                            claim: Some(&deferred),
                            admitted: &admitted,
                            caller,
                            run: None,
                        },
                    )?),
                    _ => Err(ProtocolError::new(
                        ErrorCode::InvalidArgument,
                        format!(
                            "{} is not a change-set mutation this daemon serves",
                            method.as_str()
                        ),
                    )),
                }
            })();
            // The claim went to another copy of this action. That copy is the one that acts, and
            // this one answers from its reply rather than recording a second outcome over it.
            if deferred.lost() {
                copied.store(true, Ordering::Release);
                return answer_from_retained(&service, &actor, action_id, name, digest);
            }
            // An apply that refused before its claim wrote nothing at all, and there is nothing to
            // settle or to give back: the action is untouched and the caller can ask again with
            // what it now knows is there. That is every `DRAFT_CONFLICT` an apply returns before
            // its claim. A reference that moved between the comparison and the move is a conflict
            // after the claim, and is recorded with the action like any other error after it.
            if matches!(method, Method::DiffApply | Method::DiffRevert) && !deferred.taken() {
                return outcome;
            }
            let record = match &outcome {
                Ok(value) => {
                    RetainedOutcome::Ok(kr_cbor::to_canonical_vec(value).map_err(|error| {
                        ProtocolError::new(ErrorCode::InvalidArgument, error.to_string())
                    })?)
                }
                Err(error) => RetainedOutcome::Error {
                    code: error.code,
                    detail: error.message.clone(),
                },
            };
            // Recorded before it is returned, so the reply and the record cannot disagree about
            // what happened. A journal that will not take the record is not an ordinary failure
            // of the request: the work was done and no record of it exists, so what the caller is
            // told is that its outcome is not established rather than an error that reads like
            // nothing happened.
            if let Err(error) = service.settle_action(&actor, action_id, name, digest, &record) {
                return Err(ProtocolError::new(
                    ErrorCode::OutcomeUnknown,
                    format!(
                        "this action was performed and this host could not record what it came \
                         to: {error}"
                    ),
                ));
            }
            outcome
        })
        .await
    }
}

/// Reads one change set: the version asked for, every version of it, and everything that names it.
fn read_change_set(
    service: &ChangeSetService,
    params: &ChangesetReadParams,
) -> kr_changeset::Result<ChangesetReadResult> {
    let version = service.record(params.change_set_id, params.version.0)?;
    let named = VersionRef {
        change_set_id: version.change_set_id,
        version: version.version,
    };
    Ok(ChangesetReadResult {
        versions: service.versions(params.change_set_id)?,
        materialisations: materialise::every(service, named.change_set_id, named.version)?,
        results: materialise::results(service, named.change_set_id, named.version)?,
        evidence: service.evidence(named.change_set_id, named.version)?,
        version,
    })
}

/// Reads what this host made of the test reports the suites that ran against one version wrote.
///
/// A report is served only when the result of its run records an output reference with the
/// report's path and digest, so a row the change-set store does not vouch for is never answered.
/// The newest run's reports come first, and at most [`MAX_REPORTS_PER_ANSWER`] are answered with
/// the rest counted, so the answer stays inside a control frame however many runs the version has.
fn read_test_reports(
    service: &ChangeSetService,
    reports: &crate::test_reports::Reports,
    params: &TestReportsParams,
) -> Answer<TestReportsResult> {
    let version = service.record(params.change_set_id, params.version.0)?;
    let named = VersionRef {
        change_set_id: version.change_set_id,
        version: version.version,
    };
    let mut results = materialise::results(service, named.change_set_id, named.version)?;
    results.reverse();
    if let Some(run) = params.materialisation_id.0 {
        results.retain(|result| result.materialisation_id == run);
    }
    let mut served = Vec::new();
    let mut omitted = 0_u64;
    for result in &results {
        let held = reports
            .of_run(result.materialisation_id)
            .map_err(|error| error.to_protocol_error())?;
        for report in held {
            let vouched = result.outputs.iter().any(|output| {
                output.label == report.output_path && output.digest == report.output_digest
            });
            if !vouched {
                continue;
            }
            if served.len() < MAX_REPORTS_PER_ANSWER {
                served.push(report);
            } else {
                omitted += 1;
            }
        }
    }
    Ok(TestReportsResult {
        version: named,
        reports: served,
        omitted: kr_protocol::scalars::U64::new(omitted),
    })
}

/// The environments a reader of a recorded version acts in.
#[derive(Clone, Debug)]
pub enum ScopedEnvironments {
    /// The one environment this host acts in, for a workflow.
    One(kr_protocol::ids::EnvironmentId),
    /// The environments a paired device's grant selects.
    Selected(kr_protocol::grant::EnvironmentSelector),
}

impl ScopedEnvironments {
    fn admits(&self, environment_id: kr_protocol::ids::EnvironmentId) -> bool {
        match self {
            Self::One(only) => *only == environment_id,
            Self::Selected(selector) => selector.admits(environment_id),
        }
    }
}

/// What a recorded version has to be inside for a caller to read it or write it out.
///
/// One rule for every caller that is bounded by a scope: a workflow, whose definition names the
/// workspace it works on, and a paired device, whose grant selects environments and sessions and
/// reaches back to a moment. A member that is `None` bounds nothing.
#[derive(Clone, Debug)]
pub struct VersionScope {
    /// The environments the caller acts in.
    pub environments: ScopedEnvironments,
    /// The workspace the caller is scoped to, when it is scoped to one.
    pub workspace: Option<kr_protocol::ids::WorkspaceId>,
    /// The sessions the caller reaches, when it is bounded by a selector of them.
    ///
    /// A selector that is not "any" admits a version only when the version records the session it
    /// was captured for and the selector admits that one: a version that records none is out of
    /// scope rather than assumed to be inside it.
    pub sessions: Option<kr_protocol::grant::SessionSelector>,
    /// The earliest capture the caller reaches, when its history reaches back to a moment.
    pub captured_since: Option<kr_protocol::scalars::TimestampMs>,
}

/// Why a recorded version is not inside a scope.
#[derive(Debug)]
pub enum OutOfScope {
    /// The version could not be read, so it could not be checked.
    Unreadable(kr_changeset::ChangeSetError),
    /// It was captured in an environment the caller does not act in.
    Environment {
        /// The environment it was captured in.
        captured_in: kr_protocol::ids::EnvironmentId,
    },
    /// It was captured from a workspace the caller is not scoped to.
    Workspace {
        /// The workspace it was captured from.
        captured_from: kr_protocol::ids::WorkspaceId,
        /// The workspace the caller is scoped to.
        declared: kr_protocol::ids::WorkspaceId,
    },
    /// It was captured for a session the caller does not reach, or for none.
    Session,
    /// It was captured before the moment the caller's history reaches back to.
    History,
}

/// Returns the recorded version a change set and a version number name, the latest when no number
/// is given, when it is inside `scope`.
///
/// The check is made against the version's own record, so an identifier the caller made up, one
/// from another environment and one captured from another workspace are each out of scope the same
/// way. A version that cannot be read cannot be checked, and is refused.
///
/// # Errors
///
/// Returns why the version is not inside the scope.
pub fn version_in_scope(
    service: &ChangeSetService,
    change_set_id: kr_protocol::ids::ChangeSetId,
    version: Option<kr_protocol::ids::ChangeSetVersion>,
    scope: &VersionScope,
) -> std::result::Result<kr_protocol::changeset::ChangeSetVersionRecord, OutOfScope> {
    let record = service
        .record(change_set_id, version)
        .map_err(OutOfScope::Unreadable)?;
    if !scope.environments.admits(record.environment_id) {
        return Err(OutOfScope::Environment {
            captured_in: record.environment_id,
        });
    }
    if let Some(declared) = scope.workspace
        && record.workspace_id != declared
    {
        return Err(OutOfScope::Workspace {
            captured_from: record.workspace_id,
            declared,
        });
    }
    if let Some(sessions) = scope.sessions.as_ref() {
        let reached = matches!(sessions, kr_protocol::grant::SessionSelector::Any)
            || record
                .provenance
                .session_id
                .0
                .is_some_and(|session| sessions.admits(session));
        if !reached {
            return Err(OutOfScope::Session);
        }
    }
    if let Some(since) = scope.captured_since
        && record.captured_at_ms.get() < since.get()
    {
        return Err(OutOfScope::History);
    }
    Ok(record)
}

/// A materialisation as a paired device is shown it: where it is on this host is not told.
///
/// The directory is for a person at this host and for a tool the caller runs there, and a device
/// is neither. What it keeps is the materialisation's identity, which is what it names the
/// materialisation by.
pub fn shown_to_a_device(
    mut record: kr_protocol::changeset::MaterialisationRecord,
) -> kr_protocol::changeset::MaterialisationRecord {
    record.directory_path = kr_protocol::hostinfo::export::withheld(
        kr_protocol::hostinfo::export::ContentClass::Path,
        &record.directory_path,
    );
    record
}

/// Returns the version a diff read names, when it names one.
pub(crate) fn version_of(params: &DiffReadParams) -> Answer<Option<VersionRef>> {
    match (params.change_set_id.0, params.version.0) {
        (None, None) => Ok(None),
        (Some(change_set_id), Some(version)) => Ok(Some(VersionRef {
            change_set_id,
            version,
        })),
        (Some(_), None) => Err(ProtocolError::new(
            ErrorCode::InvalidArgument,
            "a diff read of a change set names the exact version it reads",
        )),
        (None, Some(_)) => Err(ProtocolError::new(
            ErrorCode::InvalidArgument,
            "a version number names no change set on its own",
        )),
    }
}

/// Captures one version.
fn capture(
    service: &ChangeSetService,
    actor_id: &ActorId,
    params: &ChangesetCaptureParams,
    admitted: &dyn kr_changeset::store::StillAdmitted,
    caller: Caller,
) -> kr_changeset::Result<ChangesetCaptureResult> {
    let order = CaptureOrder {
        workspace_id: params.workspace_id,
        change_set_id: params.change_set_id.0,
        label: &params.label,
        request: kr_changeset::capture::CaptureRequest {
            policy: &params.policy,
            grant: &params.grant,
            quiescence_declared: params.quiescence_declared,
            required_consistency: params.required_consistency.0,
            quiescence: None,
        },
        pin: params.pin,
        provenance: Provenance {
            actor_id: actor_id.clone(),
            method: "changeset.capture".to_owned(),
            session_id: params.session_id,
            workflow_run_id: params.workflow_run_id,
            derived_from: Nullable(None),
            derivation: String::new(),
            note: params.note.clone(),
        },
        admitted: Some(admitted),
        caller,
    };
    let (version, pinned) = service.capture(&order)?;
    Ok(ChangesetCaptureResult { version, pinned })
}

/// Materialises one exact version into a private directory.
fn materialise_version(
    service: &ChangeSetService,
    params: &ChangesetMaterializeParams,
    admitted: &dyn kr_changeset::store::StillAdmitted,
) -> kr_changeset::Result<ChangesetMaterializeResult> {
    let materialisation = materialise::materialise(
        service,
        VersionRef {
            change_set_id: params.change_set_id,
            version: params.version,
        },
        params.purpose,
        &params.label,
        Some(admitted),
    )?;
    Ok(ChangesetMaterializeResult {
        materialisation,
        limitations: materialise::limitations(),
    })
}

/// One action's claim, taken the instant the apply's preflight has passed.
///
/// It remembers what became of it, because the two outcomes the caller has to tell apart are
/// "nothing was claimed, so nothing was written" and "another copy holds this action".
struct DeferredClaim<'a> {
    service: &'a ChangeSetService,
    actor: &'a ActorId,
    action_id: kr_protocol::scalars::Uuid,
    method: &'a str,
    digest: kr_protocol::scalars::Digest256,
    admitted: &'a dyn kr_changeset::store::StillAdmitted,
    state: std::cell::Cell<ClaimState>,
}

/// What became of a deferred claim.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ClaimState {
    /// It was never asked for: the work refused before it reached the moment it is taken.
    Untried,
    /// This copy of the action holds it.
    Taken,
    /// Another copy of the action holds it.
    Lost,
}

impl<'a> DeferredClaim<'a> {
    fn new(
        service: &'a ChangeSetService,
        actor: &'a ActorId,
        action_id: kr_protocol::scalars::Uuid,
        method: &'a str,
        digest: kr_protocol::scalars::Digest256,
        admitted: &'a dyn kr_changeset::store::StillAdmitted,
    ) -> Self {
        Self {
            service,
            actor,
            action_id,
            method,
            digest,
            admitted,
            state: std::cell::Cell::new(ClaimState::Untried),
        }
    }

    fn taken(&self) -> bool {
        self.state.get() == ClaimState::Taken
    }

    fn lost(&self) -> bool {
        self.state.get() == ClaimState::Lost
    }
}

impl kr_changeset::apply::ActionClaim for DeferredClaim<'_> {
    fn claim(&self) -> kr_changeset::Result<bool> {
        let held = self.service.claim_action(
            self.actor,
            self.action_id,
            self.method,
            self.digest,
            Some(self.admitted),
        )?;
        self.state.set(if held {
            ClaimState::Taken
        } else {
            ClaimState::Lost
        });
        Ok(held)
    }
}

/// The records this module's store keeps, as a repeat is told of them when they cannot be read.
const RECORDS: &str = "change-set actions";

/// The record an action left, read for a repeat of it.
///
/// A store that cannot be read is not one that holds no record: the action may have been carried
/// out, so the repeat is told that what became of it is not known. A reused identifier keeps its
/// code. The lookup cannot tell a first action from a repeat, so a first action on a store that
/// cannot be read is told the same.
fn kept(
    service: &ChangeSetService,
    actor: &ActorId,
    action_id: kr_protocol::scalars::Uuid,
    method: &str,
    digest: kr_protocol::scalars::Digest256,
) -> Answer<Option<RetainedOutcome>> {
    service
        .retained_action(actor, action_id, method, digest)
        .map_err(|error| ControllerError::found_unreadable_on_the_wire(error.into(), RECORDS))
}

/// [`kept`] for a mutation about to be performed, noting in `copied` when the lookup refuses
/// because the record cannot be read.
///
/// A row that cannot be read says that a record exists, so what the lookup refuses with goes back as
/// a copy does, under the authority the mutation arrived under. The conflict of a reused identifier
/// is no copy, and [`ChangeSetModule::write`] holds it to the same check by its code.
fn kept_noting(
    service: &ChangeSetService,
    actor: &ActorId,
    action_id: kr_protocol::scalars::Uuid,
    method: &str,
    digest: kr_protocol::scalars::Digest256,
    copied: &AtomicBool,
) -> Answer<Option<RetainedOutcome>> {
    kept(service, actor, action_id, method, digest).inspect_err(|refusal| {
        if refusal.code != ErrorCode::IdConflict {
            copied.store(true, Ordering::Release);
        }
    })
}

/// The answer a record of an action is: the result it kept, or the refusal it kept. A result that
/// cannot be decoded leaves open what the action came to.
fn recorded(retained: RetainedOutcome) -> Answer<ParamsValue> {
    match retained {
        RetainedOutcome::Ok(result) => kr_cbor::decode(&result, &kr_cbor::Limits::DEFAULT)
            .map(ParamsValue::new)
            .map_err(|_| ControllerError::record_unreadable(RECORDS).to_protocol_error()),
        RetainedOutcome::Error { code, detail } => Err(ProtocolError::new(code, detail)),
    }
}

/// Answers from the record another copy of this action left, or says nothing is known.
fn answer_from_retained(
    service: &ChangeSetService,
    actor: &ActorId,
    action_id: kr_protocol::scalars::Uuid,
    method: &str,
    digest: kr_protocol::scalars::Digest256,
) -> Answer<ParamsValue> {
    match kept(service, actor, action_id, method, digest)? {
        Some(retained) => recorded(retained),
        // The claim this action lost to was given back before it could be read.
        None => Err(ProtocolError::new(
            ErrorCode::OutcomeUnknown,
            "the record of this action went away while it was being read, so what it came to is \
             not known",
        )),
    }
}

/// What an apply runs under besides its parameters.
///
/// Built where the apply is ordered, field by field: a field left out of an order is a bound left
/// off it, so there is no constructor with defaults.
pub(crate) struct ApplyBy<'a> {
    /// What takes the durable claim, after the preflight and before anything is written.
    pub(crate) claim: Option<&'a dyn kr_changeset::apply::ActionClaim>,
    /// The authority the apply arrived under.
    pub(crate) admitted: &'a dyn kr_changeset::store::StillAdmitted,
    /// Who the apply is performed for.
    pub(crate) caller: Caller,
    /// The workflow run an apply belongs to, which the versions it records name.
    pub(crate) run: Option<kr_protocol::ids::WorkflowRunId>,
}

/// Applies or reverts one version at one destination.
pub(crate) fn run_apply(
    service: &ChangeSetService,
    actor_id: &ActorId,
    action_id: ActionId,
    params: &DiffApplyParams,
    revert: bool,
    by: ApplyBy<'_>,
) -> kr_changeset::Result<DiffApplyResult> {
    let order = ApplyOrder {
        action_id,
        version: VersionRef {
            change_set_id: params.change_set_id,
            version: params.version,
        },
        destination: params.destination,
        workspace_id: params.workspace_id.0,
        expected_reference: params.expected_reference.0.as_ref(),
        affected: &params.affected,
        paths: &params.paths,
        preflight_only: params.preflight_only,
        acknowledged_limitations: &params.acknowledged_limitations,
        revert,
        provenance: Provenance {
            actor_id: actor_id.clone(),
            method: if revert { "diff.revert" } else { "diff.apply" }.to_owned(),
            session_id: Nullable(None),
            workflow_run_id: Nullable(by.run),
            derived_from: Nullable(None),
            derivation: String::new(),
            note: String::new(),
        },
        claim: by.claim,
        admitted: Some(by.admitted),
        caller: by.caller,
    };
    apply::apply(service, &order)
}

/// Runs one synchronous service call on a blocking task.
///
/// A dropped connection cannot cancel it: the task owns the work, and only the reply is lost.
async fn blocking<T, F>(work: F) -> Answer<T>
where
    T: Send + 'static,
    F: FnOnce() -> Answer<T> + Send + 'static,
{
    tokio::task::spawn_blocking(work).await.unwrap_or_else(|_| {
        Err(ProtocolError::new(
            ErrorCode::OutcomeUnknown,
            "the change-set service could not report what happened to this action",
        ))
    })
}

fn frame(request_id: RequestId, outcome: Answer<ParamsValue>) -> ControlFrame {
    ControlFrame::Response(Response {
        request_id,
        outcome: match outcome {
            Ok(value) => Outcome::Ok(value),
            Err(error) => Outcome::Error(error),
        },
    })
}

fn parse<T: kr_protocol::wire::WireMessage>(params: &ParamsValue) -> Result<T> {
    params.to_typed().map_err(|error| {
        ControllerError::InvalidArgument(kr_project::git::redact(&error.to_string()))
    })
}

fn typed<T: kr_protocol::wire::WireMessage>(params: &ParamsValue) -> Answer<T> {
    params.to_typed().map_err(|error| {
        // A decoding refusal quotes what it could not decode, which is whatever the request
        // carried, so it goes through the project service's own rule before it is answered with.
        ProtocolError::new(
            ErrorCode::InvalidArgument,
            kr_project::git::redact(&error.to_string()),
        )
    })
}

fn encode<T: serde::Serialize>(value: &T) -> Answer<ParamsValue> {
    ParamsValue::from_typed(value)
        .map_err(|error| ProtocolError::new(ErrorCode::InvalidArgument, error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_daemon_serves_the_whole_changes_and_diffs_group() {
        for method in [
            Method::DiffRead,
            Method::DiffApply,
            Method::DiffRevert,
            Method::ChangesetCapture,
            Method::ChangesetRead,
            Method::ChangesetMaterialize,
        ] {
            assert!(
                ChangeSetModule::serves(method),
                "{} belongs to this service",
                method.as_str()
            );
        }
        // A repository, a workspace and a plugin catalogue are other services'.
        assert!(!ChangeSetModule::serves(Method::ProjectInit));
        assert!(!ChangeSetModule::serves(Method::WorkspaceCreate));
        assert!(!ChangeSetModule::serves(Method::CatalogueAdd));
        assert!(!ChangeSetModule::serves(Method::UploadBegin));
    }

    #[test]
    fn every_method_of_the_group_carries_the_right_the_specification_names() {
        use kr_protocol::rights::ActionRight;

        // Section 23's method-group row: `files.read` for content, `files.apply_diff` for apply
        // and revert, `changeset.create` for capture and `workspace.manage` for materialisation.
        for (method, right) in [
            (Method::DiffRead, ActionRight::FilesRead),
            (Method::DiffApply, ActionRight::FilesApplyDiff),
            (Method::DiffRevert, ActionRight::FilesApplyDiff),
            (Method::ChangesetCapture, ActionRight::ChangesetCreate),
            (Method::ChangesetRead, ActionRight::FilesRead),
            (Method::ChangesetMaterialize, ActionRight::WorkspaceManage),
        ] {
            let entry = method.entry();
            assert!(
                entry.required_rights.iter().any(|required| matches!(
                    required.authority,
                    kr_protocol::authority::RequiredAuthority::Right { right: held }
                        if held == right
                )),
                "{} requires {}",
                method.as_str(),
                right.as_str()
            );
        }
    }

    #[test]
    fn every_method_of_the_group_is_reachable_from_a_local_caller() {
        use kr_protocol::actor::ActorIngress;
        use kr_protocol::authority::AuthorityDecision;

        for method in [
            Method::DiffRead,
            Method::DiffApply,
            Method::DiffRevert,
            Method::ChangesetCapture,
            Method::ChangesetRead,
            Method::ChangesetMaterialize,
        ] {
            let decision = kr_protocol::method::decide(
                method.as_str(),
                method.entry().version,
                ActorIngress::LocalIpc,
            );
            assert!(
                matches!(decision, AuthorityDecision::Listed(_)),
                "{} is not reachable from a local caller",
                method.as_str()
            );
        }
    }

    #[test]
    fn a_read_of_a_change_set_names_the_exact_version_it_reads() {
        // A change set with no version is the latest; a version with no change set names nothing.
        let change_set_id = kr_protocol::ids::ChangeSetId::new(kr_ipc::new_uuid());
        let version = kr_protocol::ids::ChangeSetVersion::new(3);
        assert_eq!(
            version_of(&DiffReadParams {
                workspace_id: Nullable(None),
                change_set_id: Nullable(Some(change_set_id)),
                version: Nullable(Some(version)),
            })
            .expect("a complete reference"),
            Some(VersionRef {
                change_set_id,
                version
            })
        );
        assert!(
            version_of(&DiffReadParams {
                workspace_id: Nullable(None),
                change_set_id: Nullable(Some(change_set_id)),
                version: Nullable(None),
            })
            .is_err()
        );
        assert!(
            version_of(&DiffReadParams {
                workspace_id: Nullable(None),
                change_set_id: Nullable(None),
                version: Nullable(Some(version)),
            })
            .is_err()
        );
    }
}
