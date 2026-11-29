//! Narrowing an answer to what the device's grant admits.

use kr_protocol::changeset::{
    ChangesetMaterializeParams, ChangesetMaterializeResult, DiffApplyResult, DiffReadParams,
    VersionRef,
};
use kr_protocol::envelope::{
    ControlFrame, MutationRequest, Outcome, ParamsValue, Request, Response,
};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::ids::{ActorId, RequestId};
use kr_protocol::method::Method;
use kr_protocol::session::SessionListResult;

use super::acting::Acting;
use super::{RemoteConnection, failure, outcome_not_shown};
use crate::changeset::{ScopedEnvironments, VersionNumbers, VersionScope};
use crate::given::Recorded;

/// The words a device whose history has a bound is told for a version a workspace has pinned, in
/// place of the host's own, which name the version and its change set.
const PINNED_FOR_A_BOUND: &str = "a version of a change set is pinned against this workspace";

/// Tells the pinned versions among a workspace's retained items in words that name no version,
/// unless the device's history reaches every moment. A retained item of any other kind keeps its
/// words.
fn told_pins(retained: &mut [kr_protocol::project::RetainedItem], reaches_every_moment: bool) {
    if reaches_every_moment {
        return;
    }
    for item in retained {
        if item.kind == kr_protocol::project::RetainedKind::PinnedChangeSet {
            item.detail = PINNED_FOR_A_BOUND.to_owned();
        }
    }
}

impl RemoteConnection {
    /// Narrows an answer to what this device's grant admits.
    ///
    /// Two things need it. A listing names no session, so the selector has nothing to check and
    /// the narrowing has to happen to the answer: the registry's own words for this method are
    /// "the sessions this actor may observe". And a session read carries the last command block,
    /// which is session content rather than metadata: a command line and the directory it ran in.
    /// The grant's history lower bound decides whether this device sees it.
    pub(super) fn narrow(&self, answer: ControlFrame, acting: &Acting) -> ControlFrame {
        let ControlFrame::Response(Response {
            request_id,
            outcome: Outcome::Ok(value),
        }) = answer
        else {
            return answer;
        };
        if let Ok(listed) = value.to_typed::<SessionListResult>() {
            let selector = &self.device.grant.session_selector;
            let narrowed = SessionListResult {
                sessions: listed
                    .sessions
                    .into_iter()
                    .filter(|summary| selector.admits(summary.session_id))
                    .collect(),
            };
            return match ParamsValue::from_typed(&narrowed) {
                Ok(value) => ControlFrame::Response(Response {
                    request_id,
                    outcome: Outcome::Ok(value),
                }),
                Err(error) => failure(
                    request_id,
                    ProtocolError::new(ErrorCode::InvalidArgument, error.to_string()),
                ),
            };
        }
        if let Ok(listed) = value.to_typed::<kr_protocol::project::ProjectListResult>() {
            let selector = &self.device.grant.environment_selector;
            let narrowed = kr_protocol::project::ProjectListResult {
                projects: listed
                    .projects
                    .into_iter()
                    .filter(|summary| selector.admits(summary.environment_id))
                    .collect(),
            };
            return match ParamsValue::from_typed(&narrowed) {
                Ok(value) => ControlFrame::Response(Response {
                    request_id,
                    outcome: Outcome::Ok(value),
                }),
                Err(error) => failure(
                    request_id,
                    ProtocolError::new(ErrorCode::InvalidArgument, error.to_string()),
                ),
            };
        }
        if let Ok(listed) = value.to_typed::<kr_protocol::project::WorkspaceListResult>() {
            let env_selector = &self.device.grant.environment_selector;
            let session_selector = &self.device.grant.session_selector;
            let narrowed = kr_protocol::project::WorkspaceListResult {
                workspaces: listed
                    .workspaces
                    .into_iter()
                    .filter(|summary| env_selector.admits(summary.environment_id))
                    .map(|mut summary| {
                        summary
                            .bound_sessions
                            .retain(|s| session_selector.admits(*s));
                        self.tell_pins(&mut summary);
                        summary
                    })
                    .collect(),
            };
            return match ParamsValue::from_typed(&narrowed) {
                Ok(value) => ControlFrame::Response(Response {
                    request_id,
                    outcome: Outcome::Ok(value),
                }),
                Err(error) => failure(
                    request_id,
                    ProtocolError::new(ErrorCode::InvalidArgument, error.to_string()),
                ),
            };
        }
        if let Ok(read) = value.to_typed::<kr_protocol::project::WorkspaceReadResult>() {
            let env_selector = &self.device.grant.environment_selector;
            if !env_selector.admits(read.workspace.environment_id) {
                return failure(request_id, outside_the_grant("working copy"));
            }
            let session_selector = &self.device.grant.session_selector;
            let mut workspace = read.workspace;
            workspace
                .bound_sessions
                .retain(|session| session_selector.admits(*session));
            self.tell_pins(&mut workspace);
            return encoded(
                request_id,
                &kr_protocol::project::WorkspaceReadResult { workspace },
            );
        }
        if let Ok(read) = value.to_typed::<kr_protocol::project::ProjectReadResult>() {
            let env_selector = &self.device.grant.environment_selector;
            if !env_selector.admits(read.project.environment_id) {
                return failure(request_id, outside_the_grant("repository"));
            }
            let session_selector = &self.device.grant.session_selector;
            let narrowed = kr_protocol::project::ProjectReadResult {
                workspaces: read
                    .workspaces
                    .into_iter()
                    .filter(|summary| env_selector.admits(summary.environment_id))
                    .map(|mut summary| {
                        summary
                            .bound_sessions
                            .retain(|session| session_selector.admits(*session));
                        self.tell_pins(&mut summary);
                        summary
                    })
                    .collect(),
                ..read
            };
            return encoded(request_id, &narrowed);
        }
        if let Ok(read) = value.to_typed::<kr_protocol::changeset::ChangesetReadResult>() {
            // Retained content, and the grant says how far back it reaches. A grant with no lower
            // bound retains none of it, which is the reading every other retained answer on this
            // path takes.
            let Some(bound) = self.device.grant.history.lower_bound_ms.0 else {
                return failure(
                    request_id,
                    ProtocolError::new(
                        ErrorCode::PermissionDenied,
                        "this device's grant retains no history, so it does not read a recorded \
                         change-set version",
                    ),
                );
            };
            if read.version.captured_at_ms.get() < bound.get() {
                return failure(request_id, version_not_reached(read.version.change_set_id));
            }
            let narrowed = kr_protocol::changeset::ChangesetReadResult {
                versions: read
                    .versions
                    .into_iter()
                    .filter(|summary| summary.captured_at_ms.get() >= bound.get())
                    .collect(),
                // Where a materialisation is on this host is for a person here, and no answer to a
                // device names it.
                materialisations: read
                    .materialisations
                    .into_iter()
                    .map(crate::changeset::shown_to_a_device)
                    .collect(),
                ..read
            };
            return encoded(request_id, &narrowed);
        }
        self.narrow_read(request_id, value, acting)
    }

