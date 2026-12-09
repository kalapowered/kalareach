//! What only the local owner may do at a worker, whichever socket another caller came in on.
//!
//! The local owner is the operating-system user the worker's listener authenticated, acting under
//! no grant. The control daemon forwards callers it heard on its own local socket as well as
//! paired devices, and a caller it heard locally can still act under a grant, so the socket a
//! request entered the host on does not say whether its caller is the owner. Every owner exemption
//! here is decided by that alone, and every other caller is narrowed:
//!
//! * it is drawn the screen that is showing, and never the buffer behind it;
//! * it is not served the session's retained output;
//! * it is given the last command only when its history scope reaches it;
//! * it reads the questions its history scope admits, one its grant names only while it is open;
//! * it detaches the attachments its own connection made, and no other;
//! * an authority revision takes its input lease away;
//! * it cancels its own undispatched intents, and no other actor's.
//!
//! Each rule has two tests. The first asks it of a caller the daemon heard on its local socket,
//! acting under a grant. The second asks it of the callers whose answer does not depend on the
//! socket: the owner in one of its own windows on the worker's socket, the owner as the daemon
//! forwards it, and a paired device. `the_local_owner_is_the_local_ingress_holding_no_grant` states
//! the question all of them ask, over every ingress.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use common::{LIVENESS_DEADLINE, carries};
use kr_ipc::client::{BoundLink, Client, Codec, LocalClient};
use kr_ipc::endpoint::Listener;
use kr_ipc::verify::{ControllerIdentity, WorkerIdentity};
use kr_protocol::actor::{ActorEnvelope, ActorIngress};
use kr_protocol::attachment::{
    AttachMode, AttachmentCapability, SessionAttachParams, SessionAttachResult,
    SessionDetachParams, TerminalPresentationMode,
};
use kr_protocol::envelope::{
    ActionTarget, ControlFrame, MutationRequest, Outcome, ParamsValue, Request,
};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::grant::HistoryScope;
use kr_protocol::hello::PROTOCOL_VERSION;
use kr_protocol::identity::{DesktopBinding, WorkerProfile};
use kr_protocol::ids::{
    ActionId, ActionWindowId, ActorId, AttachmentId, AuthorityRevision, BuildId, ConnectionId,
    ControllerGeneration, DeviceId, GrantId, InputLeaseEpoch, QuestionId, RequestId, SessionEpoch,
    SessionId,
};
use kr_protocol::input::InputAcquireParams;
use kr_protocol::local::{ControllerConnectionRole, ForwardedRequest, LocalClientKind};
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::question::{
    Question, QuestionAnswer, QuestionAnswerParams, QuestionCreateParams, QuestionKind,
    QuestionReadParams, QuestionReadResult,
};
use kr_protocol::receipt::{ActionCancelParams, Receipt, ReceiptState, RejectionReason};
use kr_protocol::recovery::{
    EventStream, EventsSubscribeParams, HistoryPageParams, HistoryPageResult, OutputEvent,
};
use kr_protocol::rights::ActionRight;
use kr_protocol::root::{
    CwdRevision, EditorBufferRevision, EditorFence, EditorKeymap, EditorState,
    FenceAcknowledgement, FencePublication, KeyQueueSnapshot, PendingReaderInput, PromptGeneration,
    QueueDrainReport, ReaderContext, ReaderRevision, RootCommandBlockParams, RootEditorEnterParams,
    RootEditorFenceResult, RootEofDetachParams,
};
use kr_protocol::scalars::{CanonicalSet, Digest256, Nullable, TimestampMs, U64, Uuid};
use kr_protocol::session::{
    Dimensions, DisplayNumber, SessionReadParams, SessionReadResult, ShellMode,
};
use kr_protocol::worker::{AuthorityRevisionNotice, MAX_REVISION_REACH_NAMES, RevisionReach};
use kr_shell_integration::contract::events::{BridgeEvent, EofGesture, HooksActivated};
use kr_shell_integration::contract::fence::LeaseView;
use kr_shell_integration::contract::qualification::ShellKind;
use kr_shell_integration::contract::requests::{BridgeAnswer, WorkerRequest};
use kr_shell_integration::contract::transport::{
    EventOutcome, HandshakeOutcome, WorkerExpectation,
};
use kr_shell_integration::host::endpoint::HostEndpoint;
use kr_shell_integration::host::scripted::{
    ReferenceShell, ScriptedBridge, ToBridge, qualified_hello,
};
use kr_transport::clock::SystemContinuousClock;
use kr_worker::fence::FenceDriver;
use kr_worker::journal::Submission;
use kr_worker::runtime::SessionRuntime;
use kr_worker::service::{Caller, ServiceBinding, WorkerService};
use kr_worker::session::{Session, SessionConfig};

/// A line the shell prints before the application takes the screen, and so the buffer that is not
/// showing once it has.
const BEHIND: &[u8] = b"kr-printed-before-the-application";

/// A line the application prints on the screen it takes, which is the screen that is showing.
const SHOWN: &[u8] = b"kr-the-application-screen";

/// What the retained output carries once the application's screen is drawn. A Windows
/// pseudo-console clears to the end of each line it draws, so the line ending does not follow the
/// text directly there as it does on a Unix terminal.
#[cfg(windows)]
const SCREEN_DRAWN: &[u8] = b"kr-the-application-screen";
#[cfg(not(windows))]
const SCREEN_DRAWN: &[u8] = b"kr-the-application-screen\r\n";

/// A shell that prints [`BEHIND`], then takes the alternate screen and prints [`SHOWN`] there.
const TWO_BUFFERS: &str = "printf 'kr-printed-before-the-application\\n'; printf '\\033[?1049h'; \
                           printf 'kr-the-application-screen\\n'; sleep 120";

/// What a grant that lets its holder watch the terminal and type into it carries.
const WATCH_AND_TYPE: &[ActionRight] = &[ActionRight::SessionView, ActionRight::TerminalInput];

/// The actor whose intents the cancellation tests try to take back.
const ANOTHER_ACTOR: &str = "device:another-phone";

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

/// A request identifier that no other request on any of this test's connections uses.
fn next_request() -> RequestId {
    static NEXT: AtomicU64 = AtomicU64::new(1_000_000);
    RequestId::new(NEXT.fetch_add(1, Ordering::Relaxed))
}

/// Waits for `work`, and fails the test rather than hanging when the worker stops answering.
async fn within<T>(what: &str, work: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(LIVENESS_DEADLINE, work)
        .await
        .unwrap_or_else(|_| panic!("{what} within {LIVENESS_DEADLINE:?}"))
}

/// The owner as the daemon forwards it: heard on the daemon's local socket, acting under no grant.
fn the_owner_forwarded() -> ActorEnvelope {
    ActorEnvelope {
        actor_id: ActorId::new("local:the-owner").expect("an actor"),
        ingress: ActorIngress::LocalIpc,
        device_id: Nullable::null(),
        grant_id: Nullable::null(),
        grant_revision: Nullable::null(),
        controller_generation: ControllerGeneration::new(1),
        connection_id: ConnectionId::new(Uuid::from_bytes([1; 16])),
    }
}

/// The principal of the caller [`local_under_a_grant`] describes.
const UNDER_A_GRANT: &str = "local:under-a-grant";

/// A caller the daemon heard on its local socket, acting under a grant the daemon checked at
/// `revision`.
fn local_under_a_grant(revision: u64) -> ActorEnvelope {
    ActorEnvelope {
        actor_id: ActorId::new(UNDER_A_GRANT).expect("an actor"),
        ingress: ActorIngress::LocalIpc,
        device_id: Nullable::null(),
        grant_id: Nullable::some(GrantId::new(Uuid::from_bytes([2; 16]))),
        grant_revision: Nullable::some(AuthorityRevision::new(revision)),
        controller_generation: ControllerGeneration::new(1),
        connection_id: ConnectionId::new(Uuid::from_bytes([3; 16])),
    }
}

/// A paired device, acting under a grant the daemon checked at `revision`.
fn device(revision: u64) -> ActorEnvelope {
    ActorEnvelope {
        actor_id: ActorId::new("device:a-test-phone").expect("an actor"),
        ingress: ActorIngress::PairedDevice,
        device_id: Nullable::some(DeviceId::new(Uuid::from_bytes([4; 16]))),
        grant_id: Nullable::some(GrantId::new(Uuid::from_bytes([5; 16]))),
        grant_revision: Nullable::some(AuthorityRevision::new(revision)),
        controller_generation: ControllerGeneration::new(1),
        connection_id: ConnectionId::new(Uuid::from_bytes([6; 16])),
    }
}

/// A second phone, paired and granted apart from [`device`].
fn another_device(revision: u64) -> ActorEnvelope {
    ActorEnvelope {
        actor_id: ActorId::new("device:another-test-phone").expect("an actor"),
        ingress: ActorIngress::PairedDevice,
        device_id: Nullable::some(DeviceId::new(Uuid::from_bytes([0x14; 16]))),
        grant_id: Nullable::some(another_devices_grant()),
        grant_revision: Nullable::some(AuthorityRevision::new(revision)),
        controller_generation: ControllerGeneration::new(1),
        connection_id: ConnectionId::new(Uuid::from_bytes([0x16; 16])),
    }
}

fn another_devices_grant() -> GrantId {
    GrantId::new(Uuid::from_bytes([0x15; 16]))
}

fn detaching(attachment_id: AttachmentId) -> SessionDetachParams {
    SessionDetachParams {
        attachment_id: Nullable::some(attachment_id),
        line_token: Nullable::null(),
        after_input: None,
        fenced_report: false,
    }
}

fn cancelling(action_id: ActionId) -> ActionCancelParams {
    ActionCancelParams { action_id }
}

/// Asserts that the terminal an attachment was admitted as is served the stream, so the screen it
/// is drawn arrives as bytes.
#[track_caller]
fn served_the_stream(attached: &SessionAttachResult) {
    assert_eq!(
        attached.attachment.presentation.as_ref().copied(),
        Some(TerminalPresentationMode::Direct),
        "a terminal of the session's own size is served the stream: {attached:?}"
    );
}

/// Asserts that the terminal an attachment was admitted as is not served the stream, because the
/// screen a caller shown the live screen alone is drawn can never carry everything, so the screen
/// it is drawn arrives as rows.
#[track_caller]
fn served_the_canonical_screen(attached: &SessionAttachResult) {
    assert_eq!(
        (
            attached.attachment.presentation.as_ref().copied(),
            attached.attachment.presentation_reason
        ),
        (
            Some(TerminalPresentationMode::Viewport),
            Some(kr_protocol::attachment::PresentationReason::RestorationIncomplete)
        ),
        "a caller shown the live screen alone is not served the stream: {attached:?}"
    );
}

/// Asserts that an intent was taken back before it was dispatched.
#[track_caller]
fn cancelled(receipt: &Receipt) {
    assert_eq!(receipt.state, ReceiptState::Rejected, "{receipt:?}");
    assert_eq!(
        receipt.reason.as_ref(),
        Some(&RejectionReason::Cancelled),
        "{receipt:?}"
    );
}

/// Writes a subscription and returns the screen it is drawn.
///
/// That is everything the subscription is sent up to and including [`SHOWN`]: the bytes of a
/// terminal that is served the stream, and the text of the rows of a terminal that is served the
/// canonical screen as state, which is how a caller shown the live screen alone is drawn from its
/// attach. The screen a subscription joins on paints the buffer that is not showing before the
/// one that is, so any of [`BEHIND`] this caller is drawn has arrived by the time [`SHOWN`] has,
/// and the wait ends on something the application printed rather than on a length of time.
async fn drawn(
    client: &mut Client<impl Codec>,
    frame: ControlFrame,
    request_id: RequestId,
) -> Vec<u8> {
    within("the subscription", client.send(&frame))
        .await
        .expect("writes the subscription");
    let started = tokio::time::Instant::now();
    let deadline = started + LIVENESS_DEADLINE;
    let mut answered = false;
    let mut seen = Vec::new();
    while !answered || !carries(&seen, SHOWN) {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, client.recv()).await {
            Ok(Ok(ControlFrame::Response(response))) if response.request_id == request_id => {
                if let Outcome::Error(error) = response.outcome {
                    panic!("the subscription is refused: {error:?}");
                }
                answered = true;
            }
            Ok(Ok(ControlFrame::Notification(notification)))
                if notification.event_type.as_str() == "session.output" =>
            {
                let event: OutputEvent = notification
                    .payload
                    .to_typed()
                    .expect("an output event decodes");
                seen.extend_from_slice(event.bytes.as_slice());
            }
            Ok(Ok(ControlFrame::Notification(notification)))
                if notification.event_type.as_str() == "session.projection.rows" =>
            {
                let page: kr_protocol::projection::ProjectionRowPage =
                    notification.payload.to_typed().expect("a row page decodes");
                for row in &page.rows {
                    for run in &row.runs {
                        seen.extend_from_slice(run.text.as_bytes());
                    }
                }
            }
            // Anything else this connection is sent is not the screen.
            Ok(Ok(_)) => {}
            Ok(Err(error)) => panic!(
                "waited {:?} for the screen and the connection ended ({error}): {}",
                started.elapsed(),
                printable(&seen)
            ),
            Err(_) => panic!(
                "waited {:?} for the screen: {}",
                started.elapsed(),
                printable(&seen)
            ),
        }
    }
    seen
}

/// What a terminal was sent, as text a failure message can show.
fn printable(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).escape_debug().to_string()
}

/// One read, forwarded by the control daemon for the actor it vouches for, with the history scope
/// of the grant the daemon decided it under when one travels with it.
///
/// A caller under a grant has authority that runs out, so its read carries a deadline; the owner's
/// does not.
fn forwarded_read(
    actor: &ActorEnvelope,
    request: Request,
    history: Option<HistoryScope>,
) -> ControlFrame {
    ControlFrame::ForwardedRead(Box::new(ForwardedRequest {
        request,
        authority_deadline_boot_ms: if actor.grant_id.is_present() {
            Nullable::some(U64::new(kr_ipc::clock::boot_elapsed_ms() + 30_000))
        } else {
            Nullable::null()
        },
        actor: actor.clone(),
        history,
        items_readable: false,
        file_items_readable: false,
    }))
}

/// The questions a question read was answered with, in the order it gave them.
fn asked(answered: ParamsValue) -> Vec<QuestionId> {
    answered
        .to_typed::<QuestionReadResult>()
        .expect("a question read")
        .questions
        .into_iter()
        .map(|question| question.question_id)
        .collect()
}

/// A grant's history scope that reaches back to `lower_bound_ms`, or that retains no history, and
/// includes the live screen either way.
fn reaching(lower_bound_ms: Option<u64>) -> HistoryScope {
    HistoryScope {
        lower_bound_ms: Nullable(lower_bound_ms.map(TimestampMs::new)),
        include_live_screen: true,
        named_questions: CanonicalSet::new(),
        named_approvals: CanonicalSet::new(),
    }
}

/// Writes one request and returns the worker's answer to it.
async fn answer(
    client: &mut Client<impl Codec>,
    frame: ControlFrame,
    request_id: RequestId,
) -> Result<ParamsValue, ProtocolError> {
    within("the worker's answer", async {
        client.send(&frame).await.expect("writes the request");
        loop {
            if let ControlFrame::Response(response) =
                client.recv().await.expect("the worker answers")
                && response.request_id == request_id
            {
                return match response.outcome {
                    Outcome::Ok(value) => Ok(value),
                    Outcome::Error(error) => Err(error),
                };
            }
        }
    })
    .await
}

/// One worker service with a real session behind it, and the daemon identity to forward through.
struct Wired {
    service: Arc<WorkerService>,
    runtime: Arc<SessionRuntime>,
    session_id: SessionId,
    environment_id: kr_protocol::ids::EnvironmentId,
    endpoint: kr_ipc::paths::Endpoint,
    controller: Arc<ControllerIdentity>,
    boot: kr_protocol::identity::BootIdentity,
    /// The root shell's side of a managed session's bridge, which this test plays, and the task
    /// serving the worker's side. Neither exists for an unmanaged session.
    bridge: Option<(ScriptedBridge, tokio::task::JoinHandle<()>)>,
    // Ends the serving task when the fixture is dropped, whether or not a case closed it.
    _serving: kr_ipc::testing::Serving,
    // Declared last: the directory is removed after every field above has let go of its files.
    _temp: kr_ipc::testing::TempHost,
}

impl Wired {
    fn target(&self) -> ActionTarget {
        ActionTarget {
            environment_id: self.environment_id,
            session_id: Nullable::some(self.session_id),
            session_epoch: Nullable::some(SessionEpoch::V1),
            application_instance_id: Nullable::null(),
            agent_binding_revision: Nullable::null(),
        }
    }

    /// A terminal of the session's own size, asking for `requested`.
    fn terminal(&self, requested: &[AttachmentCapability]) -> SessionAttachParams {
        SessionAttachParams {
            session_id: self.session_id,
            mode: AttachMode::Terminal,
            claim_geometry: false,
            dimensions: Nullable::some(Dimensions::new(80, 24)),
            terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
            requested: requested.iter().copied().collect(),
        }
    }

    /// A terminal of `dimensions` that claims the size, asking for `requested`.
    fn terminal_claiming(
        &self,
        requested: &[AttachmentCapability],
        dimensions: Dimensions,
    ) -> SessionAttachParams {
        SessionAttachParams {
            claim_geometry: true,
            dimensions: Nullable::some(dimensions),
            ..self.terminal(requested)
        }
    }

    /// Who owns the session's size, and at what size.
    fn size(&self) -> (Option<AttachmentId>, Dimensions) {
        let geometry = self.runtime.session().geometry();
        (geometry.owner.0, geometry.dimensions)
    }

    /// A subscription of one attachment to the session's output.
    fn subscription(&self, request_id: RequestId, attachment_id: AttachmentId) -> Request {
        let mut streams = CanonicalSet::new();
        streams.insert(EventStream::Output);
        Request {
            request_id,
            method: Method::EventsSubscribe.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(&EventsSubscribeParams {
                session_id: self.session_id,
                attachment_id,
                streams,
                from_cursor: Nullable::null(),
            })
            .expect("encodes"),
        }
    }

    /// One of the owner's own windows: a connection on the worker's own socket.
    async fn window(&self) -> LocalClient {
        within(
            "a window's connection",
            LocalClient::connect(&self.endpoint, LocalClientKind::Cli, build()),
        )
        .await
        .expect("connects")
    }

