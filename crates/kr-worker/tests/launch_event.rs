//! The launch surface against a real worker: what a read says while a connection's attachment list
//! is held, and what the stream of events says as the editor and the input move.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use kr_ipc::client::{BoundLink, LocalClient};
use kr_ipc::endpoint::Listener;
use kr_ipc::verify::{ControllerIdentity, WorkerIdentity};
use kr_protocol::actor::{ActorEnvelope, ActorIngress};
use kr_protocol::attachment::{
    AttachMode, AttachmentCapability, SessionAttachParams, SessionAttachResult, SessionDetachParams,
};
use kr_protocol::envelope::{
    ActionTarget, ControlFrame, MutationRequest, Outcome, ParamsValue, Request,
};
use kr_protocol::error::ProtocolError;
use kr_protocol::grant::HistoryScope;
use kr_protocol::hello::PROTOCOL_VERSION;
use kr_protocol::identity::{BootIdentity, DesktopBinding, WorkerProfile};
use kr_protocol::ids::{
    ActionId, ActionWindowId, ActorId, AttachmentId, AuthorityRevision, BuildId, ConnectionId,
    ControllerGeneration, DeviceId, GrantId, InputLeaseEpoch, InputSequence, RequestId,
    SessionEpoch, SessionId,
};
use kr_protocol::input::{
    InputAcquireParams, InputContent, InputReleaseParams, InputWriteParams, InputWriteResult,
};
use kr_protocol::local::{
    ControllerConnectionRole, ForwardedMutation, ForwardedRequest, LocalClientKind,
};
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::recovery::{EventStream, EventsSubscribeParams};
use kr_protocol::rights::ActionRight;
use kr_protocol::root::{
    CwdRevision, EditorBufferRevision, EditorKeymap, EditorState, FenceAcknowledgement,
    KeyQueueSnapshot, LAUNCH_SURFACE_CHANGED_EVENT, LaunchEditor, LaunchInput,
    LaunchSurfaceChanged, LaunchUnverified, PendingReaderInput, PromptGeneration, QueueDrainReport,
    ReaderContext, ReaderRevision, RootEditorEnterParams, RootEditorFenceResult,
    ShellLaunchSurfaceParams, ShellLaunchSurfaceResult,
};
use kr_protocol::scalars::{Bytes, CanonicalSet, Nullable, TimestampMs, U64, Uuid};
use kr_protocol::session::{Dimensions, DisplayNumber, ShellMode};
use kr_shell_integration::contract::events::{BridgeEvent, HooksActivated};
use kr_shell_integration::contract::fence::LeaseView;
use kr_shell_integration::contract::qualification::ShellKind;
use kr_shell_integration::contract::requests::{BridgeAnswer, WorkerRequest};
use kr_worker::fence::{FenceDriver, Outbound, Step};
use kr_worker::pty::ShellCommand;
use kr_worker::runtime::SessionRuntime;
use kr_worker::service::{ServiceBinding, WorkerService};
use kr_worker::session::{Session, SessionConfig};

mod common;

/// How long a case waits for something that is meant to happen.
const BOUND: Duration = Duration::from_secs(20);

fn build() -> BuildId {
    BuildId::new("kr-launch-event/0").expect("a build identifier")
}

/// A managed session with the root editor's fence machine registered and qualified without a
/// bridge, behind a worker service that serves its endpoint.
struct Hosted {
    service: Arc<WorkerService>,
    runtime: Arc<SessionRuntime>,
    session_id: SessionId,
    environment_id: kr_protocol::ids::EnvironmentId,
    endpoint: kr_ipc::paths::Endpoint,
    controller: Arc<ControllerIdentity>,
    boot: BootIdentity,
    // Declared last: the directory is removed after every field above has let go of its files.
    _temp: kr_ipc::testing::TempHost,
}

impl Hosted {
    fn target(&self) -> ActionTarget {
        ActionTarget {
            environment_id: self.environment_id,
            session_id: Nullable::some(self.session_id),
            session_epoch: Nullable::some(SessionEpoch::V1),
            application_instance_id: Nullable::null(),
            agent_binding_revision: Nullable::null(),
        }
    }
}

