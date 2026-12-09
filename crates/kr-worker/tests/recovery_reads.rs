//! Section 23's state recovery reads - `events.subscribe`, `events.snapshot`, `history.page` and
//! `action.read` - bounded by the stream cursor and the present view authority over their subject,
//! and paged to what their reader can receive.
//!
//! `history.page`'s cursor and range are proved in the persistence suite. These prove the rest,
//! each through the worker's real endpoint, handshake and forwarding: a read names its own session
//! and a subscription its own attachment; a page of the resources a snapshot or a subscription
//! carries is cut to the frame its reader declared, and a reader that follows the continuations
//! reads every resource once; a subscription from a cursor retention has passed is told the range
//! and the bound that took it; a paired device's snapshot and subscription are held to its grant's
//! present view on every page, beside the local owner, who is shown everything, and the device is
//! refused retained history outright; and a receipt answers only the actor whose action it is, only
//! for this worker's own session, and only in a frame its reader can receive.

#![cfg(unix)]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kr_ipc::client::{BoundLink, Client, Codec, LocalClient};
use kr_ipc::endpoint::Listener;
use kr_ipc::verify::{ControllerIdentity, WorkerIdentity};
use kr_protocol::actor::{ActorEnvelope, ActorIngress};
use kr_protocol::agent::{AgentConversationParams, AgentConversationResult, ConversationService};
use kr_protocol::attachment::{
    AttachMode, AttachmentCapability, SessionAttachParams, SessionAttachResult,
};
use kr_protocol::broker::{
    BrokerGrant, BrokerGrants, DecodingTrust, InstanceCapabilityRecord, IntegrationMode,
};
use kr_protocol::envelope::{ActionTarget, ControlFrame, Outcome, ParamsValue, Request, Response};
use kr_protocol::error::ProtocolError;
use kr_protocol::frame::{FrameCodec, StreamKind};
use kr_protocol::gateway::{
    DeclarativeEntry, DeclarativeTable, NativeFraming, NativeMethodClass, RichMethodTable,
};
use kr_protocol::grant::HistoryScope;
use kr_protocol::hello::{PROTOCOL_VERSION, ReceiveLimits};
use kr_protocol::identity::{
    DesktopBinding, ProcessStartIdentity, ProcessStartSource, WorkerProfile,
};
use kr_protocol::ids::{
    ActionId, ActorId, ApplicationInstanceId, AuthorityRevision, BrokerBindingId, BuildId,
    CapabilityId, CapabilityRevision, ConnectionId, ControllerGeneration, DeviceId,
    GatewayConnectionId, GrantId, MethodTableVersion, PendingResourceId, PluginId, PublisherId,
    RequestId, SessionEpoch, SessionId, UpstreamMethod,
};
use kr_protocol::local::{ForwardedRequest, LocalClientKind};
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::projection::AgentResourceSnapshotContinuation;
use kr_protocol::receipt::{ActionReadParams, ActionReadResult};
use kr_protocol::recovery::{
    AgentInstancesParams, AgentInstancesResult, EventStream, EventsSnapshotParams,
    EventsSnapshotResult, EventsSubscribeParams, EventsSubscribeResult, HistoryGapCause,
};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{Digest256, Nullable, TimestampMs, U64, Uuid};
use kr_protocol::session::{Dimensions, DisplayNumber, ShellMode};
use kr_worker::broker::{
    BrokerError, BrokerTransport, Credential, ManagedProcess, PendingTransmission, TransportHandle,
    UpstreamDispatch, UpstreamOutcome, UpstreamRequest,
};
use kr_worker::persistence::retention::OutputRetention;
use kr_worker::runtime::SessionRuntime;
use kr_worker::service::{ServiceBinding, WorkerService};
use kr_worker::session::{Session as TerminalSession, SessionConfig};

mod common;
#[path = "common/shutdown.rs"]
mod shutdown;

use common::LIVENESS_DEADLINE;

/// The smallest control frame a peer may declare.
const FRAME: usize = kr_transport::scheduler::MIN_CONTROL_FRAME_LEN;

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

fn instance() -> ApplicationInstanceId {
    ApplicationInstanceId::new(Uuid::from_bytes([2; 16]))
}

fn binding() -> BrokerBindingId {
    BrokerBindingId::new(Uuid::from_bytes([9; 16]))
}

fn plugin() -> PluginId {
    PluginId::new("kalareach.codex").expect("a plugin")
}

fn publisher() -> PublisherId {
    PublisherId::new("kalareach").expect("a publisher")
}

fn package_digest() -> Digest256 {
    Digest256::from_bytes([5; 32])
}

fn permission() -> UpstreamMethod {
    UpstreamMethod::new("session/request_permission").expect("a method")
}

/// One native request, as the upstream writes it, under an identifier of its own.
fn request_frame() -> Vec<u8> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    format!(
        r#"{{"id":{id},"method":"session/request_permission","params":{{"path":"/srv/notes.txt","options":[{{"optionId":"allow","name":"Allow this once"}},{{"optionId":"reject","name":"Reject"}}]}}}}"#
    )
    .into_bytes()
}

/// A request identifier no other request of this suite uses.
fn next_request() -> RequestId {
    static NEXT: AtomicU64 = AtomicU64::new(1_000_000);
    RequestId::new(NEXT.fetch_add(1, Ordering::Relaxed))
}

/// Waits for one exchange with the worker, and fails naming what it waited for rather than hanging.
async fn within<T>(what: &str, work: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(LIVENESS_DEADLINE, work)
        .await
        .unwrap_or_else(|_| panic!("{what} within {LIVENESS_DEADLINE:?}"))
}

/// A transport that takes every answer at once.
#[derive(Debug, Default)]
struct Answering;

impl UpstreamDispatch for Answering {
    fn admit(&self, _request: &UpstreamRequest) -> Result<(), BrokerError> {
        Ok(())
    }

    fn submit(&self, request: &UpstreamRequest) -> Result<PendingTransmission, BrokerError> {
        Ok(PendingTransmission::settled(Ok(UpstreamOutcome {
            upstream_request_id: None,
            turn_id: request.turn_id.clone(),
            provenance: kr_protocol::broker::ActionProvenance::UpstreamTypedRpc,
        })))
    }
}

fn process(pid: u64) -> ProcessStartIdentity {
    ProcessStartIdentity::new(pid, ProcessStartSource::MacosProcBsdInfo, 900)
}

fn managed(instance: ApplicationInstanceId, pid: u64) -> ManagedProcess {
    ManagedProcess::new(
        instance,
        process(pid),
        TransportHandle {
            transport: BrokerTransport::PrivateSocket,
            application_instance_id: instance,
            executable_digest: Digest256::from_bytes([3; 32]),
            process: process(pid),
        },
        Credential::from_bytes([9; 32]),
        TimestampMs::new(1),
    )
}

fn approval_table() -> DeclarativeTable {
    let mut table = DeclarativeTable {
        plugin_id: plugin(),
        publisher_id: publisher(),
        table_version: MethodTableVersion::new(1),
        upstream_protocol_version: "1".to_owned(),
        digest: Digest256::from_bytes([1; 32]),
        framing: NativeFraming::JsonLines,
        request_id_field: "id".to_owned(),
        response_id_field: "id".to_owned(),
        method_field: "method".to_owned(),
        params_field: "params".to_owned(),
        result_field: "result".to_owned(),
        error_field: "error".to_owned(),
        entries: vec![DeclarativeEntry {
            method: permission(),
            class: NativeMethodClass::Mutation,
            expects_response: true,
            approval_option_field: Nullable::some("option_id".to_owned()),
            reverse: Nullable::null(),
        }],
    };
    table.digest = table.canonical_digest().expect("encodable");
    table
}

/// A worker serving one session, with one instance whose native requests the broker holds.
struct Host {
    service: Arc<WorkerService>,
    runtime: Arc<SessionRuntime>,
    session_id: SessionId,
    environment_id: kr_protocol::ids::EnvironmentId,
    endpoint: kr_ipc::paths::Endpoint,
    /// The control daemon's identity, to forward a paired device's reads as the daemon does.
    controller: Arc<ControllerIdentity>,
    /// The boot the daemon proves its generation against.
    boot: kr_protocol::identity::BootIdentity,
    /// The native connection the requests arrive on.
    connection: GatewayConnectionId,
    _shutdown: shutdown::Shutdown,
    // Declared last: the directory is removed after every field above has let go of its files.
    _temp: kr_ipc::testing::TempHost,
}

impl Host {
    fn target(&self) -> ActionTarget {
        ActionTarget {
            environment_id: self.environment_id,
            session_id: Nullable::some(self.session_id),
            session_epoch: Nullable::some(SessionEpoch::V1),
            application_instance_id: Nullable::null(),
            agent_binding_revision: Nullable::null(),
        }
    }

    /// A terminal that watches the session.
    fn terminal(&self) -> SessionAttachParams {
        SessionAttachParams {
            session_id: self.session_id,
            mode: AttachMode::Terminal,
            claim_geometry: false,
            dimensions: Nullable::some(Dimensions::new(80, 24)),
            terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
            requested: [AttachmentCapability::ObserveTerminal]
                .into_iter()
                .collect(),
        }
    }
}

async fn host() -> Host {
    host_in(ShellMode::NativeCompat).await
}