    /// One of the control daemon's connections to this worker, proved for the generation it
    /// accepts.
    ///
    /// The daemon forwards each caller over a proxy of that caller's own, which owns the caller's
    /// attachments, and it announces authority revisions over its authority connection.
    async fn daemon(&self, role: ControllerConnectionRole) -> BoundLink {
        let mut daemon = within(
            "the daemon's connection",
            BoundLink::connect(&self.endpoint, build()),
        )
        .await
        .expect("connects as the daemon");
        within("the role", daemon.send(&ControlFrame::ControllerRole(role)))
            .await
            .expect("declares the role");
        match within("the worker's answer to the role", daemon.recv())
            .await
            .expect("the worker answers")
        {
            ControlFrame::ControllerRole(declared) => assert_eq!(declared, role),
            other => panic!("the worker answered {other:?}"),
        }
        let identity = Arc::clone(&self.controller);
        let boot = self.boot.clone();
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

    /// Forwards one mutation for `actor`, admitted under a grant that carries `rights`.
    async fn forward<T: serde::Serialize>(
        &self,
        daemon: &mut Client<impl Codec>,
        actor: &ActorEnvelope,
        rights: &[ActionRight],
        method: Method,
        params: &T,
    ) -> Result<ParamsValue, ProtocolError> {
        self.forward_action(
            daemon,
            actor,
            rights,
            method,
            params,
            ActionId::new(kr_ipc::new_uuid()),
        )
        .await
    }

    /// Forwards one mutation for `actor` as [`Self::forward`] does, as the action `action_id`.
    async fn forward_action<T: serde::Serialize>(
        &self,
        daemon: &mut Client<impl Codec>,
        actor: &ActorEnvelope,
        rights: &[ActionRight],
        method: Method,
        params: &T,
        action_id: ActionId,
    ) -> Result<ParamsValue, ProtocolError> {
        // The daemon sends the scope of the grant an attach was decided under, and the worker
        // draws the screen by it.
        let owner = actor.ingress == ActorIngress::LocalIpc && !actor.grant_id.is_present();
        let history =
            (method == Method::SessionAttach && !owner).then(common::a_scope_with_the_live_screen);
        self.forward_action_within(daemon, actor, rights, method, params, action_id, history)
            .await
    }

    /// Forwards one mutation as [`Self::forward_action`] does, with the history scope given, or
    /// none.
    #[allow(clippy::too_many_arguments)]
    async fn forward_action_within<T: serde::Serialize>(
        &self,
        daemon: &mut Client<impl Codec>,
        actor: &ActorEnvelope,
        rights: &[ActionRight],
        method: Method,
        params: &T,
        action_id: ActionId,
        history: Option<kr_protocol::grant::HistoryScope>,
    ) -> Result<ParamsValue, ProtocolError> {
        let mutation = MutationRequest {
            request_id: next_request(),
            method: method.into(),
            method_version: MethodVersion::V1,
            action_id,
            target: self.target(),
            params: ParamsValue::from_typed(params).expect("encodes"),
            grant_id: Nullable::null(),
            expected: ParamsValue::empty(),
            action_window_id: ActionWindowId::new("forwarded").expect("a window identifier"),
            requested_ttl_ms: kr_protocol::limits::DEFAULT_MUTATION_TTL,
        };
        // A paired device's dispatch travels with the lease the daemon took for it, for the
        // revision the grant was checked at, which the test has announced to the worker.
        let lease = (actor.ingress == ActorIngress::PairedDevice).then(|| {
            common::a_lease(
                1,
                actor
                    .grant_revision
                    .as_ref()
                    .map_or(0, |revision| revision.get()),
            )
        });
        let rights = rights.iter().copied().collect();
        let deadline = U64::new(kr_ipc::clock::boot_elapsed_ms() + 30_000);
        within("the worker's answer", async {
            match history {
                Some(history) => {
                    daemon
                        .forward_within(&mutation, actor, &rights, deadline, lease, history)
                        .await
                }
                None => {
                    daemon
                        .forward(&mutation, actor, &rights, deadline, lease)
                        .await
                }
            }
        })
        .await
        .expect("the forward reaches the worker")
    }

    /// Forwards an attach for `actor` of a terminal of the session's own size.
    async fn attach_for(
        &self,
        daemon: &mut Client<impl Codec>,
        actor: &ActorEnvelope,
        rights: &[ActionRight],
        requested: &[AttachmentCapability],
    ) -> SessionAttachResult {
        self.forward(
            daemon,
            actor,
            rights,
            Method::SessionAttach,
            &self.terminal(requested),
        )
        .await
        .expect("the attach is admitted")
        .to_typed()
        .expect("an attachment")
    }

    /// Forwards an attach for `actor` of a terminal of `dimensions` that claims the size.
    async fn attach_claiming_for(
        &self,
        daemon: &mut Client<impl Codec>,
        actor: &ActorEnvelope,
        rights: &[ActionRight],
        requested: &[AttachmentCapability],
        dimensions: Dimensions,
    ) -> SessionAttachResult {
        self.forward(
            daemon,
            actor,
            rights,
            Method::SessionAttach,
            &self.terminal_claiming(requested, dimensions),
        )
        .await
        .expect("the attach is admitted")
        .to_typed()
        .expect("an attachment")
    }

    /// Attaches a terminal of `dimensions` that claims the size, in one of the owner's windows.
    async fn attach_claiming_in(
        &self,
        window: &mut Client<impl Codec>,
        requested: &[AttachmentCapability],
        dimensions: Dimensions,
    ) -> SessionAttachResult {
        within(
            "the attach",
            window.mutate(
                Method::SessionAttach,
                ActionId::new(kr_ipc::new_uuid()),
                self.target(),
                &self.terminal_claiming(requested, dimensions),
            ),
        )
        .await
        .expect("the call reaches the worker")
        .expect("the attach is admitted")
        .to_typed()
        .expect("an attachment")
    }

    /// Attaches a terminal of the session's own size in one of the owner's windows.
    async fn attach_in(
        &self,
        window: &mut Client<impl Codec>,
        requested: &[AttachmentCapability],
    ) -> SessionAttachResult {
        within(
            "the attach",
            window.mutate(
                Method::SessionAttach,
                ActionId::new(kr_ipc::new_uuid()),
                self.target(),
                &self.terminal(requested),
            ),
        )
        .await
        .expect("the call reaches the worker")
        .expect("the attach is admitted")
        .to_typed()
        .expect("an attachment")
    }

    /// Attaches a terminal for `actor` over `daemon`, subscribes it, and returns the screen it is
    /// drawn.
    ///
    /// `narrowed` says whether the caller is shown the live screen alone, which decides whether its
    /// screen arrives as rows (and its attach says so) or as the stream's bytes.
    async fn drawn_for(
        &self,
        daemon: &mut Client<impl Codec>,
        actor: &ActorEnvelope,
        narrowed: bool,
    ) -> Vec<u8> {
        let attached = self
            .attach_for(
                daemon,
                actor,
                &[ActionRight::SessionView],
                &[AttachmentCapability::ObserveTerminal],
            )
            .await;
        if narrowed {
            served_the_canonical_screen(&attached);
        } else {
            served_the_stream(&attached);
        }
        let request_id = next_request();
        let frame = forwarded_read(
            actor,
            self.subscription(request_id, attached.attachment.attachment_id),
            None,
        );
        drawn(daemon, frame, request_id).await
    }

    /// Attaches a terminal in one of the owner's windows, subscribes it, and returns the screen it
    /// is drawn.
    async fn drawn_in(&self, window: &mut Client<impl Codec>) -> Vec<u8> {
        let attached = self
            .attach_in(window, &[AttachmentCapability::ObserveTerminal])
            .await;
        served_the_stream(&attached);
        let request_id = next_request();
        let frame =
            ControlFrame::Request(self.subscription(request_id, attached.attachment.attachment_id));
        drawn(window, frame, request_id).await
    }

    /// A read of the session's retained output from its beginning.
    fn page(&self, request_id: RequestId) -> Request {
        Request {
            request_id,
            method: Method::HistoryPage.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(&HistoryPageParams {
                session_id: self.session_id,
                from_cursor: U64::ZERO,
                max_bytes: U64::new(64 * 1024),
            })
            .expect("encodes"),
        }
    }

    /// Forwards a read of the session's retained output for `actor`.
    async fn page_for(
        &self,
        daemon: &mut Client<impl Codec>,
        actor: &ActorEnvelope,
    ) -> Result<HistoryPageResult, ProtocolError> {
        let request_id = next_request();
        let frame = forwarded_read(actor, self.page(request_id), None);
        answer(daemon, frame, request_id)
            .await
            .map(|page| page.to_typed().expect("a history page"))
    }

    /// Reads the session's retained output in one of the owner's windows.
    async fn page_in(
        &self,
        window: &mut Client<impl Codec>,
    ) -> Result<HistoryPageResult, ProtocolError> {
        let request_id = next_request();
        let frame = ControlFrame::Request(self.page(request_id));
        answer(window, frame, request_id)
            .await
            .map(|page| page.to_typed().expect("a history page"))
    }

    /// A read of the screen a share that includes the live screen would give.
    fn preview(&self, request_id: RequestId) -> Request {
        Request {
            request_id,
            method: Method::SessionScreenPreview.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(&kr_protocol::sharing::SessionScreenPreviewParams {
                session_id: self.session_id,
                history: HistoryScope {
                    lower_bound_ms: Nullable::null(),
                    include_live_screen: true,
                    named_questions: CanonicalSet::new(),
                    named_approvals: CanonicalSet::new(),
                },
            })
            .expect("encodes"),
        }
    }

    /// Forwards a read of the screen preview for `actor`.
    async fn preview_for(
        &self,
        daemon: &mut Client<impl Codec>,
        actor: &ActorEnvelope,
    ) -> Result<kr_protocol::sharing::SessionScreenPreviewResult, ProtocolError> {
        let request_id = next_request();
        let frame = forwarded_read(actor, self.preview(request_id), None);
        answer(daemon, frame, request_id)
            .await
            .map(|previewed| previewed.to_typed().expect("a screen preview"))
    }

    /// Reads the screen preview in one of the owner's windows.
    async fn preview_in(
        &self,
        window: &mut Client<impl Codec>,
    ) -> Result<kr_protocol::sharing::SessionScreenPreviewResult, ProtocolError> {
        let request_id = next_request();
        let frame = ControlFrame::Request(self.preview(request_id));
        answer(window, frame, request_id)
            .await
            .map(|previewed| previewed.to_typed().expect("a screen preview"))
    }

    /// Reports, as a managed root shell's hooks do, that `command` started at `started_at_ms`, and
    /// returns once the worker has recorded it.
    async fn report_command(&mut self, command: &str, started_at_ms: u64) {
        let session_id = self.session_id;
        let (bridge, _) = self.bridge.as_mut().expect("a managed session");
        within(
            "the command's report",
            bridge.send_event(BridgeEvent::CommandBlock(Box::new(
                RootCommandBlockParams {
                    session_id,
                    prompt_generation: PromptGeneration::new(2),
                    command: command.to_owned(),
                    started_at_ms: TimestampMs::new(started_at_ms),
                    duration_ms: Nullable::null(),
                    exit_status: Nullable::null(),
                    cwd: "/tmp/project".to_owned(),
                    cwd_revision: CwdRevision::new(1),
                },
            ))),
        )
        .await
        .expect("reports the command");
        within("the worker's record of the command", async {
            loop {
                if let ToBridge::EventResult { result, .. } =
                    bridge.recv().await.expect("the worker answers")
                    && let EventOutcome::CommandBlockRecorded(_) = *result
                {
                    return;
                }
            }
        })
        .await;
    }

    /// Asks, as a managed root shell's hooks do before they run a line accepted at prompt
    /// generation 2, what to run `executable` as, and returns once the worker has answered, with
    /// the bypass it answered with.
    #[cfg(unix)]
    async fn resolve_command(
        &mut self,
        executable: &str,
    ) -> Option<kr_protocol::root::CommandBypassReason> {
        let session_id = self.session_id;
        let (bridge, _) = self.bridge.as_mut().expect("a managed session");
        within(
            "the command's question",
            bridge.send_event(BridgeEvent::CommandResolve(
                kr_protocol::root::RootCommandResolveParams {
                    session_id,
                    prompt_generation: PromptGeneration::new(2),
                    argv: vec![executable.to_owned()],
                    executable: executable.to_owned(),
                    interactive: true,
                    cwd: "/tmp/project".to_owned(),
                    cwd_revision: CwdRevision::new(1),
                },
            )),
        )
        .await
        .expect("asks the question");
        within("the worker's answer", async {
            loop {
                if let ToBridge::EventResult { result, .. } =
                    bridge.recv().await.expect("the worker answers")
                    && let EventOutcome::CommandResolved(answer) = *result
                {
                    return answer.bypass.0;
                }
            }
        })
        .await
    }

    /// A read of the session's metadata and current state.
    fn session_read(&self, request_id: RequestId) -> Request {
        Request {
            request_id,
            method: Method::SessionRead.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(&SessionReadParams {
                session_id: self.session_id,
            })
            .expect("encodes"),
        }
    }

    /// Forwards a session read for `actor`, with the history scope the daemon decided it under
    /// when one travels with it.
    async fn read_for(
        &self,
        daemon: &mut Client<impl Codec>,
        actor: &ActorEnvelope,
        history: Option<HistoryScope>,
    ) -> SessionReadResult {
        let request_id = next_request();
        let frame = forwarded_read(actor, self.session_read(request_id), history);
        answer(daemon, frame, request_id)
            .await
            .expect("the session is read")
            .to_typed()
            .expect("a session read")
    }

    /// Has an application inside the session ask a question, `asked_ms_ago` milliseconds ago, and
    /// returns it as the worker holds it.
    ///
    /// It is asked through the session's own question ledger, as the worker records one a verified
    /// source asked, so it can be dated before a grant's history bound.
    fn ask(&self, request: &str, asked_ms_ago: u64) -> Question {
        let source = kr_worker::questions::binding::VerifiedSource {
            process: kr_ipc::identity::current_process_start_identity()
                .expect("a process identity"),
            executable: Some("kr-test-agent".to_owned()),
            session_member: true,
            ancestry: true,
            launch_channel: true,
            connection_id: ConnectionId::new(Uuid::from_bytes([7; 16])),
        };
        let params = QuestionCreateParams {
            session_id: self.session_id,
            request_id: request.to_owned(),
            agent_name: Nullable::some("kr-test-agent".to_owned()),
            context: "The build finished with two failing tests.".to_owned(),
            question: format!("Push the branch anyway? ({request})"),
            kind: QuestionKind::Confirm,
            choices: Vec::new(),
            requested_expiry_ms: Nullable::some(kr_protocol::scalars::DurationMs::new(3_600_000)),
            wait_ms: Nullable::null(),
        };
        let asked_at = kr_worker::questions::Now {
            utc_ms: TimestampMs::new(kr_ipc::now_ms().get() - asked_ms_ago),
            boot_ms: kr_ipc::clock::boot_elapsed_ms() - asked_ms_ago,
        };
        self.service
            .questions()
            .create(
                &source,
                &params,
                asked_at,
                kr_worker::testing::order_stamp(0),
            )
            .expect("the question is asked")
            .0
            .question
    }

    /// Has the owner answer `question` now, which resolves it.
    fn resolve(&self, question: &Question) {
        self.service
            .questions()
            .answer(
                &ActorId::new("local:the-owner").expect("an actor"),
                None,
                &QuestionAnswerParams {
                    session_id: self.session_id,
                    question_id: question.question_id,
                    expected_revision: question.revision,
                    answer: QuestionAnswer::Decision { decided: true },
                },
                kr_worker::questions::Now {
                    utc_ms: kr_ipc::now_ms(),
                    boot_ms: kr_ipc::clock::boot_elapsed_ms(),
                },
            )
            .expect("the question is answered");
    }

    /// A read of the session's questions, resolved ones included, or of the one it names.
    fn question_read(&self, request_id: RequestId, question_id: Option<QuestionId>) -> Request {
        Request {
            request_id,
            method: Method::QuestionRead.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(&QuestionReadParams {
                session_id: self.session_id,
                question_id: Nullable(question_id),
                include_resolved: true,
            })
            .expect("encodes"),
        }
    }

    /// Forwards a question read for `actor`, with the history scope the daemon decided it under
    /// when one travels with it, and returns the questions it is answered with.
    async fn questions_for(
        &self,
        daemon: &mut Client<impl Codec>,
        actor: &ActorEnvelope,
        history: Option<HistoryScope>,
        question_id: Option<QuestionId>,
    ) -> Result<Vec<QuestionId>, ProtocolError> {
        let request_id = next_request();
        let frame = forwarded_read(actor, self.question_read(request_id, question_id), history);
        answer(daemon, frame, request_id).await.map(asked)
    }

    /// Reads the session's questions in one of the owner's windows.
    async fn questions_in(&self, window: &mut Client<impl Codec>) -> Vec<QuestionId> {
        let request_id = next_request();
        let frame = ControlFrame::Request(self.question_read(request_id, None));
        asked(
            answer(window, frame, request_id)
                .await
                .expect("the questions are read"),
        )
    }

    /// Reads the session in one of the owner's windows.
    async fn read_in(&self, window: &mut Client<impl Codec>) -> SessionReadResult {
        let request_id = next_request();
        let frame = ControlFrame::Request(self.session_read(request_id));
        answer(window, frame, request_id)
            .await
            .expect("the session is read")
            .to_typed()
            .expect("a session read")
    }

    /// Forwards a request for the input lease for `actor`'s attachment.
    async fn acquire_for(
        &self,
        daemon: &mut Client<impl Codec>,
        actor: &ActorEnvelope,
        rights: &[ActionRight],
        attachment_id: AttachmentId,
    ) {
        self.forward(
            daemon,
            actor,
            rights,
            Method::InputAcquire,
            &InputAcquireParams {
                session_id: self.session_id,
                attachment_id,
                expected_epoch: Nullable::null(),
            },
        )
        .await
        .expect("the lease is granted");
        assert_eq!(self.lease_holder(), Some(attachment_id));
    }

    /// Whether this session still has the attachment.
    fn attached(&self, attachment_id: AttachmentId) -> bool {
        self.runtime
            .session()
            .attachments()
            .iter()
            .any(|summary| summary.attachment_id == attachment_id)
    }

    /// The attachment that holds the input lease, if one does.
    fn lease_holder(&self) -> Option<AttachmentId> {
        self.runtime.session().lease().holder.as_ref().copied()
    }

    /// Announces an authority revision on the daemon's authority connection, and returns once this
    /// worker has installed it.
    ///
    /// A worker inside a dispatch transition answers that the revision is still pending for it, and
    /// the daemon announces it again. So does this.
    async fn revise(&self, authority: &mut Client<impl Codec>, revision: u64) {
        self.revise_within(authority, revision, RevisionReach::Host)
            .await;
    }

    /// As [`Self::revise`], for a revision that withdrew only the authority `reach` names.
    async fn revise_within(
        &self,
        authority: &mut Client<impl Codec>,
        revision: u64,
        reach: RevisionReach,
    ) {
        let notice = AuthorityRevisionNotice {
            environment_id: self.environment_id,
            revision: AuthorityRevision::new(revision),
            reach,
            evidence_from: 0,
        };
        let started = tokio::time::Instant::now();
        loop {
            match within(
                "the worker's acknowledgement",
                authority.announce_revision(notice.clone()),
            )
            .await
            {
                Ok(acknowledged) => {
                    assert_eq!(acknowledged.revision.get(), revision);
                    return;
                }
                Err(kr_ipc::IpcError::IdentityUnavailable { detail, .. })
                    if detail.starts_with(ErrorCode::ResourceUnavailable.as_str())
                        && started.elapsed() < LIVENESS_DEADLINE =>
                {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                Err(error) => panic!("the worker installs revision {revision}: {error}"),
            }
        }
    }

    /// Records an undispatched intent of `actor` in the session's journal, and returns its action.
    ///
    /// It is written into the journal directly because who may take it back is the question here,
    /// and an intent accepted and never dispatched is the state a cancellation reaches.
    fn intend(&self, actor: &str, number: u8) -> ActionId {
        let action_id = ActionId::new(Uuid::from_bytes([number; 16]));
        let now_ms = kr_ipc::now_ms();
        let mut session = self.runtime.session();
        session
            .journal_mut()
            .expect("a journal")
            .accept(&Submission {
                actor_id: ActorId::new(actor).expect("an actor"),
                action_id,
                method: Method::AgentApprovalRespond.into(),
                method_version: MethodVersion::V1,
                payload_digest: Digest256::from_bytes([number; 32]),
                subject_digest: Digest256::from_bytes([number.wrapping_add(128); 32]),
                intent: vec![0xa0],
                accepted_deadline_ms: Some(TimestampMs::new(now_ms.get() + 120_000)),
                now_ms,
            })
            .expect("the intent is recorded");
        action_id
    }

    /// What the session's journal records about one of `actor`'s actions now.
    fn receipt(&self, actor: &str, action_id: ActionId) -> Receipt {
        let session = self.runtime.session();
        session
            .journal()
            .expect("a journal")
            .read(ActorId::new(actor).expect("an actor"), action_id)
            .expect("reads")
            .expect("a receipt")
    }

    /// Has the root editor of this managed session enter an empty prompt, as its reader does, and
    /// returns the fence the worker published to it, which names the attachment holding the keys.
    async fn fence_at_the_prompt(&mut self) -> EditorFence {
        let session_id = self.session_id;
        let editor = EditorState {
            buffer_empty: true,
            buffer_revision: EditorBufferRevision::new(1),
            keymap: EditorKeymap::Emacs,
            pending: PendingReaderInput::NONE,
        };
        let (bridge, _) = self.bridge.as_mut().expect("a managed session");
        within(
            "the editor's entry",
            bridge.send_event(BridgeEvent::EditorEnter(RootEditorEnterParams {
                session_id,
                root_process: kr_ipc::identity::current_process_start_identity()
                    .expect("this process"),
                prompt_generation: PromptGeneration::new(2),
                reader_revision: ReaderRevision::new(1),
                reader_context: ReaderContext::Primary,
                editor,
                cwd_revision: CwdRevision::new(1),
            })),
        )
        .await
        .expect("enters");
        within("the fence", async {
            loop {
                match bridge
                    .recv()
                    .await
                    .expect("the worker writes to the bridge")
                {
                    ToBridge::Request { id, request } => {
                        if let WorkerRequest::Fence(params) = *request {
                            bridge
                                .answer(
                                    id,
                                    BridgeAnswer::Fence(RootEditorFenceResult::Acknowledged(
                                        FenceAcknowledgement {
                                            fence_id: params.fence_id,
                                            prompt_generation: PromptGeneration::new(2),
                                            reader_revision: ReaderRevision::new(1),
                                            reader_context: ReaderContext::Primary,
                                            queues: QueueDrainReport::CLEAR,
                                            snapshot: KeyQueueSnapshot::drained(),
                                            editor,
                                            cwd_revision: CwdRevision::new(1),
                                        },
                                    )),
                                )
                                .await
                                .expect("acknowledges");
                        }
                    }
                    ToBridge::FencePublished(FencePublication::Published(fence)) => return fence,
                    ToBridge::FencePublished(other) => panic!("the fence was withheld: {other:?}"),
                    _ => {}
                }
            }
        })
        .await
    }

    /// Makes the detach gesture at the empty prompt `fence` stands for, as the root editor's
    /// reader does, and returns once the session has detached the attachment the fence names.
    async fn detach_at_the_prompt(&mut self, fence: &EditorFence) {
        let session_id = self.session_id;
        let (bridge, _) = self.bridge.as_mut().expect("a managed session");
        within(
            "the gesture",
            bridge.send_event(BridgeEvent::EofDetach(RootEofDetachParams {
                session_id,
                fence_id: fence.fence_id,
                prompt_generation: fence.prompt_generation,
                input_epoch: fence.input_epoch,
            })),
        )
        .await
        .expect("submits");
        within("the detach", async {
            loop {
                if let ToBridge::EventResult { result, .. } =
                    bridge.recv().await.expect("the worker answers")
                {
                    match *result {
                        EventOutcome::Detached(detached) => {
                            assert_eq!(detached.detached_attachment, fence.originating_attachment);
                            return;
                        }
                        EventOutcome::Refused(error) => {
                            panic!("the gesture was refused: {error:?}")
                        }
                        _ => {}
                    }
                }
            }
        })
        .await;
    }

    /// Ends what this fixture started: asks for the session's close where the shell does not end
    /// with the session, and stops the task that serves the bridge.
    ///
    /// Wait for the Unix session to drain while Tokio still drives its timers.
    /// On Windows the job ends the shell when the session drops.
    async fn close(&self) {
        drop(kr_worker::testing::ClosedOnDrop::of(&self.runtime));
        if let Some((_, serving)) = self.bridge.as_ref() {
            serving.abort();
        }
        if cfg!(unix) {
            within("session cleanup", self.runtime.wait_closed()).await;
        }
    }
}

async fn wired(script: &str) -> Wired {
    wired_in(script, ShellMode::NativeCompat).await
}

/// A managed session, whose root shell's bridge this test plays.
///
/// What the shell's private hooks report reaches the worker over that bridge, so a test that needs
/// a command block reports one there, exactly as a managed root shell would.
async fn managed() -> Wired {
    wired_in("exec cat", ShellMode::Managed).await
}

async fn wired_in(script: &str, shell_mode: ShellMode) -> Wired {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let config = SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id,
        display_number: DisplayNumber::new(1),
        shell: kr_worker::testing::posix_script(script),
        shell_mode,
        worker_profile: WorkerProfile::HeadlessUser,
        desktop: DesktopBinding::none(),
        dimensions: Dimensions::new(80, 24),
        journal_path: Some(environment.journal_database(session_id)),
        spool_directory: Some(environment.session_spool(session_id)),
        worker_endpoint: None,
        launch_profile: kr_protocol::session::LaunchProfile::default(),
        send_queue_bytes: 8 * 1024 * 1024,
        resident_bytes: 1024 * 1024,
        time: kr_worker::action::time::TimeSources::system(),
    };
    let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
    let process = kr_ipc::identity::current_process_start_identity().expect("a process identity");
    let identity = Arc::new(
        WorkerIdentity::generate(
            session_id,
            SessionEpoch::V1,
            boot.clone(),
            process.clone(),
            PROTOCOL_VERSION,
        )
        .expect("a session key"),
    );
    let store =
        kr_crypto::store::open_store_in(&environment.secrets_dir()).expect("a secret store");
    let controller = ControllerIdentity::initialise(store.store.as_ref(), environment_id)
        .expect("a controller identity");

    // A managed session's bridge endpoint is in its own owner-only runtime directory, on the
    // internal disk, and it is bound before the shell starts.
    let bridge_endpoint = (shell_mode == ShellMode::Managed).then(|| {
        HostEndpoint::open_for_session(
            environment.runtime_root(),
            environment.runtime_dir(),
            session_id,
        )
        .expect("binds the bridge")
    });
    let mut session = Session::open(config).expect("opens the session");
    session.launch().expect("launches the shell");
    if bridge_endpoint.is_some() {
        session.install_fence(FenceDriver::new(
            session_id,
            LeaseView::unheld(InputLeaseEpoch::new(0)),
            Arc::new(SystemContinuousClock::new()),
        ));
    }
    let runtime = Arc::new(
        SessionRuntime::start(session, Arc::new(kr_ipc::clock::SystemSharedClock))
            .expect("starts the runtime"),
    );
    let bridge = match bridge_endpoint {
        Some(host_endpoint) => Some(bridged(&runtime, host_endpoint, session_id, process).await),
        None => None,
    };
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
    let serving = kr_ipc::testing::Serving::spawn(Arc::clone(&service).serve(listener));
    Wired {
        _serving: serving,
        _temp: temp,
        service,
        runtime,
        session_id,
        environment_id,
        endpoint,
        controller: Arc::new(controller),
        boot,
        bridge,
    }
}

/// Registers this test as the managed session's root shell, and returns its side of the bridge.
///
/// The reference bridge runs in this process, so this process is the root shell the worker expects
/// on the endpoint. The integration's hooks are then reported live, which is when a managed root
/// shell starts reporting what its commands do.
async fn bridged(
    runtime: &Arc<SessionRuntime>,
    host_endpoint: HostEndpoint,
    session_id: SessionId,
    process: kr_protocol::identity::ProcessStartIdentity,
) -> (ScriptedBridge, tokio::task::JoinHandle<()>) {
    let address = host_endpoint.address().clone();
    let secret = host_endpoint.secret().clone();
    let expectation = WorkerExpectation {
        session_id,
        root_process: process.clone(),
        supported_editor_abis: vec!["zle-5.9".to_owned()],
        supported_integration_versions: vec!["1".to_owned()],
        launched_package: None,
        already_registered: false,
        gesture: EofGesture::default(),
    };
    let serving = tokio::spawn(
        kr_worker::fence::bridge::BridgeServer::new(
            Arc::clone(runtime),
            host_endpoint,
            expectation,
        )
        .serve(),
    );
    let shell = ReferenceShell::new(ShellKind::Zsh, "/bin/cat", "5.9", "zle-5.9");
    let hello = qualified_hello(&shell, session_id, &address, process, &secret).expect("a hello");
    let (mut bridge, outcome) = within(
        "the bridge's registration",
        ScriptedBridge::connect(&address, &hello),
    )
    .await
    .expect("connects");
    assert!(
        matches!(outcome, HandshakeOutcome::Accepted(_)),
        "a qualified root shell registers: {outcome:?}"
    );
    within(
        "the hooks' report",
        bridge.send_event(BridgeEvent::HooksActivated(HooksActivated {
            session_id,
            prompt_generation: PromptGeneration::new(1),
            modules: Vec::new(),
        })),
    )
    .await
    .expect("reports the hooks live");
    (bridge, serving)
}

// ---------------------------------------------------------------------------------------------
// Who the local owner is
// ---------------------------------------------------------------------------------------------

/// The one question every other test here asks the worker: the local ingress, and no grant.
///
/// The daemon vouches for both, and neither decides it alone. A caller heard on a local socket can
/// act under a grant, and a caller that reached the host any other way is held to a grant even
/// when it names none.
#[test]
fn the_local_owner_is_the_local_ingress_holding_no_grant() {
    assert!(Caller::local(ActorId::new("local:501").expect("an actor")).is_local_owner());
    for ingress in ActorIngress::ALL.iter().copied() {
        for grant_id in [
            Nullable::null(),
            Nullable::some(GrantId::new(Uuid::from_bytes([7; 16]))),
        ] {
            let under_a_grant = grant_id.is_present();
            let caller = Caller::forwarded(
                &ActorEnvelope {
                    ingress,
                    grant_id,
                    ..the_owner_forwarded()
                },
                &CanonicalSet::new(),
            );
            assert_eq!(
                caller.is_local_owner(),
                ingress == ActorIngress::LocalIpc && !under_a_grant,
                "{ingress:?}, under a grant: {under_a_grant}"
            );
        }
    }
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-10.50: the screen an attachment is drawn
// ---------------------------------------------------------------------------------------------

/// KR-REQ-10.50: a caller the daemon heard on its local socket, acting under a grant, is drawn the
/// screen that is showing and never the buffer behind it.
///
/// Section 10's live-screen exception is the most of the screen a grant is drawn, and the socket
/// the daemon heard the caller on does not change what the caller holds, which is a grant.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_local_caller_under_a_grant_is_drawn_the_live_screen_alone() {
    let wired = wired(TWO_BUFFERS).await;
    common::produced(&wired.runtime, SCREEN_DRAWN).await;

    let mut proxy = wired.daemon(ControllerConnectionRole::Proxy).await;
    let drawn = wired
        .drawn_for(&mut proxy, &local_under_a_grant(1), true)
        .await;
    assert!(
        !carries(&drawn, BEHIND),
        "a caller under a grant is drawn nothing of the buffer that is not showing: {}",
        printable(&drawn)
    );

    drop(proxy);
    wired.close().await;
}

/// KR-REQ-10.50: the local owner is drawn the whole screen on either socket, and a paired device
/// the screen that is showing, as each always was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_local_owner_is_drawn_the_whole_screen_and_a_device_the_live_screen() {
    let wired = wired(TWO_BUFFERS).await;
    common::produced(&wired.runtime, SCREEN_DRAWN).await;

