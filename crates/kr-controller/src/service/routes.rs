//! The local door's routes: which handler answers each read and each mutation.

use std::sync::Arc;

use kr_protocol::confirmation::OwnerConfirmationPendingResult;
use kr_protocol::envelope::{
    ControlFrame, MutationRequest, Outcome, ParamsValue, Request, Response,
};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::ids::{
    ActorId, AuthorityRevision, ConnectionId, ControllerGeneration, GrantId, RequestId,
};
use kr_protocol::method::Method;
use kr_protocol::scalars::Nullable;
use kr_transport::window::AcceptedDeadline;

use crate::error::{ControllerError, Result};
use crate::given::local_door::Instead;
use crate::given::{Given, Settled};

use super::writes::LocalWrite;
use super::{Controller, encode, error_reply, net, parse, respond};

/// The local write methods this daemon performs itself that take no admission into a service:
/// the environment record, the update handover, the setting up of backups, the person's deletion of
/// a copy privacy mode lists, the person's confirmation of a policy the host found restored and the
/// host's own sign-in and sign-out, the owner's saving and removal of a launch command, and the
/// search path report of a `kr` command. Each
/// asks the registration and the deadline again where its effect lands, after the waits that come
/// first: the environment record in each write of it, the update handover immediately before it
/// closes the gate, stops or resumes, the setting up of backups before each request that changes
/// the storage service and in the transaction that records the setup, the deletion in the write
/// that records it, the confirmation where it removes the record of the wait under that record's
/// lock, the sign-in and the sign-out before each change of the account, the sign-out's last ask
/// under the account's hold, a launch command's saving and removal under the store's lock,
/// immediately before the file is renamed into place, and the search path report inside the
/// registration check that keeps it. The sign-in's keep is another ask: it runs
/// after the request has answered and its connection has ended, so it asks the fence this host
/// owes and the local owner's membership lease, under the account's hold, immediately before it
/// writes its grant.
///
/// The fence check and the registration check run for each of them before it does anything. A
/// method that takes an admission asks both inside the service that performs it, so this list is
/// the only place a method is held to the fence by name, and a method that belongs here and is
/// missing runs while the fence is owed. `every_local_write_in_the_method_table_has_one_route`
/// walks the registry and fails for a local write that has no route, and for a method here that
/// has none.
pub(super) const NO_ADMISSION: [Method; 15] = [
    Method::HostPolicyConfirm,
    Method::EnvironmentEnrol,
    Method::EnvironmentForget,
    Method::EnvironmentRefresh,
    Method::HostUpdateHandover,
    Method::BackupEnable,
    Method::BackupBundleWrite,
    Method::PrivacyRetainedDelete,
    Method::AccountSignIn,
    Method::AccountSignOut,
    Method::AccountStorageSignIn,
    Method::AccountStorageSignOut,
    Method::ShellLaunchCommandsSave,
    Method::ShellLaunchCommandsRemove,
    Method::HostSearchPathReport,
];

impl Controller {
    /// Performs one project or workspace mutation under the admission its ingress recorded.
    ///
    /// Both doors reach the project service through here, so the checks the daemon owes such a
    /// mutation are made once rather than once per ingress: a local caller and a paired device get
    /// the same answer to the same request, and neither can drift away from the other.
    ///
    /// Everything between the envelope check and this point can wait: for this task to be
    /// scheduled and for the registry's lock. The admission is asked about here, with the registry
    /// lock held across the answer for the reason [`Self::check_admission`] states, and it travels
    /// into the service through [`Self::check_registration`], which the service asks twice more:
    /// immediately before it acts, and inside the transaction that begins the effect, so its own
    /// preparation is covered as well.
    ///
    /// `grant` is the grant a paired device holds, set by the network door, or none for a caller on
    /// this machine's own socket. It is how the service tells the two apart.
    ///
    /// # Errors
    ///
    /// Returns the refusal the admission or the project service decided.
    pub(crate) async fn project_mutation(
        self: &Arc<Self>,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        method: Method,
        carried: crate::authority::AdmittedMutation,
        grant: Option<GrantId>,
    ) -> Given<std::result::Result<ParamsValue, ProtocolError>> {
        // Only the authority half of the admission is asked here. Section 9 keeps a receipt
        // readable after the window that admitted its action is gone, so a copy whose window passed
        // while it waited for the registry, or one that carries no freshness at all, is answered
        // from the project service's record. What neither may do is perform the action: the
        // service asks the whole admission, deadline included, where the action begins.
        {
            let registry = self.registry.lock().await;
            if let Err(error) = self.check_admission(
                &registry,
                &crate::authority::AdmittedMutation {
                    deadline: None,
                    ..carried
                },
            ) {
                return Given::fresh(Err(error.to_protocol_error()));
            }
        }
        // And again inside the service's own work. Between the answer above and the effect there
        // is a blocking task to be scheduled and a retained record to be looked for, and a clone
        // or a materialisation takes long enough that a grant can run out or a revocation can
        // complete inside one. The service asks this immediately after it has failed to find a
        // retained record and immediately before it performs the action, so a retry still gets its
        // own result while a first admission does not begin under authority that has gone, nor
        // while a fence this host owes stops dispatch.
        //
        // And once more inside the transaction that begins the effect: the one that writes the
        // operation row, the one that writes the workspace row and the one that reserves a
        // removal. Resolving a destination, opening and surveying a repository and taking the
        // journal's lock all happen before it, so a revocation or an expiry that completes during
        // that preparation, or a fence this host fails to raise in it, reaches an action that then
        // does not begin. That is section 9's revalidation immediately before the effect.
        let admission = self.admission_in_service(carried);
        let retained = self.retained_in_service(carried);
        self.project
            .write(actor_id, mutation, method, admission, retained, grant)
            .await
    }