    /// Removes from a session read the content this device's grant does not reach.
    ///
    /// The command block the private hooks reported is a command line and a working directory,
    /// which is what the person typed and where it ran. A grant whose history lower bound is after
    /// the command started, or which retains no history at all, does not see it; the rest of the
    /// read is metadata and passes through. Anything that is not a session read passes through
    /// too: it named its session and was already checked against the selector.
    fn narrow_read(
        &self,
        request_id: RequestId,
        value: ParamsValue,
        acting: &Acting,
    ) -> ControlFrame {
        let passed = |value| {
            ControlFrame::Response(Response {
                request_id,
                outcome: Outcome::Ok(value),
            })
        };
        let Ok(read) = value.to_typed::<kr_protocol::session::SessionReadResult>() else {
            return passed(value);
        };
        let bound = acting.grant.history.lower_bound_ms.0;
        let admitted = read.last_command_block.as_ref().is_some_and(|block| {
            bound.is_some_and(|bound| block.started_at_ms.get() >= bound.get())
        });
        if admitted {
            return passed(value);
        }
        let narrowed = kr_protocol::session::SessionReadResult {
            last_command_block: kr_protocol::scalars::Nullable::null(),
            held: false,
            ..read
        };
        match ParamsValue::from_typed(&narrowed) {
            Ok(value) => passed(value),
            Err(error) => failure(
                request_id,
                ProtocolError::new(ErrorCode::InvalidArgument, error.to_string()),
            ),
        }
    }

    /// Tells a workspace's pinned versions in words that name no version, unless this device's
    /// history reaches every moment.
    ///
    /// The host's own words name the version a pin holds and its change set, which a device whose
    /// history has a bound, or that has no lower bound at all, is not shown the numbers of.
    fn tell_pins(&self, workspace: &mut kr_protocol::project::WorkspaceSummary) {
        let reaches_every_moment = self
            .device
            .grant
            .history
            .lower_bound_ms
            .0
            .is_some_and(|bound| bound.get() == 0);
        told_pins(&mut workspace.retained, reaches_every_moment);
    }

    /// Returns what a recorded version has to be inside for this device's grant to reach it, or
    /// nothing when the grant retains no history, which reaches none.
    fn version_scope(&self) -> Option<VersionScope> {
        let bound = self.device.grant.history.lower_bound_ms.0?;
        Some(VersionScope {
            environments: ScopedEnvironments::Selected(
                self.device.grant.environment_selector.clone(),
            ),
            workspace: None,
            sessions: Some(self.device.grant.session_selector.clone()),
            captured_since: Some(bound),
        })
    }

    /// Returns the numbers this device is shown for versions, or nothing when its grant retains no
    /// history, which reaches none.
    fn version_numbers(&self) -> Option<VersionNumbers> {
        let bound = self.device.grant.history.lower_bound_ms.0?;
        Some(VersionNumbers::new(
            std::sync::Arc::clone(self.controller.changesets().service()),
            std::sync::Arc::clone(self.controller.attention()),
            bound.get(),
        ))
    }

    /// Turns the number a device names a version of a change set by back into the host's own.
    ///
    /// The device sends the number it was shown, which is the host's plus an offset from the first
    /// version its history reaches. A number that is not one of those is refused as a version the
    /// grant does not reach, whatever it is: the host's own number is one, and the refusal does not
    /// repeat the number it was sent.
    ///
    /// # Errors
    ///
    /// Returns the refusal when the number is not one the device was shown.
    pub(super) async fn turn_back(
        &self,
        change_set_id: kr_protocol::ids::ChangeSetId,
        shown: kr_protocol::ids::ChangeSetVersion,
    ) -> Result<kr_protocol::ids::ChangeSetVersion, ProtocolError> {
        let Some(numbers) = self.version_numbers() else {
            return Err(retains_no_history());
        };
        let turned = tokio::task::spawn_blocking(move || {
            numbers.prime(change_set_id);
            numbers.turned_back(change_set_id, shown)
        })
        .await
        .map_err(|_| {
            ProtocolError::new(
                ErrorCode::OutcomeUnknown,
                "this host could not check the version against this device's grant",
            )
        })?;
        turned.ok_or_else(|| version_not_reached(change_set_id))
    }