    // The owner in one of its own windows. It holds no grant to be narrowed by, so it is drawn the
    // buffer behind the application as well as the one in front.
    let mut window = wired.window().await;
    let drawn = wired.drawn_in(&mut window).await;
    assert!(
        carries(&drawn, BEHIND),
        "the owner is drawn the buffer that is not showing too: {}",
        printable(&drawn)
    );

    // The same owner as the daemon forwards it. Another socket, the same caller.
    let mut proxy = wired.daemon(ControllerConnectionRole::Proxy).await;
    let drawn = wired
        .drawn_for(&mut proxy, &the_owner_forwarded(), false)
        .await;
    assert!(
        carries(&drawn, BEHIND),
        "the owner the daemon forwards is drawn the buffer that is not showing too: {}",
        printable(&drawn)
    );

    // A paired device is drawn the screen that is showing, and nothing behind it. The daemon has
    // had the worker acknowledge the revision the device's grant was checked at.
    common::announced_over_a_link_of_its_own(
        &wired.endpoint,
        &wired.controller,
        &wired.boot,
        wired.environment_id,
        1,
        1,
    )
    .await;
    let mut phone = wired.daemon(ControllerConnectionRole::Proxy).await;
    let drawn = wired.drawn_for(&mut phone, &device(1), true).await;
    assert!(
        !carries(&drawn, BEHIND),
        "a device is drawn nothing of the buffer that is not showing: {}",
        printable(&drawn)
    );

    drop((window, proxy, phone));
    wired.close().await;
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-10.49: who is served the session's retained output
// ---------------------------------------------------------------------------------------------

/// KR-REQ-10.49: a caller acting under a grant that forwarded no history scope with its read is
/// refused the session's retained output, a paired device the daemon forwarded anyway included.
///
/// A history page is a byte range and a grant's history scope is a moment in time, so a page is
/// narrowed through the scope that comes with the read. Without one there is nothing to narrow
/// by, and the worker refuses rather than serve more than the grant allows, whichever socket the
/// read came in on; only the local owner, who holds no grant, reads without one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_caller_under_a_grant_that_sent_no_history_scope_is_refused_the_retained_history() {
    let wired = wired(TWO_BUFFERS).await;
    common::produced(&wired.runtime, SCREEN_DRAWN).await;

    let mut proxy = wired.daemon(ControllerConnectionRole::Proxy).await;
    let refused = wired
        .page_for(&mut proxy, &local_under_a_grant(1))
        .await
        .expect_err("a caller under a grant is not served the retained output");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(
        refused.message.contains("retained history"),
        "the refusal says what it withheld: {refused:?}"
    );

    // A paired device the daemon forwarded with no scope is refused here in the same words.
    let mut phone = wired.daemon(ControllerConnectionRole::Proxy).await;
    let refused = wired
        .page_for(&mut phone, &device(1))
        .await
        .expect_err("a device is not served the retained output");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(refused.message.contains("retained history"), "{refused:?}");

    drop((proxy, phone));
    wired.close().await;
}

/// KR-REQ-10.50: the screen an issuer is shown before a share exists is the owner's read. A caller
/// acting under a grant is refused it, whichever socket it came in on, a paired device the daemon
/// forwarded anyway included; the owner is served it in one of its windows and as the daemon
/// forwards it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_local_owner_previews_the_screen() {
    let wired = wired(TWO_BUFFERS).await;
    common::produced(&wired.runtime, SCREEN_DRAWN).await;

    let mut proxy = wired.daemon(ControllerConnectionRole::Proxy).await;
    for actor in [local_under_a_grant(1), device(1)] {
        let refused = wired
            .preview_for(&mut proxy, &actor)
            .await
            .expect_err("a caller under a grant is not given the screen");
        assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    }

    let forwarded = wired
        .preview_for(&mut proxy, &the_owner_forwarded())
        .await
        .expect("the owner the daemon forwards previews the screen")
        .screen
        .0
        .expect("the scope includes the screen");
    assert!(
        forwarded
            .lines
            .iter()
            .any(|line| line.contains("kr-the-application-screen")),
        "{forwarded:?}"
    );
    let mut window = wired.window().await;
    let in_a_window = wired
        .preview_in(&mut window)
        .await
        .expect("the owner previews the screen in one of its windows");
    assert!(in_a_window.screen.0.is_some());

    drop((window, proxy));
    wired.close().await;
}

/// KR-REQ-10.49: the local owner reads the session's retained output on either socket, as it
/// always did.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_local_owner_reads_the_retained_history_on_either_socket() {
    let wired = wired(TWO_BUFFERS).await;
    common::produced(&wired.runtime, SCREEN_DRAWN).await;

    // In one of its own windows, it reads everything the application wrote, the line the buffer
    // behind the application holds included.
    let mut window = wired.window().await;
    let page = wired
        .page_in(&mut window)
        .await
        .expect("the owner reads the retained output");
    assert!(
        carries(page.bytes.as_slice(), BEHIND),
        "{}",
        printable(page.bytes.as_slice())
    );

    // And as the daemon forwards it.
    let mut proxy = wired.daemon(ControllerConnectionRole::Proxy).await;
    let page = wired
        .page_for(&mut proxy, &the_owner_forwarded())
        .await
        .expect("the owner the daemon forwards reads the retained output");
    assert!(
        carries(page.bytes.as_slice(), BEHIND),
        "{}",
        printable(page.bytes.as_slice())
    );

    drop((window, proxy));
    wired.close().await;
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-10.49: the last command a session read carries
// ---------------------------------------------------------------------------------------------