    /// Performs one automation mutation under the admission its ingress recorded.
    ///
    /// The admission is asked here, under the registry lock, for the reason
    /// [`Self::check_admission`] states, and then carried into the workflow journal, which asks it
    /// again inside the transaction that performs the action, immediately before the action's
    /// first write ([`Self::admission_in_service`]: a fence this host owes, the registration, the
    /// deadline). Nothing the service does before that write can wait long enough to outlast
    /// it: the answer and the write are under the journal's one lock, and the journal holds no
    /// record of an action it has not written. A retry is answered from its record before the
    /// admission is asked, so a caller whose window has since been replaced still gets its own
    /// result.
    ///
    /// # Errors
    ///
    /// Returns the refusal the admission or the automation service decided.
    pub(crate) async fn automation_mutation(
        self: &Arc<Self>,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        method: Method,
        carried: crate::authority::AdmittedMutation,
        caller_grant: Option<kr_protocol::ids::GrantId>,
    ) -> Given<std::result::Result<ParamsValue, ProtocolError>> {
        // Only the authority half of the admission is asked here, as for the project service: a
        // receipt outlives the window that admitted its action, so the journal answers a copy from
        // its record whatever its window, and asks the whole admission, deadline included, before
        // the action's first write.
        {
            let registry = self.registry.lock().await;
            if let Err(error) = self.check_admission(
                &registry,
                &crate::authority::AdmittedMutation {
                    deadline: None,
                    ..carried
                },
            ) {
                return Given::fresh(Err(error.to_protocol_error()));
            }
        }
        let admission: crate::automation::Admission = Arc::new(self.admission_in_service(carried));
        #[cfg(feature = "testing")]
        self.after_the_automation_admission.wait().await;
        let given = self
            .automation
            .write(actor_id, mutation, method, admission, caller_grant)
            .await;
        // The journal reads a repeat's record inside its own transaction, after the lookup the
        // door made and without asking the admission, so what it gives back as a copy goes back
        // only under the authority this attempt arrived under, asked with the answer in hand.
        // The conflict of a reused identifier is no copy, and is held to the same check.
        if given.is_held_to_the_strict_check()
            && let Err(refusal) = self.check_retained_in_hand(&carried).await
        {
            return given.refused_by(refusal.to_protocol_error());
        }
        given
    }

    /// Reads one session's summary the way `session.read` answers it: from its worker while it
    /// runs, and from what this host recorded once it has closed. A session's name is built from
    /// it, at either door.
    pub(super) async fn session_summary(
        self: &Arc<Self>,
        session_id: kr_protocol::ids::SessionId,
    ) -> Result<kr_protocol::session::SessionSummary> {
        let read = self
            .session_read(&encode(&kr_protocol::session::SessionReadParams {
                session_id,
            })?)
            .await?;
        Ok(parse::<kr_protocol::session::SessionReadResult>(&read)?.session)
    }

    /// Whether this daemon answers a read with text it can take back before it leaves: what a
    /// session's worker answered, what a model wrote and what a closed session retained. Such a
    /// read is served with [`Self::read_released`].
    pub(super) fn releases(request: &Request) -> bool {
        match request.method.method() {
            Some(
                Method::SessionRead
                | Method::SessionList
                | Method::HistoryPage
                | Method::HistoryTimes,
            ) => true,
            // A receipt of an action the host performed itself names no session, and the
            // catalogue answers it.
            Some(Method::ActionRead) => request
                .params
                .to_typed::<kr_protocol::receipt::ActionReadParams>()
                .is_ok_and(|params| params.session_id.is_some()),
            Some(method) => {
                crate::attention::AttentionModule::serves(method)
                    || method == Method::SessionDescribe
            }
            None => false,
        }
    }

    /// Serves one read whose answer is released under a privacy fence, to the owner at this
    /// machine, who reaches the whole of every session's history. The answer is written with
    /// [`crate::attention::AttentionModule::write_released_held`], which checks what holds it before
    /// every write.
    pub(super) async fn read_released(
        self: &Arc<Self>,
        actor_id: &ActorId,
        request: &Request,
    ) -> crate::attention::Released {
        if let Some(method @ (Method::SessionRead | Method::SessionList)) = request.method.method()
        {
            let answer = self.session_released(method, &request.params).await;
            return crate::attention::Released::of(
                request.request_id,
                answer.map_err(|error| error.to_protocol_error()),
            );
        }
        if let Some(method @ (Method::HistoryPage | Method::HistoryTimes | Method::ActionRead)) =
            request.method.method()
        {
            return self.archive_read_released(actor_id, request, method).await;
        }
        if request.method.method() == Some(Method::SessionDescribe) {
            // A session's name is the environment's metadata, filtered for whoever asks.
            let described = async {
                let params: kr_protocol::describe::SessionDescribeParams = parse(&request.params)?;
                let summary = self.session_summary(params.session_id).await?;
                self.session_describe(summary, true).await
            };
            return crate::attention::Released::of(
                request.request_id,
                described.await.map_err(|error| error.to_protocol_error()),
            );
        }
        self.attention
            .read_released(
                self.attention_reach().as_ref(),
                &crate::attention::Caller::Owner,
                actor_id,
                request,
            )
            .await
    }

    /// Serves one read of the local socket: [`Self::read_method`], and for the owner's
    /// outstanding confirmations also the list that replaces the answer where the local owner's
    /// lease ends before the answer is written. Both lists are made before anything is asked of the
    /// lease again, from the same entries ([`net::owner::Listed`]), and the answer is the one
    /// whose lease the writer asks with the bound the list was decided under.
    pub(super) async fn local_read(
        self: &Arc<Self>,
        actor_id: &ActorId,
        request: &Request,
    ) -> (ControlFrame, Option<Instead>) {
        if request.method.method() != Some(Method::OwnerConfirmationPending) {
            return (self.read_method(actor_id, request, false).await, None);
        }
        if let Err(error) = net::methods::decode_pending_params(&request.params) {
            return (respond(request.request_id, Err(error)), None);
        }
        let caller = self.local_caller(actor_id);
        let listed = match self.pairing_pending(caller, false).await {
            Ok(listed) => listed,
            Err(error) => return (respond(request.request_id, Err(error)), None),
        };
        let told =
            |list: &OwnerConfirmationPendingResult| respond(request.request_id, encode(list));
        let instead = listed
            .held
            .map(|bound| Instead::new(told(&listed.closed), bound));
        (told(&listed.full), instead)
    }