#[allow(clippy::too_many_lines)]
async fn host_in(mode: ShellMode) -> Host {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
    let current = kr_ipc::identity::current_process_start_identity().expect("a process identity");
    let identity = Arc::new(
        WorkerIdentity::generate(
            session_id,
            SessionEpoch::V1,
            boot.clone(),
            current,
            PROTOCOL_VERSION,
        )
        .expect("a session key"),
    );
    let store =
        kr_crypto::store::open_store_in(&environment.secrets_dir()).expect("a secret store");
    let controller = Arc::new(
        ControllerIdentity::initialise(store.store.as_ref(), environment_id)
            .expect("a controller identity"),
    );
    let config = SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id,
        display_number: DisplayNumber::new(1),
        shell: kr_worker::testing::posix_script("exec cat"),
        shell_mode: mode,
        worker_profile: WorkerProfile::HeadlessUser,
        desktop: DesktopBinding::none(),
        dimensions: Dimensions::new(80, 24),
        journal_path: Some(environment.journal_database(session_id)),
        spool_directory: Some(environment.session_spool(session_id)),
        worker_endpoint: None,
        send_queue_bytes: 1024 * 1024,
        resident_bytes: 64 * 1024,
        time: kr_worker::action::time::TimeSources::system(),
        launch_profile: kr_protocol::session::LaunchProfile::default(),
    };
    let journal_path = config.journal_path.clone().expect("the harness journals");
    if let Some(parent) = journal_path.parent() {
        std::fs::create_dir_all(parent).expect("the journal directory");
    }
    let mut session = TerminalSession::open(config).expect("opens the session");
    session.launch().expect("launches the shell");
    if mode == ShellMode::Managed {
        // Registered and qualified without a bridge: the phases are the driver's own, and what a
        // read of the launch surface needs from them is a session that has qualified.
        session.install_fence(kr_worker::fence::FenceDriver::new(
            session_id,
            kr_shell_integration::contract::fence::LeaseView::unheld(
                kr_protocol::ids::InputLeaseEpoch::new(0),
            ),
            Arc::new(kr_transport::clock::SystemContinuousClock::new()),
        ));
        let mut driver = session.fence_mut().expect("a driver");
        assert!(driver.registered(
            kr_shell_integration::contract::qualification::ShellKind::Zsh,
            "zle-5.9"
        ));
        let _ = driver.bridge_event(
            RequestId::new(1),
            &kr_shell_integration::contract::events::BridgeEvent::HooksActivated(
                kr_shell_integration::contract::events::HooksActivated {
                    session_id,
                    prompt_generation: kr_protocol::root::PromptGeneration::new(1),
                    modules: Vec::new(),
                },
            ),
        );
    }
    let runtime = Arc::new(
        SessionRuntime::start(session, Arc::new(kr_ipc::clock::SystemSharedClock))
            .expect("starts the runtime"),
    );
    let endpoint = environment
        .worker_endpoint(DisplayNumber::new(1))
        .expect("an endpoint");
    let listener = Listener::bind(&endpoint).expect("binds the endpoint");
    let service = Arc::new(
        WorkerService::new(
            Arc::clone(&runtime),
            identity,
            endpoint.clone(),
            ServiceBinding {
                environment_id,
                boot_identity: boot.clone(),
                controller_public_key: *controller.public_key(),
                controller_generation: ControllerGeneration::new(1),
                journal_path: Some(journal_path),
                build_id: build(),
            },
        )
        .expect("a worker service"),
    );
    let serving = kr_ipc::testing::Serving::spawn(Arc::clone(&service).serve(listener));
    let shutdown = shutdown::Shutdown::new(&temp, service.runtime(), Some(serving));

    let broker = service.broker();
    broker
        .register_instance(
            instance(),
            IntegrationMode::Gateway,
            None,
            Some(managed(instance(), 41)),
        )
        .expect("the instance is registered");
    broker
        .bind_descriptor(
            binding(),
            instance(),
            plugin(),
            publisher(),
            package_digest(),
            BrokerGrants::granted([
                BrokerGrant::UpstreamAction,
                BrokerGrant::ApprovalInterpreter,
            ]),
            Some(DecodingTrust {
                plugin_id: plugin(),
                publisher_id: publisher(),
                package_digest: package_digest(),
                methods: [permission()].into_iter().collect(),
                schema_versions: ["kr-approval/1".to_owned()].into_iter().collect(),
                max_decisions: U64::new(4),
                may_encode_response: true,
                granted_at: TimestampMs::new(1),
            }),
            TimestampMs::new(1),
        )
        .expect("the binding is bound");
    broker
        .record_capability(InstanceCapabilityRecord {
            capability_id: CapabilityId::new("agent.approval").expect("a capability"),
            capability_version: "1".to_owned(),
            application_instance_id: instance(),
            identity: kr_protocol::broker::InstanceCapabilityIdentity::default(),
            revision: CapabilityRevision::new(1),
            state: kr_protocol::broker::InstanceCapabilityState::QualifiedAvailable,
            source: kr_protocol::broker::InstanceEvidenceSource::HostProbe,
            invalidated_by: [kr_protocol::broker::InstanceInvalidation::BindingChanged]
                .into_iter()
                .collect(),
            disabled_reason: Nullable::null(),
            observed_at: TimestampMs::new(1),
        })
        .expect("the evidence is recorded");
    broker
        .pin_table(
            instance(),
            kr_worker::broker::PackageIdentity {
                plugin_id: plugin(),
                publisher_id: publisher(),
                package_digest: package_digest(),
            },
            approval_table(),
            RichMethodTable {
                table_version: MethodTableVersion::new(1),
                upstream_protocol_version: "1".to_owned(),
                entries: vec![kr_protocol::gateway::RichMethodEntry {
                    method: UpstreamMethod::new("session/cancel").expect("a method"),
                    class: NativeMethodClass::Mutation,
                    required_right: ActionRight::AgentCancel,
                    operation: Nullable::some(kr_protocol::gateway::RichOperation::TurnCancel),
                    provenance: kr_protocol::broker::ActionProvenance::UpstreamTypedRpc,
                }],
            },
        )
        .expect("the installed tables are pinned");
    let connection = broker
        .open_native_connection(instance(), &[9; 32], &process(41), &plugin(), "1")
        .expect("the native connection is authenticated");
    broker.bind_connection_dispatch(connection, Arc::new(Answering) as Arc<dyn UpstreamDispatch>);
    Host {
        _shutdown: shutdown,
        _temp: temp,
        service,
        runtime,
        session_id,
        environment_id,
        endpoint,
        controller,
        boot,
        connection,
    }
}

/// Records one native request that arrived at `at_ms`: a resource the broker now holds.
fn arrive(host: &Host, at_ms: u64) -> PendingResourceId {
    host.service
        .broker()
        .forward_native(host.connection, &request_frame(), TimestampMs::new(at_ms))
        .expect("forwarded")
        .1
        .expect("it expects a response")
        .resource_id
}

/// What a peer that receives the smallest frame declares.
fn smallest() -> ReceiveLimits {
    ReceiveLimits {
        max_control_frame_len: U64::new(FRAME as u64),
        ..ReceiveLimits::default()
    }
}

/// The local owner, on the worker's own socket, receiving `limits`.
async fn owner(host: &Host, limits: ReceiveLimits) -> LocalClient {
    within(
        "a local connection",
        LocalClient::connect_receiving(&host.endpoint, LocalClientKind::Cli, build(), limits),
    )
    .await
    .expect("connects")
}

/// Connects as the control daemon and proves the generation, to forward a device's reads.
async fn daemon(host: &Host) -> BoundLink {
    daemon_receiving(host, ReceiveLimits::default()).await
}

/// Connects as the control daemon receiving `limits`, and proves the generation.
async fn daemon_receiving(host: &Host, limits: ReceiveLimits) -> BoundLink {
    let mut daemon = within(
        "the daemon's connection",
        BoundLink::connect_receiving(&host.endpoint, build(), limits),
    )
    .await
    .expect("connects as the daemon");
    let identity = Arc::clone(&host.controller);
    let boot = host.boot.clone();
    within(
        "the worker's acceptance of the generation",
        daemon.present_generation(move |nonce| {
            identity
                .generation_token(ControllerGeneration::new(1), &boot, nonce)
                .map_err(kr_ipc::IpcError::from)
        }),
    )
    .await
    .expect("the worker accepts the generation");
    daemon
}

/// The envelope the control daemon vouches for a paired device acting under a grant.
fn device() -> ActorEnvelope {
    ActorEnvelope {
        actor_id: ActorId::new("device:a-test-phone").expect("an actor"),
        ingress: ActorIngress::PairedDevice,
        device_id: Nullable::some(DeviceId::new(Uuid::from_bytes([9; 16]))),
        grant_id: Nullable::some(GrantId::new(Uuid::from_bytes([8; 16]))),
        grant_revision: Nullable::some(AuthorityRevision::new(1)),
        controller_generation: ControllerGeneration::new(1),
        connection_id: ConnectionId::new(Uuid::from_bytes([7; 16])),
    }
}

/// A grant's history scope reaching back to `lower_bound_ms`.
fn reaching_back_to(lower_bound_ms: u64) -> HistoryScope {
    HistoryScope {
        lower_bound_ms: Nullable::some(TimestampMs::new(lower_bound_ms)),
        include_live_screen: true,
        named_questions: kr_protocol::scalars::CanonicalSet::new(),
        named_approvals: kr_protocol::scalars::CanonicalSet::new(),
    }
}

/// Forwards one device's read as the daemon does, with the scope of the device's grant.
async fn forwarded<T: serde::Serialize>(
    daemon: &mut Client<impl Codec>,
    scope: Option<HistoryScope>,
    method: Method,
    params: &T,
) -> Result<ParamsValue, ProtocolError> {
    forwarded_as(daemon, device(), scope, method, params).await
}

/// Forwards one read as the daemon does for `actor`, with the scope of that actor's grant.
async fn forwarded_as<T: serde::Serialize>(
    daemon: &mut Client<impl Codec>,
    actor: ActorEnvelope,
    scope: Option<HistoryScope>,
    method: Method,
    params: &T,
) -> Result<ParamsValue, ProtocolError> {
    let request_id = next_request();
    let read = ControlFrame::ForwardedRead(Box::new(ForwardedRequest {
        request: Request {
            request_id,
            method: method.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(params).expect("encodes"),
        },
        authority_deadline_boot_ms: Nullable::some(U64::new(
            kr_ipc::clock::boot_elapsed_ms() + 30_000,
        )),
        actor,
        history: scope,
        items_readable: false,
        file_items_readable: false,
    }));
    within("the worker's answer", async {
        daemon.send(&read).await.expect("writes the read");
        loop {
            match daemon.recv().await.expect("the worker answers") {
                ControlFrame::Response(response) if response.request_id == request_id => {
                    return match response.outcome {
                        Outcome::Ok(value) => Ok(value),
                        Outcome::Error(error) => Err(error),
                    };
                }
                _ => {}
            }
        }
    })
    .await
}