/// KR-REQ-10.49: a caller the daemon heard on its local socket, acting under a grant, is given a
/// session's last command only when a history scope came with the read and reaches back to when
/// the command started, and so is a paired device.
///
/// The command block is a command line and the directory it ran in: what a person typed, and
/// where. That is retained history, which the shared filter decides by the moment it was produced,
/// and a caller with no scope to decide it by is given none of it. The rest of the read is
/// metadata and is served either way. The daemon narrows a paired device's own read by the same
/// rule before it answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_local_caller_under_a_grant_reads_the_last_command_only_inside_its_scope() {
    let mut wired = managed().await;
    let started_at_ms = kr_ipc::now_ms().get();
    wired.report_command("cargo test", started_at_ms).await;

    let caller = local_under_a_grant(1);
    let mut proxy = wired.daemon(ControllerConnectionRole::Proxy).await;
    // No scope came with the read, so nothing here can place the command inside the grant.
    let read = wired.read_for(&mut proxy, &caller, None).await;
    assert!(
        read.last_command_block.0.is_none(),
        "a caller under a grant with no scope is given no command: {read:?}"
    );
    assert_eq!(
        read.session.session_id, wired.session_id,
        "and the rest of the read is served"
    );
    // A scope whose history begins after the command started, and one that retains no history at
    // all: the live screen it includes is not a command line.
    for (history, what) in [
        (
            reaching(Some(started_at_ms + 1)),
            "begins after the command",
        ),
        (reaching(None), "retains no history"),
    ] {
        let read = wired.read_for(&mut proxy, &caller, Some(history)).await;
        assert!(
            read.last_command_block.0.is_none(),
            "a scope that {what} is given no command: {read:?}"
        );
    }
    // A scope that reaches back to when the command started is given it.
    let read = wired
        .read_for(&mut proxy, &caller, Some(reaching(Some(started_at_ms))))
        .await;
    assert_eq!(
        read.last_command_block.0.map(|block| block.command),
        Some("cargo test".to_owned())
    );

    // A paired device the daemon forwarded with no scope is given no command either.
    let mut phone = wired.daemon(ControllerConnectionRole::Proxy).await;
    let read = wired.read_for(&mut phone, &device(1), None).await;
    assert!(read.last_command_block.0.is_none(), "{read:?}");

    drop((proxy, phone));
    wired.close().await;
}

/// KR-REQ-10.49: the local owner reads the last command on either socket, as it always did.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_local_owner_reads_the_last_command_on_either_socket() {
    let mut wired = managed().await;
    wired
        .report_command("cargo test", kr_ipc::now_ms().get())
        .await;

    // In one of its own windows.
    let mut window = wired.window().await;
    let read = wired.read_in(&mut window).await;
    assert_eq!(
        read.last_command_block.0.map(|block| block.command),
        Some("cargo test".to_owned())
    );

    // And as the daemon forwards it.
    let mut proxy = wired.daemon(ControllerConnectionRole::Proxy).await;
    let read = wired
        .read_for(&mut proxy, &the_owner_forwarded(), None)
        .await;
    assert_eq!(
        read.last_command_block.0.map(|block| block.command),
        Some("cargo test".to_owned())
    );

    drop((window, proxy));
    wired.close().await;
}

/// Privacy mode removes a session's kept command records when it turns on: a command typed before
/// it is not served by a read of the session while it is on.
///
/// The command line is what a person typed and can hold a secret, so it is content, and privacy
/// mode disables the retention of a session's content history.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_typed_before_privacy_mode_is_not_served_while_it_is_on() {
    let mut wired = managed().await;
    wired
        .report_command("cargo test", kr_ipc::now_ms().get())
        .await;
    let mut window = wired.window().await;
    let read = wired.read_in(&mut window).await;
    assert_eq!(
        read.last_command_block.0.map(|block| block.command),
        Some("cargo test".to_owned()),
        "the control: the command is served before privacy mode is on"
    );

    wired
        .runtime
        .session()
        .enable_privacy(kr_worker::privacy::PrivacyGeneration::new(1), &mut [])
        .expect("privacy mode turns on");

    let read = wired.read_in(&mut window).await;
    drop(window);
    wired.close().await;
    assert!(
        read.last_command_block.0.is_none(),
        "no command record is served while privacy mode is on: {read:?}"
    );
}

/// The foreground line of a session whose command records privacy mode removed says what it says
/// for a session that has none. The answers the shell's questions were given for the line that ran
/// before are removed with the records, so the foreground line names none of them.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_foreground_line_with_no_command_record_says_what_it_says_for_a_fresh_session() {
    let mut wired = managed().await;
    let fresh = wired
        .runtime
        .session()
        .foreground()
        .expect("the foreground is read")
        .answered;
    wired.resolve_command("/bin/ls").await;
    wired.report_command("ls", kr_ipc::now_ms().get()).await;
    let named = wired
        .runtime
        .session()
        .foreground()
        .expect("the foreground is read")
        .answered;
    assert!(
        !named.is_empty(),
        "the control: the line the newest record names is given its answers"
    );

    wired
        .runtime
        .session()
        .enable_privacy(kr_worker::privacy::PrivacyGeneration::new(1), &mut [])
        .expect("privacy mode turns on");
    let after = wired
        .runtime
        .session()
        .foreground()
        .expect("the foreground is read")
        .answered;
    wired.close().await;
    assert_eq!(
        after, fresh,
        "with the records removed the foreground line names no answer, as for a fresh session"
    );
}

/// While privacy mode is on the foreground line still names the answers the shell's question was
/// given for the line it runs, so a program adopted under privacy mode keeps its bypass. What the
/// session keeps for that is the line's number: no text and no folder.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_foreground_line_names_the_answers_of_the_running_line_under_privacy_mode() {
    let mut wired = managed().await;
    wired
        .runtime
        .session()
        .enable_privacy(kr_worker::privacy::PrivacyGeneration::new(1), &mut [])
        .expect("privacy mode turns on");
    let bypass = wired.resolve_command("/bin/ls").await;
    wired.report_command("ls", kr_ipc::now_ms().get()).await;
    let (foreground, kept) = {
        let session = wired.runtime.session();
        (
            session.foreground().expect("the foreground is read"),
            session.last_command_block(),
        )
    };
    wired.close().await;
    assert_eq!(
        foreground.answered,
        [("/bin/ls".to_owned(), bypass)],
        "the foreground line names the executable and the bypass the shell was answered with"
    );
    assert!(
        foreground.private,
        "and says that its answers name no program"
    );
    assert!(
        kept.is_none(),
        "while no record of the line, text or folder, is kept: {kept:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-10.51: the questions a caller reads
// ---------------------------------------------------------------------------------------------

/// KR-REQ-10.51: a caller the daemon heard on its local socket, acting under a grant, reads the
/// questions its grant's history scope admits and no others, and so does a paired device.
///
/// A question is session content: what an application asked and, once it is answered, the answer.
/// One asked at or after the moment the scope reaches back to is read in any state. One the grant
/// names is read however early it was asked, but only while it is open: the grant permits that
/// current decision, not the record it leaves once decided. Everything else is withheld. A read
/// naming a question outside the scope is refused, and a read whose scope did not come with it is
/// refused with the reason rather than answered with everything.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_local_caller_under_a_grant_reads_only_the_questions_its_scope_admits() {
    let wired = wired("sleep 120").await;
    // Three questions asked a minute ago, and two asked now; one of each pair is answered.
    let unnamed = wired.ask("unnamed", 60_000);
    let named = wired.ask("named", 60_000);
    let named_answered = wired.ask("named-answered", 60_000);
    let bound = kr_ipc::now_ms().get() - 30_000;
    let later = wired.ask("later", 0);
    let later_answered = wired.ask("later-answered", 0);
    wired.resolve(&named_answered);
    wired.resolve(&later_answered);
    let scope = HistoryScope {
        named_questions: [named.question_id, named_answered.question_id]
            .into_iter()
            .collect(),
        ..reaching(Some(bound))
    };
    let admitted = vec![
        named.question_id,
        later.question_id,
        later_answered.question_id,
    ];

    for caller in [local_under_a_grant(1), device(1)] {
        let mut proxy = wired.daemon(ControllerConnectionRole::Proxy).await;
        assert_eq!(
            wired
                .questions_for(&mut proxy, &caller, Some(scope.clone()), None)
                .await
                .expect("the questions are read"),
            admitted,
            "the named open question and those asked after the bound, and nothing else, for \
             {:?}",
            caller.ingress
        );
        // Named one at a time: the open one it names is read, and the one it names that has been
        // answered, and the one it never named, are refused as outside the scope.
        assert_eq!(
            wired
                .questions_for(
                    &mut proxy,
                    &caller,
                    Some(scope.clone()),
                    Some(named.question_id)
                )
                .await
                .expect("the named open question is read"),
            vec![named.question_id]
        );
        for outside in [&named_answered, &unnamed] {
            let refused = wired
                .questions_for(
                    &mut proxy,
                    &caller,
                    Some(scope.clone()),
                    Some(outside.question_id),
                )
                .await
                .expect_err("a question outside the scope is not read");
            assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
        }
        // No scope came with the read: nothing here can hold it to the grant, so it is refused.
        let refused = wired
            .questions_for(&mut proxy, &caller, None, None)
            .await
            .expect_err("a read under a grant whose scope did not come is refused");
        assert_eq!(
            refused.code,
            ErrorCode::UnsupportedCapability,
            "{refused:?}"
        );
        drop(proxy);
    }
    wired.close().await;
}

/// KR-REQ-10.51: a worker says, in its answer to the daemon's hello, that it holds a question read
/// to the scope the read carries, beside saying that it reads one: a daemon sends a question read
/// with a scope only to a worker that says both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_states_that_it_holds_a_question_read_to_its_scope() {
    let wired = wired("sleep 120").await;
    let daemon = within(
        "the daemon's connection",
        BoundLink::connect(&wired.endpoint, build()),
    )
    .await
    .expect("connects as the daemon");
    let stated = &daemon.acknowledgement().capabilities;
    for capability in [
        kr_protocol::local::FORWARDED_HISTORY_SCOPE,
        kr_protocol::local::FORWARDED_QUESTION_SCOPE,
        kr_protocol::local::FORWARDED_SCREEN_BASIS,
        kr_protocol::local::FORWARDED_ITEM_REACH,
    ] {
        assert!(
            stated.iter().any(|stated| stated.as_str() == capability),
            "{capability} is not stated: {stated:?}"
        );
    }
    drop(daemon);
    wired.close().await;
}

/// KR-REQ-10.51: the local owner reads every question, answered ones included, on either socket,
/// as it always did.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_local_owner_reads_every_question_on_either_socket() {
    let wired = wired("sleep 120").await;
    let earlier = wired.ask("earlier", 60_000);
    let answered = wired.ask("answered", 60_000);
    let later = wired.ask("later", 0);
    wired.resolve(&answered);
    let every = vec![earlier.question_id, answered.question_id, later.question_id];

    // In one of its own windows.
    let mut window = wired.window().await;
    assert_eq!(wired.questions_in(&mut window).await, every);

    // And as the daemon forwards it, with no scope, since it acts under no grant.
    let mut proxy = wired.daemon(ControllerConnectionRole::Proxy).await;
    assert_eq!(
        wired
            .questions_for(&mut proxy, &the_owner_forwarded(), None, None)
            .await
            .expect("the owner reads the questions"),
        every
    );

    drop((window, proxy));
    wired.close().await;
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-10.41: whose attachment a caller may detach
// ---------------------------------------------------------------------------------------------

/// KR-REQ-10.41: a caller the daemon heard on its local socket, acting under a grant, detaches the
/// attachments its own connection made and nothing else.
///
/// An attachment identifier is not permission. Detaching another window's attachment is something
/// the owner does on purpose; a caller under a grant is somebody else, whichever socket it came in
/// on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_local_caller_under_a_grant_detaches_only_what_its_own_connection_made() {
    let wired = wired("sleep 120").await;
    let mut window = wired.window().await;
    let owners = wired
        .attach_in(&mut window, &[AttachmentCapability::ObserveTerminal])
        .await
        .attachment
        .attachment_id;

    let caller = local_under_a_grant(1);
    let mut proxy = wired.daemon(ControllerConnectionRole::Proxy).await;
    let refused = wired
        .forward(
            &mut proxy,
            &caller,
            &[ActionRight::SessionView],
            Method::SessionDetach,
            &detaching(owners),
        )
        .await
        .expect_err("a caller under a grant cannot detach the owner's window");
    assert_eq!(
        refused.code,
        ErrorCode::AmbiguousAttachment,
        "the refusal names the attachment: {refused:?}"
    );
    assert!(
        wired.attached(owners),
        "and the owner's window is still attached"
    );

    // Its own attachment it may detach.
    let its_own = wired
        .attach_for(
            &mut proxy,
            &caller,
            &[ActionRight::SessionView],
            &[AttachmentCapability::ObserveTerminal],
        )
        .await
        .attachment
        .attachment_id;
    wired
        .forward(
            &mut proxy,
            &caller,
            &[ActionRight::SessionView],
            Method::SessionDetach,
            &detaching(its_own),
        )
        .await
        .expect("a caller detaches what its own connection made");
    assert!(!wired.attached(its_own));

    drop((window, proxy));
    wired.close().await;
}

/// KR-REQ-10.41: the local owner detaches another window's attachment on either socket, and a
/// paired device does not, as each always did.
///
/// KR-REQ-07.52, the part about detaching: a detach removes only the attachment it names, and the
/// session and its shell go on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_local_owner_detaches_another_windows_attachment_and_a_device_does_not() {
    let wired = wired("sleep 120").await;
    let mut window = wired.window().await;
    let first = wired
        .attach_in(&mut window, &[AttachmentCapability::ObserveTerminal])
        .await
        .attachment
        .attachment_id;
    let second = wired
        .attach_in(&mut window, &[AttachmentCapability::ObserveTerminal])
        .await
        .attachment
        .attachment_id;

    // A paired device is refused another connection's attachment.
    let mut phone = wired.daemon(ControllerConnectionRole::Proxy).await;
    let refused = wired
        .forward(
            &mut phone,
            &device(1),
            &[ActionRight::SessionView],
            Method::SessionDetach,
            &detaching(first),
        )
        .await
        .expect_err("a device cannot detach the owner's window");
    assert_eq!(refused.code, ErrorCode::AmbiguousAttachment, "{refused:?}");
    assert!(wired.attached(first));

    // The owner as the daemon forwards it detaches another window's attachment.
    let mut proxy = wired.daemon(ControllerConnectionRole::Proxy).await;
    wired
        .forward(
            &mut proxy,
            &the_owner_forwarded(),
            &[],
            Method::SessionDetach,
            &detaching(first),
        )
        .await
        .expect("the owner the daemon forwards detaches another window's attachment");
    assert!(!wired.attached(first));
    assert!(
        wired.attached(second),
        "the other attachment stays when one is detached"
    );
    assert_eq!(
        wired.runtime.state(),
        kr_protocol::session::SessionState::Live,
        "and so does the session"
    );

    // And so does the owner in another of its own windows.
    let mut other_window = wired.window().await;
    within(
        "the detach",
        other_window.mutate(
            Method::SessionDetach,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &detaching(second),
        ),
    )
    .await
    .expect("the call reaches the worker")
    .expect("the owner detaches another window's attachment");
    assert!(!wired.attached(second));

    drop((window, phone, proxy, other_window));
    wired.close().await;
}

/// KR-REQ-10.41: a detach a caller may not make is refused before anything changes, and so it is
/// recorded as a rejection, never dispatched, rather than as an outcome nobody can establish: a
/// caller under a grant and a paired device each naming another connection's attachment.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_detach_refused_for_another_connections_attachment_is_recorded_as_rejected() {
    let wired = wired("sleep 120").await;
    let mut window = wired.window().await;
    let owners = wired
        .attach_in(&mut window, &[AttachmentCapability::ObserveTerminal])
        .await
        .attachment
        .attachment_id;

    let mut proxy = wired.daemon(ControllerConnectionRole::Proxy).await;
    for (actor, number) in [(local_under_a_grant(1), 71_u8), (device(1), 72)] {
        let action_id = ActionId::new(Uuid::from_bytes([number; 16]));
        let refused = wired
            .forward_action(
                &mut proxy,
                &actor,
                &[ActionRight::SessionView],
                Method::SessionDetach,
                &detaching(owners),
                action_id,
            )
            .await
            .expect_err("another connection's attachment is not this caller's to detach");
        assert_eq!(refused.code, ErrorCode::AmbiguousAttachment, "{refused:?}");
        let receipt = wired.receipt(actor.actor_id.as_str(), action_id);
        assert_eq!(
            receipt.state,
            ReceiptState::Rejected,
            "a refusal decided before anything changed is not an unknown outcome: {receipt:?}"
        );
        assert_eq!(
            receipt.error.as_ref().map(|error| error.code),
            Some(ErrorCode::AmbiguousAttachment),
            "{receipt:?}"
        );
        assert!(
            wired.attached(owners),
            "the owner's window is still attached"
        );
    }

    drop((window, proxy));
    wired.close().await;
}

/// KR-REQ-10.41, the control: a detach whose effect cannot be established once its dispatch
/// marker is written stays `unknown`, never a rejection. The attachment that owns the session's
/// size is detached, and the claim it would hand the size to is one the session's budget refuses
/// after the attachment has been removed: the attachment is gone and the size did not move, which
/// is not a refusal decided before anything changed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_detach_whose_succession_fails_after_its_marker_stays_unknown() {
    let wired = wired("sleep 120").await;
    let mut proxy = wired.daemon(ControllerConnectionRole::Proxy).await;
    let owner = the_owner_forwarded();
    let claiming = |dimensions: Dimensions| SessionAttachParams {
        claim_geometry: true,
        dimensions: Nullable::some(dimensions),
        ..wired.terminal(&[
            AttachmentCapability::ObserveTerminal,
            AttachmentCapability::Geometry,
        ])
    };
    let sized: SessionAttachResult = wired
        .forward(
            &mut proxy,
            &owner,
            &[],
            Method::SessionAttach,
            &claiming(Dimensions::new(80, 24)),
        )
        .await
        .expect("the claim is admitted")
        .to_typed()
        .expect("an attachment");
    let sized = sized.attachment.attachment_id;
    // Valid dimensions, whose two screen buffers the session's budget does not hold: a claim that
    // does not own the size is admitted without them, and the size is only asked for when the
    // claim succeeds to it.
    wired
        .forward(
            &mut proxy,
            &owner,
            &[],
            Method::SessionAttach,
            &claiming(Dimensions::new(2_000, 130)),
        )
        .await
        .expect("a second claim is admitted");

    let action_id = ActionId::new(kr_ipc::new_uuid());
    let failed = wired
        .forward_action(
            &mut proxy,
            &owner,
            &[],
            Method::SessionDetach,
            &detaching(sized),
            action_id,
        )
        .await
        .expect_err("the size cannot be handed on");
    assert_eq!(failed.code, ErrorCode::ResourceUnavailable, "{failed:?}");
    assert!(
        !wired.attached(sized),
        "the attachment is gone all the same"
    );
    let receipt = wired.receipt("local:the-owner", action_id);
    assert_eq!(
        receipt.state,
        ReceiptState::Unknown,
        "a failure after the marker is an outcome nobody can establish: {receipt:?}"
    );

    drop(proxy);
    wired.close().await;
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-10.45: whose input lease an authority revision fences
// ---------------------------------------------------------------------------------------------