    /// Serves one read of the daemon's own.
    ///
    /// `device_manages_host` is whether the decision a paired device's read was taken under holds
    /// `host.manage`; the owner at the machine is known by its socket and every other caller says
    /// no. `host.doctor` reads the workers' counts only for a caller that is given them.
    pub(super) async fn read_method(
        self: &Arc<Self>,
        actor_id: &ActorId,
        request: &Request,
        device_manages_host: bool,
    ) -> ControlFrame {
        let Some(method) = request.method.method() else {
            return error_reply(
                request.request_id,
                ErrorCode::PermissionDenied,
                "the method is not in the registry",
            );
        };
        if crate::transfer::TransferModule::serves(method) {
            return self.transfer.read_frame(actor_id, request).await;
        }
        if crate::project::ProjectModule::serves(method) {
            return self.project.read_frame(request).await;
        }
        if crate::voice::VoiceModule::serves(method) {
            // Voice is reachable from a paired device and nothing else, which is the registry's
            // own entry rather than a rule restated here. An actor that resolves to no live device
            // reaches none of it.
            let Some(device_id) = self.paired_device(actor_id) else {
                return error_reply(
                    request.request_id,
                    ErrorCode::PermissionDenied,
                    "voice is reachable from a paired device",
                );
            };
            return self.voice().read_frame(device_id, request).await;
        }
        if crate::catalogue::CatalogueModule::serves(method) {
            return self
                .catalogue_read_frame(kr_protocol::actor::ActorIngress::LocalIpc, request)
                .await;
        }
        if crate::changeset::ChangeSetModule::serves(method) {
            return self.changesets.read_frame(request, None).await;
        }
        if crate::automation::AutomationModule::serves(method) {
            return self.automation.read_frame(request, None).await;
        }
        if net::methods::serves(method) {
            let caller = self.local_caller(actor_id);
            let outcome = self.pairing_read(caller, method, &request.params).await;
            return respond(request.request_id, outcome);
        }
        // The diagnostics are two answers, not one. The owner at their own machine is shown the
        // paths this host resolved and the names they chose, because that is a person asking their
        // own host where its files are; everything else that reaches a read arrived over the
        // network, and what leaves for somebody else to read carries each value on its class's
        // terms. The two are separated here rather than inside each answer, so a diagnostic added
        // later cannot forget which one it is.
        let owner = is_owners_own_socket(actor_id);
        let outcome = match method {
            Method::HostInfo => self
                .host_info()
                .await
                .and_then(|answer| host_read(answer, owner)),
            Method::EnvironmentCapabilities => self
                .environment_capabilities(&request.params)
                .await
                .and_then(|answer| host_read(answer, owner)),
            Method::EnvironmentList => self
                .environment_list()
                .await
                .and_then(|answer| host_read(answer, owner)),
            Method::EnvironmentInventory => self.environment_inventory(&request.params).await,
            Method::HostDoctor => self
                .host_doctor(owner || device_manages_host)
                .await
                .and_then(|answer| host_read(answer, owner)),
            Method::SessionList => self.session_list(&request.params).await,
            Method::SessionRead => self.session_read(&request.params).await,
            // The one read of a live worker's journal this daemon makes: its record of the
            // processes it owns, read-only, in one short read (`crate::processes`).
            Method::SessionProcesses => self.session_processes(&request.params).await,
            // A closed or crashed session's history and receipts are the archive's, and it serves
            // them with no worker. A live session's are its worker's, and this daemon says which
            // endpoint to ask rather than reading the rest of another process's journal behind its
            // back.
            Method::HistoryPage => self.archive_history_page(&request.params).await,
            Method::HistoryTimes => self.archive_history_times(&request.params).await,
            Method::ActionRead => {
                // A receipt of an action this host performed itself names no session and is kept
                // by the service that performed it. The catalogue's are answered from there, for
                // the actor that submitted the action; every other receipt is the archive's.
                if let Some(answer) = self.host_action_read(actor_id, request).await {
                    return answer;
                }
                self.archive_action_read(actor_id, &request.params, owner)
                    .await
            }
            Method::AgentToolsStatus => self.agent_tools_status(&request.params),
            Method::GrantList => self.grant_list(self.host_device_id(), &request.params),
            Method::DeviceList => self.device_list(&request.params).await,
            Method::DeliveryDestinationList => self.delivery_destination_list(&request.params),
            Method::OrganisationList => self.organisation_list().await,
            Method::ShellLaunchCommandsList => self.launch_commands_list(),
            Method::PrivacyStatus => self.privacy_status().await,
            Method::AccountStatus => self.account_status(&request.params),
            Method::AccountStorageStatus => self.account_storage_status(&request.params),
            Method::BackupRead => self.backup_read(&request.params).await,
            Method::BackupStatus => self.backup_status(&request.params).await,
            // Only a paired device whose decision holds `host.manage` reads it, as the registry
            // says. The guard asks for that decision and not for the owner's socket, so a caller
            // this host has no name for is refused as the socket is. The local door refuses the
            // socket through the registry before it comes here; this is the second layer.
            Method::BackupCheckpoint if !device_manages_host => {
                Err(ControllerError::PermissionDenied {
                    detail:
                        "the backup checkpoint is read by a paired device, and the local socket \
                         does not serve it"
                            .to_owned(),
                })
            }
            Method::BackupCheckpoint => self.backup_checkpoint(&request.params).await,
            Method::DescriptionSetup => self.description_setup(),
            // The list tells which programs of the owner's agents are found on this host: the
            // owner at their own machine reads it, and a paired device only by the right to manage
            // the host. The registry asks the device's decision for that right first; this is the
            // second layer, so a caller this host has no name for is refused as well.
            Method::HostAgentProgramsList if !owner && !device_manages_host => {
                Err(ControllerError::PermissionDenied {
                    detail: "the agent programs found on this host are read by the owner at this \
                             machine and by a paired device that may manage the host"
                        .to_owned(),
                })
            }
            Method::HostAgentProgramsList => {
                self.host_agent_programs_list(&request.params, device_manages_host)
                    .await
            }
            _ => Err(ControllerError::InvalidArgument(format!(
                "{} is not a read this daemon serves",
                method.as_str()
            ))),
        };
        respond(request.request_id, outcome)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "a write is the actor, the request, the connection it arrived on and where that \
                  began, and the admission it carries"
    )]
    pub(super) async fn write_method(
        self: &Arc<Self>,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        method: Method,
        connection_id: ConnectionId,
        origin: Option<kr_protocol::local::BridgeOrigin>,
        accepted: Option<AcceptedDeadline>,
        admitted: Option<AuthorityRevision>,
    ) -> Settled<ControlFrame> {
        let settled = self
            .route_write(
                actor_id,
                mutation,
                method,
                connection_id,
                origin,
                accepted,
                admitted,
            )
            .await;
        #[cfg(feature = "testing")]
        self.after_a_route_answers.wait().await;
        settled
    }

    /// The route the write takes, matched by its kind, and what the route came to.
    #[expect(
        clippy::too_many_arguments,
        reason = "a write is the actor, the request, the connection it arrived on and where that \
                  began, and the admission it carries"
    )]
    async fn route_write(
        self: &Arc<Self>,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        method: Method,
        connection_id: ConnectionId,
        origin: Option<kr_protocol::local::BridgeOrigin>,
        accepted: Option<AcceptedDeadline>,
        admitted: Option<AuthorityRevision>,
    ) -> Settled<ControlFrame> {
        let request_id = mutation.request_id;
        // A refusal made before the service is asked: nothing of this request's is in it.
        let refused =
            |error: ControllerError| Settled::of(Given::fresh(respond(request_id, Err(error))));
        // What a service answered with a result or a refusal, framed, with where it came from.
        let framed = |given: Given<Result<ParamsValue>>| {
            Settled::of(given.map(|outcome| respond(request_id, outcome)))
        };
        let withdrawn = || ControllerError::PermissionDenied {
            detail: "the authority this connection was admitted under has been withdrawn; open a \
                     new connection"
                .to_owned(),
        };
        let window_passed = || ControllerError::WindowExpired {
            detail: "the deadline this action was admitted under passed before it could run"
                .to_owned(),
        };
        let Some(kind) = LocalWrite::of(method) else {
            return refused(ControllerError::InvalidArgument(format!(
                "{} is not a mutation this daemon serves",
                method.as_str()
            )));
        };
        // The admission the mutation carries into its service's transaction: the deadline this
        // daemon accepted, the authority revision it was admitted under, and the connection it
        // arrived on. Every service re-checks all three inside its own transaction.
        //
        // The revision is the one `perform_at` read beside the registration check, before anything
        // waited, and never one read here. A revocation of another device stamps every surviving
        // registration with the revision it advanced to, so a change admitted before it and
        // checked against a revision read afterwards would be checked against the authority that
        // replaced the one it was admitted under.
        let carried = admitted.map(|admitted_revision| crate::authority::AdmittedMutation {
            connection_id,
            admitted_revision,
            deadline: accepted.map(|accepted| accepted.deadline),
        });
        match kind {
            LocalWrite::Pairing => {
                // Pairing and owner confirmation are the network module's, and a local caller
                // reaches them as the host's own account: the issuing owner of what it invites.
                let caller = self.local_caller(actor_id);
                #[cfg(feature = "testing")]
                self.after_the_pairing_caller.wait().await;
                let deadline = accepted.map(|accepted| accepted.deadline);
                // The landing the caller takes to the records: the feed's ask, the footing made
                // once here, and no bound until the caller's scope is read again where the record
                // is made.
                let caller = caller.landed(self.pairing_landing(connection_id, admitted, deadline));
                let guard = self.pairing_guard(connection_id, admitted, deadline);
                let life = self.pairing_life(deadline);
                let retained = self.pairing_standing(connection_id, admitted);
                Settled::of(
                    self.pairing_write(|| Ok(()), caller, method, mutation, retained, guard, life)
                        .await
                        .map(|outcome| respond(request_id, outcome)),
                )
            }
            LocalWrite::Transfer => {
                // The stored subject is read first, because reading it waits: for a blocking thread
                // and for the journal's lock. The admission is asked after it, inside the
                // service's own work, so that answer is the last thing between this mutation and
                // its effect rather than one more thing with waits after it.
                match self
                    .transfer
                    .check_subject_of_record(actor_id, mutation, method)
                    .await
                {
                    Ok(None) => {}
                    // What the stored subject says is the record's, a copy of what an earlier
                    // request left.
                    Ok(Some(refused)) => {
                        return Settled::of(refused.copied().map(|error| {
                            ControlFrame::Response(Response {
                                request_id,
                                outcome: Outcome::Error(error),
                            })
                        }));
                    }
                    Err(error) => {
                        return Settled::of(Given::fresh(ControlFrame::Response(Response {
                            request_id,
                            outcome: Outcome::Error(error),
                        })));
                    }
                }
                let Some(carried) = carried else {
                    return refused(withdrawn());
                };
                // The admission travels into the service's blocking work and is asked there, once
                // no retained record has answered and immediately before the action: this task, a
                // blocking thread and the journal are all waited for before it. It is the check
                // every service asks from inside its work, so a fence this host owes, a
                // registration it has withdrawn or replaced, and a deadline that has passed each
                // stop the action. This service answers its own retained actions before this
                // point, so anything still travelling is a first admission, which needs the
                // deadline it was admitted under, or an exact repeat of an action that claimed an
                // effect and was interrupted: a mutation carrying no freshness is only ever the
                // second, and the service lets it finish that and begin nothing.
                let admission = match accepted {
                    Some(_) => crate::transfer::TransferAdmission::new(Arc::clone(self), carried),
                    None => crate::transfer::TransferAdmission::settling(Arc::clone(self), carried),
                };
                // The person at this machine has no bound on the drafts it keeps.
                Settled::of(
                    self.transfer
                        .write_frame(actor_id, mutation, method, admission, None)
                        .await,
                )
            }
            LocalWrite::Voice => {
                // Section 23 gives `voice.grant` both ingresses: a paired device changes its own
                // voice grant, and the person at this machine changes a device's. The other four
                // are a paired device's alone, which the registry refuses before this, and an
                // actor on this socket that resolves to no device reaches none of them.
                let actor = match self.paired_device(actor_id) {
                    Some(device_id) => crate::voice::VoiceActor::Device(device_id),
                    None if method == Method::VoiceGrant => crate::voice::VoiceActor::Owner,
                    None => {
                        return refused(ControllerError::PermissionDenied {
                            detail: "voice is reachable from a paired device".to_owned(),
                        });
                    }
                };
                // Everything between the envelope check and here can wait: for this task to be
                // scheduled, for a blocking thread, for the coordinator's own lock. An action whose
                // accepted deadline passed while it queued does not go on to write. A retry of a
                // completed voice change is answered from its record before this, so anything
                // still travelling is a first admission, and a first admission needs a deadline.
                let Some(accepted) =
                    accepted.filter(|accepted| self.clock.now() < accepted.deadline)
                else {
                    return refused(window_passed());
                };
                if let Err(error) = self.authorised(connection_id) {
                    return refused(error.into());
                }
                let Some(admitted_revision) = admitted else {
                    return refused(withdrawn());
                };
                // The admission travels with the change, and the voice service asks it again
                // where it writes.
                let carried = crate::authority::AdmittedMutation {
                    connection_id,
                    admitted_revision,
                    deadline: Some(accepted.deadline),
                };
                // The revision this daemon is at, read now: a voice grant is written under the
                // authority in force at the moment of the write rather than the one a connection
                // was admitted under.
                let authority_revision = self.policy.lock().map_or_else(
                    |_| AuthorityRevision::new(0),
                    |policy| policy.authority_revision(),
                );
                framed(
                    self.voice_mutation(
                        super::voice_actions::VoiceIngress {
                            actor_id: actor_id.clone(),
                            actor,
                            route: None,
                        },
                        mutation,
                        method,
                        authority_revision,
                        carried,
                    )
                    .await,
                )
            }
            LocalWrite::Catalogue => {
                let Some(carried) = carried else {
                    return refused(withdrawn());
                };
                // The admission travels into the catalogue and is asked again where the change
                // becomes durable, holding the change's registration standing for that commit.
                let admission: Arc<dyn crate::catalogue::Admission> = Arc::new(
                    crate::catalogue::DaemonAdmission::new(Arc::clone(self), carried),
                );
                // The owner's own ceremony, checked by this host's pairing service against its
                // owner devices. `None` is a host that is not on the network and so has no owner
                // device, and every method that needs the owner's confirmation (adopting a root, a
                // grant, an installation that widens what a package may do) is then refused
                // rather than performed under the identity of whoever asked.
                let pairing = self
                    .network_guard()
                    .map(|guard| Arc::clone(guard.pairing()));
                let confirmations = pairing
                    .as_deref()
                    .map(|host| host as &dyn crate::sharing::OwnerConfirmations);
                Settled::of(
                    self.catalogue_write(actor_id, mutation, method, confirmations, admission)
                        .await
                        .map(|outcome| crate::catalogue::frame(request_id, outcome)),
                )
            }
            LocalWrite::Project => {
                let Some(carried) = carried else {
                    return refused(withdrawn());
                };
                // The machine's own socket: the caller holds no grant.
                Settled::of(
                    self.project_mutation(actor_id, mutation, method, carried, None)
                        .await
                        .map(|outcome| crate::project::frame(request_id, outcome)),
                )
            }
            LocalWrite::Automation => {
                let Some(carried) = carried else {
                    return refused(withdrawn());
                };
                // A run dispatches its nodes and waits for each of them, so the effect and its
                // reply are separated by however long that took, and a revocation can land in the
                // interval. The reply is told under the authority the caller has by then.
                Settled::of(
                    self.automation_mutation(actor_id, mutation, method, carried, None)
                        .await
                        .map(|outcome| crate::automation::frame(request_id, outcome)),
                )
            }
            LocalWrite::Attention => {
                // The attention store's actions are the daemon's own, committed with their records
                // inside this daemon's guarded operation, so a revocation that begins while one is
                // committing finishes after it. The deadline is not asked here: a receipt outlives
                // the window that admitted its action (section 9), so the store reads its record
                // first and asks the deadline where the action begins.
                let Some(carried) = carried else {
                    return refused(withdrawn());
                };
                Settled::of(
                    self.attention
                        .write_frame(
                            self,
                            &crate::attention::Caller::Owner,
                            actor_id,
                            mutation,
                            method,
                            &carried,
                        )
                        .await,
                )
            }
            LocalWrite::ChangeSet => {
                // Everything between the envelope check and this point can wait: for this task to
                // be scheduled and for a blocking thread. An action whose connection lost its
                // authority in the meantime does not go on to write. The deadline is not asked
                // here: a receipt outlives the window that admitted its action (section 9), so the
                // service reads its record first and asks the deadline where the action begins.
                if let Err(error) = self.authorised(connection_id) {
                    return refused(error.into());
                }
                let Some(carried) = carried else {
                    return refused(withdrawn());
                };
                // What the change-set service holds its effects under: the connection this
                // mutation arrived on, the authority revision it was admitted under, and the
                // deadline this daemon accepted. Between this point and the transaction that
                // commits an effect lie a blocking task, the journal's own lock and, for a
                // capture, a whole working tree being read, and authority can run out inside any
                // of them. The service runs each of those transactions inside this daemon's own
                // guarded operation, so a revocation that begins while one is committing
                // finishes after it.
                let controller = Arc::clone(self);
                Settled::of(
                    self.changesets
                        .write_frame(actor_id, mutation, method, carried, controller, None)
                        .await,
                )
            }
            LocalWrite::NotServed => refused(ControllerError::InvalidArgument(format!(
                "{} is not a mutation this daemon serves",
                method.as_str()
            ))),
            LocalWrite::SessionCreate
            | LocalWrite::Authority
            | LocalWrite::MachineGroup
            | LocalWrite::Claimed
            | LocalWrite::Installation
            | LocalWrite::Checks
            | LocalWrite::Setup
            | LocalWrite::Worker
            | LocalWrite::Derived(_)
            | LocalWrite::Unrecorded(_) => {
                let Some(carried) = carried else {
                    return refused(withdrawn());
                };
                self.write_of_this_daemon(
                    kind,
                    actor_id,
                    mutation,
                    method,
                    connection_id,
                    origin,
                    accepted,
                    admitted,
                    carried,
                )
                .await
            }
        }
    }

    /// The writes the daemon performs itself, once the admission they carry is in hand.
    #[expect(
        clippy::too_many_arguments,
        reason = "a write is the actor, the request, the connection it arrived on and where that \
                  began, and the admission it carries"
    )]
    async fn write_of_this_daemon(
        self: &Arc<Self>,
        kind: LocalWrite,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        method: Method,
        connection_id: ConnectionId,
        origin: Option<kr_protocol::local::BridgeOrigin>,
        accepted: Option<AcceptedDeadline>,
        admitted: Option<AuthorityRevision>,
        carried: crate::authority::AdmittedMutation,
    ) -> Settled<ControlFrame> {
        let request_id = mutation.request_id;
        let refused =
            |error: ControllerError| Settled::of(Given::fresh(respond(request_id, Err(error))));
        let framed = |given: Given<Result<ParamsValue>>| {
            Settled::of(given.map(|outcome| respond(request_id, outcome)))
        };
        let window_passed = || ControllerError::WindowExpired {
            detail: "the deadline this action was admitted under passed before it could run"
                .to_owned(),
        };
        // The methods in [`NO_ADMISSION`] take no admission into a service. They still do not run
        // for a connection whose registration was withdrawn while the call waited, and they do not
        // run while this host owes a fence it could not raise: whichever service performs an
        // effect, an owed fence stops it.
        if NO_ADMISSION.contains(&method)
            && let Err(error) = self
                .authorised(connection_id)
                .map_err(ControllerError::from)
                .and_then(|_| self.check_fence())
        {
            return Settled::of(Given::fresh(error_reply(
                request_id,
                error.code(),
                error.to_string(),
            )));
        }
        match (kind, method) {
            // A create needs freshness of its own. An admission that carries none is a retry of an
            // action this host may already hold: section 9 keeps its record readable after the
            // window that admitted it is gone, and the reservation is where such a retry is
            // answered from. What it may not do is start a session.
            (LocalWrite::SessionCreate, _) => match accepted {
                Some(_) => framed(self.session_create(actor_id, mutation, carried).await),
                None => refused(ControllerError::WindowExpired {
                    detail: "this action carries no freshness, so it may be answered from what \
                             this host holds and may not start a session"
                        .to_owned(),
                }),
            },
            (LocalWrite::Worker, Method::SessionClose) => {
                let actor = local_actor(actor_id.clone(), connection_id, self.generation);
                let closed = self
                    .session_close(mutation, &actor, accepted, carried)
                    .await;
                // A closure the host has accepted and not finished is a request outstanding, and
                // the setting decides whether that keeps the machine awake while it finishes. The
                // caller's answer does not wait for that decision.
                self.review_power_soon();
                framed(closed)
            }
            // A prompt a caller at this machine sends to a session's agent. The daemon records the
            // draft it names, if it names one, and passes it to the session's worker as it does a
            // paired device's.
            (LocalWrite::Worker, _) => framed(
                self.local_prompt(actor_id, mutation, connection_id, accepted, carried)
                    .await,
            ),
            // A record the installation holds, or cannot read, is a copy of what an earlier
            // attempt left.
            (LocalWrite::Installation, _) => framed(
                self.agent_tools_change(actor_id, mutation, method, carried)
                    .await,
            ),
            (LocalWrite::Authority, _) => self
                .authority_change(
                    actor_id,
                    super::authority_changes::AuthorityCaller::Owner,
                    mutation,
                    method,
                    carried,
                )
                .await
                .map(|outcome| respond(request_id, outcome)),
            // The policy an organisation signed, applied under the registry's guard and kept in the
            // store of applied policies: no action is claimed and no answer is kept, since the same
            // policy again is accepted and puts its list in force again.
            (LocalWrite::Derived(_), Method::OrganisationPolicyApply) => {
                framed(self.organisation_policy_apply(mutation, carried).await)
            }
            // The host presenting the lease its organisation signed for its own local owner, who
            // answers to a membership lease like a member while the host is exclusively
            // organisation-managed. The same function the paired door calls does the work, as the
            // host's own device identity and key: the local caller proves no key, the operating
            // system identity the socket authenticated is the proof. The event it answers with
            // derives from the one an earlier presentation left, so the answer is a copy, but for
            // the answer of a presentation whose own change (a lease that ends sooner, or a chain
            // that drops a lease, with a lease that is new or was in force) withdrew the whole host
            // through the barrier it waited for, which settles with the proof of it.
            (LocalWrite::Derived(_), Method::MembershipPresent) => self
                .membership_present_settled(
                    self.local_owner_device(),
                    &self.host_authorisation_key,
                    mutation,
                    carried,
                )
                .await
                .map(|outcome| respond(request_id, outcome)),
            // Deleting a copy privacy mode lists as having left this host is the person's own
            // action, apart from turning privacy mode on, and privacy mode does not stop it. The
            // registration it was admitted under is asked again in the write that records the
            // request, and the daemon keeps no record of the action: asked again it asks again.
            (LocalWrite::Derived(_), Method::PrivacyRetainedDelete) => {
                match accepted.filter(|accepted| self.clock.now() < accepted.deadline) {
                    Some(_) => framed(self.privacy_retained_delete(mutation, carried).await),
                    None => refused(window_passed()),
                }
            }
            (LocalWrite::Claimed, Method::EnvironmentEnrol)
            | (LocalWrite::Claimed, Method::EnvironmentForget)
            | (LocalWrite::Claimed, Method::EnvironmentRefresh) => {
                // The envelope this host built for the connection, not anything the caller sent. A
                // refresh may open a bridge, and what may cross one is decided by this.
                let actor = local_actor(actor_id.clone(), connection_id, self.generation);
                // Each is performed once per actor's action: claimed first, and what it came to is
                // kept under the claim before it is answered, so a retry is answered from that
                // record rather than enrolling, forgetting or observing again. A retry that finds
                // the record is answered under the same check as any retained answer. A connection
                // that came over a process bridge has already crossed its one: the helper that
                // made it refuses to carry a request that would open another, and this is the
                // rule kept where only the destination can keep it.
                framed(
                    self.claimed_action(
                        actor_id,
                        mutation,
                        connection_id,
                        admitted,
                        self.environment_record(
                            &actor,
                            origin.is_some(),
                            mutation,
                            method,
                            carried,
                        ),
                    )
                    .await,
                )
            }
            // Privacy mode and a session's pinned name are this daemon's own, each changed once per
            // actor's action: the action is claimed first, and what it came to is kept under the
            // claim before it is answered, so a retry is answered from that record.
            (LocalWrite::Claimed, Method::PrivacySet)
            | (LocalWrite::Claimed, Method::SessionRename)
            | (LocalWrite::Claimed, Method::DescriptionConfigure)
            | (LocalWrite::Claimed, Method::DescriptionDownload) => framed(
                self.claimed_action(actor_id, mutation, connection_id, admitted, async {
                    if method == Method::PrivacySet {
                        let outcome = self.privacy_set(mutation, carried).await;
                        // The state is published: the description host looks again, with its
                        // fences following it.
                        self.descriptions.wake_host();
                        outcome
                    } else if crate::describe::serves(method) {
                        Given::fresh(self.description_write(method, mutation, carried).await)
                    } else {
                        let summary = match mutation.target.session_id.as_ref().copied() {
                            Some(session_id) => self.session_summary(session_id).await,
                            None => Err(ControllerError::InvalidArgument(
                                "a rename names the session it renames".to_owned(),
                            )),
                        };
                        Given::fresh(match summary {
                            Ok(summary) => {
                                self.session_rename(actor_id, mutation, summary, carried)
                                    .await
                            }
                            Err(error) => Err(error),
                        })
                    }
                })
                .await,
            ),
            // The host's own sign-in to the managed account service is this daemon's, started once
            // per actor's action: the action is claimed first, and what it came to is kept under
            // the claim before it is answered, so a retry is answered from that record. Signing out
            // is claimed the same way: a retry of a request whose answer was lost is answered from
            // the first, and does not sign out an account signed in since. The sign-in and
            // sign-out of the account at a storage service the person runs are claimed the same
            // way, and act on that account alone.
            (LocalWrite::Claimed, Method::AccountSignIn) => framed(
                self.claimed_action(actor_id, mutation, connection_id, admitted, async {
                    Given::of_a_change(self.account_sign_in(mutation, carried).await)
                })
                .await,
            ),
            (LocalWrite::Claimed, Method::AccountSignOut) => framed(
                self.claimed_action(actor_id, mutation, connection_id, admitted, async {
                    Given::of_a_change(self.account_sign_out(mutation, carried).await)
                })
                .await,
            ),
            (LocalWrite::Claimed, Method::AccountStorageSignIn) => framed(
                self.claimed_action(actor_id, mutation, connection_id, admitted, async {
                    Given::of_a_change(self.account_storage_sign_in(mutation, carried).await)
                })
                .await,
            ),
            (LocalWrite::Claimed, Method::AccountStorageSignOut) => framed(
                self.claimed_action(actor_id, mutation, connection_id, admitted, async {
                    Given::of_a_change(self.account_storage_sign_out(mutation, carried).await)
                })
                .await,
            ),
            // Only the owner at this machine replaces what the host runs. A step is performed once
            // per actor's action: it is claimed first, and what it came to is kept under the claim
            // before it is answered, so a caller whose answer was lost is told it again rather
            // than beginning a second attempt.
            (LocalWrite::Claimed, Method::HostUpdateHandover) => {
                if !is_owners_own_socket(actor_id) {
                    return refused(ControllerError::PermissionDenied {
                        detail: "only the owner at this machine hands its control daemon over to \
                                 an update"
                            .to_owned(),
                    });
                }
                framed(
                    self.claimed_action(actor_id, mutation, connection_id, admitted, async {
                        Given::fresh(self.update_handover(mutation, &carried).await)
                    })
                    .await,
                )
            }
            // The disclosed checks are started once per actor's action: what the start came to is
            // written down for 30 days before it is given, and a retry is answered from that record
            // ([`Controller::retained`]), so a retry does not start another run.
            (LocalWrite::Checks, _) => framed(
                self.start_capability_checks(actor_id, mutation, carried)
                    .await,
            ),
            // A machine group step changes this environment's own record under the revision it was
            // admitted at, read before anything waited rather than again here: a revocation of
            // another device stamps every surviving connection with the revision it advanced to,
            // and a step checked against a revision read afterwards would be checked against the
            // authority that replaced the one it was admitted under.
            (LocalWrite::MachineGroup, _) => {
                framed(self.machine_step(actor_id, mutation, method, carried).await)
            }
            // Setting this host's backups up changes the host's own record and the account's
            // storage at the service, and nothing a session holds. A call is idempotent on its
            // archive, and its repeats are answered from what the first left.
            (LocalWrite::Setup, _) => {
                match accepted.filter(|accepted| self.clock.now() < accepted.deadline) {
                    Some(_) => match self.authorised(connection_id) {
                        Ok(_) => framed(self.backup_enable(mutation, carried).await),
                        Err(error) => refused(error.into()),
                    },
                    None => refused(window_passed()),
                }
            }
            // Moving the recovery bundle on writes the account's storage at the service and
            // nothing a session holds. A call carries a new identity each time.
            (LocalWrite::Unrecorded(_), Method::BackupBundleWrite) => {
                match accepted.filter(|accepted| self.clock.now() < accepted.deadline) {
                    Some(_) => match self.authorised(connection_id) {
                        Ok(_) => {
                            unrecorded_write(request_id, self.backup_bundle_write(mutation).await)
                        }
                        Err(error) => refused(error.into()),
                    },
                    None => refused(window_passed()),
                }
            }
            // The owner at this machine keeps or clears the login the host's proxy asks for, in
            // the host's secret store. The answer is one fixed word, and asked again the host keeps
            // the same login or finds nothing to remove, so no action is claimed and no answer is
            // kept: neither the login nor a digest of the request is written to the registry. The
            // admission is asked again under the registry lock, where the item is written.
            (LocalWrite::Unrecorded(_), Method::NetworkProxyLoginSet) => {
                match accepted.filter(|accepted| self.clock.now() < accepted.deadline) {
                    Some(_) => unrecorded_write(
                        request_id,
                        self.network_proxy_login_set(mutation, carried).await,
                    ),
                    None => refused(window_passed()),
                }
            }
            (LocalWrite::Unrecorded(_), Method::NetworkProxyLoginClear) => {
                match accepted.filter(|accepted| self.clock.now() < accepted.deadline) {
                    Some(_) => unrecorded_write(
                        request_id,
                        self.network_proxy_login_clear(mutation, carried).await,
                    ),
                    None => refused(window_passed()),
                }
            }
            // The owner at this machine saves or removes a launch command. The change names the
            // revision of the list it was decided from: one against a revision the list has left
            // writes nothing and is answered with the list as it stands, so a repeat can neither
            // restore an earlier command nor delete a recreated one, and the daemon keeps no
            // record of the action. The registration and the deadline are asked again under the
            // store's lock, immediately before the file is renamed into place.
            (
                LocalWrite::Unrecorded(_),
                Method::ShellLaunchCommandsSave | Method::ShellLaunchCommandsRemove,
            ) => match accepted.filter(|accepted| self.clock.now() < accepted.deadline) {
                Some(_) => unrecorded_write(
                    request_id,
                    self.launch_commands_write(mutation, method, carried).await,
                ),
                None => refused(window_passed()),
            },
            // A `kr` command that the user ran at this machine tells the daemon its search path, so
            // that the daemon looks for agent programs where that command does. The registry gives
            // it the local ingress alone; the listener's check of the user gives the daemon's own
            // user. The actor is checked again here, and a request that came over a process bridge
            // is refused. The daemon keeps the report in memory, writes nothing, and keeps no
            // record of the request: a repeat replaces the report with the same one.
            (LocalWrite::Unrecorded(_), Method::HostSearchPathReport) => {
                if !is_owners_own_socket(actor_id) {
                    return refused(ControllerError::PermissionDenied {
                        detail: "this control daemon takes a search path report only on its own \
                                 local socket, and this request did not arrive there"
                            .to_owned(),
                    });
                }
                if origin.is_some() {
                    return refused(ControllerError::PermissionDenied {
                        detail: "this control daemon takes a search path report only on its own \
                                 local socket, and this request came over a process bridge"
                            .to_owned(),
                    });
                }
                match accepted.filter(|accepted| self.clock.now() < accepted.deadline) {
                    Some(_) => unrecorded_write(
                        request_id,
                        self.host_search_path_report(mutation, &carried),
                    ),
                    None => refused(window_passed()),
                }
            }
            // The person at this machine confirms the policy this host found restored, which ends
            // the wait that refuses every other grant. It changes no policy and no grant, so it
            // takes no admission, and the daemon keeps no record of the action: asked again it
            // answers that it lifted nothing.
            (LocalWrite::Unrecorded(_), Method::HostPolicyConfirm) => {
                match accepted.filter(|accepted| self.clock.now() < accepted.deadline) {
                    Some(_) => unrecorded_write(
                        request_id,
                        self.confirm_the_restored_policy(carried).await,
                    ),
                    None => refused(window_passed()),
                }
            }
            // A stop of this daemon, asked on its own local socket by a program that runs on this
            // machine. No device, paired party, plugin or workflow method reaches it: the registry
            // gives it the local ingress alone, the actor is checked again here, and a request
            // that came over a process bridge is refused. It takes no admission into a service and
            // is not held to the fence by name, so a host that owes a fence can still be stopped
            // and started again; the answer is told under the fence like any other write's, which
            // withholds it as an unknown outcome, and the daemon stops all the same. The daemon
            // keeps no record of the request.
            (LocalWrite::Unrecorded(_), Method::HostStop) => {
                if !is_owners_own_socket(actor_id) {
                    return refused(ControllerError::PermissionDenied {
                        detail: "this control daemon takes a stop request only on its own local \
                                 socket, and this request did not arrive there"
                            .to_owned(),
                    });
                }
                if origin.is_some() {
                    return refused(ControllerError::PermissionDenied {
                        detail: "this control daemon takes a stop request only on its own local \
                                 socket, and this request came over a process bridge"
                            .to_owned(),
                    });
                }
                match accepted.filter(|accepted| self.clock.now() < accepted.deadline) {
                    Some(_) => match self.authorised(connection_id) {
                        Ok(_) => match self.host_stop(mutation).await {
                            Ok(stopped) => {
                                let answered = unrecorded_write(request_id, stopped.answer);
                                if stopped.then_stops {
                                    answered.stopping_after_the_answer()
                                } else {
                                    answered
                                }
                            }
                            Err(error) => unrecorded_write(request_id, Err(error)),
                        },
                        Err(error) => refused(error.into()),
                    },
                    None => refused(window_passed()),
                }
            }
            _ => refused(ControllerError::InvalidArgument(format!(
                "{} is not a mutation this daemon serves",
                method.as_str()
            ))),
        }
    }
}