async fn managed() -> Hosted {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
    let process = kr_ipc::identity::current_process_start_identity().expect("a process identity");
    let identity = Arc::new(
        WorkerIdentity::generate(
            session_id,
            SessionEpoch::V1,
            boot.clone(),
            process,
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
        shell: ShellCommand {
            program: "/bin/sh".to_owned(),
            arguments: vec![
                "-c".to_owned(),
                "stty raw -echo; printf '\\033[?2004hkr-ready.'; exec cat".to_owned(),
            ],
            cwd: "/".to_owned(),
            environment: vec![
                ("TERM".to_owned(), "xterm-256color".to_owned()),
                ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
                ("PS1".to_owned(), String::new()),
            ],
        },
        shell_mode: ShellMode::Managed,
        worker_profile: WorkerProfile::HeadlessUser,
        desktop: DesktopBinding::none(),
        dimensions: Dimensions::new(80, 24),
        journal_path: Some(environment.journal_database(session_id)),
        spool_directory: Some(environment.session_spool(session_id)),
        worker_endpoint: None,
        send_queue_bytes: 8 * 1024 * 1024,
        resident_bytes: 1024 * 1024,
        time: kr_worker::action::time::TimeSources::system(),
        launch_profile: kr_protocol::session::LaunchProfile::default(),
    };
    let mut session = Session::open(config).expect("opens the session");
    session.launch().expect("launches the shell");
    session.install_fence(FenceDriver::new(
        session_id,
        LeaseView::unheld(InputLeaseEpoch::new(0)),
        Arc::new(kr_transport::clock::ManualClock::new()),
    ));
    let mut driver = session.fence_mut().expect("a driver");
    assert!(driver.registered(ShellKind::Zsh, "zle-5.9"));
    let _ = driver.bridge_event(
        kr_protocol::ids::RequestId::new(1),
        &BridgeEvent::HooksActivated(HooksActivated {
            session_id,
            prompt_generation: kr_protocol::root::PromptGeneration::new(1),
            modules: Vec::new(),
        }),
    );
    assert!(driver.phase().reports_ready());
    drop(driver);
    let runtime = Arc::new(
        SessionRuntime::start(session, Arc::new(kr_ipc::clock::SystemSharedClock))
            .expect("starts the runtime"),
    );
    // The application has asked for bracketed paste, which is when the recogniser holds a prefix.
    common::produced(&runtime, b"kr-ready.").await;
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
                build_id: build(),
                journal_path: None,
            },
        )
        .expect("a worker service"),
    );
    tokio::spawn(Arc::clone(&service).serve(listener));
    Hosted {
        service,
        runtime,
        session_id,
        environment_id,
        endpoint,
        controller,
        boot,
        _temp: temp,
    }
}

/// Attaches a terminal and subscribes its stream. It may type when `input` is set.
async fn attached(hosted: &Hosted, input: bool) -> (LocalClient, AttachmentId) {
    let mut client = LocalClient::connect(&hosted.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    if input {
        requested.insert(AttachmentCapability::Input);
    }
    let attached: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            hosted.target(),
            &SessionAttachParams {
                session_id: hosted.session_id,
                mode: AttachMode::Terminal,
                claim_geometry: false,
                dimensions: Nullable::some(Dimensions::new(80, 24)),
                terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                requested,
            },
        )
        .await
        .expect("reaches the worker")
        .expect("attaches")
        .to_typed()
        .expect("decodes");
    let attachment_id = attached.attachment.attachment_id;
    let mut streams = CanonicalSet::new();
    streams.insert(EventStream::Output);
    client
        .request(
            Method::EventsSubscribe,
            &EventsSubscribeParams {
                session_id: hosted.session_id,
                attachment_id,
                streams,
                from_cursor: Nullable::null(),
            },
        )
        .await
        .expect("reaches the worker")
        .expect("subscribes");
    (client, attachment_id)
}

/// Takes the input lease for `attachment_id`, and returns its epoch.
async fn acquire(
    hosted: &Hosted,
    client: &mut LocalClient,
    attachment_id: AttachmentId,
) -> InputLeaseEpoch {
    let lease: kr_protocol::input::InputAcquireResult = client
        .mutate(
            Method::InputAcquire,
            ActionId::new(kr_ipc::new_uuid()),
            hosted.target(),
            &InputAcquireParams {
                session_id: hosted.session_id,
                attachment_id,
                expected_epoch: Nullable::null(),
            },
        )
        .await
        .expect("reaches the worker")
        .expect("acquires")
        .to_typed()
        .expect("decodes");
    lease.lease.epoch
}

/// Attaches a terminal that holds the input lease, and returns its client, identifier and epoch.
async fn controlling(hosted: &Hosted) -> (LocalClient, AttachmentId, InputLeaseEpoch) {
    let (mut client, attachment_id) = attached(hosted, true).await;
    let epoch = acquire(hosted, &mut client, attachment_id).await;
    (client, attachment_id, epoch)
}

/// Lets the input lease go.
async fn release(
    hosted: &Hosted,
    client: &mut LocalClient,
    attachment_id: AttachmentId,
    epoch: InputLeaseEpoch,
) {
    client
        .mutate(
            Method::InputRelease,
            ActionId::new(kr_ipc::new_uuid()),
            hosted.target(),
            &InputReleaseParams {
                session_id: hosted.session_id,
                attachment_id,
                epoch,
                after_input: None,
                fenced_report: false,
            },
        )
        .await
        .expect("reaches the worker")
        .expect("releases");
}

/// Ends the attachment, which releases the lease it holds.
async fn detach(hosted: &Hosted, client: &mut LocalClient, attachment_id: AttachmentId) {
    client
        .mutate(
            Method::SessionDetach,
            ActionId::new(kr_ipc::new_uuid()),
            hosted.target(),
            &SessionDetachParams {
                attachment_id: Nullable::some(attachment_id),
                line_token: Nullable::null(),
                after_input: None,
                fenced_report: false,
            },
        )
        .await
        .expect("reaches the worker")
        .expect("detaches");
}