/// KR-REQ-10.45: the empty-prompt gesture detaches an attachment made under a grant inside the
/// session, not through the service's own detach, and the service still counts as made under a
/// grant only attachments the session has: once another attachment is made, the one the gesture
/// detached is no longer among them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_attachment_the_empty_prompt_gesture_detaches_is_no_longer_counted_as_granted() {
    let mut wired = managed().await;
    let caller = local_under_a_grant(1);
    let observe_and_type = [
        AttachmentCapability::ObserveTerminal,
        AttachmentCapability::Input,
    ];
    let mut proxy = wired.daemon(ControllerConnectionRole::Proxy).await;
    let granted = wired
        .attach_for(&mut proxy, &caller, WATCH_AND_TYPE, &observe_and_type)
        .await
        .attachment
        .attachment_id;
    wired
        .acquire_for(&mut proxy, &caller, WATCH_AND_TYPE, granted)
        .await;
    assert_eq!(wired.lease_holder(), Some(granted));
    assert!(wired.service.holds_granted_attachment(granted));

    let fence = wired.fence_at_the_prompt().await;
    assert_eq!(fence.originating_attachment, granted);
    wired.detach_at_the_prompt(&fence).await;
    assert!(!wired.attached(granted), "the gesture detached it");

    let other = wired
        .attach_for(
            &mut proxy,
            &caller,
            &[ActionRight::SessionView],
            &[AttachmentCapability::ObserveTerminal],
        )
        .await
        .attachment
        .attachment_id;
    assert!(wired.service.holds_granted_attachment(other));
    assert!(
        !wired.service.holds_granted_attachment(granted),
        "the attachment the gesture detached is no longer counted as made under a grant"
    );

    drop(proxy);
    wired.close().await;
}

/// KR-REQ-10.45: the empty-prompt gesture detaches an attachment made under a grant inside the
/// session, and nothing the service holds about that attachment outlives it: it is not left for
/// the next attach or read to clear.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_empty_prompt_gesture_leaves_nothing_of_a_granted_attachment_behind() {
    let mut wired = managed().await;
    let caller = local_under_a_grant(1);
    let observe_and_type = [
        AttachmentCapability::ObserveTerminal,
        AttachmentCapability::Input,
    ];
    let mut proxy = wired.daemon(ControllerConnectionRole::Proxy).await;
    let granted = wired
        .attach_for(&mut proxy, &caller, WATCH_AND_TYPE, &observe_and_type)
        .await
        .attachment
        .attachment_id;
    wired
        .acquire_for(&mut proxy, &caller, WATCH_AND_TYPE, granted)
        .await;
    assert!(wired.service.holds_granted_attachment(granted));

    let fence = wired.fence_at_the_prompt().await;
    assert_eq!(fence.originating_attachment, granted);
    wired.detach_at_the_prompt(&fence).await;
    assert!(!wired.attached(granted), "the gesture detached it");
    assert!(
        !wired.service.holds_granted_attachment(granted),
        "and nothing of it is held as an attachment made under a grant"
    );

    drop(proxy);
    wired.close().await;
}

/// KR-REQ-10.45, the control: an attachment made under a grant that its own connection detaches
/// through the service at the same prompt, rather than by the gesture, goes from what the service
/// holds at once, as it always did.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_granted_attachment_detached_through_the_service_at_the_prompt_is_let_go_at_once() {
    let mut wired = managed().await;
    let caller = local_under_a_grant(1);
    let observe_and_type = [
        AttachmentCapability::ObserveTerminal,
        AttachmentCapability::Input,
    ];
    let mut proxy = wired.daemon(ControllerConnectionRole::Proxy).await;
    let granted = wired
        .attach_for(&mut proxy, &caller, WATCH_AND_TYPE, &observe_and_type)
        .await
        .attachment
        .attachment_id;
    wired
        .acquire_for(&mut proxy, &caller, WATCH_AND_TYPE, granted)
        .await;
    let fence = wired.fence_at_the_prompt().await;
    assert_eq!(fence.originating_attachment, granted);

    wired
        .forward(
            &mut proxy,
            &caller,
            &[ActionRight::SessionView],
            Method::SessionDetach,
            &detaching(granted),
        )
        .await
        .expect("its own attachment is detached");
    assert!(!wired.attached(granted));
    assert!(
        !wired.service.holds_granted_attachment(granted),
        "and it is no longer held as made under a grant"
    );

    drop(proxy);
    wired.close().await;
}

/// KR-REQ-10.45: an authority revision takes the input lease from a caller the daemon heard on its
/// local socket, acting under a grant.
///
/// A revision replaces the authority a grant carries, and the lease is what lets its holder's
/// keystrokes reach the application, so the lease goes with the authority. Which socket the grant
/// was presented on is no part of that.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revision_takes_the_lease_from_a_local_caller_under_a_grant() {
    let wired = wired("sleep 120").await;
    let mut authority = wired.daemon(ControllerConnectionRole::Authority).await;

    let caller = local_under_a_grant(1);
    let mut proxy = wired.daemon(ControllerConnectionRole::Proxy).await;
    let attachment_id = wired
        .attach_for(
            &mut proxy,
            &caller,
            WATCH_AND_TYPE,
            &[
                AttachmentCapability::ObserveTerminal,
                AttachmentCapability::Input,
            ],
        )
        .await
        .attachment
        .attachment_id;
    wired
        .acquire_for(&mut proxy, &caller, WATCH_AND_TYPE, attachment_id)
        .await;

    wired.revise(&mut authority, 2).await;
    assert_eq!(
        wired.lease_holder(),
        None,
        "the revision took the lease from the grant it replaced"
    );

    drop((authority, proxy));
    wired.close().await;
}

/// KR-REQ-10.45: an authority revision takes a paired device's lease and leaves the local owner's
/// on either socket, as it always did.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revision_takes_a_devices_lease_and_leaves_the_local_owners() {
    let wired = wired("sleep 120").await;
    let mut authority = wired.daemon(ControllerConnectionRole::Authority).await;
    let observe_and_type = [
        AttachmentCapability::ObserveTerminal,
        AttachmentCapability::Input,
    ];

    // A paired device's lease goes with the authority its grant carried. The worker has
    // acknowledged the revision the device's grant was checked at.
    wired.revise(&mut authority, 1).await;
    let mut phone = wired.daemon(ControllerConnectionRole::Proxy).await;
    let phones = wired
        .attach_for(&mut phone, &device(1), WATCH_AND_TYPE, &observe_and_type)
        .await
        .attachment
        .attachment_id;
    wired
        .acquire_for(&mut phone, &device(1), WATCH_AND_TYPE, phones)
        .await;
    wired.revise(&mut authority, 2).await;
    assert_eq!(wired.lease_holder(), None, "the device's lease went");

    // The owner's stays, in one of its own windows. No revision replaces the operating-system
    // identity it rests on.
    let mut window = wired.window().await;
    let owners = wired
        .attach_in(&mut window, &observe_and_type)
        .await
        .attachment
        .attachment_id;
    common::take_the_keys(&mut window, wired.environment_id, wired.session_id, owners).await;
    assert_eq!(wired.lease_holder(), Some(owners));
    wired.revise(&mut authority, 3).await;
    assert_eq!(
        wired.lease_holder(),
        Some(owners),
        "the owner's lease stays"
    );

    // And as the daemon forwards it.
    let mut proxy = wired.daemon(ControllerConnectionRole::Proxy).await;
    let forwarded = wired
        .attach_for(&mut proxy, &the_owner_forwarded(), &[], &observe_and_type)
        .await
        .attachment
        .attachment_id;
    wired
        .acquire_for(&mut proxy, &the_owner_forwarded(), &[], forwarded)
        .await;
    wired.revise(&mut authority, 4).await;
    assert_eq!(
        wired.lease_holder(),
        Some(forwarded),
        "the lease of the owner the daemon forwards stays"
    );

    drop((authority, phone, window, proxy));
    wired.close().await;
}

/// The grant and the device [`device`] acts under.
fn devices_grant() -> GrantId {
    GrantId::new(Uuid::from_bytes([5; 16]))
}

fn devices_own_id() -> DeviceId {
    DeviceId::new(Uuid::from_bytes([4; 16]))
}

/// A grant and a device that are not [`device`]'s.
fn a_stranger() -> (GrantId, DeviceId) {
    (
        GrantId::new(Uuid::from_bytes([9; 16])),
        DeviceId::new(Uuid::from_bytes([8; 16])),
    )
}

/// The reach of the revisions after `since` when they withdrew this grant and no device.
fn grant_reach(since: u64, grant_id: GrantId) -> RevisionReach {
    RevisionReach::Within {
        since: AuthorityRevision::new(since),
        grants: [grant_id].into_iter().collect(),
        devices: CanonicalSet::new(),
    }
}

/// The reach of the revisions after `since` when they withdrew this device and no grant.
fn device_reach(since: u64, device_id: DeviceId) -> RevisionReach {
    RevisionReach::Within {
        since: AuthorityRevision::new(since),
        grants: CanonicalSet::new(),
        devices: [device_id].into_iter().collect(),
    }
}

/// A worker that has acknowledged revision 2 and a phone that holds its input lease under
/// [`device`]'s grant, at that revision.
struct Typing {
    authority: BoundLink,
    phone: BoundLink,
    attachment: AttachmentId,
    // Declared last: the directory is removed after every field above has let go of its files.
    wired: Wired,
}

const OBSERVE_AND_TYPE: [AttachmentCapability; 2] = [
    AttachmentCapability::ObserveTerminal,
    AttachmentCapability::Input,
];

impl Typing {
    async fn start() -> Self {
        Self::start_with("sleep 120").await
    }

    async fn start_with(script: &str) -> Self {
        let wired = wired(script).await;
        let mut authority = wired.daemon(ControllerConnectionRole::Authority).await;
        let mut phone = wired.daemon(ControllerConnectionRole::Proxy).await;
        // The first revision this worker is told has no revision before it that it acknowledged,
        // so it is taken as the whole host's.
        wired.revise(&mut authority, 2).await;
        let attachment = wired
            .attach_for(&mut phone, &device(2), WATCH_AND_TYPE, &OBSERVE_AND_TYPE)
            .await
            .attachment
            .attachment_id;
        wired
            .acquire_for(&mut phone, &device(2), WATCH_AND_TYPE, attachment)
            .await;
        Self {
            wired,
            authority,
            phone,
            attachment,
        }
    }

    /// Takes the lease again at `revision`, which the daemon has validated the phone at by now.
    ///
    /// The daemon has the worker acknowledge that revision before it takes the lease the phone's
    /// dispatch travels with: a revision whose fence the worker ran by itself has been installed
    /// and not acknowledged, and the daemon's announcement of it again does that.
    async fn takes_the_lease_again(&mut self, revision: u64) {
        self.wired.revise(&mut self.authority, revision).await;
        self.wired
            .acquire_for(
                &mut self.phone,
                &device(revision),
                WATCH_AND_TYPE,
                self.attachment,
            )
            .await;
    }

    fn holds_the_lease(&self) -> bool {
        self.wired.lease_holder() == Some(self.attachment)
    }

    async fn close(self) {
        drop((self.authority, self.phone));
        self.wired.close().await;
    }
}

/// KR-REQ-10.45: a revision takes the input lease of the callers its reach names, and no other
/// caller's.
///
/// A device that withdraws what it delegated changes its own subtree of grants. Another device
/// that holds the input lease under a grant outside it keeps the lease and goes on typing at its
/// epoch; the device whose grant, or whose pairing, the revision named loses it, with whatever it
/// had not delivered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revision_takes_the_lease_of_the_grants_and_devices_it_names_and_no_other() {
    let mut typing = Typing::start().await;
    let (stranger_grant, stranger_device) = a_stranger();

    typing
        .wired
        .revise_within(&mut typing.authority, 3, grant_reach(2, stranger_grant))
        .await;
    typing
        .wired
        .revise_within(&mut typing.authority, 4, device_reach(3, stranger_device))
        .await;
    assert!(
        typing.holds_the_lease(),
        "a revision that names neither the phone's grant nor the phone leaves its lease"
    );

    // Its grant: the lease goes.
    typing
        .wired
        .revise_within(&mut typing.authority, 5, grant_reach(4, devices_grant()))
        .await;
    assert_eq!(
        typing.wired.lease_holder(),
        None,
        "the phone's grant was named"
    );

    // Its pairing: the lease goes.
    typing.takes_the_lease_again(5).await;
    typing
        .wired
        .revise_within(&mut typing.authority, 6, device_reach(5, devices_own_id()))
        .await;
    assert_eq!(typing.wired.lease_holder(), None, "the phone was named");
    typing.close().await;
}

/// KR-REQ-10.45: a reach describes the revisions after its `since`, and a worker trusts it when it
/// has fenced every revision up to that one. A reach that covers several revisions the worker has
/// not fenced, as an announcement does that is made after two withdrawals ran together, is trusted;
/// one that begins after a revision the worker missed is not, and the worker takes the lease of
/// every caller under a grant, whatever the reach names.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reach_is_trusted_by_a_worker_that_has_fenced_the_revision_it_follows_and_by_no_other() {
    let mut typing = Typing::start().await;
    let (stranger_grant, _) = a_stranger();

    // Revisions 3 and 4 ran together and the worker was told of 4: the reach describes both.
    typing
        .wired
        .revise_within(&mut typing.authority, 4, grant_reach(2, stranger_grant))
        .await;
    assert!(
        typing.holds_the_lease(),
        "revisions 3 and 4 named a stranger's grant"
    );
    typing
        .wired
        .revise_within(&mut typing.authority, 6, grant_reach(4, devices_grant()))
        .await;
    assert_eq!(
        typing.wired.lease_holder(),
        None,
        "revisions 5 and 6 named the phone's grant"
    );

    // Revision 7 was never told to this worker, and the reach of 8 begins after it.
    typing.takes_the_lease_again(6).await;
    typing
        .wired
        .revise_within(&mut typing.authority, 8, grant_reach(7, stranger_grant))
        .await;
    assert_eq!(
        typing.wired.lease_holder(),
        None,
        "revision 7 may have withdrawn the phone's grant"
    );

    // Once it has caught up, a reach that follows names its callers again.
    typing.takes_the_lease_again(8).await;
    typing
        .wired
        .revise_within(&mut typing.authority, 9, grant_reach(8, stranger_grant))
        .await;
    assert!(typing.holds_the_lease());
    typing.close().await;
}

/// The rights and the capabilities of a phone that may take the size of the session.
const WATCH_AND_SIZE: &[ActionRight] = &[ActionRight::SessionView, ActionRight::TerminalGeometry];
const OBSERVE_AND_SIZE: [AttachmentCapability; 2] = [
    AttachmentCapability::ObserveTerminal,
    AttachmentCapability::Geometry,
];

/// A worker that has acknowledged revision 2, a phone that owns the session's size under
/// [`device`]'s grant, and the owner's own window, which claimed the size after it.
struct Resizing {
    authority: BoundLink,
    phone: BoundLink,
    window: LocalClient,
    phones: AttachmentId,
    windows: AttachmentId,
    // Declared last: the directory is removed after every field above has let go of its files.
    wired: Wired,
}

impl Resizing {
    async fn start() -> Self {
        let wired = wired("sleep 120").await;
        let mut authority = wired.daemon(ControllerConnectionRole::Authority).await;
        let mut phone = wired.daemon(ControllerConnectionRole::Proxy).await;
        wired.revise(&mut authority, 2).await;
        let phones = wired
            .attach_claiming_for(
                &mut phone,
                &device(2),
                WATCH_AND_SIZE,
                &OBSERVE_AND_SIZE,
                Dimensions::new(100, 40),
            )
            .await
            .attachment
            .attachment_id;
        let mut window = wired.window().await;
        let windows = wired
            .attach_claiming_in(&mut window, &OBSERVE_AND_SIZE, Dimensions::new(120, 30))
            .await
            .attachment
            .attachment_id;
        assert_eq!(
            wired.size(),
            (Some(phones), Dimensions::new(100, 40)),
            "the phone claimed the size first, and a later claim displaces nobody"
        );
        Self {
            wired,
            authority,
            phone,
            window,
            phones,
            windows,
        }
    }

    async fn close(self) {
        drop((self.authority, self.phone, self.window));
        self.wired.close().await;
    }
}

/// KR-REQ-10.45: a revision takes the size of the session from the callers its reach names, and no
/// other caller's, before the worker acknowledges it.
///
/// The phone owns the size under a grant that carries no input right. A revision that names
/// another grant leaves the size where it is. One that names the phone's grant, or its pairing,
/// hands the size to the oldest remaining claim, the owner's own window, at the window's size, and
/// the phone's claim is gone: it owns nothing again until it claims anew.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revision_takes_the_size_from_the_callers_it_names_and_from_no_other() {
    let mut sized = Resizing::start().await;
    let (stranger_grant, stranger_device) = a_stranger();

    sized
        .wired
        .revise_within(&mut sized.authority, 3, grant_reach(2, stranger_grant))
        .await;
    sized
        .wired
        .revise_within(&mut sized.authority, 4, device_reach(3, stranger_device))
        .await;
    assert_eq!(
        sized.wired.size().0,
        Some(sized.phones),
        "a revision that names neither the phone's grant nor the phone leaves its size"
    );

    sized
        .wired
        .revise_within(&mut sized.authority, 5, grant_reach(4, devices_grant()))
        .await;
    assert_eq!(
        sized.wired.size(),
        (Some(sized.windows), Dimensions::new(120, 30)),
        "the phone's grant was named, so the size is the owner's window's"
    );

    // The owner's own window is nobody's grant: a revision of the whole host leaves it the size.
    sized.wired.revise(&mut sized.authority, 6).await;
    assert_eq!(sized.wired.size().0, Some(sized.windows));
    sized.close().await;
}

/// The reach of the revisions after `since` when they withdrew these grants and no device.
fn grants_reach(since: u64, grants: &[GrantId]) -> RevisionReach {
    RevisionReach::Within {
        since: AuthorityRevision::new(since),
        grants: grants.iter().copied().collect(),
        devices: CanonicalSet::new(),
    }
}

/// Whether the attachment still claims the size of the session.
fn claims_the_size(sized: &Resizing, attachment_id: AttachmentId) -> bool {
    sized
        .wired
        .runtime
        .session()
        .attachments()
        .iter()
        .find(|summary| summary.attachment_id == attachment_id)
        .is_some_and(|summary| summary.claim_geometry)
}

/// A second phone that claims the size under a grant of its own, after the owner's window.
async fn a_second_phone_claiming(sized: &Resizing) -> (BoundLink, AttachmentId) {
    let mut phone = sized.wired.daemon(ControllerConnectionRole::Proxy).await;
    let attachment_id = sized
        .wired
        .attach_claiming_for(
            &mut phone,
            &another_device(2),
            WATCH_AND_SIZE,
            &OBSERVE_AND_SIZE,
            Dimensions::new(90, 30),
        )
        .await
        .attachment
        .attachment_id;
    (phone, attachment_id)
}

/// KR-REQ-10.45: a revision takes the size from the claim of the grant it names and leaves the
/// claims of the others, the owner's among them.
///
/// Two phones and the owner's window claim the size, the first phone first. A revision that names
/// the second phone's grant takes its claim, which does not own the size, and the first phone
/// keeps the size at its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revision_takes_the_claim_it_names_and_leaves_the_owner_the_size() {
    let mut sized = Resizing::start().await;
    let (second, seconds) = a_second_phone_claiming(&sized).await;

    sized
        .wired
        .revise_within(
            &mut sized.authority,
            3,
            grants_reach(2, &[another_devices_grant()]),
        )
        .await;
    assert!(
        !claims_the_size(&sized, seconds),
        "the grant of the second phone was named"
    );
    assert!(claims_the_size(&sized, sized.phones));
    assert!(claims_the_size(&sized, sized.windows));
    assert_eq!(
        sized.wired.size(),
        (Some(sized.phones), Dimensions::new(100, 40)),
        "the first phone keeps the size: its grant was not named"
    );
    drop(second);
    sized.close().await;
}