    /// Holds what a `changeset.read` says about other versions to this device's grant.
    ///
    /// The version asked for was checked before the read, and what is listed about it is its own:
    /// its materialisations, results and evidence. The summaries of the change set's other
    /// versions are listed beside it, and a summary names a version's number, its content digest
    /// and the revision it is based on, so one captured for a session the grant does not reach, or
    /// before the moment its history reaches back to, is not listed.
    ///
    /// A version also names the version it was derived from, in its summary and, for the one that
    /// was asked for, in its provenance beside a sentence about why. Where the grant does not
    /// reach that source the reference is left empty and the sentence is not given, because they
    /// would name the source and say how the version it reads relates to it. What the version
    /// holds of its own is not narrowed: its provenance method, its consistency detail and its
    /// evidence rows can still show that it was derived.
    pub(super) async fn within_the_grant(&self, answer: ControlFrame) -> ControlFrame {
        let (request_id, read) = match change_set_read(answer) {
            Ok(read) => read,
            Err(answer) => return *answer,
        };
        let Some(scope) = self.version_scope() else {
            // A grant that retains no history is refused further on, with the sentence every
            // other read of a recorded version gives it.
            return encoded(request_id, &read);
        };
        let Some(numbers) = self.version_numbers() else {
            return encoded(request_id, &read);
        };
        let service = std::sync::Arc::clone(self.controller.changesets().service());
        let held = tokio::task::spawn_blocking(move || {
            let mut read = read;
            // The floor of the change set is read before the versions it judges.
            numbers.prime(read.version.change_set_id);
            let reaches = |version: VersionRef| {
                numbers.reaches(version)
                    && crate::changeset::version_in_scope(
                        &service,
                        version.change_set_id,
                        Some(version.version),
                        &scope,
                    )
                    .is_ok()
            };
            read.versions.retain(|summary| {
                reaches(VersionRef {
                    change_set_id: summary.change_set_id,
                    version: summary.version,
                })
            });
            for summary in &mut read.versions {
                if summary
                    .derived_from
                    .0
                    .is_some_and(|source| !reaches(source))
                {
                    summary.derived_from = kr_protocol::scalars::Nullable::null();
                }
            }
            let provenance = &mut read.version.provenance;
            if provenance
                .derived_from
                .0
                .is_some_and(|source| !reaches(source))
            {
                provenance.derived_from = kr_protocol::scalars::Nullable::null();
                provenance.derivation.clear();
            }
            numbers.read(read)
        })
        .await;
        match held {
            Ok(Some(read)) => encoded(request_id, &read),
            Ok(None) => failure(
                request_id,
                ProtocolError::new(
                    ErrorCode::OutcomeUnknown,
                    "this host read the change set and could not state its answer to a paired device",
                ),
            ),
            Err(_) => failure(
                request_id,
                ProtocolError::new(
                    ErrorCode::OutcomeUnknown,
                    "this host could not check the versions against this device's grant",
                ),
            ),
        }
    }

    /// Checks that the recorded version a device names is one its grant reaches.
    ///
    /// The version has to be in an environment the grant selects, for a session the grant selects
    /// (a grant that names sessions reaches only a version that records one of them), and captured
    /// at or after the moment the grant's history reaches back to. A grant with no lower bound
    /// retains none of it. A version outside the grant, one captured before the moment its
    /// history reaches back to and one this host cannot read are each refused in the same words,
    /// so the refusal does not tell a device which of the three it is. It does not hide every
    /// version: a read that names no version reads the latest one and is refused when the grant
    /// does not reach it, which tells a device that a later version exists.
    ///
    /// Returns the number of the version it checked, which is the latest one when none was named:
    /// what is then read has to be that version, and not the one that is latest by then.
    ///
    /// # Errors
    ///
    /// Returns the refusal when the grant does not reach the version.
    pub(super) async fn check_version(
        &self,
        change_set_id: kr_protocol::ids::ChangeSetId,
        version: Option<kr_protocol::ids::ChangeSetVersion>,
    ) -> Result<kr_protocol::ids::ChangeSetVersion, ProtocolError> {
        let (Some(scope), Some(numbers)) = (self.version_scope(), self.version_numbers()) else {
            return Err(retains_no_history());
        };
        let service = std::sync::Arc::clone(self.controller.changesets().service());
        let checked = tokio::task::spawn_blocking(move || {
            numbers.reached(change_set_id, || {
                crate::changeset::version_in_scope(&service, change_set_id, version, &scope)
                    .ok()
                    .map(|record| record.version)
            })
        })
        .await;
        match checked {
            Ok(Some(version)) => Ok(version),
            Ok(None) => Err(version_not_reached(change_set_id)),
            Err(_) => Err(ProtocolError::new(
                ErrorCode::OutcomeUnknown,
                "this host could not check the version against this device's grant",
            )),
        }
    }

    /// Checks a device's `changeset.read` and returns the request that reads exactly the version
    /// that was checked.
    ///
    /// # Errors
    ///
    /// Returns the refusal when the parameters are not a change-set read's or the grant does not
    /// reach the version.
    pub(super) async fn pinned_change_set_read(
        &self,
        request: &Request,
    ) -> Result<Request, ProtocolError> {
        let params: kr_protocol::changeset::ChangesetReadParams =
            request.params.to_typed().map_err(|error| {
                ProtocolError::new(
                    ErrorCode::InvalidArgument,
                    kr_project::git::redact(&error.to_string()),
                )
            })?;
        let named = match params.version.0 {
            Some(shown) => Some(self.turn_back(params.change_set_id, shown).await?),
            None => None,
        };
        let checked = self.check_version(params.change_set_id, named).await?;
        let pinned = kr_protocol::changeset::ChangesetReadParams {
            version: kr_protocol::scalars::Nullable::some(checked),
            ..params
        };
        Ok(Request {
            params: ParamsValue::from_typed(&pinned).map_err(|error| {
                ProtocolError::new(ErrorCode::InvalidArgument, error.to_string())
            })?,
            ..request.clone()
        })
    }