/// The editor state the reader reports at an empty prompt.
fn an_empty_prompt() -> EditorState {
    EditorState {
        buffer_empty: true,
        buffer_revision: EditorBufferRevision::new(1),
        keymap: EditorKeymap::Emacs,
        pending: PendingReaderInput::NONE,
    }
}

/// Has the reader of the root editor enter prompt number `prompt` and acknowledge the fence the
/// worker asks it for, so that a fence stands behind the prompt. Someone has to hold the input
/// lease first, because the machine asks for a fence only when one does.
fn stand_a_prompt(hosted: &Hosted, prompt: u64) {
    let session_id = hosted.session_id;
    let mut asked = None;
    hosted
        .runtime
        .session()
        .stimulate_fence(|driver| {
            let effects = driver.bridge_event(
                kr_protocol::ids::RequestId::new(prompt + 1),
                &BridgeEvent::EditorEnter(RootEditorEnterParams {
                    session_id,
                    root_process: kr_ipc::identity::current_process_start_identity()
                        .expect("this process"),
                    prompt_generation: PromptGeneration::new(prompt),
                    reader_revision: ReaderRevision::new(prompt),
                    reader_context: ReaderContext::Primary,
                    editor: an_empty_prompt(),
                    cwd_revision: CwdRevision::new(1),
                }),
            );
            asked = effects.steps.iter().find_map(|step| match step {
                Step::Send(Outbound::Request(request)) => match request.as_ref() {
                    WorkerRequest::Fence(params) => Some(params.fence_id),
                    _ => None,
                },
                _ => None,
            });
            effects
        })
        .expect("the session has a fence machine");
    let fence_id = asked.expect("the reader was asked for a fence");
    hosted
        .runtime
        .session()
        .stimulate_fence(|driver| {
            driver.bridge_answer(&BridgeAnswer::Fence(RootEditorFenceResult::Acknowledged(
                FenceAcknowledgement {
                    fence_id,
                    reader_context: ReaderContext::Primary,
                    prompt_generation: PromptGeneration::new(prompt),
                    reader_revision: ReaderRevision::new(prompt),
                    queues: QueueDrainReport::CLEAR,
                    snapshot: KeyQueueSnapshot::drained(),
                    editor: an_empty_prompt(),
                    cwd_revision: CwdRevision::new(1),
                },
            )))
        })
        .expect("the session has a fence machine");
}

/// Writes `bytes` to the terminal as the holder of the lease.
async fn write(
    session_id: SessionId,
    client: &mut LocalClient,
    attachment_id: AttachmentId,
    epoch: InputLeaseEpoch,
    sequence: u64,
    bytes: &[u8],
) -> Result<InputWriteResult, String> {
    let params = InputWriteParams {
        session_id,
        attachment_id,
        epoch,
        sequence: InputSequence::new(sequence),
        input: InputContent::Bytes {
            bytes: Bytes::new(bytes.to_vec()),
        },
    };
    client
        .request(Method::InputWrite, &params)
        .await
        .map_err(|error| format!("the write did not reach the worker: {error}"))?
        .map_err(|error| format!("the write was refused: {}", error.message))?
        .to_typed()
        .map_err(|error| format!("the answer did not decode: {error}"))
}

/// Asks the worker for the launch surface over `client`.
async fn surface_over(client: &mut LocalClient, session_id: SessionId) -> ShellLaunchSurfaceResult {
    client
        .request(
            Method::ShellLaunchSurface,
            &ShellLaunchSurfaceParams { session_id },
        )
        .await
        .expect("reaches the worker")
        .expect("reads")
        .to_typed()
        .expect("decodes")
}

/// Returns the launch event a frame carries, and nothing for any other frame.
fn launch_event_of(frame: ControlFrame) -> Option<LaunchSurfaceChanged> {
    match frame {
        ControlFrame::Notification(notification)
            if notification.event_type.as_str() == LAUNCH_SURFACE_CHANGED_EVENT =>
        {
            Some(
                notification
                    .payload
                    .to_typed()
                    .expect("a launch event decodes"),
            )
        }
        _ => None,
    }
}

/// Reads what the stream is sent until a launch event that `wanted` accepts arrives, and returns it
/// with how many frames came before it. `what` is what the case says when none arrives.
async fn launch_event_where(
    client: &mut LocalClient,
    wanted: impl Fn(&LaunchSurfaceChanged) -> bool,
    what: &str,
) -> (LaunchSurfaceChanged, usize) {
    let deadline = tokio::time::Instant::now() + BOUND;
    let mut before = 0;
    loop {
        let frame = tokio::time::timeout_at(deadline, client.recv())
            .await
            .unwrap_or_else(|_| panic!("{what}"))
            .expect("the stream is open");
        match launch_event_of(frame) {
            Some(event) if wanted(&event) => return (event, before),
            _ => before += 1,
        }
    }
}