/// KR-REQ-10.45: a revision that names the grants of several claims takes all of them, the owner's
/// too, and the size goes to the owner's own window.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revision_takes_every_claim_it_names_and_the_size_goes_to_one_it_does_not() {
    let mut sized = Resizing::start().await;
    let (second, seconds) = a_second_phone_claiming(&sized).await;

    sized
        .wired
        .revise_within(
            &mut sized.authority,
            3,
            grants_reach(2, &[devices_grant(), another_devices_grant()]),
        )
        .await;
    assert!(!claims_the_size(&sized, sized.phones));
    assert!(!claims_the_size(&sized, seconds));
    assert_eq!(
        sized.wired.size(),
        (Some(sized.windows), Dimensions::new(120, 30)),
        "both grants were named, so the size is the owner's window's"
    );
    drop(second);
    sized.close().await;
}

/// KR-REQ-10.50: a paired device is attached only under a grant whose history includes the live
/// screen, and the worker decides that from the scope the daemon sent and no other.
///
/// An attach decided under a grant that does not include the screen, and one that comes with no
/// scope for a worker to be sure of, are refused before the attachment is made. The same attach
/// under a grant that includes the screen is admitted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_whose_grant_does_not_reach_the_live_screen_is_not_attached() {
    let wired = wired("sleep 120").await;
    let mut authority = wired.daemon(ControllerConnectionRole::Authority).await;
    let mut phone = wired.daemon(ControllerConnectionRole::Proxy).await;
    wired.revise(&mut authority, 2).await;
    let before = wired.runtime.session().attachments().len();
    let watching = [ActionRight::SessionView];
    let observing = [AttachmentCapability::ObserveTerminal];

    let mut no_screen = common::a_scope_with_the_live_screen();
    no_screen.include_live_screen = false;
    for (what, history) in [
        (
            "a grant whose history does not include the screen",
            Some(no_screen),
        ),
        ("an attach that carries no scope", None),
    ] {
        let refused = wired
            .forward_action_within(
                &mut phone,
                &device(2),
                &watching,
                Method::SessionAttach,
                &wired.terminal(&observing),
                ActionId::new(kr_ipc::new_uuid()),
                history,
            )
            .await
            .expect_err(what);
        assert_eq!(
            refused.code,
            ErrorCode::PermissionDenied,
            "{what}: {refused}"
        );
    }
    assert_eq!(
        wired.runtime.session().attachments().len(),
        before,
        "a refused attach made no attachment"
    );

    wired
        .attach_for(&mut phone, &device(2), &watching, &observing)
        .await;
    assert_eq!(wired.runtime.session().attachments().len(), before + 1);
    drop((authority, phone));
    wired.close().await;
}

/// KR-REQ-10.45: a revision of the whole host takes the size from every caller under a grant, as
/// it takes every input lease of one, and the local owner's claim stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revision_of_the_whole_host_takes_the_size_from_every_caller_under_a_grant() {
    let mut sized = Resizing::start().await;

    sized.wired.revise(&mut sized.authority, 3).await;
    assert_eq!(
        sized.wired.size(),
        (Some(sized.windows), Dimensions::new(120, 30))
    );
    let summaries = sized.wired.runtime.session().attachments();
    assert!(
        summaries
            .iter()
            .find(|summary| summary.attachment_id == sized.phones)
            .is_some_and(|summary| !summary.claim_geometry),
        "the phone's claim is gone, and it is attached still"
    );
    sized.close().await;
}

/// Holds the worker's dispatch boundary on a thread of its own until it is dropped.
struct HeldBoundary {
    release: Option<std::sync::mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl HeldBoundary {
    async fn take(wired: &Wired) -> Self {
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let (held, confirmed) = tokio::sync::oneshot::channel::<()>();
        let service = Arc::clone(&wired.service);
        let thread = std::thread::spawn(move || {
            let _boundary = service.hold_the_dispatch_boundary();
            let _ = held.send(());
            let _ = wait.recv();
        });
        within("the boundary to be held", confirmed)
            .await
            .expect("the holder ended without holding the boundary");
        Self {
            release: Some(release),
            thread: Some(thread),
        }
    }

    fn release(mut self) {
        drop(self.release.take());
        if let Some(thread) = self.thread.take() {
            thread.join().expect("the holding thread finishes");
        }
    }
}

impl Wired {
    /// Announces a revision once, and returns the refusal a worker inside a dispatch transition
    /// answers with.
    async fn announced_and_refused(
        &self,
        authority: &mut Client<impl Codec>,
        revision: u64,
        reach: RevisionReach,
    ) {
        let refused = within(
            "the refusal",
            authority.announce_revision(AuthorityRevisionNotice {
                environment_id: self.environment_id,
                revision: AuthorityRevision::new(revision),
                reach,
                evidence_from: 0,
            }),
        )
        .await
        .expect_err("an announcement is refused while the worker is inside a dispatch transition");
        assert!(
            matches!(
                &refused,
                kr_ipc::IpcError::IdentityUnavailable { detail, .. }
                    if detail.starts_with(ErrorCode::ResourceUnavailable.as_str())
            ),
            "{refused:?}"
        );
    }
}

/// KR-REQ-10.45: an announcement refused because the worker was inside a dispatch transition is
/// fenced by the worker itself afterwards, for the reach it was announced with. The reaches of
/// several refused announcements join into one when they follow each other, and a revision between
/// them that none of them describes makes the fence the whole host's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_revision_is_fenced_by_the_worker_for_the_reach_it_was_announced_with() {
    let mut typing = Typing::start().await;
    let (stranger_grant, stranger_device) = a_stranger();

    // Revisions 3 and 4 follow each other and name strangers: nothing of the phone's goes.
    let boundary = HeldBoundary::take(&typing.wired).await;
    typing
        .wired
        .announced_and_refused(&mut typing.authority, 3, grant_reach(2, stranger_grant))
        .await;
    typing
        .wired
        .announced_and_refused(&mut typing.authority, 4, device_reach(3, stranger_device))
        .await;
    assert!(
        typing.holds_the_lease(),
        "nothing is fenced while the boundary is held"
    );
    boundary.release();
    typing.wired.service.fence_what_is_owed_for_tests();
    assert!(
        typing.holds_the_lease(),
        "the joined reach names strangers only"
    );
    assert_eq!(
        typing.wired.service.acknowledged_revision(),
        Some(AuthorityRevision::new(4))
    );

    // Revision 6, which follows a revision 5 that this worker was never told of: the fence is the
    // whole host's.
    let boundary = HeldBoundary::take(&typing.wired).await;
    typing
        .wired
        .announced_and_refused(&mut typing.authority, 6, grant_reach(5, stranger_grant))
        .await;
    boundary.release();
    typing.wired.service.fence_what_is_owed_for_tests();
    assert_eq!(
        typing.wired.lease_holder(),
        None,
        "revision 5 may have withdrawn the phone's grant"
    );

    // Revisions 7 and 8 follow each other, and the second names the phone's grant: the joined
    // reach takes the lease.
    typing.takes_the_lease_again(6).await;
    let boundary = HeldBoundary::take(&typing.wired).await;
    typing
        .wired
        .announced_and_refused(&mut typing.authority, 7, grant_reach(6, stranger_grant))
        .await;
    typing
        .wired
        .announced_and_refused(&mut typing.authority, 8, grant_reach(7, devices_grant()))
        .await;
    boundary.release();
    typing.wired.service.fence_what_is_owed_for_tests();
    assert_eq!(
        typing.wired.lease_holder(),
        None,
        "revision 8 named the phone's grant"
    );

    // Revisions 9 and 11 both name strangers, and revision 10 between them is described by
    // neither: the joined fence is the whole host's.
    typing.takes_the_lease_again(8).await;
    let boundary = HeldBoundary::take(&typing.wired).await;
    typing
        .wired
        .announced_and_refused(&mut typing.authority, 9, grant_reach(8, stranger_grant))
        .await;
    typing
        .wired
        .announced_and_refused(&mut typing.authority, 11, grant_reach(10, stranger_grant))
        .await;
    boundary.release();
    typing.wired.service.fence_what_is_owed_for_tests();
    assert_eq!(
        typing.wired.lease_holder(),
        None,
        "revision 10 may have withdrawn the phone's grant"
    );
    typing.close().await;
}

/// KR-REQ-10.45: an announcement of a revision the worker has already fenced, which the daemon
/// repeats on every proxy it opens and for every page of evidence, owes nothing when it is refused
/// for the boundary. Recorded, its reach, which is the whole host's, would join the reach of the
/// next revision refused and take the lease of a caller that revision never named.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_repeat_of_a_revision_already_fenced_widens_no_later_reach() {
    let mut typing = Typing::start().await;
    let (stranger_grant, _) = a_stranger();

    let boundary = HeldBoundary::take(&typing.wired).await;
    typing
        .wired
        .announced_and_refused(&mut typing.authority, 2, RevisionReach::Host)
        .await;
    typing
        .wired
        .announced_and_refused(&mut typing.authority, 3, grant_reach(2, stranger_grant))
        .await;
    boundary.release();
    typing.wired.service.fence_what_is_owed_for_tests();
    assert_eq!(
        typing.wired.service.acknowledged_revision(),
        Some(AuthorityRevision::new(3))
    );
    assert!(
        typing.holds_the_lease(),
        "revision 3 named a stranger's grant, and the repeat of revision 2 owed nothing"
    );
    typing.close().await;
}

/// KR-REQ-10.45: the reaches of any number of revisions a worker was refused join into one, so
/// what the daemon keeps of old revisions does not decide whether a refused worker fences by name.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_reaches_of_many_refused_revisions_join_into_one() {
    let mut typing = Typing::start().await;
    let (stranger_grant, _) = a_stranger();

    let boundary = HeldBoundary::take(&typing.wired).await;
    for revision in 3..=40 {
        typing
            .wired
            .announced_and_refused(
                &mut typing.authority,
                revision,
                grant_reach(revision - 1, stranger_grant),
            )
            .await;
    }
    boundary.release();
    typing.wired.service.fence_what_is_owed_for_tests();
    assert_eq!(
        typing.wired.service.acknowledged_revision(),
        Some(AuthorityRevision::new(40))
    );
    assert!(
        typing.holds_the_lease(),
        "thirty-eight revisions named a stranger's grant"
    );
    typing.close().await;
}

/// KR-REQ-10.45: a worker that was refused revisions for its dispatch boundary and then accepts an
/// announcement joins what it was refused to that announcement's reach, so a notice that begins
/// after the revisions it was refused still describes all of them and a caller none of them named
/// keeps its lease.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_announcement_accepted_after_refused_ones_is_joined_to_what_was_refused() {
    let mut typing = Typing::start().await;
    let (stranger_grant, _) = a_stranger();

    let boundary = HeldBoundary::take(&typing.wired).await;
    for revision in 3..=10 {
        typing
            .wired
            .announced_and_refused(
                &mut typing.authority,
                revision,
                grant_reach(revision - 1, stranger_grant),
            )
            .await;
    }
    boundary.release();

    // The worker accepts revision 11 before its own maintenance has run. The notice begins after
    // revision 10, which it was refused and holds the reach of.
    typing
        .wired
        .revise_within(&mut typing.authority, 11, grant_reach(10, stranger_grant))
        .await;
    assert_eq!(
        typing.wired.service.acknowledged_revision(),
        Some(AuthorityRevision::new(11))
    );
    assert!(
        typing.holds_the_lease(),
        "the nine revisions it holds and the one it was told named a stranger's grant"
    );

    // The same sequence where one of the refused revisions names the phone's grant takes the lease.
    let boundary = HeldBoundary::take(&typing.wired).await;
    typing
        .wired
        .announced_and_refused(&mut typing.authority, 12, grant_reach(11, devices_grant()))
        .await;
    typing
        .wired
        .announced_and_refused(&mut typing.authority, 13, grant_reach(12, stranger_grant))
        .await;
    boundary.release();
    typing
        .wired
        .revise_within(&mut typing.authority, 14, grant_reach(13, stranger_grant))
        .await;
    assert_eq!(
        typing.wired.lease_holder(),
        None,
        "revision 12 named the phone's grant"
    );

    // A worker that was refused revisions 15 to 20 and accepts a repeat of the newest one: the
    // notice begins after revision 19, and what the worker holds of 15 to 18 is joined to it.
    typing.takes_the_lease_again(14).await;
    let boundary = HeldBoundary::take(&typing.wired).await;
    for revision in 15..=20 {
        typing
            .wired
            .announced_and_refused(
                &mut typing.authority,
                revision,
                grant_reach(revision - 1, stranger_grant),
            )
            .await;
    }
    boundary.release();
    typing
        .wired
        .revise_within(&mut typing.authority, 20, grant_reach(19, stranger_grant))
        .await;
    assert_eq!(
        typing.wired.service.acknowledged_revision(),
        Some(AuthorityRevision::new(20))
    );
    assert!(
        typing.holds_the_lease(),
        "six revisions named a stranger's grant, and the repeat of the newest does not widen them"
    );
    typing.close().await;
}

/// KR-REQ-10.45: a reach that names as many grants as a notice may carry reaches the worker over
/// its control connection, and a lease it does not name stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reach_of_the_most_names_a_notice_may_carry_is_read_by_the_worker() {
    let mut typing = Typing::start().await;
    let strangers: CanonicalSet<GrantId> = (1..=MAX_REVISION_REACH_NAMES as u128)
        .map(|name| GrantId::new(Uuid::from_bytes((name << 64).to_be_bytes())))
        .collect();
    assert_eq!(strangers.len(), MAX_REVISION_REACH_NAMES);

    typing
        .wired
        .revise_within(
            &mut typing.authority,
            3,
            RevisionReach::Within {
                since: AuthorityRevision::new(2),
                grants: strangers,
                devices: CanonicalSet::new(),
            },
        )
        .await;
    assert_eq!(
        typing.wired.service.acknowledged_revision(),
        Some(AuthorityRevision::new(3))
    );
    assert!(typing.holds_the_lease());
    typing.close().await;
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-23.46: whose intent a caller may cancel
// ---------------------------------------------------------------------------------------------

/// KR-REQ-23.46: a caller the daemon heard on its local socket, acting under a grant, cancels its
/// own undispatched intent and not another actor's.
///
/// Section 23 reaches another actor's intent only under host-owner authority, and at a worker that
/// is the operating-system user its listener authenticated. The daemon checks `host.manage` before
/// it forwards a cancellation of another actor's intent, so the grant here carries it: what the
/// worker decides is who the caller is, and a caller under a grant is not that user whichever
/// socket it came in on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_local_caller_under_a_grant_cancels_its_own_intent_and_no_other() {
    let wired = wired("sleep 120").await;
    let anothers = wired.intend(ANOTHER_ACTOR, 1);
    let its_own = wired.intend(UNDER_A_GRANT, 2);

    let caller = local_under_a_grant(1);
    let mut proxy = wired.daemon(ControllerConnectionRole::Proxy).await;
    let refused = wired
        .forward(
            &mut proxy,
            &caller,
            &[ActionRight::HostManage],
            Method::ActionCancel,
            &cancelling(anothers),
        )
        .await
        .expect_err("a caller under a grant cannot cancel another actor's intent");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert_eq!(
        wired.receipt(ANOTHER_ACTOR, anothers).state,
        ReceiptState::Accepted,
        "and that intent is still pending"
    );

    // Its own intent it may take back.
    wired
        .forward(
            &mut proxy,
            &caller,
            &[ActionRight::HostManage],
            Method::ActionCancel,
            &cancelling(its_own),
        )
        .await
        .expect("a caller cancels its own undispatched intent");
    cancelled(&wired.receipt(UNDER_A_GRANT, its_own));

    drop(proxy);
    wired.close().await;
}

/// KR-REQ-23.46: the local owner cancels another actor's intent on either socket, and a paired
/// device does not, whatever its grant carries, as each always did.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_local_owner_cancels_another_actors_intent_and_a_device_does_not() {
    let wired = wired("sleep 120").await;
    let first = wired.intend(ANOTHER_ACTOR, 1);
    let second = wired.intend(ANOTHER_ACTOR, 2);

    // A paired device is refused another actor's intent.
    let mut phone = wired.daemon(ControllerConnectionRole::Proxy).await;
    let refused = wired
        .forward(
            &mut phone,
            &device(1),
            &[ActionRight::HostManage],
            Method::ActionCancel,
            &cancelling(first),
        )
        .await
        .expect_err("a device cannot cancel another actor's intent");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert_eq!(
        wired.receipt(ANOTHER_ACTOR, first).state,
        ReceiptState::Accepted
    );

    // The owner as the daemon forwards it cancels another actor's intent.
    let mut proxy = wired.daemon(ControllerConnectionRole::Proxy).await;
    wired
        .forward(
            &mut proxy,
            &the_owner_forwarded(),
            &[],
            Method::ActionCancel,
            &cancelling(first),
        )
        .await
        .expect("the owner the daemon forwards cancels another actor's intent");
    cancelled(&wired.receipt(ANOTHER_ACTOR, first));

    // And so does the owner in one of its own windows.
    let mut window = wired.window().await;
    within(
        "the cancellation",
        window.mutate(
            Method::ActionCancel,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &cancelling(second),
        ),
    )
    .await
    .expect("the call reaches the worker")
    .expect("the owner cancels another actor's intent");
    cancelled(&wired.receipt(ANOTHER_ACTOR, second));

    drop((phone, proxy, window));
    wired.close().await;
}

// ---------------------------------------------------------------------------------------------
// KR-PERF-002, KR-REQ-10.45: the input path and the authority that fences it.
// ---------------------------------------------------------------------------------------------

/// Tells a watchdog thread to end when the case that started it ends, by any way out of it.
struct WatchdogEnds(Arc<std::sync::atomic::AtomicBool>);