/// The reply of a write that keeps no record of its action and reads none: the only place a plain
/// result becomes a reply, so a result that was read from a record cannot reach it by this way.
fn unrecorded_write(request_id: RequestId, result: Result<ParamsValue>) -> Settled<ControlFrame> {
    Settled::of(Given::fresh(respond(request_id, result)))
}

/// Builds the actor envelope a local caller acts under.
///
/// Ingress is recorded as the local operating-system path, never as a paired device. A local
/// caller cannot relabel itself, because the host constructs this rather than accepting it.
#[must_use]
pub fn local_actor(
    actor_id: ActorId,
    connection_id: ConnectionId,
    generation: ControllerGeneration,
) -> kr_protocol::actor::ActorEnvelope {
    kr_protocol::actor::ActorEnvelope {
        actor_id,
        ingress: kr_protocol::actor::ActorIngress::LocalIpc,
        device_id: Nullable::null(),
        grant_id: Nullable::null(),
        grant_revision: Nullable::null(),
        controller_generation: generation,
        connection_id,
    }
}

/// Whether this caller is the owner, at this machine, over its own socket.
///
/// The local listener admits an operating-system peer and names it after that peer's user; a paired
/// device is named after its device identity by the transport. Anything this host cannot recognise
/// as the local peer is treated as somebody else, because that is the answer that withholds rather
/// than the one that publishes.
pub(super) fn is_owners_own_socket(actor_id: &ActorId) -> bool {
    actor_id.as_str().starts_with(LOCAL_PRINCIPAL_PREFIX)
}