/// Reads the stream until the next launch event, whatever it says.
async fn next_launch_event(client: &mut LocalClient, what: &str) -> (LaunchSurfaceChanged, usize) {
    launch_event_where(client, |_| true, what).await
}

/// Asks for the launch surface, and returns the answer with the launch events the connection was
/// sent before it. A frame written to a connection before an answer is read with that answer, so
/// an event that was owed to the connection by then is among them.
async fn surface_and_events_before_it(
    client: &mut LocalClient,
    session_id: SessionId,
) -> (ShellLaunchSurfaceResult, Vec<LaunchSurfaceChanged>) {
    let surface = surface_over(client, session_id).await;
    let mut events = Vec::new();
    while let Some(frame) = client.take_held() {
        events.extend(launch_event_of(frame));
    }
    (surface, events)
}

/// Whether an event says what a read says.
fn says(surface: &ShellLaunchSurfaceResult, event: &LaunchSurfaceChanged) -> bool {
    surface.session_id == event.session_id
        && surface.editor == event.editor
        && surface.input == event.input
}

/// Reads the stream until an event that `wanted` accepts, then reads the surface over the same
/// connection and checks that the two say the same, unless the connection was sent a newer event
/// in between, which the read is then held against.
async fn told_what_the_read_says(
    client: &mut LocalClient,
    session_id: SessionId,
    wanted: impl Fn(&LaunchSurfaceChanged) -> bool,
    what: &str,
) -> LaunchSurfaceChanged {
    let (event, _) = launch_event_where(client, wanted, what).await;
    let (surface, later) = surface_and_events_before_it(client, session_id).await;
    let newest = later.last().unwrap_or(&event);
    assert!(
        says(&surface, newest),
        "the event says {newest:?} and the read says {surface:?}"
    );
    event
}

/// Waits until no stream has built the launch surface for 200 ms, and returns how many builds there
/// have been. A change can leave one more build behind it, so a count is taken only when quiet.
async fn quiet_builds(hosted: &Hosted) -> usize {
    let mut builds = hosted.service.view_builds();
    let mut since = std::time::Instant::now();
    let deadline = since + BOUND;
    loop {
        tokio::time::sleep(Duration::from_millis(10)).await;
        let now = hosted.service.view_builds();
        if now != builds {
            builds = now;
            since = std::time::Instant::now();
        } else if since.elapsed() >= Duration::from_millis(200) {
            return builds;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the launch surface was still being built at the end of the bound"
        );
    }
}