impl Drop for WatchdogEnds {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// An application that reads nothing until a named pipe is written to, and keeps all it reads in a
/// file.
///
/// Until it reads, what the worker hands the terminal waits in the kernel's small buffer and in
/// the worker's own queue, and the part in the queue is what a fence of the lease discards. Every
/// byte typed is then either in the file or counted as discarded.
///
/// It sets its terminal raw first and says so, and [`LateReader::start`] returns once it has: a
/// terminal that is not raw yet holds what is typed to a line, and a line has room for only so many
/// bytes, so what does not fit is dropped by the kernel and is neither kept nor counted.
struct LateReader {
    _kept: tempfile::TempDir,
    received: std::path::PathBuf,
    trigger: std::path::PathBuf,
    typing: Typing,
}

impl LateReader {
    async fn start() -> Self {
        let kept = tempfile::tempdir().expect("a directory for what the application keeps");
        let received = kept.path().join("received");
        let trigger = kept.path().join("trigger");
        let ready = kept.path().join("ready");
        let made = std::process::Command::new("mkfifo")
            .arg(&trigger)
            .status()
            .expect("mkfifo runs");
        assert!(made.success(), "the trigger is made");
        let script = format!(
            "stty raw -echo && : > {}; cat {} >/dev/null; exec {} {}",
            kr_worker::testing::shell_quoted(&ready),
            kr_worker::testing::shell_quoted(&trigger),
            common::KEEPS_WHAT_IT_READS,
            kr_worker::testing::shell_quoted(&received)
        );
        let typing = Typing::start_with(&script).await;
        within("the application to set its terminal raw", async {
            while !ready.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await;
        Self {
            _kept: kept,
            received,
            trigger,
            typing,
        }
    }
}

/// The application starts reading.
async fn starts_reading(trigger: std::path::PathBuf) {
    tokio::task::spawn_blocking(move || std::fs::write(trigger, b"x"))
        .await
        .expect("the trigger task ends")
        .expect("the trigger is pulled");
}

/// How many bytes the application has kept.
fn kept(received: &std::path::Path) -> usize {
    std::fs::read(received).map_or(0, |bytes| bytes.len())
}

impl Wired {
    /// One `input.write` of `bytes`, forwarded by the daemon for the phone at `revision`, with the
    /// authority deadline it travels with.
    #[allow(clippy::too_many_arguments)]
    async fn type_for(
        &self,
        daemon: &mut Client<impl Codec>,
        revision: u64,
        deadline_boot_ms: u64,
        epoch: InputLeaseEpoch,
        sequence: u64,
        attachment_id: AttachmentId,
        bytes: &[u8],
    ) -> Result<kr_protocol::input::InputWriteResult, ProtocolError> {
        let request_id = next_request();
        let frame = ControlFrame::ForwardedRead(Box::new(ForwardedRequest {
            request: Request {
                request_id,
                method: Method::InputWrite.into(),
                method_version: MethodVersion::V1,
                params: ParamsValue::from_typed(&kr_protocol::input::InputWriteParams {
                    session_id: self.session_id,
                    attachment_id,
                    epoch,
                    sequence: kr_protocol::ids::InputSequence::new(sequence),
                    input: kr_protocol::input::InputContent::Bytes {
                        bytes: kr_protocol::scalars::Bytes::new(bytes.to_vec()),
                    },
                })
                .expect("encodes"),
            },
            authority_deadline_boot_ms: Nullable::some(U64::new(deadline_boot_ms)),
            actor: device(revision),
            history: None,
            items_readable: false,
            file_items_readable: false,
        }));
        answer(daemon, frame, request_id)
            .await
            .map(|value| value.to_typed().expect("decodes"))
    }

    /// The phone takes the lease again at `revision`, and the answer says what that discarded.
    async fn acquire_result_for(
        &self,
        daemon: &mut Client<impl Codec>,
        revision: u64,
        attachment_id: AttachmentId,
    ) -> kr_protocol::input::InputAcquireResult {
        self.forward(
            daemon,
            &device(revision),
            WATCH_AND_TYPE,
            Method::InputAcquire,
            &InputAcquireParams {
                session_id: self.session_id,
                attachment_id,
                expected_epoch: Nullable::null(),
            },
        )
        .await
        .expect("the lease is granted")
        .to_typed()
        .expect("decodes")
    }
}

/// KR-PERF-002, KR-REQ-10.45: a phone's keystrokes are accepted while the fence of a revision holds
/// the session, and the install then takes the lease with everything of it that was not delivered,
/// counted exactly.
///
/// The fence passes the journal with the session held and installs the revision afterwards. The
/// keystrokes the phone types in between were validated under the revision still in force, so they
/// are accepted, and they wait for nothing of the session: this case types them while the fence is
/// stopped there. The install is one step of the input domain, so no keystroke is accepted between
/// the lease going and the revision that took it. What the phone typed and the application has not
/// read is discarded, and every byte it typed is in the application's file or in the count the
/// lease change reports.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "the application's input is read through a named pipe trigger"
)]
async fn keystrokes_typed_while_a_fence_holds_the_session_are_accepted_and_the_install_counts_what_it_discards()
 {
    const BLOCK: usize = 8 * 1024;
    const BLOCKS: usize = 4;

    let LateReader {
        _kept,
        received,
        trigger,
        typing:
            Typing {
                wired,
                mut authority,
                mut phone,
                attachment,
            },
    } = LateReader::start().await;
    let epoch = wired.runtime.session().lease().epoch;
    let far = kr_ipc::clock::boot_elapsed_ms() + 600_000;

    let (arrived, release) = wired.service.stall_next_fence();
    // A regression leaves the fence holding what the keystrokes wait for. A thread of its own lets
    // the fence go once the case has waited its liveness bound since the fence stopped, so that the
    // case fails naming the wait instead of waiting with it; it says so when it did, and the case
    // asserts it did not.
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Whatever way the case ends, a panic before the fence stops included, the watchdog ends with
    // it and gives up its hold on the fence, which a held fence needs for the runtime to shut down.
    let _watchdog_ends = WatchdogEnds(Arc::clone(&done));
    let stalled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let let_go = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watchdog = {
        let (release, done, stalled, let_go) = (
            release.clone(),
            Arc::clone(&done),
            Arc::clone(&stalled),
            Arc::clone(&let_go),
        );
        std::thread::spawn(move || {
            let mut stalled_at = None;
            loop {
                if done.load(Ordering::Acquire) {
                    return;
                }
                if stalled.load(Ordering::Acquire) {
                    stalled_at.get_or_insert_with(std::time::Instant::now);
                }
                if stalled_at
                    .is_some_and(|at: std::time::Instant| at.elapsed() >= LIVENESS_DEADLINE)
                {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let_go.store(true, Ordering::Release);
            let _ = release.send(());
        })
    };
    let revising = wired.revise_within(&mut authority, 3, grant_reach(2, devices_grant()));
    let typing = async {
        within("the fence to reach its stop", arrived)
            .await
            .expect("the fence stopped");
        stalled.store(true, Ordering::Release);
        // The session is held by the fence and the revision is not installed. The phone's
        // keystrokes are validated at revision 2, which is the one in force.
        let mut accepted = 0_u64;
        for sequence in 0..BLOCKS {
            let written = tokio::time::timeout(
                LIVENESS_DEADLINE,
                wired.type_for(
                    &mut phone,
                    2,
                    far,
                    epoch,
                    sequence as u64,
                    attachment,
                    &[b'k'; BLOCK],
                ),
            )
            .await
            .unwrap_or_else(|_| {
                panic!("a keystroke was kept waiting by a fence that holds the session")
            })
            .expect("the keystroke is accepted under the revision in force");
            accepted += written.forwarded_bytes.get() + written.held_prefix_bytes.get();
        }
        done.store(true, Ordering::Release);
        // The watchdog may have let the fence go first, which the assertion below names.
        let _ = release.send(());
        accepted
    };
    let (revised, accepted) = tokio::join!(revising, typing);
    watchdog.join().expect("the watchdog ends");
    assert!(
        !let_go.load(Ordering::Acquire),
        "the keystrokes were accepted while the fence held the session, not after the watchdog \
         let it go"
    );
    let () = revised;
    assert_eq!(
        accepted,
        (BLOCK * BLOCKS) as u64,
        "every keystroke was accepted"
    );

    // The install took the lease, and with it a keystroke validated under the revision before it.
    assert_eq!(
        wired.lease_holder(),
        None,
        "the install took the phone's lease"
    );
    let refused = wired
        .type_for(
            &mut phone,
            2,
            far,
            epoch,
            BLOCKS as u64,
            attachment,
            b"late",
        )
        .await
        .expect_err("a keystroke validated under a revision the worker has passed is refused");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");

    // The phone takes the lease again under the new revision. What the last lease left in the
    // worker's queue is reported as discarded, and the application reads the rest.
    let discarded = wired
        .acquire_result_for(&mut phone, 3, attachment)
        .await
        .discarded_bytes
        .get();
    starts_reading(trigger).await;
    tokio::time::timeout(LIVENESS_DEADLINE, async {
        loop {
            let delivered = kept(&received) as u64;
            if delivered + discarded == accepted {
                return;
            }
            assert!(
                delivered + discarded < accepted,
                "more bytes are accounted for ({delivered} kept and {discarded} discarded) than \
                 were accepted ({accepted})"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "every byte to be kept or counted within {LIVENESS_DEADLINE:?}: {} kept, {discarded} \
             discarded and {accepted} accepted",
            kept(&received)
        )
    });
    assert!(
        discarded > 0,
        "the case is about bytes the application had not read, and none was left"
    );

    drop((authority, phone));
    wired.close().await;
}

/// KR-PERF-002: a keystroke whose authority has run out is refused at once and leaves the lease to
/// a task that takes the dispatch barrier, so it never moves a lease that a mutation validated
/// before its marker.
///
/// The barrier is held, as it is across a mutation's marker and effect, and the phone types with an
/// authority deadline that has passed. The keystroke is refused, and the lease stays where it is
/// until the barrier is let go; the task then releases it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_keystroke_whose_authority_ran_out_leaves_the_lease_to_a_task_under_the_dispatch_barrier()
{
    let mut typing = Typing::start().await;
    let epoch = typing.wired.runtime.session().lease().epoch;
    let lapsed = kr_ipc::clock::boot_elapsed_ms().saturating_sub(1);

    let boundary = HeldBoundary::take(&typing.wired).await;
    let refused = typing
        .wired
        .type_for(
            &mut typing.phone,
            2,
            lapsed,
            epoch,
            0,
            typing.attachment,
            b"late",
        )
        .await
        .expect_err("a keystroke whose authority ran out is refused");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(
        typing.holds_the_lease(),
        "the lease stays where a mutation inside the dispatch barrier validated it"
    );

    boundary.release();
    within("the lease to be released", async {
        while typing.holds_the_lease() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await;
    typing.close().await;
}

/// Waits until the application's output, as the session retained it, holds `text`.
async fn the_application_printed(runtime: &kr_worker::runtime::SessionRuntime, text: &[u8]) {
    within("the application's output", async {
        loop {
            let seen = {
                let session = runtime.session();
                let mut seen = Vec::new();
                let mut cursor = 0_u64;
                loop {
                    let page = session
                        .history_page(cursor, 1024 * 1024)
                        .expect("reads the retained output");
                    if page.bytes.as_slice().is_empty() {
                        break;
                    }
                    seen.extend_from_slice(page.bytes.as_slice());
                    cursor = page.next_cursor.get();
                }
                seen
            };
            if seen.windows(text.len()).any(|window| window == text) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await;
}

/// KR-PERF-002, KR-REQ-08.64: a revision that takes a lease while a paste is open has the paste
/// closed at the application at once, with nothing more typed and no reply written.
///
/// The install releases the lease in one step of the input domain, and what that queued for the
/// terminal's writer, the notice that the lease moved, goes to the writer with the install and not
/// with whatever writes next. The application here is `exec tee`, which prints the paste back; that
/// text holds no query, so no reply follows and there is no later write to carry it.
///
/// KR-REQ-08.49, source loss with no successor only: the lease a revision takes while a paste is
/// open ends the paste at the application, with no reply and no new actor behind it. Not shown
/// here: the order of that end against a reply or a new actor's first byte, which the takeover
/// and the lost-holder cases show.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revision_that_takes_a_lease_with_a_paste_open_has_the_paste_closed_at_once() {
    let kept = tempfile::tempdir().expect("a directory for what the application keeps");
    let received = kept.path().join("received");
    let script = format!(
        "stty raw -echo; printf '\\033[?2004hkr-ready.'; exec tee {}",
        kr_worker::testing::shell_quoted(&received)
    );
    let mut typing = Typing::start_with(&script).await;
    the_application_printed(&typing.wired.runtime, b"kr-ready.").await;
    let epoch = typing.wired.runtime.session().lease().epoch;
    let far = kr_ipc::clock::boot_elapsed_ms() + 600_000;
    // What the application was handed, read without the session: from the file it keeps, or where
    // a Windows pseudo-console would hold back what the host wrote, from what the terminal's writer
    // wrote. The second counts the terminator the writer adds when a lease ends inside a paste, and
    // not only a lease's own bytes.
    let handed = |only_a_lease: bool| -> Vec<u8> {
        #[cfg(windows)]
        {
            typing
                .wired
                .runtime
                .input()
                .terminal_writes()
                .into_iter()
                .filter(|write| write.of_a_lease || !only_a_lease)
                .flat_map(|write| write.bytes)
                .collect()
        }
        #[cfg(not(windows))]
        {
            let _ = only_a_lease;
            std::fs::read(&received).unwrap_or_default()
        }
    };

    let opening = b"\x1b[200~pasted";
    typing
        .wired
        .type_for(
            &mut typing.phone,
            2,
            far,
            epoch,
            0,
            typing.attachment,
            opening,
        )
        .await
        .expect("the phone opens a paste");
    within("the paste to reach the application", async {
        while handed(true) != opening {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await;

    typing
        .wired
        .revise_within(&mut typing.authority, 3, grant_reach(2, devices_grant()))
        .await;
    assert_eq!(
        typing.wired.lease_holder(),
        None,
        "the install took the lease"
    );

    // Nothing more is typed, and what the application prints back holds no query: the end of the
    // paste is the install's.
    let closed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !handed(false).ends_with(b"\x1b[201~") {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(
        closed.is_ok(),
        "the paste the lease left open was not closed: the application has {:?}",
        String::from_utf8_lossy(&handed(false))
    );
    typing.close().await;
}

/// KR-PERF-002: the release a refused keystroke leaves to a task is for the lease it named.
///
/// The attachment can hold a newer lease by the time the task has the dispatch barrier, taken under
/// authority that has not run out, and that one is not the keystroke's to end.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_release_a_refused_keystroke_asks_for_leaves_a_newer_lease_alone() {
    use kr_worker::session::GrantedInput;

    let typing = Typing::start().await;
    let named = typing.wired.runtime.session().lease().epoch.get();
    typing
        .wired
        .runtime
        .session()
        .acquire_input(
            typing.attachment,
            ConnectionId::new(kr_ipc::new_uuid()),
            None,
        )
        .expect("the phone takes the lease again");
    let current = typing.wired.runtime.session().lease().epoch.get();
    assert_ne!(named, current, "taking the lease again moved its epoch");

    typing.wired.runtime.session().fence_granted_input(
        GrantedInput::Lease {
            attachment_id: typing.attachment,
            epoch: named,
        },
        None,
    );
    assert!(
        typing.holds_the_lease(),
        "a release for the lease that ended does not end the one that followed it"
    );

    typing.wired.runtime.session().fence_granted_input(
        GrantedInput::Lease {
            attachment_id: typing.attachment,
            epoch: current,
        },
        None,
    );
    assert!(
        !typing.holds_the_lease(),
        "and the release for the lease that stands ends it"
    );
    typing.close().await;
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-07.63: a program started outside the session's job
// ---------------------------------------------------------------------------------------------

/// KR-REQ-07.63: the owner's request for a program outside the session's job is refused by name
/// where the worker cannot hold one, and nothing is recorded.
///
/// This worker is headless, so on Windows no desktop is bound to it, and everywhere else no job
/// holds the session: whichever platform runs the case, the answer is `UNSUPPORTED_CAPABILITY`. The
/// caller is the owner as the daemon forwards it, outside the session, so it is the worker's
/// reading of the request that refuses and not its reading of the caller. The record that says a
/// program was started is the one thing that would show a start, and it is not written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_that_cannot_hold_a_program_outside_a_job_refuses_the_request_by_name() {
    let wired = wired("sleep 120").await;
    let params = kr_protocol::session_external::SessionExternalStartParams {
        session_id: wired.session_id,
        program: if cfg!(windows) {
            r"C:\Windows\System32\notepad.exe"
        } else {
            "/bin/ls"
        }
        .to_owned(),
        arguments: Vec::new(),
    };
    let mut proxy = wired.daemon(ControllerConnectionRole::Proxy).await;
    let refused = wired
        .forward(
            &mut proxy,
            &the_owner_forwarded(),
            &[ActionRight::HostManage],
            Method::SessionExternalStart,
            &params,
        )
        .await
        .expect_err("a worker that cannot hold a program outside a job starts none");
    assert_eq!(
        refused.code,
        ErrorCode::UnsupportedCapability,
        "refused by name: {refused:?}"
    );

    let journal = kr_worker::journal::Journal::open(
        wired._temp.environment().journal_database(wired.session_id),
    )
    .expect("opens the journal");
    let stored = journal
        .read_owned(wired.session_id)
        .expect("reads the record");
    assert!(
        stored.is_none_or(|record| !record
            .limits
            .contains(&kr_worker::ownership::EXTERNAL_START_LIMIT.to_owned())),
        "no record says a program was started"
    );
    drop(proxy);
    wired.close().await;
}

/// KR-REQ-07.63: a caller the worker's own reading places inside the session is refused a program
/// outside its job, before the request is read, and no line is written.
///
/// The caller is this test process, which the broker is told is an application instance it found
/// running, so the worker's reading of the connection's caller, the one the dispatch takes before
/// the session is held, says the caller is inside. The control comes first: the same request from
/// the same process, before it is placed, reaches the check of the request and is refused there by
/// name. The caller's check comes before the platform's, so the case runs alike on every platform,
/// and a request that the caller's check let through would be refused as unsupported instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_caller_the_worker_finds_inside_the_session_is_refused_a_program_outside_its_job() {
    let wired = wired("sleep 120").await;
    let params = kr_protocol::session_external::SessionExternalStartParams {
        session_id: wired.session_id,
        program: if cfg!(windows) {
            r"C:\Windows\System32\notepad.exe"
        } else {
            "/bin/ls"
        }
        .to_owned(),
        arguments: Vec::new(),
    };
    let ask = |mut window: LocalClient| {
        let params = params.clone();
        let target = wired.target();
        async move {
            within(
                "the request for a program outside the job",
                window.mutate(
                    Method::SessionExternalStart,
                    ActionId::new(kr_ipc::new_uuid()),
                    target,
                    &params,
                ),
            )
            .await
            .expect("the call reaches the worker")
            .expect_err("no program is started")
        }
    };

    let outside = ask(wired.window().await).await;
    assert_eq!(
        outside.code,
        ErrorCode::UnsupportedCapability,
        "control: a caller outside the session reaches the check of the request: {outside:?}"
    );

    let profile = kr_protocol::broker::LaunchProfile {
        profile_id: kr_protocol::ids::LaunchProfileId::new("lp-external-caller").expect("valid"),
        environment_id: wired.environment_id,
        binary: kr_protocol::broker::BinaryIdentity {
            resolved_path: "/usr/local/bin/agent".to_owned(),
            digest: Digest256::from_bytes([3; 32]),
            version: "1".to_owned(),
            distribution: "build".to_owned(),
        },
        arguments: Vec::new(),
        authentication: kr_protocol::broker::AuthenticationState::Authenticated,
        mode: kr_protocol::broker::IntegrationMode::NativeTerminal,
        ownership: kr_protocol::broker::AgentOwnership::Full,
        vendor_mode: Nullable::null(),
        resolved_at: TimestampMs::new(1),
    };
    wired
        .service
        .broker()
        .adopt_instance(
            profile,
            kr_protocol::ids::ApplicationInstanceId::new(Uuid::from_bytes([7; 16])),
            kr_ipc::identity::current_process_start_identity().expect("a process identity"),
            None,
        )
        .expect("the broker takes this process for an application it found running");

    let inside = ask(wired.window().await).await;
    assert_eq!(
        inside.code,
        ErrorCode::PermissionDenied,
        "a caller the worker finds inside the session is refused: {inside:?}"
    );

    let journal = kr_worker::journal::Journal::open(
        wired._temp.environment().journal_database(wired.session_id),
    )
    .expect("opens the journal");
    let stored = journal
        .read_owned(wired.session_id)
        .expect("reads the record");
    assert!(
        stored.is_none_or(|record| !record
            .limits
            .contains(&kr_worker::ownership::EXTERNAL_START_LIMIT.to_owned())),
        "no record says a program was started"
    );
    wired.close().await;
}

// ---------------------------------------------------------------------------------------------
// An agent's signal: who may send one
// ---------------------------------------------------------------------------------------------

/// The signal that a hook in the session would send: the agent waits on one call.
#[cfg(unix)]
fn a_wait(wired: &Wired) -> kr_protocol::signal::AgentSignalSetParams {
    kr_protocol::signal::AgentSignalSetParams {
        session_id: wired.session_id,
        agent: kr_protocol::signal::SignalAgent::ClaudeCode,
        state: kr_protocol::signal::AgentSignalState::Blocked,
        source: Digest256::from_bytes([1; 32]),
        key: Nullable::some(Digest256::from_bytes([2; 32])),
    }
}

/// Sends `params` as the signal method on a window's connection, and returns the worker's answer.
#[cfg(unix)]
async fn send_a_signal(
    wired: &Wired,
    params: &kr_protocol::signal::AgentSignalSetParams,
) -> Result<kr_protocol::signal::AgentSignalSetResult, ProtocolError> {
    send_a_signal_under(wired, ActionId::new(kr_ipc::new_uuid()), params).await
}

/// The same, under the action identifier that the caller names.
#[cfg(unix)]
async fn send_a_signal_under(
    wired: &Wired,
    action: ActionId,
    params: &kr_protocol::signal::AgentSignalSetParams,
) -> Result<kr_protocol::signal::AgentSignalSetResult, ProtocolError> {
    let mut window = wired.window().await;
    send_a_signal_on(wired, &mut window, action, params).await
}

/// The same, on the window's connection that the caller names: a call sent again under its action's
/// identifier is the same call only on the window it was first sent on, because the window is part
/// of what the receipt's digests cover.
#[cfg(unix)]
async fn send_a_signal_on(
    wired: &Wired,
    window: &mut LocalClient,
    action: ActionId,
    params: &kr_protocol::signal::AgentSignalSetParams,
) -> Result<kr_protocol::signal::AgentSignalSetResult, ProtocolError> {
    within(
        "the signal",
        window.mutate(Method::AgentSignalSet, action, wired.target(), params),
    )
    .await
    .expect("the call reaches the worker")
    .map(|answer| answer.to_typed().expect("a signal result"))
}

/// The kinds of the host events the session's journal holds once a failed command's row stands in
/// it. The worker queues its notices in order, so a notice queued before the command is in the
/// journal when the command's row is, and a kind that is absent was never queued.
#[cfg(unix)]
fn host_event_kinds_after_a_failed_command(wired: &Wired) -> Vec<String> {
    wired
        .runtime
        .session()
        .feed_command_block(kr_protocol::root::RootCommandBlockParams {
            session_id: wired.session_id,
            prompt_generation: kr_protocol::root::PromptGeneration::new(1),
            command: "false".to_owned(),
            started_at_ms: TimestampMs::new(1_700_000_000_000),
            duration_ms: Nullable::null(),
            exit_status: Nullable::some(U64::new(3)),
            cwd: "/tmp".to_owned(),
            cwd_revision: kr_protocol::root::CwdRevision::new(1),
        });
    let journal = kr_worker::journal::Journal::open(
        wired._temp.environment().journal_database(wired.session_id),
    )
    .expect("opens the journal");
    let began = std::time::Instant::now();
    loop {
        let kinds: Vec<String> = journal
            .host_events_after(0, 100)
            .expect("the feed reads")
            .into_iter()
            .map(|(_, event)| event.kind)
            .collect();
        if kinds
            .iter()
            .any(|kind| kind == kr_worker::journal::COMMAND_COMPLETED)
        {
            return kinds;
        }
        assert!(
            began.elapsed() < std::time::Duration::from_secs(60),
            "the failed command's row was never written"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

/// Makes the broker take the test program's own process for an application it found running in
/// the session, so that a signal from it is a call from inside the session.
#[cfg(unix)]
fn adopt_the_test_process(wired: &Wired) {
    let profile = kr_protocol::broker::LaunchProfile {
        profile_id: kr_protocol::ids::LaunchProfileId::new("lp-signal-caller").expect("valid"),
        environment_id: wired.environment_id,
        binary: kr_protocol::broker::BinaryIdentity {
            resolved_path: "/usr/local/bin/agent".to_owned(),
            digest: Digest256::from_bytes([3; 32]),
            version: "1".to_owned(),
            distribution: "build".to_owned(),
        },
        arguments: Vec::new(),
        authentication: kr_protocol::broker::AuthenticationState::Authenticated,
        mode: kr_protocol::broker::IntegrationMode::NativeTerminal,
        ownership: kr_protocol::broker::AgentOwnership::Full,
        vendor_mode: Nullable::null(),
        resolved_at: TimestampMs::new(1),
    };
    wired
        .service
        .broker()
        .adopt_instance(
            profile,
            kr_protocol::ids::ApplicationInstanceId::new(Uuid::from_bytes([7; 16])),
            kr_ipc::identity::current_process_start_identity().expect("a process identity"),
            None,
        )
        .expect("the broker takes this process for an application it found running");
}

/// A caller the worker finds outside the session is refused the signal by name, and nothing is
/// recorded or journaled for it. The control: the same call from a process the broker places
/// inside the session is taken (and ignored, since that process is not the foreground program or
/// its child), so the refusal is the binding's and not the request's.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signal_from_a_caller_outside_the_session_is_refused_and_changes_nothing() {
    let wired = wired("sleep 120").await;
    let params = a_wait(&wired);

    let answer = send_a_signal(&wired, &params).await;
    assert!(
        answer.is_err(),
        "a caller outside the session is refused, not taken: {answer:?}"
    );
    let refused = answer.expect_err("refused");
    assert_eq!(refused.code, ErrorCode::NotInKrSession, "{refused:?}");

    adopt_the_test_process(&wired);
    let taken = send_a_signal(&wired, &params)
        .await
        .expect("a caller inside the session is taken");
    assert_eq!(
        taken.outcome,
        kr_protocol::signal::AgentSignalOutcome::Ignored,
        "this process is neither the foreground program nor its child"
    );

    let kinds = host_event_kinds_after_a_failed_command(&wired);
    assert!(
        !kinds
            .iter()
            .any(|kind| kind == kr_worker::journal::AGENT_SIGNAL),
        "no signal row was journaled: {kinds:?}"
    );
    wired.close().await;
}

/// The call of a signal is kept in the worker's database as the action's intent. The intent holds
/// the call's conversation digest and no byte of the wait's key, and a malformed call is refused
/// before anything of it is kept.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_stored_intent_of_a_signal_holds_its_conversation_digest_and_no_byte_of_its_key() {
    /// A digest whose 32 bytes are all different, so that no byte pattern of one is a part of another.
    fn digest_from(first: u8) -> [u8; 32] {
        std::array::from_fn(|place| first + u8::try_from(place).expect("a small place"))
    }
    /// Whether `blob` holds `digest` as its raw bytes or as lower-case or upper-case hexadecimal text.
    fn holds(blob: &[u8], digest: &[u8; 32]) -> bool {
        let lower: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        let upper = lower.to_uppercase();
        [digest.as_slice(), lower.as_bytes(), upper.as_bytes()]
            .iter()
            .any(|form| blob.windows(form.len()).any(|window| window == *form))
    }

    let wired = wired("sleep 120").await;
    adopt_the_test_process(&wired);
    let (source, key, refused_source) = (digest_from(0x10), digest_from(0x40), digest_from(0x70));

    let mut call = a_wait(&wired);
    call.source = Digest256::from_bytes(source);
    call.key = Nullable::some(Digest256::from_bytes(key));
    send_a_signal(&wired, &call)
        .await
        .expect("a caller inside the session is taken");

    // A blocked call with no key is malformed: it is refused, and its digest is kept nowhere.
    let mut malformed = a_wait(&wired);
    malformed.source = Digest256::from_bytes(refused_source);
    malformed.key = Nullable::null();
    let refused = send_a_signal(&wired, &malformed).await;
    assert!(
        refused.is_err(),
        "a malformed signal is refused: {refused:?}"
    );

    let store =
        rusqlite::Connection::open(wired._temp.environment().journal_database(wired.session_id))
            .expect("the session's journal");
    let intents: Vec<Vec<u8>> = store
        .prepare("SELECT intent FROM receipts WHERE method = ?1")
        .expect("the receipts are read")
        .query_map(["agent.signal.set"], |row| row.get::<_, Vec<u8>>(0))
        .expect("the intents are read")
        .map(|intent| intent.expect("an intent"))
        .take(8)
        .collect();
    assert_eq!(
        intents.len(),
        1,
        "the call that was taken is kept, the one that was refused is not"
    );
    assert!(
        holds(&intents[0], &source),
        "the conversation digest is kept, and this search finds a digest in the form it is kept in"
    );
    assert!(
        !holds(&intents[0], &key),
        "no byte of the wait's key is kept"
    );
    assert!(
        !holds(&intents[0], &refused_source),
        "a refused call leaves nothing of its text"
    );
    wired.close().await;
}

/// The receipt of a signal holds two digests of the call, and neither covers the wait's key: the
/// call sent again under its action's identifier with another key is the same call, and is
/// answered from the receipt. The control: a call that differs in what the digests do cover is a
/// conflict under the same identifier.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_digests_of_a_signals_receipt_do_not_cover_its_key() {
    let wired = wired("sleep 120").await;
    adopt_the_test_process(&wired);
    let action = ActionId::new(kr_ipc::new_uuid());
    let mut window = wired.window().await;
    let mut call = a_wait(&wired);
    send_a_signal_on(&wired, &mut window, action, &call)
        .await
        .expect("a caller inside the session is taken");

    call.key = Nullable::some(Digest256::from_bytes([0x55; 32]));
    let again = send_a_signal_on(&wired, &mut window, action, &call).await;
    assert!(
        again.is_ok(),
        "a call that differs only in its key is the same call: {again:?}"
    );

    call.source = Digest256::from_bytes([0x66; 32]);
    let different = send_a_signal_on(&wired, &mut window, action, &call).await;
    let conflict = different.expect_err("another conversation under the same identifier");
    assert_eq!(conflict.code, ErrorCode::IdConflict, "{conflict:?}");
    wired.close().await;
}

/// A caller whose place the worker cannot establish is not taken for one inside the session: the
/// binding of a process that ended before it was read refuses it as undetermined, which is the
/// answer the signal's dispatch refuses by. The caller is the case's own child, ended through its
/// own handle.
#[cfg(unix)]
#[test]
fn a_caller_that_ended_before_it_was_read_is_undetermined_and_refused() {
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("the case's own child starts");
    let pid = child.id();
    let admitted = kr_ipc::identity::process_start_identity(pid).expect("the child is running");
    child.kill().expect("the case ends its own child");
    let began = std::time::Instant::now();
    while child
        .try_wait()
        .expect("the case reads its own child")
        .is_none()
    {
        assert!(
            began.elapsed() < std::time::Duration::from_secs(30),
            "the case's own child ends after it is killed"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    let boundary = kr_worker::questions::SessionBoundary {
        boundary: kr_worker::ownership::OwnershipBoundary::TerminalGroup {
            group: pid,
            terminal: None,
        },
        root: kr_ipc::identity::current_process_start_identity().expect("a process identity"),
    };
    let bound = kr_worker::questions::binding::Binding::of(kr_worker::questions::binding::verify(
        Some(pid),
        Some(&admitted),
        ConnectionId::new(Uuid::from_bytes([5; 16])),
        Some(&boundary),
        None,
    ));
    assert!(
        matches!(
            bound,
            kr_worker::questions::binding::Binding::Undetermined(_)
        ),
        "a caller that is gone is undetermined, not outside and not inside: {bound:?}"
    );
    let answer = bound.source();
    assert!(
        answer.is_err(),
        "an undetermined caller is refused, not taken as bound: {answer:?}"
    );
    let refused = answer.expect_err("refused");
    assert_eq!(refused.code(), ErrorCode::ResourceUnavailable);
}

/// What the run of the case below that is the signal's caller is told: the worker's endpoint, and
/// the session and the environment that the signal is for.
#[cfg(unix)]
const CALLER_ENDPOINT: &str = "KR_LOCAL_OWNER_CALLER_ENDPOINT";
#[cfg(unix)]
const CALLER_SESSION: &str = "KR_LOCAL_OWNER_CALLER_SESSION";
#[cfg(unix)]
const CALLER_ENVIRONMENT: &str = "KR_LOCAL_OWNER_CALLER_ENVIRONMENT";

/// The caller's side of the case below, which runs in the process that the case starts: one signal
/// over a window's connection, and a failure of this process if the worker does not take it.
#[cfg(unix)]
async fn send_a_signal_as_the_caller() {
    let endpoint = kr_ipc::paths::Endpoint::from_path(
        std::env::var_os(CALLER_ENDPOINT).expect("the endpoint is given"),
    )
    .expect("an endpoint");
    let session_id: SessionId = std::env::var(CALLER_SESSION)
        .expect("the session is given")
        .parse()
        .expect("a session identifier");
    let environment_id: kr_protocol::ids::EnvironmentId = std::env::var(CALLER_ENVIRONMENT)
        .expect("the environment is given")
        .parse()
        .expect("an environment identifier");
    let target = ActionTarget {
        environment_id,
        session_id: Nullable::some(session_id),
        session_epoch: Nullable::some(SessionEpoch::V1),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    };
    let params = kr_protocol::signal::AgentSignalSetParams {
        session_id,
        agent: kr_protocol::signal::SignalAgent::ClaudeCode,
        state: kr_protocol::signal::AgentSignalState::Blocked,
        source: Digest256::from_bytes([1; 32]),
        key: Nullable::some(Digest256::from_bytes([2; 32])),
    };
    let mut window = within(
        "a window's connection",
        LocalClient::connect(&endpoint, LocalClientKind::Cli, build()),
    )
    .await
    .expect("connects");
    within(
        "the signal",
        window.mutate(
            Method::AgentSignalSet,
            ActionId::new(kr_ipc::new_uuid()),
            target,
            &params,
        ),
    )
    .await
    .expect("the call reaches the worker")
    .expect("the signal is taken");
}

/// Starts this test binary again, running `case` as the caller of a signal to `wired`'s worker. The
/// caller is the case's own child: it is ended through its own handle and nothing else.
#[cfg(unix)]
fn start_a_caller(wired: &Wired, case: &str) -> std::process::Child {
    std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args(["--exact", case, "--nocapture", "--test-threads=1"])
        .env(CALLER_ENDPOINT, wired.endpoint.as_path())
        .env(CALLER_SESSION, wired.session_id.to_string())
        .env(CALLER_ENVIRONMENT, wired.environment_id.to_string())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("the case's own child starts")
}

/// Waits to the case's own deadline for `child` to have ended, and returns how it ended.
#[cfg(unix)]
async fn ended_within_the_deadline(child: &mut std::process::Child) -> std::process::ExitStatus {
    let began = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait().expect("the case reads its own child") {
            return status;
        }
        assert!(
            began.elapsed() < LIVENESS_DEADLINE,
            "the case's own child ends within {LIVENESS_DEADLINE:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// How many receipts of a signal the session's journal holds in `state`.
#[cfg(unix)]
fn receipts_of_signals(wired: &Wired, state: &str) -> i64 {
    rusqlite::Connection::open(wired._temp.environment().journal_database(wired.session_id))
        .expect("the session's journal")
        .query_row(
            "SELECT COUNT(*) FROM receipts WHERE method = ?1 AND state = ?2",
            ["agent.signal.set", state],
            |row| row.get::<_, i64>(0),
        )
        .expect("the receipts are counted")
}

/// A caller that ends while the worker asks the kernel who it is is refused, through the service
/// and not through the binding alone: the call that was in flight leaves a receipt that reads
/// `rejected`, none that reads `applied`, and no signal row in the host's journal. The control: the
/// same caller, left running, is a process inside the session, and its call is taken and leaves a
/// receipt that reads `applied`, so the refusal is the ended caller's and not the call's. The
/// callers are this test's own children, which are neither the foreground program nor its child, so
/// what a taken call leaves for a person to see is its receipt and nothing else.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signal_from_a_caller_that_ends_while_it_is_bound_is_refused_and_applies_nothing() {
    const CASE: &str =
        "a_signal_from_a_caller_that_ends_while_it_is_bound_is_refused_and_applies_nothing";
    if std::env::var_os(CALLER_ENDPOINT).is_some() {
        send_a_signal_as_the_caller().await;
        return;
    }
    let wired = wired("sleep 120").await;
    adopt_the_test_process(&wired);

    let mut stays = start_a_caller(&wired, CASE);
    let status = ended_within_the_deadline(&mut stays).await;
    assert!(
        status.success(),
        "the caller that stays is taken: {status:?}"
    );
    assert_eq!(
        receipts_of_signals(&wired, "applied"),
        1,
        "the call of the caller that stayed is applied"
    );

    let (arrived, release) = wired.service.pause_in_binding();
    let mut leaves = start_a_caller(&wired, CASE);
    tokio::task::spawn_blocking(move || arrived.recv_timeout(LIVENESS_DEADLINE))
        .await
        .expect("the wait ends")
        .expect("the caller's call is being bound");
    leaves.kill().expect("the case ends its own child");
    ended_within_the_deadline(&mut leaves).await;
    release.send(()).expect("the binding is let go");

    // The call settles as a refusal or as an effect, whichever the worker decides: the receipts are
    // read until both calls have settled, and then the state each settled in is what is asserted.
    let began = std::time::Instant::now();
    while receipts_of_signals(&wired, "applied") + receipts_of_signals(&wired, "rejected") < 2 {
        assert!(
            began.elapsed() < LIVENESS_DEADLINE,
            "the call whose caller ended settles within {LIVENESS_DEADLINE:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    // Nothing may be applied for the call that was bound after its caller ended: the receipts are
    // read for as long as a taken call needs to be applied, a few hundred times that.
    let began = std::time::Instant::now();
    while began.elapsed() < std::time::Duration::from_secs(3) {
        assert_eq!(
            receipts_of_signals(&wired, "applied"),
            1,
            "a call whose caller ended before it was bound is not applied"
        );
        assert_eq!(
            receipts_of_signals(&wired, "rejected"),
            1,
            "a call whose caller ended before it was bound is refused, and its receipt reads rejected"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let kinds = host_event_kinds_after_a_failed_command(&wired);
    assert!(
        !kinds
            .iter()
            .any(|kind| kind == kr_worker::journal::AGENT_SIGNAL),
        "no signal row was journaled for the refused call: {kinds:?}"
    );
    wired.close().await;
}