/// Encodes one host-and-environment read for whoever asked: the one function that decides the form
/// a paired device reads of this host.
///
/// The owner at their own machine, on its owner-only socket, is answered with the display form:
/// the account the environments belong to, the directories this host resolved, what the platform
/// said. Everybody else - a paired device, and any caller that is not the owner's own socket - is
/// answered with the export form of the same answer,
/// [`kr_protocol::hostinfo::export::ForExport::for_export`], which carries each
/// account name, path and platform message as its class and its length and composes the rest
/// from this build's own words. The four answers are `host.info`, `environment.list`,
/// `environment.capabilities` and `host.doctor`; each has its one reduction beside its type, and
/// the protocol's tests walk every field of all four, so a field added to one is classed before it
/// can be sent. The one thing a device reads by the right its grant holds, the host's metrics in
/// `host.doctor`, is left out where the answer is written, under the decision it is written under
/// (`crate::net::answer_shown`), because no decision is known here.
fn host_read<T>(answer: T, owner: bool) -> Result<ParamsValue>
where
    T: kr_protocol::hostinfo::export::ForExport + serde::Serialize,
{
    if owner {
        encode(&answer)
    } else {
        encode(answer.for_export().get())
    }
}

/// How the local listener names the operating-system peer it admitted.
pub(super) const LOCAL_PRINCIPAL_PREFIX: &str = kr_protocol::sharing::LOCAL_PRINCIPAL_PREFIX;