/// Forwards one of the device's mutations as the daemon does, admitted under a grant that lets it
/// watch the session.
async fn forwarded_mutation<T: serde::Serialize>(
    daemon: &mut Client<impl Codec>,
    host: &Host,
    method: Method,
    params: &T,
) -> Result<ParamsValue, ProtocolError> {
    let request_id = next_request();
    let lease = common::a_lease_after_the_announcement(daemon, host.environment_id, 1, 1).await;
    let mutation = ControlFrame::Forwarded(Box::new(kr_protocol::local::ForwardedMutation {
        mutation: kr_protocol::envelope::MutationRequest {
            request_id,
            method: method.into(),
            method_version: MethodVersion::V1,
            action_id: ActionId::new(kr_ipc::new_uuid()),
            grant_id: Nullable::null(),
            target: host.target(),
            expected: ParamsValue::empty(),
            action_window_id: kr_protocol::ids::ActionWindowId::new("forwarded")
                .expect("a window identifier"),
            requested_ttl_ms: kr_protocol::limits::DEFAULT_MUTATION_TTL,
            params: ParamsValue::from_typed(params).expect("encodes"),
        },
        actor: device(),
        grant_rights: [ActionRight::SessionView].into_iter().collect(),
        accepted_deadline_boot_ms: U64::new(kr_ipc::clock::boot_elapsed_ms() + 30_000),
        history: (method == Method::SessionAttach).then(common::a_scope_with_the_live_screen),
        screen_basis: None,
        workflow_run_id: None,
        lease: Some(lease),
        items_readable: false,
        file_items_readable: false,
    }));
    within("the worker's answer", async {
        daemon.send(&mutation).await.expect("writes the mutation");
        loop {
            match daemon.recv().await.expect("the worker answers") {
                ControlFrame::Response(response) if response.request_id == request_id => {
                    return match response.outcome {
                        Outcome::Ok(value) => Ok(value),
                        Outcome::Error(error) => Err(error),
                    };
                }
                _ => {}
            }
        }
    })
    .await
}

/// Asserts that an answer, framed as the worker frames it, is inside a frame of `frame` bytes.
fn fits(answer: &ParamsValue, frame: usize) {
    let framed = FrameCodec::new(StreamKind::Control)
        .encode_message(&ControlFrame::Response(Response {
            request_id: RequestId::new(u64::MAX),
            outcome: Outcome::Ok(answer.clone()),
        }))
        .expect("the answer frames");
    assert!(
        framed.len() <= frame,
        "the answer is {} bytes framed, and the reader said it receives {frame}",
        framed.len()
    );
}