/// The envelope the control daemon vouches for a paired device acting under a grant.
fn a_device() -> ActorEnvelope {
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

/// The history scope of a grant that reaches the session and leaves the live screen out.
fn a_scope_without_the_live_screen() -> HistoryScope {
    HistoryScope {
        lower_bound_ms: Nullable::some(TimestampMs::new(1)),
        include_live_screen: false,
        named_questions: CanonicalSet::new(),
        named_approvals: CanonicalSet::new(),
    }
}

/// A request identifier that no other request of the process uses.
fn next_request() -> RequestId {
    static NEXT: AtomicU64 = AtomicU64::new(1_000_000);
    RequestId::new(NEXT.fetch_add(1, Ordering::Relaxed))
}

/// A paired device, over the link the control daemon opens for it. The daemon forwards the
/// device's reads with the history scope of its grant, and that scope is what says whether the
/// device is shown the live screen.
struct Device {
    link: BoundLink,
    scope: HistoryScope,
    /// The launch events the device was sent while it waited for an answer.
    sent: VecDeque<LaunchSurfaceChanged>,
}

impl Device {
    async fn connect(hosted: &Hosted, scope: HistoryScope) -> Self {
        let mut link = BoundLink::connect(&hosted.endpoint, build())
            .await
            .expect("connects as the daemon");
        link.send(&ControlFrame::ControllerRole(
            ControllerConnectionRole::Proxy,
        ))
        .await
        .expect("declares the role");
        match link.recv().await.expect("the worker answers") {
            ControlFrame::ControllerRole(ControllerConnectionRole::Proxy) => {}
            other => panic!("the worker answered {other:?}"),
        }
        let identity = Arc::clone(&hosted.controller);
        let boot = hosted.boot.clone();
        link.present_generation(move |nonce| {
            identity
                .generation_token(ControllerGeneration::new(1), &boot, nonce)
                .map_err(kr_ipc::IpcError::from)
        })
        .await
        .expect("the worker accepts the generation");
        // What the daemon does before it forwards a device's mutation: the worker acknowledges the
        // revision the grant was validated at.
        common::announced_over_a_link_of_its_own(
            &hosted.endpoint,
            &hosted.controller,
            &hosted.boot,
            hosted.environment_id,
            1,
            1,
        )
        .await;
        Self {
            link,
            scope,
            sent: VecDeque::new(),
        }
    }

    /// Writes one frame and returns the worker's answer to it, keeping the launch events that
    /// arrive first.
    async fn call(
        &mut self,
        frame: ControlFrame,
        request_id: RequestId,
    ) -> Result<ParamsValue, ProtocolError> {
        tokio::time::timeout(BOUND, async {
            self.link.send(&frame).await.expect("writes the request");
            loop {
                match self.link.recv().await.expect("the worker answers") {
                    ControlFrame::Response(response) if response.request_id == request_id => {
                        return match response.outcome {
                            Outcome::Ok(value) => Ok(value),
                            Outcome::Error(error) => Err(error),
                        };
                    }
                    other => self.sent.extend(launch_event_of(other)),
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the worker answered the device within {BOUND:?}"))
    }

    /// Reads `method` as the daemon forwards it for the device, with the device's scope.
    async fn read<T: serde::Serialize>(
        &mut self,
        method: Method,
        params: &T,
    ) -> Result<ParamsValue, ProtocolError> {
        let request_id = next_request();
        let frame = ControlFrame::ForwardedRead(Box::new(ForwardedRequest {
            request: Request {
                request_id,
                method: method.into(),
                method_version: MethodVersion::V1,
                params: ParamsValue::from_typed(params).expect("encodes"),
            },
            actor: a_device(),
            authority_deadline_boot_ms: Nullable::some(U64::new(
                kr_ipc::clock::boot_elapsed_ms() + 30_000,
            )),
            history: Some(self.scope.clone()),
        }));
        self.call(frame, request_id).await
    }

    /// Attaches a terminal that watches, as the daemon forwards it for the device.
    async fn attach(&mut self, hosted: &Hosted) -> AttachmentId {
        let request_id = next_request();
        let mutation = MutationRequest {
            request_id,
            method: Method::SessionAttach.into(),
            method_version: MethodVersion::V1,
            action_id: ActionId::new(kr_ipc::new_uuid()),
            target: hosted.target(),
            params: ParamsValue::from_typed(&SessionAttachParams {
                session_id: hosted.session_id,
                mode: AttachMode::Terminal,
                claim_geometry: false,
                dimensions: Nullable::some(Dimensions::new(80, 24)),
                terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                requested: [AttachmentCapability::ObserveTerminal]
                    .into_iter()
                    .collect(),
            })
            .expect("encodes"),
            grant_id: Nullable::null(),
            expected: ParamsValue::empty(),
            action_window_id: ActionWindowId::new("forwarded").expect("a window identifier"),
            requested_ttl_ms: kr_protocol::limits::DEFAULT_MUTATION_TTL,
        };
        let frame = ControlFrame::Forwarded(Box::new(ForwardedMutation {
            mutation,
            actor: a_device(),
            grant_rights: [ActionRight::SessionView].into_iter().collect(),
            accepted_deadline_boot_ms: U64::new(kr_ipc::clock::boot_elapsed_ms() + 30_000),
            history: Some(common::a_scope_with_the_live_screen()),
            screen_basis: None,
            workflow_run_id: None,
            lease: Some(common::a_lease(1, 1)),
        }));
        let attached: SessionAttachResult = self
            .call(frame, request_id)
            .await
            .expect("the attach is admitted")
            .to_typed()
            .expect("an attachment");
        attached.attachment.attachment_id
    }

    /// Subscribes the attachment's stream, under the device's scope.
    async fn subscribe(
        &mut self,
        hosted: &Hosted,
        attachment_id: AttachmentId,
    ) -> Result<ParamsValue, ProtocolError> {
        let mut streams = CanonicalSet::new();
        streams.insert(EventStream::Output);
        self.read(
            Method::EventsSubscribe,
            &EventsSubscribeParams {
                session_id: hosted.session_id,
                attachment_id,
                streams,
                from_cursor: Nullable::null(),
            },
        )
        .await
    }

    /// Asks for the launch surface, as the daemon forwards it for the device.
    async fn surface(&mut self, hosted: &Hosted) -> ShellLaunchSurfaceResult {
        self.read(
            Method::ShellLaunchSurface,
            &ShellLaunchSurfaceParams {
                session_id: hosted.session_id,
            },
        )
        .await
        .expect("reads")
        .to_typed()
        .expect("decodes")
    }

    /// Returns the launch events the device was sent before the last answer it was given.
    fn take_sent(&mut self) -> Vec<LaunchSurfaceChanged> {
        self.sent.drain(..).collect()
    }
}

/// Whether the editor is verified.
fn is_verified(event: &LaunchSurfaceChanged) -> bool {
    matches!(event.editor, LaunchEditor::Verified { .. })
}

/// KR-REQ-13.11: a stream is told what the launch surface says once it has begun, and again each
/// time that changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_is_sent_the_launch_view_after_its_first_frame_and_on_each_change() {
    let hosted = managed().await;
    let (mut watcher, _) = attached(&hosted, false).await;
    let (first, frames_before) = next_launch_event(
        &mut watcher,
        "the stream was sent no launch event after its first frame",
    )
    .await;
    assert!(
        frames_before > 0,
        "a launch event came before the first frame of the stream"
    );
    let surface = surface_over(&mut watcher, hosted.session_id).await;
    assert!(
        says(&surface, &first),
        "the first launch event says {first:?} and the read says {surface:?}"
    );
    let (_typist, _, _) = controlling(&hosted).await;
    let (second, _) = launch_event_where(
        &mut watcher,
        |event| event.input == LaunchInput::HeldElsewhere,
        "taking the lease sent no launch event to the other stream",
    )
    .await;
    assert_eq!(
        second.editor, first.editor,
        "taking the lease changed what the editor says"
    );
}

/// What a device whose grant leaves the live screen out is told: nothing by the stream, and the
/// input withheld by the read.
async fn hidden_is_told_nothing(hidden: &mut Device, hosted: &Hosted) {
    let surface = hidden.surface(hosted).await;
    let sent = hidden.take_sent();
    assert!(
        sent.is_empty(),
        "a stream that is not shown the live screen was sent a launch event: {sent:?}"
    );
    assert_eq!(
        surface.input,
        LaunchInput::Withheld,
        "the read of a caller that is not shown the live screen did not withhold the input"
    );
}

/// A stream whose grant leaves the live screen out is sent no launch event, and a stream of the
/// same session whose grant reaches it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_whose_grant_does_not_reach_the_live_screen_is_sent_no_launch_event() {
    let hosted = managed().await;
    let mut hidden = Device::connect(&hosted, a_scope_without_the_live_screen()).await;
    let attachment_id = hidden.attach(&hosted).await;
    hidden
        .subscribe(&hosted, attachment_id)
        .await
        .expect("the subscription is answered");
    let (mut shown, _) = attached(&hosted, false).await;
    next_launch_event(
        &mut shown,
        "the stream that is shown the live screen was sent no launch event after its first frame",
    )
    .await;
    let (_typist, _, _) = controlling(&hosted).await;
    launch_event_where(
        &mut shown,
        |event| event.input == LaunchInput::HeldElsewhere,
        "taking the lease sent no launch event to the stream that is shown the live screen",
    )
    .await;
    hidden_is_told_nothing(&mut hidden, &hosted).await;
}

/// Two connections are each told their own side of the input, and a change of holder that leaves
/// the editor's answer as it was is told to both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_connections_are_each_sent_their_own_input_and_a_holder_change_with_the_same_editor_answer_sends_both_a_new_event()
 {
    let hosted = managed().await;
    let (mut first, first_attachment) = attached(&hosted, true).await;
    let (mut second, second_attachment) = attached(&hosted, true).await;
    next_launch_event(
        &mut first,
        "the first stream was sent no launch event after its first frame",
    )
    .await;
    next_launch_event(
        &mut second,
        "the second stream was sent no launch event after its first frame",
    )
    .await;
    let epoch = acquire(&hosted, &mut first, first_attachment).await;
    let (told_first, _) = launch_event_where(
        &mut first,
        |event| event.input == LaunchInput::HeldHere,
        "the connection that took the lease was not told that it holds it",
    )
    .await;
    let (told_second, _) = launch_event_where(
        &mut second,
        |event| event.input == LaunchInput::HeldElsewhere,
        "the other connection was not told that the input is held elsewhere",
    )
    .await;
    assert_eq!(
        told_first.editor, told_second.editor,
        "the two connections were told different editors"
    );
    release(&hosted, &mut first, first_attachment, epoch).await;
    acquire(&hosted, &mut second, second_attachment).await;
    launch_event_where(
        &mut second,
        |event| event.input == LaunchInput::HeldHere,
        "the connection that took the lease after the other was not told that it holds it",
    )
    .await;
    let (now_elsewhere, _) = launch_event_where(
        &mut first,
        |event| event.input == LaunchInput::HeldElsewhere,
        "the connection that let the lease go was not told that it is held elsewhere now",
    )
    .await;
    assert_eq!(
        now_elsewhere.editor, told_first.editor,
        "the change of holder changed what the editor says"
    );
}

/// What a connection is told of the input and the editor is what the read says, for each of the
/// three relations of a connection to the holder and for an editor that is verified and one that
/// is not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_event_and_the_read_agree_for_the_three_holder_relations_both_values_of_shown_and_two_standings()
 {
    let hosted = managed().await;
    let session_id = hosted.session_id;
    let (mut holder, holder_attachment) = attached(&hosted, true).await;
    let (mut other, _) = attached(&hosted, false).await;
    // A device whose grant leaves the live screen out is told none of it.
    let mut hidden = Device::connect(&hosted, a_scope_without_the_live_screen()).await;
    let hidden_attachment = hidden.attach(&hosted).await;
    hidden
        .subscribe(&hosted, hidden_attachment)
        .await
        .expect("the subscription is answered");
    let mut inputs = Vec::new();
    let mut editors = Vec::new();
    // Nobody holds the input, and the editor has no fence behind it.
    for (client, what) in [
        (&mut holder, "the first stream"),
        (&mut other, "the second stream"),
    ] {
        let told = told_what_the_read_says(
            client,
            session_id,
            |_| true,
            &format!("{what} was sent no launch event after its first frame"),
        )
        .await;
        inputs.push(told.input);
        editors.push(is_verified(&told));
    }
    hidden_is_told_nothing(&mut hidden, &hosted).await;
    // The first connection takes the lease.
    let epoch = acquire(&hosted, &mut holder, holder_attachment).await;
    let told = told_what_the_read_says(
        &mut holder,
        session_id,
        |event| event.input == LaunchInput::HeldHere,
        "the holder was not told that it holds the input",
    )
    .await;
    inputs.push(told.input);
    let told = told_what_the_read_says(
        &mut other,
        session_id,
        |event| event.input == LaunchInput::HeldElsewhere,
        "the other connection was not told that the input is held elsewhere",
    )
    .await;
    inputs.push(told.input);
    hidden_is_told_nothing(&mut hidden, &hosted).await;
    // A fence stands behind a prompt.
    stand_a_prompt(&hosted, 1);
    for (client, what) in [
        (&mut holder, "the holder"),
        (&mut other, "the other connection"),
    ] {
        let told = told_what_the_read_says(
            client,
            session_id,
            is_verified,
            &format!("{what} was not told that the editor is verified"),
        )
        .await;
        inputs.push(told.input);
        editors.push(is_verified(&told));
    }
    hidden_is_told_nothing(&mut hidden, &hosted).await;
    release(&hosted, &mut holder, holder_attachment, epoch).await;
    for (client, what) in [
        (&mut holder, "the holder"),
        (&mut other, "the other connection"),
    ] {
        told_what_the_read_says(
            client,
            session_id,
            |event| event.input == LaunchInput::Free,
            &format!("{what} was not told that the input is free after the release"),
        )
        .await;
    }
    for relation in [
        LaunchInput::Free,
        LaunchInput::HeldHere,
        LaunchInput::HeldElsewhere,
    ] {
        assert!(
            inputs.contains(&relation),
            "the case never met the relation {relation:?}"
        );
    }
    assert!(
        editors.contains(&true) && editors.contains(&false),
        "the case did not meet both a verified editor and one that is not"
    );
}

/// The first key typed after a fence is told as one change and the keys after it are told as none,
/// and the stream does not build the launch surface for them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_key_typed_after_a_fence_sends_one_event_and_later_keys_send_none() {
    let hosted = managed().await;
    let session_id = hosted.session_id;
    let (mut typist, typing, epoch) = controlling(&hosted).await;
    let (mut watcher, _) = attached(&hosted, false).await;
    stand_a_prompt(&hosted, 1);
    launch_event_where(
        &mut watcher,
        is_verified,
        "the fence that stood behind the prompt sent no launch event",
    )
    .await;
    write(session_id, &mut typist, typing, epoch, 0, b"a")
        .await
        .expect("the first key is accepted");
    launch_event_where(
        &mut watcher,
        |event| {
            event.editor
                == LaunchEditor::Unverified {
                    reason: LaunchUnverified::ChangedSinceFence,
                }
        },
        "the first key after the fence sent no launch event",
    )
    .await;
    // A barrier and a quiet count: the first key can leave one more build behind it, which finds
    // nothing new to say, and the count is taken after that build.
    let (_, owed) = surface_and_events_before_it(&mut watcher, session_id).await;
    let builds = quiet_builds(&hosted).await;
    for (sequence, key) in [(1, b"b"), (2, b"c")] {
        write(session_id, &mut typist, typing, epoch, sequence, key)
            .await
            .expect("a later key is accepted");
    }
    let (_, sent) = surface_and_events_before_it(&mut watcher, session_id).await;
    assert!(
        owed.is_empty() && sent.is_empty(),
        "a key after the first sent a launch event: {owed:?} {sent:?}"
    );
    assert_eq!(
        quiet_builds(&hosted).await,
        builds,
        "a key after the first built the launch surface again"
    );
}

/// A paste prefix that the recogniser holds is something the editor will see, so it moves what the
/// launch surface says at the moment it is held.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_paste_prefix_moves_the_view_and_sends_an_event() {
    let hosted = managed().await;
    let session_id = hosted.session_id;
    let (mut typist, typing, epoch) = controlling(&hosted).await;
    let (mut watcher, _) = attached(&hosted, false).await;
    let input = Arc::clone(hosted.runtime.input());
    let mut held_was_seen = false;
    // The recogniser lets go of a lone Escape after 25 ms, so a slow attempt finds it gone and the
    // next one stands a new fence and tries again.
    for (sequence, prompt) in (0_u64..).zip(1_u64..=20) {
        stand_a_prompt(&hosted, prompt);
        launch_event_where(
            &mut watcher,
            is_verified,
            "the fence that stood behind the prompt sent no launch event",
        )
        .await;
        let before = input.lock().view_epoch();
        // A lone Escape may begin a paste delimiter, so the recogniser holds it until its deadline.
        write(session_id, &mut typist, typing, epoch, sequence, b"\x1b")
            .await
            .expect("the escape is accepted");
        let (held, after) = {
            let domain = input.lock();
            (domain.paste_deadline().is_some(), domain.view_epoch())
        };
        assert!(
            !held || after > before,
            "a held paste prefix changed what the launch surface reads and the view epoch did not move"
        );
        launch_event_where(
            &mut watcher,
            |event| !is_verified(event),
            "a held paste prefix sent no launch event",
        )
        .await;
        if held {
            held_was_seen = true;
            break;
        }
    }
    assert!(
        held_was_seen,
        "the recogniser's hold of a paste prefix was never seen"
    );
}

/// A release of the lease is told to the other stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_release_sends_the_holder_change() {
    let hosted = managed().await;
    let (mut watcher, _) = attached(&hosted, false).await;
    let (mut typist, typing, epoch) = controlling(&hosted).await;
    launch_event_where(
        &mut watcher,
        |event| event.input == LaunchInput::HeldElsewhere,
        "taking the lease sent no launch event to the other stream",
    )
    .await;
    release(&hosted, &mut typist, typing, epoch).await;
    launch_event_where(
        &mut watcher,
        |event| event.input == LaunchInput::Free,
        "the release sent no launch event to the other stream",
    )
    .await;
}