    /// Answers a device's `diff.read` of a recorded version.
    ///
    /// It reads the version's captured manifest from this host's own store and runs no Git, so it
    /// is served where the version is inside the grant ([`Self::check_version`]).
    pub(super) async fn recorded_diff(
        &self,
        request: &Request,
        params: &DiffReadParams,
    ) -> ControlFrame {
        let version = match crate::changeset::version_of(params) {
            Ok(Some(version)) => version,
            Ok(None) => {
                return failure(
                    request.request_id,
                    ProtocolError::new(
                        ErrorCode::InvalidArgument,
                        "a diff read of a change set names the exact version it reads",
                    ),
                );
            }
            Err(error) => return failure(request.request_id, error),
        };
        let host = match self.turn_back(version.change_set_id, version.version).await {
            Ok(host) => host,
            Err(error) => return failure(request.request_id, error),
        };
        if let Err(error) = self.check_version(version.change_set_id, Some(host)).await {
            return failure(request.request_id, error);
        }
        let pinned = match ParamsValue::from_typed(&DiffReadParams {
            version: kr_protocol::scalars::Nullable::some(host),
            ..params.clone()
        }) {
            Ok(params) => Request {
                params,
                ..request.clone()
            },
            Err(error) => {
                return failure(
                    request.request_id,
                    ProtocolError::new(ErrorCode::InvalidArgument, error.to_string()),
                );
            }
        };
        let answer =
            without_host_text(self.controller.changesets().read_frame(&pinned, None).await);
        shown_off_the_async_thread(
            self.version_numbers(),
            request.request_id,
            answer,
            |answer, numbers| {
                numbered(
                    answer,
                    numbers,
                    |numbers, read: kr_protocol::changeset::DiffReadResult| {
                        Some(numbers.diff(read))
                    },
                )
            },
        )
        .await
    }

    /// Answers a device's `diff.read` of a working copy.
    ///
    /// It runs Git on the working tree, so it is held to the rule a repository operation is
    /// ([`Self::check_working_tree_request`]), and the workspace is opened through the location
    /// the owner authorised for this device's grant, with every read bounded to it. What the
    /// device is told is the diff without this host's own words in a refusal.
    pub(super) async fn working_copy_diff(
        &self,
        request: &Request,
        acting: &Acting,
    ) -> ControlFrame {
        if let Err(error) = self
            .check_working_tree_request(Method::DiffRead, &request.params, acting, Earlier::Nothing)
            .await
        {
            return failure(request.request_id, error);
        }
        let grant = self.device.grant.grant_id;
        without_service_text(
            self.controller
                .changesets()
                .read_frame(request, Some(grant))
                .await,
        )
    }

    /// Checks a device's capture, apply, revert or working-copy diff before anything is routed.
    ///
    /// The host must have proved the Git boundary ([`Self::check_working_tree_authority`]). The
    /// request must be decided under the grant the device's locations name: a share lends the
    /// rights it carries and no location. A version it takes content from, which an apply and a
    /// revert name and a capture that appends to a change set names, has to be inside the grant by
    /// the rule every other read of a recorded version is held to ([`Self::check_version`]), so
    /// that an apply cannot install what a read would refuse. A capture names no workflow run: a
    /// run names itself.
    ///
    /// A capture that appends to a change set is held to the change set's newest version, unless
    /// the request repeats one that already recorded a version: then it is held to that version,
    /// which stays the one the device is told of however many have been added since.
    ///
    /// # Errors
    ///
    /// Returns the refusal for the first of these that does not hold.
    pub(super) async fn check_working_tree_request(
        &self,
        method: Method,
        params: &ParamsValue,
        acting: &Acting,
        earlier: Earlier,
    ) -> Result<ParamsValue, ProtocolError> {
        let turned = self.turned_working_tree_params(method, params).await?;
        self.check_turned_working_tree_request(method, &turned, acting, earlier)
            .await?;
        Ok(turned)
    }

    /// Checks a mutation of a working tree as [`Self::check_working_tree_request`] does, and
    /// returns the mutation with the version it names turned back into the host's.
    ///
    /// # Errors
    ///
    /// As [`Self::check_working_tree_request`].
    pub(super) async fn check_working_tree_mutation(
        &self,
        method: Method,
        mutation: &MutationRequest,
        acting: &Acting,
        earlier: Earlier,
    ) -> Result<MutationRequest, ProtocolError> {
        let params = self
            .check_working_tree_request(method, &mutation.params, acting, earlier)
            .await?;
        Ok(MutationRequest {
            params,
            ..mutation.clone()
        })
    }

    /// Turns the version an apply or a revert names back into the host's own: the request the
    /// change-set service claims, performs and records names the host's number, so a repeat of it
    /// finds the record whatever the numbers the device is shown now. The route of the action holds
    /// the request as the device sent it.
    async fn turned_working_tree_params(
        &self,
        method: Method,
        params: &ParamsValue,
    ) -> Result<ParamsValue, ProtocolError> {
        if !matches!(method, Method::DiffApply | Method::DiffRevert) {
            return Ok(params.clone());
        }
        let named: kr_protocol::changeset::DiffApplyParams =
            params.to_typed().map_err(|error| {
                ProtocolError::new(
                    ErrorCode::InvalidArgument,
                    kr_project::git::redact(&error.to_string()),
                )
            })?;
        let version = self.turn_back(named.change_set_id, named.version).await?;
        ParamsValue::from_typed(&kr_protocol::changeset::DiffApplyParams { version, ..named })
            .map_err(|error| ProtocolError::new(ErrorCode::InvalidArgument, error.to_string()))
    }