/// Reads every page of a snapshot on `reader`, following each continuation, holding each page to
/// `frame`, and returns the resources in the order the pages carried them and how many pages it
/// took.
async fn every_page(
    reader: &mut Client<impl Codec>,
    host: &Host,
    frame: usize,
) -> (Vec<PendingResourceId>, usize) {
    let mut from = None;
    let mut seen = Vec::new();
    let mut pages = 0;
    loop {
        let answer = within(
            "the worker's snapshot",
            reader.request(
                Method::EventsSnapshot,
                &EventsSnapshotParams {
                    session_id: host.session_id,
                    agent_resources_from: Nullable(from),
                },
            ),
        )
        .await
        .expect("the call reaches the worker")
        .expect("a snapshot");
        fits(&answer, frame);
        let snapshot: EventsSnapshotResult = answer.to_typed().expect("a snapshot decodes");
        pages += 1;
        seen.extend(
            snapshot
                .agent_resources
                .resources
                .iter()
                .map(|resource| resource.resource_id),
        );
        match snapshot.agent_resources.continue_after.0 {
            Some(after_resource_id) => {
                from = Some(AgentResourceSnapshotContinuation {
                    snapshot_id: snapshot.agent_resources.snapshot_id,
                    after_resource_id,
                });
            }
            None => return (seen, pages),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_23_48_a_read_names_its_own_session_and_a_subscription_its_own_attachment() {
    // The subject of a state recovery read is the session, and of a subscription the attachment
    // being served. A read naming a session this endpoint does not serve is refused, and an
    // attachment is subscribed by the connection that made it and by no other.
    let host = host().await;
    let mut made_it = owner(&host, ReceiveLimits::default()).await;
    let mut another = owner(&host, ReceiveLimits::default()).await;

    let elsewhere = SessionId::new(kr_ipc::new_uuid());
    within(
        "the worker's answer",
        made_it.request(
            Method::EventsSnapshot,
            &EventsSnapshotParams {
                session_id: elsewhere,
                agent_resources_from: Nullable::null(),
            },
        ),
    )
    .await
    .expect("the call reaches the worker")
    .expect_err("another session is not this endpoint's to show");

    let attached: SessionAttachResult = within(
        "the attach",
        made_it.mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            host.target(),
            &host.terminal(),
        ),
    )
    .await
    .expect("the call reaches the worker")
    .map(|value| value.to_typed().expect("decodes"))
    .expect("attaches");
    let subscription = EventsSubscribeParams {
        session_id: host.session_id,
        attachment_id: attached.attachment.attachment_id,
        streams: [EventStream::Output].into_iter().collect(),
        from_cursor: Nullable::null(),
    };
    within(
        "the worker's answer",
        another.request(Method::EventsSubscribe, &subscription),
    )
    .await
    .expect("the call reaches the worker")
    .expect_err("an attachment another connection made is not this one's to subscribe");
    within(
        "the worker's answer",
        made_it.request(Method::EventsSubscribe, &subscription),
    )
    .await
    .expect("the call reaches the worker")
    .expect("the connection that made the attachment subscribes it");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_23_48_a_snapshot_is_cut_to_its_readers_frame_and_every_resource_is_read_once() {
    // The page bound. A reader declared the smallest frame a peer may, and the broker holds more
    // resources than one such frame carries: every page fits that frame, and following the
    // continuations reads each resource once.
    let host = host().await;
    let arrived: BTreeSet<PendingResourceId> =
        (0..60).map(|index| arrive(&host, 1_000 + index)).collect();
    let mut reader = owner(&host, smallest()).await;
    let (seen, pages) = every_page(&mut reader, &host, FRAME).await;
    assert!(
        pages > 1,
        "sixty resources are more than one frame this small carries"
    );
    assert_eq!(seen.len(), arrived.len(), "each resource is read once");
    assert_eq!(seen.into_iter().collect::<BTreeSet<_>>(), arrived);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_23_48_a_subscription_is_cut_to_its_readers_frame_and_told_what_its_cursor_missed() {
    // The cursor bound and the page bound together. A subscription from a cursor the session's
    // own cap has already evicted is told the range and the bound that took it, and the resources
    // it starts from are cut to the frame its reader declared.
    let host = host().await;
    for index in 0..60 {
        arrive(&host, 1_000 + index);
    }
    {
        let mut session = host.runtime.session();
        for _ in 0..32 {
            session
                .ingest_output(&[b'x'; 8192])
                .expect("the session accepts output");
        }
        let held = session.retained_output_bytes();
        let taken = session.apply_output_retention(
            OutputRetention::new(
                std::time::Duration::from_secs(7 * 24 * 60 * 60),
                1024 * 1024 * 1024,
                1024,
            ),
            held,
            kr_ipc::now_ms(),
            true,
        );
        assert!(!taken.is_empty(), "the session cap took the oldest output");
    }
    let mut reader = owner(&host, smallest()).await;
    let attached: SessionAttachResult = within(
        "the attach",
        reader.mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            host.target(),
            &host.terminal(),
        ),
    )
    .await
    .expect("the call reaches the worker")
    .map(|value| value.to_typed().expect("decodes"))
    .expect("attaches");
    let answer = within(
        "the worker's subscription",
        reader.request(
            Method::EventsSubscribe,
            &EventsSubscribeParams {
                session_id: host.session_id,
                attachment_id: attached.attachment.attachment_id,
                streams: [EventStream::Output].into_iter().collect(),
                from_cursor: Nullable::some(U64::new(0)),
            },
        ),
    )
    .await
    .expect("the call reaches the worker")
    .expect("subscribed");
    fits(&answer, FRAME);
    let subscribed: EventsSubscribeResult = answer.to_typed().expect("decodes");
    let gap = subscribed
        .gap
        .0
        .expect("the range the cap took is reported");
    assert_eq!(gap.from_cursor.get(), 0);
    assert_eq!(gap.to_cursor, subscribed.oldest_retained_cursor);
    assert_eq!(gap.cause, Some(HistoryGapCause::SessionCapacity));
    assert!(
        subscribed.agent_resources.continue_after.is_present(),
        "the resources it starts from were cut to the frame"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_23_48_a_devices_snapshot_is_held_to_its_grants_present_view() {
    // Present view authority. The local owner is shown every resource the broker holds; a paired
    // device, whose read the daemon forwards with its grant's history scope, is shown what that
    // scope reaches and nothing recorded before it.
    let host = host().await;
    let early: BTreeSet<PendingResourceId> =
        (0..3).map(|index| arrive(&host, 1_000 + index)).collect();
    let late: BTreeSet<PendingResourceId> =
        (0..2).map(|index| arrive(&host, 5_000 + index)).collect();

    let mut window = owner(&host, ReceiveLimits::default()).await;
    let (seen, _) = every_page(
        &mut window,
        &host,
        kr_protocol::limits::MAX_CONTROL_FRAME_LEN,
    )
    .await;
    assert_eq!(
        seen.into_iter().collect::<BTreeSet<_>>(),
        early.union(&late).copied().collect(),
        "the owner is shown everything"
    );

    let mut daemon = daemon(&host).await;
    let answer = forwarded(
        &mut daemon,
        Some(reaching_back_to(3_000)),
        Method::EventsSnapshot,
        &EventsSnapshotParams {
            session_id: host.session_id,
            agent_resources_from: Nullable::null(),
        },
    )
    .await
    .expect("the device's snapshot is answered");
    let snapshot: EventsSnapshotResult = answer.to_typed().expect("decodes");
    let shown: BTreeSet<PendingResourceId> = snapshot
        .agent_resources
        .resources
        .iter()
        .map(|resource| resource.resource_id)
        .collect();
    assert_eq!(
        shown, late,
        "the device is shown what its grant reaches, and nothing older"
    );
}

/// `agent.instances` is the two parts of a snapshot a view of an agent needs, and holds them to the
/// same scope: the instances the session has, and the resources that wait on a person, cut to what
/// the reader's grant reaches. It carries nothing of the screen, and a reader that is not the local
/// owner and arrives with no scope is refused rather than shown everything.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_19_08_the_agent_instances_are_the_snapshots_two_members_under_the_same_scope() {
    let host = host().await;
    let early: BTreeSet<PendingResourceId> =
        (0..3).map(|index| arrive(&host, 1_000 + index)).collect();
    let late: BTreeSet<PendingResourceId> =
        (0..2).map(|index| arrive(&host, 5_000 + index)).collect();
    host.runtime
        .session()
        .announce_instance(kr_protocol::projection::AgentInstanceSummary {
            application_instance_id: instance(),
            plugin_id: Nullable::null(),
            profile_id: Nullable::null(),
            mode: IntegrationMode::Gateway,
            bypass: Nullable::null(),
            started_at: TimestampMs::new(1),
            ended_at: Nullable::null(),
            refusal: Nullable::null(),
        });
    let snapshot_params = EventsSnapshotParams {
        session_id: host.session_id,
        agent_resources_from: Nullable::null(),
    };
    let instances_params = AgentInstancesParams {
        session_id: host.session_id,
        agent_resources_from: Nullable::null(),
    };

    // The owner is shown what the snapshot shows, in the two members the read keeps.
    let mut window = owner(&host, ReceiveLimits::default()).await;
    let snapshot: EventsSnapshotResult = within(
        "the snapshot",
        window.request(Method::EventsSnapshot, &snapshot_params),
    )
    .await
    .expect("the call reaches the worker")
    .expect("a snapshot")
    .to_typed()
    .expect("decodes");
    let instances: AgentInstancesResult = within(
        "the instances",
        window.request(Method::AgentInstances, &instances_params),
    )
    .await
    .expect("the call reaches the worker")
    .expect("the agent instances")
    .to_typed()
    .expect("decodes");
    assert_eq!(instances.agent_instances, snapshot.agent_instances);
    assert_eq!(instances.agent_instances.instances.len(), 1);
    let resource_ids = |resources: &kr_protocol::projection::AgentResourceSnapshot| {
        resources
            .resources
            .iter()
            .map(|resource| resource.resource_id)
            .collect::<BTreeSet<_>>()
    };
    assert_eq!(
        resource_ids(&instances.agent_resources),
        early.union(&late).copied().collect::<BTreeSet<_>>()
    );
    assert_eq!(
        resource_ids(&instances.agent_resources),
        resource_ids(&snapshot.agent_resources)
    );

    // A paired device, forwarded with the scope of its grant, is shown what that scope reaches.
    let mut daemon = daemon(&host).await;
    let answer = forwarded(
        &mut daemon,
        Some(reaching_back_to(3_000)),
        Method::AgentInstances,
        &instances_params,
    )
    .await
    .expect("the device's agents are answered");
    let shown: AgentInstancesResult = answer.to_typed().expect("decodes");
    assert_eq!(resource_ids(&shown.agent_resources), late);
    assert_eq!(shown.agent_instances.instances.len(), 1);

    // With no scope, a caller that is not the local owner is shown nothing.
    let refused = forwarded(&mut daemon, None, Method::AgentInstances, &instances_params)
        .await
        .expect_err("a reader with no scope is refused");
    assert_eq!(
        refused.code,
        kr_protocol::error::ErrorCode::UnsupportedCapability,
        "{refused:?}"
    );
}

/// `agent.conversation` says whether the session has a conversation that the host serves. No
/// qualified connector that routes the agent's words is bound here, so a session with no agent and
/// a session whose agent runs in a terminal alone are both `absent`, for the local owner and for a
/// device that reaches back to a bound. The read is held to the session and the scope of
/// `agent.instances` and refuses as that read refuses: a session this endpoint does not serve and
/// a caller that arrives with no scope get the refusals of the agents' read, so a refusal says
/// nothing about whether the session or an agent exists, and a refused read leaves the agents'
/// read of the same device answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_conversation_service_is_absent_and_refuses_as_the_agents_read_does() {
    let host = host().await;
    let params = AgentConversationParams {
        session_id: host.session_id,
    };
    let mut window = owner(&host, ReceiveLimits::default()).await;
    let owner_state = |answer: ParamsValue| {
        answer
            .to_typed::<AgentConversationResult>()
            .expect("decodes")
            .state
    };

    let alone = within(
        "the conversation service of a session with no agent",
        window.request(Method::AgentConversation, &params),
    )
    .await
    .expect("the call reaches the worker")
    .expect("the conversation service");
    assert_eq!(owner_state(alone), ConversationService::Absent);

    host.runtime
        .session()
        .announce_instance(kr_protocol::projection::AgentInstanceSummary {
            application_instance_id: instance(),
            plugin_id: Nullable::null(),
            profile_id: Nullable::null(),
            mode: IntegrationMode::Gateway,
            bypass: Nullable::null(),
            started_at: TimestampMs::new(1),
            ended_at: Nullable::null(),
            refusal: Nullable::null(),
        });
    let terminal_alone = within(
        "the conversation service of an agent in a terminal alone",
        window.request(Method::AgentConversation, &params),
    )
    .await
    .expect("the call reaches the worker")
    .expect("the conversation service");
    assert_eq!(owner_state(terminal_alone), ConversationService::Absent);

    // A device is answered within its scope.
    let mut daemon = daemon(&host).await;
    let shown = forwarded(
        &mut daemon,
        Some(reaching_back_to(3_000)),
        Method::AgentConversation,
        &params,
    )
    .await
    .expect("the device's conversation service is answered");
    assert_eq!(owner_state(shown), ConversationService::Absent);

    // A caller with no scope is refused as the agents' read refuses it.
    let instances_params = AgentInstancesParams {
        session_id: host.session_id,
        agent_resources_from: Nullable::null(),
    };
    let no_scope = forwarded(&mut daemon, None, Method::AgentConversation, &params)
        .await
        .expect_err("a reader with no scope is refused");
    let no_scope_instances =
        forwarded(&mut daemon, None, Method::AgentInstances, &instances_params)
            .await
            .expect_err("a reader with no scope is refused");
    // Each refusal names its own read at the start of the sentence; the code and the rest of the
    // sentence are the same.
    assert_eq!(
        (
            no_scope.code,
            no_scope
                .message
                .replacen("the conversation service", "the read", 1)
        ),
        (
            no_scope_instances.code,
            no_scope_instances
                .message
                .replacen("the agent instances", "the read", 1)
        ),
        "the same refusal as the agents' read"
    );
    // The refusal of one read leaves the other read of a device within its scope answered.
    let still_answered = forwarded(
        &mut daemon,
        Some(reaching_back_to(3_000)),
        Method::AgentInstances,
        &instances_params,
    )
    .await
    .expect("the agents' read is answered after the conversation read was refused");
    still_answered
        .to_typed::<AgentInstancesResult>()
        .expect("the answer is the agents' read's own");

    // A session this endpoint does not serve is refused as the agents' read refuses it.
    let elsewhere = SessionId::new(kr_ipc::new_uuid());
    let other = within(
        "the conversation service of another session",
        window.request(
            Method::AgentConversation,
            &AgentConversationParams {
                session_id: elsewhere,
            },
        ),
    )
    .await
    .expect("the call reaches the worker")
    .expect_err("another session is not this endpoint's to show");
    let other_instances = within(
        "the agents of another session",
        window.request(
            Method::AgentInstances,
            &AgentInstancesParams {
                session_id: elsewhere,
                agent_resources_from: Nullable::null(),
            },
        ),
    )
    .await
    .expect("the call reaches the worker")
    .expect_err("another session is not this endpoint's to show");
    assert_eq!(
        (other.code, other.message.as_str()),
        (other_instances.code, other_instances.message.as_str()),
        "the same refusal as the agents' read, and none that names whether the session exists"
    );
}

/// `agent.instances` pages the resources as `events.snapshot` does: a reader that declared the
/// smallest frame is sent pages that fit it, a continuation names the copy the first page was cut
/// from, and following the continuations under a device's scope reads each resource its grant
/// reaches once and none it does not. A continuation after the copy has ended is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_19_08_the_agent_instances_are_paged_to_their_readers_frame_under_the_scope() {
    let host = host().await;
    let early: BTreeSet<PendingResourceId> =
        (0..20).map(|index| arrive(&host, 1_000 + index)).collect();
    let late: BTreeSet<PendingResourceId> =
        (0..60).map(|index| arrive(&host, 5_000 + index)).collect();
    let mut daemon = daemon_receiving(&host, smallest()).await;

    let mut from = None;
    let mut seen = Vec::new();
    let mut pages = 0;
    loop {
        let answer = forwarded(
            &mut daemon,
            Some(reaching_back_to(3_000)),
            Method::AgentInstances,
            &AgentInstancesParams {
                session_id: host.session_id,
                agent_resources_from: Nullable(from.clone()),
            },
        )
        .await
        .expect("a page of the agent instances");
        fits(&answer, FRAME);
        let page: AgentInstancesResult = answer.to_typed().expect("decodes");
        pages += 1;
        seen.extend(
            page.agent_resources
                .resources
                .iter()
                .map(|resource| resource.resource_id),
        );
        match page.agent_resources.continue_after.0 {
            Some(after_resource_id) => {
                from = Some(AgentResourceSnapshotContinuation {
                    snapshot_id: page.agent_resources.snapshot_id,
                    after_resource_id,
                });
            }
            None => break,
        }
    }
    assert!(
        pages > 1,
        "sixty resources are more than one frame this small carries"
    );
    assert_eq!(seen.len(), late.len(), "each resource is read once");
    let seen: BTreeSet<_> = seen.into_iter().collect();
    assert_eq!(seen, late, "and only the ones the grant reaches");
    assert!(early.is_disjoint(&seen));

    // The copy ended with its last page, so the continuation of a finished read is refused.
    let refused = forwarded(
        &mut daemon,
        Some(reaching_back_to(3_000)),
        Method::AgentInstances,
        &AgentInstancesParams {
            session_id: host.session_id,
            agent_resources_from: Nullable(from),
        },
    )
    .await
    .expect_err("the copy has ended");
    assert_eq!(
        refused.code,
        kr_protocol::error::ErrorCode::ResyncRequired,
        "{refused:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_23_48_a_receipt_answers_only_the_actor_whose_action_it_is() {
    // A receipt is keyed by the actor and the action together, so an action identifier is not a
    // way to read somebody else's result: the owner reads its own receipt and not a device's, and
    // the device reads its own and not the owner's.
    let host = host().await;
    let mut window = owner(&host, ReceiveLimits::default()).await;
    let owners = ActionId::new(kr_ipc::new_uuid());
    within(
        "the attach",
        window.mutate(
            Method::SessionAttach,
            owners,
            host.target(),
            &host.terminal(),
        ),
    )
    .await
    .expect("the call reaches the worker")
    .expect("attaches");
    let devices = kr_worker::journal::action_id_from([4; 16]);
    {
        let mut session = host.runtime.session();
        session
            .journal_mut()
            .expect("a journal")
            .accept(&kr_worker::journal::Submission {
                actor_id: device().actor_id,
                action_id: devices,
                method: Method::SessionAttach.into(),
                method_version: MethodVersion::V1,
                payload_digest: Digest256::from_bytes([4; 32]),
                subject_digest: Digest256::from_bytes([4; 32]),
                intent: vec![0xa0],
                accepted_deadline_ms: Some(TimestampMs::new(kr_ipc::now_ms().get() + 120_000)),
                now_ms: kr_ipc::now_ms(),
            })
            .expect("the device's action is admitted");
    }
    let read = |action_id| ActionReadParams {
        action_id,
        session_id: None,
    };

    let own: ActionReadResult = within(
        "the read",
        window.request(Method::ActionRead, &read(owners)),
    )
    .await
    .expect("the call reaches the worker")
    .expect("the owner reads its own receipt")
    .to_typed()
    .expect("decodes");
    assert_eq!(own.receipt.action_id, owners);
    within(
        "the read",
        window.request(Method::ActionRead, &read(devices)),
    )
    .await
    .expect("the call reaches the worker")
    .expect_err("the device's receipt is not the owner's to read");

    let mut daemon = daemon(&host).await;
    let theirs: ActionReadResult = forwarded(&mut daemon, None, Method::ActionRead, &read(devices))
        .await
        .expect("the device reads its own receipt")
        .to_typed()
        .expect("decodes");
    assert_eq!(theirs.receipt.action_id, devices);
    forwarded(&mut daemon, None, Method::ActionRead, &read(owners))
        .await
        .expect_err("the owner's receipt is not the device's to read");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_23_48_retained_history_is_served_to_the_owner_and_a_device_within_its_grant() {
    // A history page is a byte range and a grant's history scope is a moment in time, so the
    // worker narrows one to the other by when the output was written. The local owner is served
    // the page. A paired device, whose read the daemon forwards with its grant's scope, is served
    // what that scope reaches: all of it from the beginning of time, none of it from a moment that
    // has not come, and nothing when its read comes with no scope.
    let host = host().await;
    {
        let mut session = host.runtime.session();
        session
            .ingest_output(b"kr-retained-output")
            .expect("the session accepts output");
    }
    let params = kr_protocol::recovery::HistoryPageParams {
        session_id: host.session_id,
        from_cursor: U64::new(0),
        max_bytes: U64::new(4096),
    };
    let mut window = owner(&host, ReceiveLimits::default()).await;
    let page: kr_protocol::recovery::HistoryPageResult =
        within("the page", window.request(Method::HistoryPage, &params))
            .await
            .expect("the call reaches the worker")
            .expect("the owner is served the page")
            .to_typed()
            .expect("decodes");
    assert!(!page.bytes.is_empty());
    let mut daemon = daemon(&host).await;
    let whole: kr_protocol::recovery::HistoryPageResult = forwarded(
        &mut daemon,
        Some(reaching_back_to(0)),
        Method::HistoryPage,
        &params,
    )
    .await
    .expect("a grant that reaches every moment is served the page")
    .to_typed()
    .expect("decodes");
    assert_eq!(whole.bytes, page.bytes);
    let later: kr_protocol::recovery::HistoryPageResult = forwarded(
        &mut daemon,
        Some(reaching_back_to(kr_ipc::now_ms().get() + 3_600_000)),
        Method::HistoryPage,
        &params,
    )
    .await
    .expect("a grant that reaches a later moment is served a page of nothing")
    .to_typed()
    .expect("decodes");
    assert!(later.bytes.is_empty(), "{later:?}");
    let refused = forwarded(&mut daemon, None, Method::HistoryPage, &params)
        .await
        .expect_err("a read with no scope is not a paired device's to make");
    assert_eq!(
        refused.code,
        kr_protocol::error::ErrorCode::PermissionDenied,
        "{refused:?}"
    );
}

/// A worker goes on answering for a while after its session is closed, while its closure is
/// delivered. The daemon serves a device nothing of a closed session, and a read that reaches the
/// worker in that interval is refused by the worker in the same way, while the owner reads on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_23_48_a_device_is_not_served_the_output_of_a_closed_session_its_worker_still_answers_for()
 {
    let host = host().await;
    {
        let mut session = host.runtime.session();
        session
            .ingest_output(b"kr-retained-output")
            .expect("the session accepts output");
    }
    let params = kr_protocol::recovery::HistoryPageParams {
        session_id: host.session_id,
        from_cursor: U64::new(0),
        max_bytes: U64::new(4096),
    };
    let mut daemon = daemon(&host).await;
    forwarded(
        &mut daemon,
        Some(reaching_back_to(0)),
        Method::HistoryPage,
        &params,
    )
    .await
    .expect("a device is served the page while the session is live");

    {
        let mut session = host.runtime.session();
        session.begin_close(kr_protocol::session::ClosureReason::CloseRequested);
        session.finish_close();
        assert_eq!(
            session.state(),
            kr_protocol::session::SessionState::Closed,
            "the session is closed and its worker is still serving"
        );
    }
    let refused = forwarded(
        &mut daemon,
        Some(reaching_back_to(0)),
        Method::HistoryPage,
        &params,
    )
    .await
    .expect_err("a device is not served the page of a closed session");
    assert_eq!(
        refused.code,
        kr_protocol::error::ErrorCode::SessionClosed,
        "{refused:?}"
    );

    let mut window = owner(&host, ReceiveLimits::default()).await;
    let page: kr_protocol::recovery::HistoryPageResult =
        within("the page", window.request(Method::HistoryPage, &params))
            .await
            .expect("the call reaches the worker")
            .expect("the owner is served the page of the closed session")
            .to_typed()
            .expect("decodes");
    assert!(!page.bytes.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_23_48_a_receipt_read_names_its_own_session_and_fits_its_readers_frame() {
    // `action.read` is a state recovery read like the others: one that names a session names its
    // own, and its answer - the receipt and the result it keeps - is held to the frame its reader
    // declared, refused with both sizes rather than sent in a frame the reader has to discard.
    let host = host().await;
    let caller =
        ActorId::new(format!("local:{}", kr_ipc::paths::current_uid())).expect("the local caller");
    let action_id = kr_worker::journal::action_id_from([6; 16]);
    // A result larger than the smallest frame, kept with the owner's action.
    let result = kr_cbor::to_canonical_vec(&"r".repeat(20_000)).expect("encodes");
    {
        let mut session = host.runtime.session();
        let journal = session.journal_mut().expect("a journal");
        journal
            .accept(&kr_worker::journal::Submission {
                actor_id: caller.clone(),
                action_id,
                method: Method::SessionAttach.into(),
                method_version: MethodVersion::V1,
                payload_digest: Digest256::from_bytes([6; 32]),
                subject_digest: Digest256::from_bytes([6; 32]),
                intent: vec![0xa0],
                accepted_deadline_ms: Some(TimestampMs::new(kr_ipc::now_ms().get() + 120_000)),
                now_ms: kr_ipc::now_ms(),
            })
            .expect("the owner's action is admitted");
        journal
            .mark_dispatching(caller.clone(), action_id, kr_ipc::now_ms())
            .expect("dispatched");
        journal
            .settle(
                caller,
                action_id,
                kr_protocol::receipt::ReceiptState::Applied,
                Some(result.as_slice()),
                None,
                kr_ipc::now_ms(),
            )
            .expect("settled with its result");
    }
    let read = |session_id| ActionReadParams {
        action_id,
        session_id,
    };

    // The control: its own session, named, read by a reader whose frame holds the answer.
    let mut window = owner(&host, ReceiveLimits::default()).await;
    let own: ActionReadResult = within(
        "the read",
        window.request(Method::ActionRead, &read(Some(host.session_id))),
    )
    .await
    .expect("the call reaches the worker")
    .expect("its own session's receipt is read")
    .to_typed()
    .expect("decodes");
    assert_eq!(own.receipt.action_id, action_id);
    assert!(own.result.is_present(), "with the result it keeps");

    let elsewhere = SessionId::new(kr_ipc::new_uuid());
    let refused = within(
        "the read",
        window.request(Method::ActionRead, &read(Some(elsewhere))),
    )
    .await
    .expect("the call reaches the worker")
    .expect_err("a read naming another session is not this endpoint's to answer");
    assert!(
        refused.message.contains(&elsewhere.to_string()),
        "{refused:?}"
    );

    let mut small = owner(&host, smallest()).await;
    let refused = within("the read", small.request(Method::ActionRead, &read(None)))
        .await
        .expect("the call reaches the worker, and its answer reaches the reader")
        .expect_err("an answer larger than the reader's frame is refused");
    assert!(
        refused.message.contains(&FRAME.to_string())
            || refused
                .message
                .contains(&(FRAME + kr_protocol::limits::MAX_STREAM_HEADER_LEN).to_string()),
        "the refusal names the frame: {refused:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_23_48_a_devices_subscription_is_held_to_its_grant_and_its_frame_on_every_page() {
    // A subscription's resources are paged as a snapshot's are, and every page of a device's is
    // held to both bounds: the present view its grant reaches, and the frame its daemon connection
    // declared. The owner's pages, at the same frame, carry every resource once.
    let host = host().await;
    let early: BTreeSet<PendingResourceId> =
        (0..40).map(|index| arrive(&host, 1_000 + index)).collect();
    let late: BTreeSet<PendingResourceId> =
        (0..100).map(|index| arrive(&host, 5_000 + index)).collect();

    let mut daemon = daemon_receiving(&host, smallest()).await;
    let attached: SessionAttachResult =
        forwarded_mutation(&mut daemon, &host, Method::SessionAttach, &host.terminal())
            .await
            .expect("the device attaches")
            .to_typed()
            .expect("decodes");
    let answer = forwarded(
        &mut daemon,
        Some(reaching_back_to(3_000)),
        Method::EventsSubscribe,
        &EventsSubscribeParams {
            session_id: host.session_id,
            attachment_id: attached.attachment.attachment_id,
            streams: [EventStream::Output].into_iter().collect(),
            from_cursor: Nullable::null(),
        },
    )
    .await
    .expect("the device's subscription is answered");
    fits(&answer, FRAME);
    let first = answer
        .to_typed::<EventsSubscribeResult>()
        .expect("decodes")
        .agent_resources;
    let mut shown: Vec<PendingResourceId> = first
        .resources
        .iter()
        .map(|resource| resource.resource_id)
        .collect();
    let mut pages = 1;
    let mut after = first.continue_after.0;
    while let Some(after_resource_id) = after {
        let answer = forwarded(
            &mut daemon,
            Some(reaching_back_to(3_000)),
            Method::EventsSnapshot,
            &EventsSnapshotParams {
                session_id: host.session_id,
                agent_resources_from: Nullable::some(AgentResourceSnapshotContinuation {
                    snapshot_id: first.snapshot_id,
                    after_resource_id,
                }),
            },
        )
        .await
        .expect("a page the subscription began is read");
        fits(&answer, FRAME);
        let page = answer
            .to_typed::<EventsSnapshotResult>()
            .expect("decodes")
            .agent_resources;
        shown.extend(page.resources.iter().map(|resource| resource.resource_id));
        pages += 1;
        after = page.continue_after.0;
    }
    assert!(pages > 1, "the resources took more than one page");
    assert_eq!(shown.len(), late.len(), "each resource once: {shown:?}");
    assert_eq!(
        shown.into_iter().collect::<BTreeSet<_>>(),
        late,
        "every page is held to what the grant reaches"
    );

    let mut window = owner(&host, smallest()).await;
    let (seen, pages) = every_page(&mut window, &host, FRAME).await;
    assert!(pages > 1);
    assert_eq!(seen.len(), early.len() + late.len(), "each resource once");
    assert_eq!(
        seen.into_iter().collect::<BTreeSet<_>>(),
        early.union(&late).copied().collect(),
        "the owner is shown everything"
    );
}

/// A grant's history scope that reaches back to `lower_bound_ms` and not to the live screen.
fn without_the_live_screen(lower_bound_ms: u64) -> HistoryScope {
    HistoryScope {
        include_live_screen: false,
        ..reaching_back_to(lower_bound_ms)
    }
}

/// KR-REQ-13.11: what the launch surface says of the editor and of who holds the input is what the
/// live screen shows, so a paired device whose grant does not reach the screen is told neither, and
/// one that does is told which reason holds and who has the keys. The read is forwarded as the
/// daemon forwards a device's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_13_11_a_device_that_cannot_see_the_screen_is_told_neither_the_editor_nor_the_input()
{
    use kr_protocol::root::{
        LaunchEditor, LaunchInput, LaunchUnverified, ShellLaunchSurfaceParams,
        ShellLaunchSurfaceResult,
    };
    let host = host_in(ShellMode::Managed).await;
    let mut daemon = daemon(&host).await;
    let params = ShellLaunchSurfaceParams {
        session_id: host.session_id,
    };

    // A grant that reaches retained output from a time on, or from the beginning, and not the
    // live screen, is told neither.
    for lower_bound_ms in [3_000, 0] {
        let blind: ShellLaunchSurfaceResult = forwarded(
            &mut daemon,
            Some(without_the_live_screen(lower_bound_ms)),
            Method::ShellLaunchSurface,
            &params,
        )
        .await
        .expect("the read is answered")
        .to_typed()
        .expect("decodes");
        assert_eq!(
            blind.editor,
            LaunchEditor::Unverified {
                reason: LaunchUnverified::NotShown
            },
            "a grant from {lower_bound_ms} ms without the live screen"
        );
        assert_eq!(blind.input, LaunchInput::Withheld);
    }

    let seeing: ShellLaunchSurfaceResult = forwarded(
        &mut daemon,
        Some(reaching_back_to(3_000)),
        Method::ShellLaunchSurface,
        &params,
    )
    .await
    .expect("the read is answered")
    .to_typed()
    .expect("decodes");
    assert_eq!(
        seeing.editor,
        LaunchEditor::Unverified {
            reason: LaunchUnverified::NotAtPrompt
        },
        "a device that sees the screen is told which reason holds"
    );
    assert_eq!(seeing.input, LaunchInput::Free);
}

/// One question of a wait, asked as the local owner asks it.
async fn wait_question(
    client: &mut LocalClient,
    host: &Host,
    wait_id: kr_protocol::ids::CommandWaitId,
    serial: Option<u64>,
) -> kr_protocol::session_command_result::SessionCommandResultResult {
    within(
        "the worker's answer",
        client.request(
            Method::SessionCommandResult,
            &kr_protocol::session_command_result::SessionCommandResultParams {
                session_id: host.session_id,
                wait_id,
                serial: Nullable(serial.map(U64::new)),
            },
        ),
    )
    .await
    .expect("the call reaches the worker")
    .expect("the worker answers")
    .to_typed()
    .expect("decodes")
}

/// The block the shell reports for the line accepted at `generation`: running when `ended` is
/// none, and ended with its status and how long it ran otherwise.
fn command_block(
    host: &Host,
    generation: u64,
    ended: Option<(u64, u64)>,
) -> kr_protocol::root::RootCommandBlockParams {
    kr_protocol::root::RootCommandBlockParams {
        session_id: host.session_id,
        prompt_generation: kr_protocol::root::PromptGeneration::new(generation),
        command: "make test".to_owned(),
        started_at_ms: TimestampMs::new(1_700_000_000_000),
        duration_ms: Nullable(ended.map(|(_, ran)| kr_protocol::scalars::DurationMs::new(ran))),
        exit_status: Nullable(ended.map(|(status, _)| U64::new(status))),
        cwd: "/work".to_owned(),
        cwd_revision: kr_protocol::root::CwdRevision::new(1),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_end_of_a_command_is_read_by_the_owner_through_one_binding() {
    use kr_protocol::session_command_result::{CommandResultState, SessionCommandResultResult};
    let host = host_in(ShellMode::Managed).await;
    let mut client = owner(&host, ReceiveLimits::default()).await;
    let wait = kr_protocol::ids::CommandWaitId::new(kr_ipc::new_uuid());

    let bound = wait_question(&mut client, &host, wait, None).await;
    assert_eq!(
        bound,
        SessionCommandResultResult::of(CommandResultState::NoneYet, 1),
        "a wait at rest is bound to the next command"
    );
    host.runtime
        .session()
        .feed_command_block(command_block(&host, 3, None));
    assert_eq!(
        wait_question(&mut client, &host, wait, Some(1)).await,
        SessionCommandResultResult::of(CommandResultState::Running, 1)
    );
    host.runtime
        .session()
        .feed_command_block(command_block(&host, 3, Some((7, 4_200))));
    let ended = wait_question(&mut client, &host, wait, Some(1)).await;
    assert_eq!(ended.state, CommandResultState::Ended);
    let held = |member: Option<&U64>| member.map(|value| value.get());
    assert_eq!(held(ended.exit_status.as_ref()), Some(7));
    assert_eq!(
        ended.duration_ms.as_ref().map(|duration| duration.get()),
        Some(4_200)
    );
    assert_eq!(
        ended.started_at_ms.as_ref().map(|at| at.get()),
        Some(1_700_000_000_000)
    );
    assert_eq!(
        ended.ended_at_ms.as_ref().map(|at| at.get()),
        Some(1_700_000_004_200),
        "the end is the start plus the duration"
    );
    assert_eq!(
        wait_question(&mut client, &host, wait, None).await,
        ended,
        "a repeat of the first question returns the first binding"
    );
    let other = kr_protocol::ids::CommandWaitId::new(kr_ipc::new_uuid());
    assert_eq!(
        wait_question(&mut client, &host, other, None).await,
        SessionCommandResultResult::of(CommandResultState::NoneYet, 2),
        "another wait binds to the command after the one that ended"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_without_a_managed_shell_answers_no_integration() {
    use kr_protocol::session_command_result::{CommandResultState, SessionCommandResultResult};
    let host = host().await;
    let mut client = owner(&host, ReceiveLimits::default()).await;
    let wait = kr_protocol::ids::CommandWaitId::new(kr_ipc::new_uuid());
    assert_eq!(
        wait_question(&mut client, &host, wait, None).await,
        SessionCommandResultResult::only(CommandResultState::NoIntegration)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn privacy_mode_answers_gone_binds_nothing_and_a_bound_wait_stays_gone() {
    use kr_protocol::session_command_result::{CommandResultState, SessionCommandResultResult};
    use kr_worker::privacy::PrivacyGeneration;
    let host = host_in(ShellMode::Managed).await;
    let mut client = owner(&host, ReceiveLimits::default()).await;
    let gone = SessionCommandResultResult::only(CommandResultState::Gone);
    let bound_before = kr_protocol::ids::CommandWaitId::new(kr_ipc::new_uuid());
    host.runtime
        .session()
        .feed_command_block(command_block(&host, 1, None));
    assert_eq!(
        wait_question(&mut client, &host, bound_before, None)
            .await
            .state,
        CommandResultState::Running
    );

    host.runtime
        .session()
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("enables");
    assert_eq!(
        wait_question(&mut client, &host, bound_before, Some(1)).await,
        gone
    );
    let during = kr_protocol::ids::CommandWaitId::new(kr_ipc::new_uuid());
    assert_eq!(wait_question(&mut client, &host, during, None).await, gone);

    host.runtime
        .session()
        .disable_privacy(PrivacyGeneration::new(2))
        .expect("disables");
    assert_eq!(
        wait_question(&mut client, &host, bound_before, Some(1)).await,
        gone,
        "the command's record was removed, and the wait is not bound again"
    );
    assert_eq!(
        wait_question(&mut client, &host, during, None).await,
        gone,
        "a wait that asked under privacy mode is not bound to a later command"
    );

    // A privacy period that starts when no command runs and none is left out: a question under it
    // binds to nothing either, and so does not read the next command as its own.
    host.runtime
        .session()
        .feed_command_block(command_block(&host, 2, None));
    host.runtime
        .session()
        .feed_command_block(command_block(&host, 2, Some((0, 50))));
    host.runtime
        .session()
        .enable_privacy(PrivacyGeneration::new(3), &mut [])
        .expect("enables again");
    let at_rest = kr_protocol::ids::CommandWaitId::new(kr_ipc::new_uuid());
    assert_eq!(
        wait_question(&mut client, &host, at_rest, None).await,
        gone,
        "a question that asks under privacy mode with no command running binds to nothing"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_the_daemon_forwards_is_not_served_the_end_of_a_command() {
    let host = host_in(ShellMode::Managed).await;
    let mut daemon = daemon(&host).await;
    let params = kr_protocol::session_command_result::SessionCommandResultParams {
        session_id: host.session_id,
        wait_id: kr_protocol::ids::CommandWaitId::new(kr_ipc::new_uuid()),
        serial: Nullable::null(),
    };
    forwarded(
        &mut daemon,
        Some(reaching_back_to(0)),
        Method::SessionCommandResult,
        &params,
    )
    .await
    .expect_err("the table gives a paired device no such read");
}

/// A local caller that acts under a grant is answered by what its grant's history reaches: from the
/// start of the session it is bound like the owner, and a grant that reaches back only to a later
/// moment, or to none, is answered `gone` with no serial and nothing of the state of the commands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_local_caller_under_a_grant_is_served_only_when_its_history_reaches_the_start() {
    use kr_protocol::session_command_result::{
        CommandResultState, SessionCommandResultParams, SessionCommandResultResult,
    };
    let host = host_in(ShellMode::Managed).await;
    let mut daemon = daemon(&host).await;
    host.runtime
        .session()
        .feed_command_block(command_block(&host, 1, None));
    let grantee = ActorEnvelope {
        ingress: ActorIngress::LocalIpc,
        device_id: Nullable::null(),
        ..device()
    };
    let from_its_own_start = HistoryScope {
        lower_bound_ms: Nullable::null(),
        ..reaching_back_to(0)
    };
    for (what, scope, expected) in [
        (
            "a grant from the start of the session",
            reaching_back_to(0),
            SessionCommandResultResult::of(CommandResultState::Running, 1),
        ),
        (
            "a grant from a later moment",
            reaching_back_to(3_000),
            SessionCommandResultResult::only(CommandResultState::Gone),
        ),
        (
            "a grant from its own start",
            from_its_own_start,
            SessionCommandResultResult::only(CommandResultState::Gone),
        ),
    ] {
        let params = SessionCommandResultParams {
            session_id: host.session_id,
            wait_id: kr_protocol::ids::CommandWaitId::new(kr_ipc::new_uuid()),
            serial: Nullable::null(),
        };
        let answer: SessionCommandResultResult = forwarded_as(
            &mut daemon,
            grantee.clone(),
            Some(scope),
            Method::SessionCommandResult,
            &params,
        )
        .await
        .expect("the worker answers")
        .to_typed()
        .expect("decodes");
        assert_eq!(answer, expected, "{what}");
    }
}

/// A session that closes ends the wait: the worker says `closed` for as long as it answers, to a
/// wait that was bound before the close and to a question that would bind a new one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_that_closes_is_answered_closed_while_its_worker_still_answers() {
    use kr_protocol::session_command_result::{CommandResultState, SessionCommandResultResult};
    let host = host_in(ShellMode::Managed).await;
    let mut before = owner(&host, ReceiveLimits::default()).await;
    let wait = kr_protocol::ids::CommandWaitId::new(kr_ipc::new_uuid());
    host.runtime
        .session()
        .feed_command_block(command_block(&host, 1, None));
    assert_eq!(
        wait_question(&mut before, &host, wait, None).await,
        SessionCommandResultResult::of(CommandResultState::Running, 1)
    );

    {
        let mut session = host.runtime.session();
        session.begin_close(kr_protocol::session::ClosureReason::CloseRequested);
        session.finish_close();
        assert_eq!(
            session.state(),
            kr_protocol::session::SessionState::Closed,
            "the session is closed and its worker is still serving"
        );
    }
    let closed = SessionCommandResultResult::only(CommandResultState::Closed);
    let mut after = owner(&host, ReceiveLimits::default()).await;
    assert_eq!(
        wait_question(&mut after, &host, wait, Some(1)).await,
        closed,
        "a wait bound before the close is told the session closed"
    );
    let later = kr_protocol::ids::CommandWaitId::new(kr_ipc::new_uuid());
    assert_eq!(
        wait_question(&mut after, &host, later, None).await,
        closed,
        "a question after the close binds nothing"
    );
}

/// An answer given while a privacy transition is raised does not leave: the worker says `gone`,
/// and the wait goes on from the same serial once the transition has settled, because nothing was
/// removed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_is_gone_while_a_privacy_transition_is_raised() {
    use kr_protocol::session_command_result::{CommandResultState, SessionCommandResultResult};
    let host = host_in(ShellMode::Managed).await;
    let mut client = owner(&host, ReceiveLimits::default()).await;
    let wait = kr_protocol::ids::CommandWaitId::new(kr_ipc::new_uuid());
    host.runtime
        .session()
        .feed_command_block(command_block(&host, 1, None));
    let running = SessionCommandResultResult::of(CommandResultState::Running, 1);
    assert_eq!(wait_question(&mut client, &host, wait, None).await, running);

    let transition = within(
        "the transition is raised",
        host.service.raise_privacy_transition(),
    )
    .await;
    assert!(
        host.service.attention_transition_raised(),
        "a transition is raised"
    );
    assert_eq!(
        wait_question(&mut client, &host, wait, Some(1)).await,
        SessionCommandResultResult::only(CommandResultState::Gone),
        "an answer made while a transition is raised does not leave"
    );
    within("the transition settles", transition.settle()).await;
    assert!(
        !host.service.attention_transition_raised(),
        "the transition settled"
    );
    assert_eq!(
        wait_question(&mut client, &host, wait, Some(1)).await,
        running
    );
}

/// An answer is made under the fence's lease: a privacy transition that is raised after the answer
/// was made does not let its commit proceed until the lease has ended. The lease does not cover
/// the writing of the answer's bytes, so this case asserts the order of the commit and the lease
/// alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_privacy_transition_raised_after_an_answer_waits_for_the_answers_lease() {
    use kr_protocol::session_command_result::{CommandResultState, SessionCommandResultResult};
    let host = host_in(ShellMode::Managed).await;
    let mut client = owner(&host, ReceiveLimits::default()).await;
    let wait = kr_protocol::ids::CommandWaitId::new(kr_ipc::new_uuid());
    host.runtime
        .session()
        .feed_command_block(command_block(&host, 1, None));
    assert_eq!(
        wait_question(&mut client, &host, wait, None).await,
        SessionCommandResultResult::of(CommandResultState::Running, 1)
    );

    // No daemon is on the attention connection here, so a commit waits the fence's own time for an
    // acknowledgement whatever the leases are, and a commit that is still waiting after a second
    // shows nothing of the lease. The lease of the answer lasts five seconds, so a commit that
    // waits for it comes out after more than the wait for an acknowledgement and two seconds
    // besides; one that does not wait for it comes out at the wait for an acknowledgement.
    let began = std::time::Instant::now();
    let transition = within(
        "the lease ends and the transition is raised",
        host.service.raise_privacy_transition(),
    )
    .await;
    let waited = began.elapsed();
    let acknowledgement = kr_worker::attention_fence::ATTENTION_BARRIER_WAIT;
    assert!(
        waited > acknowledgement + std::time::Duration::from_millis(2_000),
        "the commit waits for the lease of the answer that left, past the wait for an \
         acknowledgement of {acknowledgement:?}: {waited:?}"
    );
    within("the transition settles", transition.settle()).await;
}

/// Holds the session on a thread of its own until the returned end is dropped or sent to.
fn hold_the_session(host: &Host) -> (std::thread::JoinHandle<()>, std::sync::mpsc::Sender<()>) {
    let runtime = Arc::clone(&host.runtime);
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let (held, taken) = std::sync::mpsc::channel::<()>();
    let thread = std::thread::spawn(move || {
        let _session = runtime.session();
        let _ = held.send(());
        let _ = wait.recv();
    });
    taken
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("the session is held");
    (thread, release)
}

/// Holds the attention fence's lock on a thread of its own for `time`, and returns once it holds it.
fn hold_the_fence_for(host: &Host, time: std::time::Duration) -> std::thread::JoinHandle<()> {
    let service = Arc::clone(&host.service);
    let (held, taken) = std::sync::mpsc::channel::<()>();
    let thread = std::thread::spawn(move || {
        let fence = service.hold_the_attention_fence_for_tests();
        let _ = held.send(());
        std::thread::sleep(time);
        drop(fence);
    });
    taken
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("the fence is held");
    thread
}

/// The longest that [`hold_the_fence_until_let_go`] holds the fence's lock when nothing lets go of
/// it: a worker whose question waits for the lock without a bound is let go of by this, and fails
/// the case's assertions after it.
const FENCE_HOLD_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Holds the attention fence's lock on a thread of its own until the returned end is sent to or
/// dropped, and for [`FENCE_HOLD_LIMIT`] at most, and returns once it holds it. The hold ends with
/// the case's word and not with a clock the case's set-up shares, so a case that asks whether the
/// thread has ended reads an order of events and not a time.
fn hold_the_fence_until_let_go(
    host: &Host,
) -> (std::thread::JoinHandle<()>, std::sync::mpsc::Sender<()>) {
    let service = Arc::clone(&host.service);
    let (let_go, wait) = std::sync::mpsc::channel::<()>();
    let (held, taken) = std::sync::mpsc::channel::<()>();
    let thread = std::thread::spawn(move || {
        let fence = service.hold_the_attention_fence_for_tests();
        let _ = held.send(());
        let _ = wait.recv_timeout(FENCE_HOLD_LIMIT);
        drop(fence);
    });
    taken
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("the fence is held");
    (thread, let_go)
}

/// One question of a wait as the local owner asks it, with the worker's refusal as it came.
async fn wait_asked(
    client: &mut LocalClient,
    host: &Host,
    wait_id: kr_protocol::ids::CommandWaitId,
    serial: Option<u64>,
) -> Result<kr_protocol::session_command_result::SessionCommandResultResult, ProtocolError> {
    within(
        "the worker's answer",
        client.request(
            Method::SessionCommandResult,
            &kr_protocol::session_command_result::SessionCommandResultParams {
                session_id: host.session_id,
                wait_id,
                serial: Nullable(serial.map(U64::new)),
            },
        ),
    )
    .await
    .expect("the call reaches the worker")
    .map(|value| value.to_typed().expect("decodes"))
}

/// Connects owners until the worker serves `total` connections, and says so. It opens no more
/// connections than the worker admits: a worker whose count does not rise fails the case at that
/// limit and does not take every descriptor of the test program.
async fn serve_connections(host: &Host, held: &mut Vec<LocalClient>, total: usize) {
    let limit = kr_worker::service::MAX_CONNECTIONS;
    assert!(
        total <= limit,
        "the case asks for no more than the worker admits"
    );
    while host.service.connections_held_for_tests() < total {
        assert!(
            held.len() < limit,
            "the worker's count of connections rises as the case connects: {} held by the case, \
             {} counted, {total} asked for",
            held.len(),
            host.service.connections_held_for_tests()
        );
        held.push(owner(host, ReceiveLimits::default()).await);
    }
    assert_eq!(
        host.service.connections_held_for_tests(),
        total,
        "the worker serves the connections the case holds, the asking one among them"
    );
}

/// Above half of its connections a worker refuses a question that would bind a wait, with the
/// refusal of an unavailable resource, before it takes the session. A wait that is bound goes on at
/// any count, and a caller without the right is told `gone` and nothing of the load.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn above_half_its_connections_a_worker_refuses_a_new_wait_and_goes_on_with_a_bound_one() {
    use kr_protocol::error::ErrorCode;
    use kr_protocol::session_command_result::{
        CommandResultState, SessionCommandResultParams, SessionCommandResultResult,
    };
    let limit = kr_worker::service::MAX_CONNECTIONS / 2;
    let host = host_in(ShellMode::Managed).await;
    let mut client = owner(&host, ReceiveLimits::default()).await;
    let mut daemon = daemon(&host).await;
    host.runtime
        .session()
        .feed_command_block(command_block(&host, 1, None));
    let running = SessionCommandResultResult::of(CommandResultState::Running, 1);
    let new_wait = || kr_protocol::ids::CommandWaitId::new(kr_ipc::new_uuid());
    let mut others = Vec::new();

    // At the limit, the asking connection and the daemon's among them: a new wait is bound.
    serve_connections(&host, &mut others, limit).await;
    let bound = new_wait();
    let at_the_limit = wait_asked(&mut client, &host, bound, None).await;
    assert_eq!(
        at_the_limit.as_ref().ok(),
        Some(&running),
        "a wait is bound at the limit, the count being the limit and not above it: {at_the_limit:?}"
    );

    // One connection above it: a question that would bind a wait is refused, and the refusal
    // comes before the session is taken, so a session that is held does not make it `busy`.
    serve_connections(&host, &mut others, limit + 1).await;
    let (holder, release) = hold_the_session(&host);
    let refused = wait_asked(&mut client, &host, new_wait(), None).await;
    drop(release);
    holder.join().expect("the holder ends");
    let Err(refusal) = refused else {
        panic!("a new wait is refused above the limit: {refused:?}");
    };
    assert_eq!(refusal.code, ErrorCode::ResourceUnavailable);

    // The wait bound at the limit is answered above it, and so is its repeat's twin: a question
    // that names the serial.
    let continued = wait_asked(&mut client, &host, bound, Some(1)).await;
    assert_eq!(
        continued.as_ref().ok(),
        Some(&running),
        "a wait that is bound goes on above the limit: {continued:?}"
    );

    // A caller without the right is told `gone`, as at any count, and nothing of the load.
    let params = SessionCommandResultParams {
        session_id: host.session_id,
        wait_id: new_wait(),
        serial: Nullable::null(),
    };
    let grantee = ActorEnvelope {
        ingress: ActorIngress::LocalIpc,
        device_id: Nullable::null(),
        ..device()
    };
    let told = forwarded_as(
        &mut daemon,
        grantee,
        Some(reaching_back_to(3_000)),
        Method::SessionCommandResult,
        &params,
    )
    .await;
    assert!(
        told.is_ok(),
        "a caller without the right is told `gone` at any count, and nothing of the load: {:?}",
        told.as_ref().err()
    );
    let told: SessionCommandResultResult = told.expect("is answered").to_typed().expect("decodes");
    assert_eq!(
        told,
        SessionCommandResultResult::only(CommandResultState::Gone)
    );
}

/// A question that finds the fence's lock held waits for it no longer than the one deadline of the
/// question, and answers `busy`: nothing was decided, its thread is free afterwards, and the next
/// question is answered.
///
/// The lock is held until the case lets go of it and not for a time, so the answer is read against
/// an order of events: it came while the lock was held, after the whole of the question's bound.
/// How long the question took past its bound is the scheduler's, and no assertion reads it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_question_is_busy_within_its_bound_while_the_fence_is_held_at_the_note() {
    use kr_protocol::session_command_result::{CommandResultState, SessionCommandResultResult};
    let host = host_in(ShellMode::Managed).await;
    let mut client = owner(&host, ReceiveLimits::default()).await;
    let wait = kr_protocol::ids::CommandWaitId::new(kr_ipc::new_uuid());
    host.runtime
        .session()
        .feed_command_block(command_block(&host, 1, None));

    let (held, let_go) = hold_the_fence_until_let_go(&host);
    let started = std::time::Instant::now();
    let answer = wait_question(&mut client, &host, wait, None).await;
    let took = started.elapsed();
    let still_held = !held.is_finished();
    drop(let_go);
    held.join().expect("the holder ends");
    assert!(
        still_held,
        "the question gave up at its bound while the fence was held, and did not wait for it: \
         {took:?}"
    );
    assert_eq!(
        answer,
        SessionCommandResultResult::only(CommandResultState::Busy)
    );
    assert!(
        took >= kr_worker::published::TAKE_BOUND,
        "the question waited for the fence for the whole of its bound of {:?} and no less: \
         {took:?}",
        kr_worker::published::TAKE_BOUND
    );
    assert_eq!(
        wait_question(&mut client, &host, wait, None).await,
        SessionCommandResultResult::of(CommandResultState::Running, 1),
        "the thread of the question is free, and the wait is answered"
    );
}

/// The fence is free when the question notes it and held when the question comes to lease the
/// answer: the question is `busy`, and it is not read as a fence that did not move, a lease that
/// was taken, or a transition that overtook the answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_question_is_busy_when_the_fence_is_held_at_its_lease() {
    use kr_protocol::session_command_result::{CommandResultState, SessionCommandResultResult};
    let host = host_in(ShellMode::Managed).await;
    let mut client = owner(&host, ReceiveLimits::default()).await;
    let wait = kr_protocol::ids::CommandWaitId::new(kr_ipc::new_uuid());
    host.runtime
        .session()
        .feed_command_block(command_block(&host, 1, None));

    let (arrived, go) = host.service.pause_a_command_result_before_its_lease();
    let question = wait_question(&mut client, &host, wait, None);
    let steps = async {
        within("the question arrives at its lease", arrived)
            .await
            .expect("the question arrives");
        let held = hold_the_fence_for(&host, std::time::Duration::from_secs(3));
        go.send(()).expect("lets the question go");
        held
    };
    let started = std::time::Instant::now();
    let (answer, held) = tokio::join!(question, steps);
    let took = started.elapsed();
    // The hold of three seconds started when the question stood at its stop, so it is the order of
    // events that is asserted: the answer came while the fence was still held, and not before the
    // question's own bound was spent.
    let still_held = !held.is_finished();
    assert_eq!(
        answer,
        SessionCommandResultResult::only(CommandResultState::Busy)
    );
    assert!(
        still_held,
        "the question gave up at its bound while the fence was held: {took:?}"
    );
    assert!(
        took >= kr_worker::published::TAKE_BOUND,
        "the question waited for the lease for the whole of its bound of {:?}: {took:?}",
        kr_worker::published::TAKE_BOUND
    );
    held.join().expect("the holder ends");
    assert_eq!(
        wait_question(&mut client, &host, wait, None).await,
        SessionCommandResultResult::of(CommandResultState::Running, 1),
        "the wait was bound by the first question, and its repeat is answered"
    );
}

/// The waits of one question share one deadline: the fence is held for most of the bound and the
/// session for all of it, and the question is `busy` at the bound and not at the sum of two.
///
/// The session is held first, and the fence's hold of 200 ms starts as the last act before the
/// question, so that nothing of the set-up is spent from it: a question that waits for the session
/// with a bound of its own begins that wait when the fence lets go, and ends at 450 ms. The case
/// asserts the whole bound as a least time, which no delay of the scheduler can fail, and 350 ms as
/// the most: 100 ms of the scheduler's delay either way. The product has no stop before the
/// fence's note that the hold could start from.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_waits_of_one_question_share_one_deadline() {
    use kr_protocol::session_command_result::{CommandResultState, SessionCommandResultResult};
    let host = host_in(ShellMode::Managed).await;
    let mut client = owner(&host, ReceiveLimits::default()).await;
    let wait = kr_protocol::ids::CommandWaitId::new(kr_ipc::new_uuid());
    host.runtime
        .session()
        .feed_command_block(command_block(&host, 1, None));

    let (holder, release) = hold_the_session(&host);
    let fence = hold_the_fence_for(&host, std::time::Duration::from_millis(200));
    let started = std::time::Instant::now();
    let answer = wait_question(&mut client, &host, wait, None).await;
    let took = started.elapsed();
    drop(release);
    holder.join().expect("the holder ends");
    fence.join().expect("the fence holder ends");
    assert_eq!(
        answer,
        SessionCommandResultResult::only(CommandResultState::Busy)
    );
    assert!(
        took >= kr_worker::published::TAKE_BOUND,
        "the question waited the whole of its bound of {:?}: {took:?}",
        kr_worker::published::TAKE_BOUND
    );
    assert!(
        took < std::time::Duration::from_millis(350),
        "the fence's wait and the session's wait are one bound of 250 ms, not two: {took:?}"
    );
}

/// The session as its owner sees it: the cursor its events have reached and who is attached.
async fn snapshot_of(
    client: &mut LocalClient,
    host: &Host,
) -> kr_protocol::recovery::EventsSnapshotResult {
    within(
        "the snapshot",
        client.request(
            Method::EventsSnapshot,
            &kr_protocol::recovery::EventsSnapshotParams {
                session_id: host.session_id,
                agent_resources_from: Nullable::null(),
            },
        ),
    )
    .await
    .expect("the call reaches the worker")
    .expect("the worker answers")
    .to_typed()
    .expect("decodes")
}

/// Asking how a command ended leaves nothing in the session: no attachment is made, and the
/// cursor of the session's events does not move, however many questions are asked and however many
/// waits are bound.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn asking_how_a_command_ended_makes_no_attachment_and_moves_no_event() {
    use kr_protocol::session_command_result::CommandResultState;
    let host = host_in(ShellMode::Managed).await;
    let mut client = owner(&host, ReceiveLimits::default()).await;
    let first = kr_protocol::ids::CommandWaitId::new(kr_ipc::new_uuid());
    assert_eq!(
        wait_question(&mut client, &host, first, None).await.state,
        CommandResultState::NoneYet
    );
    host.runtime
        .session()
        .feed_command_block(command_block(&host, 1, None));
    host.runtime
        .session()
        .feed_command_block(command_block(&host, 1, Some((0, 10))));

    let before = snapshot_of(&mut client, &host).await;
    for _ in 0..3 {
        assert_eq!(
            wait_question(&mut client, &host, first, Some(1))
                .await
                .state,
            CommandResultState::Ended
        );
    }
    let another = kr_protocol::ids::CommandWaitId::new(kr_ipc::new_uuid());
    assert_eq!(
        wait_question(&mut client, &host, another, None).await.state,
        CommandResultState::NoneYet
    );
    let after = snapshot_of(&mut client, &host).await;
    assert!(
        before.attachments.is_empty() && after.attachments.is_empty(),
        "no attachment was made"
    );
    assert_eq!(
        before.cursor, after.cursor,
        "the questions moved no event of the session"
    );
}