/// A detach of the attachment that holds the lease is told to the other stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_detach_sends_the_holder_change_to_the_other_streams() {
    let hosted = managed().await;
    let (mut watcher, _) = attached(&hosted, false).await;
    let (mut typist, typing, _) = controlling(&hosted).await;
    launch_event_where(
        &mut watcher,
        |event| event.input == LaunchInput::HeldElsewhere,
        "taking the lease sent no launch event to the other stream",
    )
    .await;
    detach(&hosted, &mut typist, typing).await;
    launch_event_where(
        &mut watcher,
        |event| event.input == LaunchInput::Free,
        "the detach sent no launch event to the other stream",
    )
    .await;
}

/// A keystroke is not held back by a view that waits for a connection's attachment list: the build
/// has let the input domain go before it asks.
#[tokio::test(flavor = "multi_thread", worker_threads = 16)]
async fn a_keystroke_is_accepted_while_a_view_build_waits_for_the_attachment_list() {
    let hosted = managed().await;
    let session_id = hosted.session_id;
    let (mut watcher, watching) = attached(&hosted, false).await;
    // Nobody holds the input, so the first build does not ask the list.
    next_launch_event(
        &mut watcher,
        "the stream was sent no launch event after its first frame",
    )
    .await;
    let held = hosted
        .service
        .hold_attachment_list(watching)
        .expect("the watcher's connection owns its attachment");
    // Taking the lease is the change that makes the watcher's build ask who holds the input.
    let (mut typist, typing, epoch) = controlling(&hosted).await;
    let started = std::time::Instant::now();
    while held.waits() == 0 {
        assert!(
            started.elapsed() < BOUND,
            "the build did not reach the attachment list"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (sent, accepted) = std::sync::mpsc::channel();
    tokio::spawn(async move {
        let written = write(session_id, &mut typist, typing, epoch, 0, b"a").await;
        let _ = sent.send(written.is_ok());
    });
    assert_eq!(
        accepted.recv_timeout(BOUND),
        Ok(true),
        "the keystroke was not accepted while the build waited for the attachment list"
    );
    drop(held);
    let (told, _) = launch_event_where(
        &mut watcher,
        |event| event.input == LaunchInput::HeldElsewhere,
        "no launch event followed once the list was let go",
    )
    .await;
    assert_eq!(
        told.input,
        LaunchInput::HeldElsewhere,
        "the connection that does not own the holder is told it is held elsewhere"
    );
}

/// A keystroke is not held back by a read that waits for a connection's attachment list: the
/// read has let the input domain go before it asks.
#[tokio::test(flavor = "multi_thread", worker_threads = 16)]
async fn a_keystroke_is_accepted_while_a_launch_surface_read_waits_for_the_attachment_list() {
    let hosted = managed().await;
    let (mut typist, typing, epoch) = controlling(&hosted).await;
    let (mut reader, watching) = attached(&hosted, false).await;
    let held = hosted
        .service
        .hold_attachment_list(watching)
        .expect("the reader's connection owns its attachment");
    let session_id = hosted.session_id;
    let read = tokio::spawn(async move {
        let surface = surface_over(&mut reader, session_id).await;
        (surface, reader)
    });
    let started = std::time::Instant::now();
    while held.waits() == 0 {
        assert!(
            started.elapsed() < BOUND,
            "the read did not reach the attachment list"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (sent, accepted) = std::sync::mpsc::channel();
    tokio::spawn(async move {
        let written = write(session_id, &mut typist, typing, epoch, 0, b"a").await;
        let _ = sent.send(written.is_ok());
    });
    assert_eq!(
        accepted.recv_timeout(BOUND),
        Ok(true),
        "the keystroke was not accepted while the read waited for the attachment list"
    );
    drop(held);
    let (surface, _reader) = tokio::time::timeout(BOUND, read)
        .await
        .expect("the read ended once the list was let go")
        .expect("the read task ran");
    assert_eq!(
        surface.input,
        LaunchInput::HeldElsewhere,
        "the connection that does not own the holder is told it is held elsewhere"
    );
}