    /// The checks of [`Self::check_working_tree_request`] on a request whose version is the host's.
    async fn check_turned_working_tree_request(
        &self,
        method: Method,
        params: &ParamsValue,
        acting: &Acting,
        earlier: Earlier,
    ) -> Result<(), ProtocolError> {
        self.check_working_tree_authority()?;
        if acting.grant.grant_id != self.device.grant.grant_id {
            return Err(ProtocolError::new(
                ErrorCode::PermissionDenied,
                "a share lends the rights it carries and no location, so this request is not \
                 served under it",
            ));
        }
        let unreadable = |error: kr_cbor::CborError| {
            ProtocolError::new(
                ErrorCode::InvalidArgument,
                kr_project::git::redact(&error.to_string()),
            )
        };
        match method {
            Method::ChangesetCapture => {
                let params: kr_protocol::changeset::ChangesetCaptureParams =
                    params.to_typed().map_err(unreadable)?;
                if params.workflow_run_id.is_present() {
                    return Err(ProtocolError::new(
                        ErrorCode::PermissionDenied,
                        "a capture a paired device asks for names no workflow run",
                    ));
                }
                if let Some(change_set_id) = params.change_set_id.0 {
                    match earlier {
                        Earlier::Nothing => {
                            self.check_version(change_set_id, None).await?;
                        }
                        Earlier::Recorded(version) => {
                            self.check_version(version.change_set_id, Some(version.version))
                                .await?;
                        }
                        // An attempt that recorded nothing leaves nothing of the change set to
                        // reach, and its answer is the class and length of a refusal.
                        Earlier::Refused => {}
                    }
                }
            }
            Method::DiffApply | Method::DiffRevert => {
                let params: kr_protocol::changeset::DiffApplyParams =
                    params.to_typed().map_err(unreadable)?;
                self.check_version(params.change_set_id, Some(params.version))
                    .await?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Answers a repeat of a capture, an apply or a revert this device asked for, from the record
    /// the first attempt left, when there is one.
    ///
    /// The answer is given under what the host proves and the grant reaches now, and in the form
    /// a device is shown. A repeat carries the window its first attempt was admitted under, so it
    /// is answered before the window is considered, as a materialisation is.
    ///
    /// # Errors
    ///
    /// Returns the outcome of the action as not shown, which is told as unknown, when the host or
    /// the grant no longer reaches what the action did.
    pub(super) async fn retained_working_tree_change(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        method: Method,
        acting: &Acting,
    ) -> Result<Option<Recorded<ControlFrame>>, ProtocolError> {
        // The record was written under the host's number, so the repeat is looked up under it.
        let Ok(turned) = self
            .turned_working_tree_params(method, &mutation.params)
            .await
        else {
            return Ok(None);
        };
        let mutation = &MutationRequest {
            params: turned,
            ..mutation.clone()
        };
        let Some(retained) = self
            .controller
            .changesets()
            .retained_frame(actor_id, mutation, method)
            .await
        else {
            return Ok(None);
        };
        let earlier = if method == Method::ChangesetCapture {
            recorded_by(&retained)
        } else {
            Earlier::Nothing
        };
        // What the record holds is the outcome of the action, which a device the grant no longer
        // reaches it for is told neither was refused nor what it came to.
        self.check_turned_working_tree_request(method, &mutation.params, acting, earlier)
            .await
            .map_err(|_| outcome_not_shown())?;
        Ok(Some(Recorded::read(
            self.shown_working_tree_change(mutation.request_id, retained, method)
                .await,
        )))
    }

    /// Checks the version a device asks to have materialised.
    ///
    /// # Errors
    ///
    /// Returns the refusal when the parameters are not a materialisation's or the grant does not
    /// reach the version.
    pub(super) async fn check_materialisation(
        &self,
        mutation: &MutationRequest,
    ) -> Result<MutationRequest, ProtocolError> {
        let turned = self.turned_materialisation(mutation).await?;
        let params: ChangesetMaterializeParams = turned
            .params
            .to_typed()
            .map_err(|error| ProtocolError::new(ErrorCode::InvalidArgument, error.to_string()))?;
        self.check_version(params.change_set_id, Some(params.version))
            .await?;
        Ok(turned)
    }

    /// Returns the materialisation `mutation` asks for with the version it names turned back into
    /// the host's own, which is the request the change-set service claims, performs and records.
    /// The route of the action holds the request as the device sent it.
    async fn turned_materialisation(
        &self,
        mutation: &MutationRequest,
    ) -> Result<MutationRequest, ProtocolError> {
        let params: ChangesetMaterializeParams = mutation.params.to_typed().map_err(|error| {
            ProtocolError::new(
                ErrorCode::InvalidArgument,
                kr_project::git::redact(&error.to_string()),
            )
        })?;
        let version = self.turn_back(params.change_set_id, params.version).await?;
        let params = ParamsValue::from_typed(&ChangesetMaterializeParams { version, ..params })
            .map_err(|error| ProtocolError::new(ErrorCode::InvalidArgument, error.to_string()))?;
        Ok(MutationRequest {
            params,
            ..mutation.clone()
        })
    }

    /// Answers a repeat of a materialisation this device asked for, from the record the first
    /// attempt left, when there is one.
    ///
    /// The answer is given under what the grant reaches now, and in the form a device is shown.
    ///
    /// # Errors
    ///
    /// Returns the outcome of the action as not shown, which is told as unknown, when the grant no
    /// longer reaches the version.
    pub(super) async fn retained_materialisation(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
    ) -> Result<Option<Recorded<ControlFrame>>, ProtocolError> {
        let Ok(turned) = self.turned_materialisation(mutation).await else {
            return Ok(None);
        };
        let Some(retained) = self
            .controller
            .changesets()
            .retained_frame(actor_id, &turned, Method::ChangesetMaterialize)
            .await
        else {
            return Ok(None);
        };
        let params: ChangesetMaterializeParams =
            turned.params.to_typed().map_err(|_| outcome_not_shown())?;
        self.check_version(params.change_set_id, Some(params.version))
            .await
            .map_err(|_| outcome_not_shown())?;
        Ok(Some(Recorded::read(
            self.shown_materialisation(turned.request_id, retained)
                .await,
        )))
    }
}

/// Puts a refusal that came out of the change-set service in the form a device is shown.
///
/// Such a refusal carries a store's or a filesystem's own words, which can name the directory a
/// materialisation is in. The code travels, and so does a refusal the daemon decided itself
/// (`PERMISSION_DENIED`: the authority was withdrawn, the version is outside the grant); the text
/// of every other one is replaced by its class and length.
pub(super) fn without_host_text(answer: ControlFrame) -> ControlFrame {
    match answer {
        ControlFrame::Response(Response {
            request_id,
            outcome: Outcome::Error(error),
        }) if error.code != ErrorCode::PermissionDenied => failure(
            request_id,
            ProtocolError::new(
                error.code,
                kr_protocol::hostinfo::export::withheld(
                    kr_protocol::hostinfo::export::ContentClass::Message,
                    &error.message,
                ),
            ),
        ),
        other => other,
    }
}

/// What an earlier attempt of the same capture came to.
pub(super) enum Earlier {
    /// This is the first attempt.
    Nothing,
    /// An earlier attempt recorded this version.
    Recorded(kr_protocol::changeset::VersionRef),
    /// An earlier attempt was refused and recorded nothing.
    Refused,
}

/// Reads what the answer a capture was given says it recorded.
fn recorded_by(retained: &ControlFrame) -> Earlier {
    let ControlFrame::Response(Response {
        outcome: Outcome::Ok(value),
        ..
    }) = retained
    else {
        return Earlier::Refused;
    };
    value
        .to_typed::<kr_protocol::changeset::ChangesetCaptureResult>()
        .map_or(Earlier::Nothing, |result| {
            Earlier::Recorded(kr_protocol::changeset::VersionRef {
                change_set_id: result.version.change_set_id,
                version: result.version.version,
            })
        })
}

/// Puts a refusal that came out of the change-set service in the form a device is shown, whatever
/// its code: the code travels, and the text is replaced by its class and length.
///
/// The text of a refusal of a working-tree request comes from the project service as well as the
/// change-set service, and some of it names a directory of this host, so no code is exempt.
pub(super) fn without_service_text(answer: ControlFrame) -> ControlFrame {
    match answer {
        ControlFrame::Response(Response {
            request_id,
            outcome: Outcome::Error(error),
        }) => failure(
            request_id,
            ProtocolError::new(
                error.code,
                kr_protocol::hostinfo::export::withheld(
                    kr_protocol::hostinfo::export::ContentClass::Message,
                    &error.message,
                ),
            ),
        ),
        other => other,
    }
}

impl RemoteConnection {
    /// Puts the answer to a materialisation in the form this device is shown: no host path, and the
    /// version in the number the device is shown.
    pub(super) async fn shown_materialisation(
        &self,
        request_id: RequestId,
        answer: ControlFrame,
    ) -> ControlFrame {
        shown_off_the_async_thread(
            self.version_numbers(),
            request_id,
            answer,
            materialisation_shown,
        )
        .await
    }

    /// Puts the answer to a capture, an apply or a revert in the form this device is shown.
    pub(super) async fn shown_working_tree_change(
        &self,
        request_id: RequestId,
        answer: ControlFrame,
        method: Method,
    ) -> ControlFrame {
        shown_off_the_async_thread(
            self.version_numbers(),
            request_id,
            answer,
            move |answer, numbers| working_tree_change_shown(answer, method, numbers),
        )
        .await
    }
}

/// Puts an answer in the numbers a device is shown on a thread that may block.
///
/// The first number a device is shown for a change set reads that change set's retained dates
/// under the change-set service's lock, which a scan can hold for a while, so the answer is not
/// put in the device's numbers on the thread of the connection. An answer that cannot be put in
/// them is told as an outcome that is not known.
async fn shown_off_the_async_thread(
    numbers: Option<VersionNumbers>,
    request_id: RequestId,
    answer: ControlFrame,
    show: impl FnOnce(ControlFrame, Option<&VersionNumbers>) -> ControlFrame + Send + 'static,
) -> ControlFrame {
    tokio::task::spawn_blocking(move || show(answer, numbers.as_ref()))
        .await
        .unwrap_or_else(|_| {
            failure(
                request_id,
                ProtocolError::new(
                    ErrorCode::OutcomeUnknown,
                    "this host carried out the request and could not state its answer to a paired \
                     device",
                ),
            )
        })
}

/// Puts the answer to a materialisation in the form a device is shown: no host path, and the
/// version in the number `numbers` gives it.
fn materialisation_shown(answer: ControlFrame, numbers: Option<&VersionNumbers>) -> ControlFrame {
    if !matches!(
        &answer,
        ControlFrame::Response(Response {
            outcome: Outcome::Ok(_),
            ..
        })
    ) {
        return without_host_text(answer);
    }
    // An answer that is not a materialisation's is not passed on as it is: it may carry what this
    // form exists to leave out.
    numbered(
        answer,
        numbers,
        |numbers, result: ChangesetMaterializeResult| {
            Some(ChangesetMaterializeResult {
                materialisation: numbers
                    .materialisation(crate::changeset::shown_to_a_device(result.materialisation))?,
                ..result
            })
        },
    )
}

/// Puts the answer to a capture, an apply or a revert in the form a device is shown.
///
/// A capture's answer is a recorded version, which names filesystem identities and no path of this
/// host. An apply's answer names a staging directory and carries sentences of this host's own about
/// what it found in the tree, which can quote the directory the workspace is in, so a device is
/// told the directory's class and the sentences' lengths instead. Every version in either is in
/// the number `numbers` gives it.
fn working_tree_change_shown(
    answer: ControlFrame,
    method: Method,
    numbers: Option<&VersionNumbers>,
) -> ControlFrame {
    if !matches!(
        &answer,
        ControlFrame::Response(Response {
            outcome: Outcome::Ok(_),
            ..
        })
    ) {
        return without_service_text(answer);
    }
    if method == Method::ChangesetCapture {
        return numbered(answer, numbers, |numbers, result| numbers.capture(result));
    }
    numbered(answer, numbers, |numbers, mut result: DiffApplyResult| {
        use kr_protocol::hostinfo::export::{ContentClass, withheld};
        if let Some(staged) = result.recovery.staged_path.0.take() {
            result.recovery.staged_path =
                kr_protocol::scalars::Nullable::some(withheld(ContentClass::Path, &staged));
        }
        result.recovery.detail = withheld(ContentClass::Message, &result.recovery.detail);
        result.detail = withheld(ContentClass::Message, &result.detail);
        for progress in &mut result.progress {
            progress.detail = withheld(ContentClass::Message, &progress.detail);
        }
        for conflict in &mut result.conflicts {
            conflict.detail = withheld(ContentClass::Message, &conflict.detail);
        }
        numbers.apply(result)
    })
}

/// The read an answer to a device's `changeset.read` carries, or the answer to give in its place.
///
/// A refusal is passed on as it is. An answer that is not a change-set read is not: it may carry
/// what narrowing a read exists to leave out.
fn change_set_read(
    answer: ControlFrame,
) -> Result<(RequestId, kr_protocol::changeset::ChangesetReadResult), Box<ControlFrame>> {
    let ControlFrame::Response(Response {
        request_id,
        outcome: Outcome::Ok(value),
    }) = &answer
    else {
        return Err(Box::new(answer));
    };
    let request_id = *request_id;
    match value.to_typed::<kr_protocol::changeset::ChangesetReadResult>() {
        Ok(read) => Ok((request_id, read)),
        Err(_) => Err(Box::new(failure(
            request_id,
            ProtocolError::new(
                ErrorCode::OutcomeUnknown,
                "this host read the change set and could not state its answer to a paired device",
            ),
        ))),
    }
}

/// Writes an answer in the numbers a device is shown for versions, or says the host could not
/// state it. A refusal is passed on as it is.
fn numbered<T: kr_protocol::wire::WireMessage>(
    answer: ControlFrame,
    numbers: Option<&VersionNumbers>,
    show: impl FnOnce(&VersionNumbers, T) -> Option<T>,
) -> ControlFrame {
    let ControlFrame::Response(Response {
        request_id,
        outcome: Outcome::Ok(value),
    }) = answer
    else {
        return answer;
    };
    let shown = numbers.and_then(|numbers| show(numbers, value.to_typed::<T>().ok()?));
    match shown {
        Some(shown) => encoded(request_id, &shown),
        None => failure(
            request_id,
            ProtocolError::new(
                ErrorCode::OutcomeUnknown,
                "this host performed the action and could not state its answer to a paired device",
            ),
        ),
    }
}

/// The refusal for a grant that retains no history, which reaches no recorded version.
fn retains_no_history() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::PermissionDenied,
        "this device's grant retains no history, so it does not read a recorded change-set version",
    )
}

/// The refusal for a recorded version this device's grant does not reach, which is also the one
/// for a version this host cannot read: whatever the reason, the device is told the same thing.
fn version_not_reached(change_set_id: kr_protocol::ids::ChangeSetId) -> ProtocolError {
    ProtocolError::new(
        ErrorCode::PermissionDenied,
        format!("this device's grant does not reach change set {change_set_id}"),
    )
}

/// Refuses a read of a subject in an environment this device's grant does not reach.
fn outside_the_grant(subject: &str) -> ProtocolError {
    ProtocolError::new(
        ErrorCode::PermissionDenied,
        format!(
            "this device's grant does not cover this environment, so it does not read that {subject}"
        ),
    )
}

/// Answers with one narrowed result, or with the refusal encoding it produced.
fn encoded<T: serde::Serialize + serde::de::DeserializeOwned>(
    request_id: RequestId,
    value: &T,
) -> ControlFrame {
    match ParamsValue::from_typed(value) {
        Ok(value) => ControlFrame::Response(Response {
            request_id,
            outcome: Outcome::Ok(value),
        }),
        Err(error) => failure(
            request_id,
            ProtocolError::new(ErrorCode::InvalidArgument, error.to_string()),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(code: ErrorCode, message: &str) -> ControlFrame {
        failure(RequestId::new(7), ProtocolError::new(code, message))
    }

    fn said(frame: &ControlFrame) -> (ErrorCode, String) {
        match frame {
            ControlFrame::Response(Response {
                outcome: Outcome::Error(error),
                ..
            }) => (error.code, error.message.clone()),
            other => panic!("a refusal was expected: {other:?}"),
        }
    }

    /// KR-REQ-10.49: an answer is put in the numbers a device is shown on a thread that may block,
    /// because the first number it is shown for a change set reads the change-set store. The test
    /// runs the runtime on its own thread, and the source of the numbers says which thread it was
    /// asked on: not that one.
    #[tokio::test(flavor = "current_thread")]
    async fn an_answer_is_put_in_a_devices_numbers_on_a_thread_that_may_block() {
        let asked_on = std::sync::Arc::new(std::sync::Mutex::new(None));
        let numbers = VersionNumbers::from_source(Some(Box::new({
            let asked_on = std::sync::Arc::clone(&asked_on);
            move |_| {
                *asked_on.lock().ok()? = Some(std::thread::current().id());
                Some((1, 5))
            }
        })));
        let answer = ControlFrame::Response(Response {
            request_id: RequestId::new(7),
            outcome: Outcome::Ok(ParamsValue::empty()),
        });
        let shown = shown_off_the_async_thread(
            Some(numbers),
            RequestId::new(7),
            answer,
            |answer, numbers| {
                numbers
                    .expect("the numbers of a device with a bound")
                    .prime(kr_protocol::ids::ChangeSetId::new(kr_ipc::new_uuid()));
                answer
            },
        )
        .await;
        assert!(
            matches!(
                shown,
                ControlFrame::Response(Response {
                    outcome: Outcome::Ok(_),
                    ..
                })
            ),
            "the answer was put in the device's numbers: {shown:?}"
        );
        let asked = *asked_on.lock().expect("the source was not poisoned");
        assert!(asked.is_some(), "the source of the numbers was asked");
        assert_ne!(
            asked,
            Some(std::thread::current().id()),
            "the source was asked on the thread that runs the runtime"
        );
    }

    /// A refusal that carries a store's own words reaches a device without them, and one the
    /// daemon decided reaches it as it was.
    #[test]
    fn the_text_of_a_refusal_from_the_change_set_service_is_not_shown_to_a_device() {
        let path = "/home/owner/.local/state/kr/changesets/materialisations/0123";
        let from_the_store = refused(
            ErrorCode::StorageUnavailable,
            &format!("could not flush the directory {path}"),
        );
        let (code, message) = said(&materialisation_shown(from_the_store, None));
        assert_eq!(code, ErrorCode::StorageUnavailable, "the code travels");
        assert!(
            message.starts_with("[message withheld, ") && !message.contains(path),
            "{message}"
        );
        // The control: the daemon's own refusal is not the store's words.
        let withdrawn = refused(
            ErrorCode::PermissionDenied,
            "the authority this connection was admitted under has been withdrawn",
        );
        let (code, message) = said(&materialisation_shown(withdrawn, None));
        assert_eq!(code, ErrorCode::PermissionDenied);
        assert!(message.contains("withdrawn"), "{message}");
        // And an answer that is not a materialisation's is refused rather than passed on.
        let other = encoded(
            RequestId::new(8),
            &kr_protocol::scalars::Nullable::<u8>::null(),
        );
        let (code, _) = said(&materialisation_shown(other, None));
        assert_eq!(code, ErrorCode::OutcomeUnknown);
    }

    /// An answer to a device's `changeset.read` that cannot be decoded as one is refused rather
    /// than passed on, as an answer to a materialisation is. A refusal that came before it is
    /// passed on as it was.
    #[test]
    fn an_answer_to_a_change_set_read_that_cannot_be_decoded_is_refused() {
        let other = encoded(
            RequestId::new(9),
            &kr_protocol::scalars::Nullable::<u8>::null(),
        );
        let refusal = change_set_read(other).expect_err("an answer that is no change-set read");
        let (code, _) = said(&refusal);
        assert_eq!(code, ErrorCode::OutcomeUnknown);

        let denied = refused(
            ErrorCode::PermissionDenied,
            "this device's grant does not reach it",
        );
        let passed = change_set_read(denied).expect_err("a refusal is not a read");
        let (code, message) = said(&passed);
        assert_eq!(code, ErrorCode::PermissionDenied);
        assert_eq!(message, "this device's grant does not reach it");
    }

    fn retained(
        kind: kr_protocol::project::RetainedKind,
        detail: &str,
    ) -> kr_protocol::project::RetainedItem {
        kr_protocol::project::RetainedItem {
            kind,
            detail: detail.to_owned(),
            change_set_id: kr_protocol::scalars::Nullable::null(),
        }
    }

    /// KR-REQ-10.49: a pinned version is told to a device whose history does not reach every moment
    /// in words that name no version, the other retained items keep their words, and a device whose
    /// history reaches every moment is told the host's own words.
    #[test]
    fn a_pinned_version_is_told_without_its_number_to_a_device_with_a_bound_only() {
        use kr_protocol::project::RetainedKind::{DirtyContent, PinnedChangeSet, ReviewEvidence};

        let host_words = "version 424242 of change set 7 is pinned against this workspace";
        let items = || {
            vec![
                retained(PinnedChangeSet, host_words),
                retained(DirtyContent, "3 files changed since the base"),
                retained(ReviewEvidence, "a review was acknowledged"),
            ]
        };

        let mut bounded = items();
        told_pins(&mut bounded, false);
        assert_eq!(bounded[0].detail, PINNED_FOR_A_BOUND);
        assert!(
            !bounded[0].detail.chars().any(|c| c.is_ascii_digit()),
            "{}",
            bounded[0].detail
        );
        assert_eq!(bounded[1].detail, "3 files changed since the base");
        assert_eq!(bounded[2].detail, "a review was acknowledged");

        let mut from_the_start = items();
        told_pins(&mut from_the_start, true);
        assert_eq!(from_the_start, items());
    }
}
