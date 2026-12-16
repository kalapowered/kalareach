//! A client and a host, in one process, over a real connection.
//!
//! The host here is deliberately thin: it answers control frames and nothing else. What the tests
//! check is the client's half of the contract — the registry decides the call shape, a mutation
//! carries a fresh identifier and the connection's action window, receipts and cursors are
//! tracked, and a reconnect subscribes from a cursor before it installs a snapshot.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use iroh::endpoint::{ConnectingError, ConnectionError};
use iroh::{Endpoint, EndpointAddr};
use kr_client::cursors::{Restoration, RestorationStep};
use kr_client::drafts::{
    Associations, Draft, DraftSealer, DraftStore, DraftSync, DraftTarget, Published,
    SyncCheckpoint, draft_collection,
};
use kr_client::error::ClientError;
use kr_client::retry::{Recovery, RequestClass, UserAction};
use kr_client::services::{
    ManagedService, NullService, RelayLeaseService, ServiceClients, SyncBackupService,
    SyncExchanged, SyncFetched, SyncPosition, SyncRecoveryId, SyncRequestFence, SyncRequestStatus,
    SyncRevision,
};
use kr_client::sync::SyncStore;

/// The position a service reports for the nth write of a collection.
fn at(write_sequence: u64) -> SyncPosition {
    SyncPosition::at(
        write_sequence,
        SyncRevision::new(Uuid::from_bytes([write_sequence as u8; 16])),
        None,
    )
}
use kr_client::session::{MAX_UNRESOLVED_ACTIONS, Session};
use kr_client::transport::NetworkTransport;
use kr_crypto::connect::{ChallengeLedger, PairedPeer};
use kr_crypto::keys::DeviceKeys;
use kr_protocol::envelope::{
    ActionTarget, ControlEvent, ControlFrame, Notification, Outcome, ParamsValue, Response,
};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::ids::{
    AgentBindingRevision, ApplicationInstanceId, AttachmentId, BootEpoch, BuildId, ClockEpoch,
    DeviceId, DeviceKeyRevision, DraftId, DraftRevision, EnvironmentId, EventSequence, EventType,
    SessionId, StreamId, SyncConflictId,
};
use kr_protocol::method::Method;
use kr_protocol::receipt::{Receipt, ReceiptState};
use kr_protocol::recovery::EventStream;
use kr_protocol::scalars::{Digest256, DurationMs, EndpointKey, Nullable, TimestampMs, U64, Uuid};
use kr_protocol::transfer::DraftState;
use kr_transport::clock::{ContinuousClock, ManualClock};
use kr_transport::config::EndpointConfig;
use kr_transport::handshake::{self, Admitted, HostEpochs, LocalIdentity, PairedDirectory};
use kr_transport::scheduler::SendLimits;
use kr_transport::window::{ActionWindowIssuer, MAX_WINDOW_VALIDITY};
use tokio::sync::Mutex;

struct Side {
    identity: Arc<LocalIdentity>,
    endpoint: Endpoint,
    record: PairedPeer,
}

#[derive(Debug)]
struct OneDevice {
    endpoint_id: EndpointKey,
    record: PairedPeer,
}

impl PairedDirectory for OneDevice {
    fn paired_peer(&self, endpoint_id: &EndpointKey) -> Option<PairedPeer> {
        (endpoint_id == &self.endpoint_id).then_some(self.record)
    }
}

async fn side(device_byte: u8, listening: bool) -> Side {
    let config = EndpointConfig {
        bind_addr: Some("127.0.0.1:0".parse().expect("a loopback address")),
        ..EndpointConfig::default()
    };
    let keys = DeviceKeys::generate().expect("device keys");
    let endpoint = if listening {
        kr_transport::endpoint::bind_listener(&config, &keys.transport)
            .await
            .expect("a listening endpoint")
    } else {
        kr_transport::endpoint::bind_dialer(&config, &keys.transport)
            .await
            .expect("a dialling endpoint")
    };
    let device_id = DeviceId::new(Uuid::from_bytes([device_byte; 16]));
    let record = PairedPeer {
        device_id,
        device_key_revision: DeviceKeyRevision::new(1),
        authorisation: *keys.authorisation.public(),
        endpoint_id: *keys.transport.public(),
    };
    let identity = Arc::new(LocalIdentity::new(
        device_id,
        DeviceKeyRevision::new(1),
        *keys.transport.public(),
        keys.authorisation.clone(),
        BuildId::new("kr/0.1.0+test").expect("a build identity"),
    ));
    Side {
        identity,
        endpoint,
        record,
    }
}

fn direct_addr(side: &Side) -> EndpointAddr {
    let mut addr = EndpointAddr::new(side.endpoint.id());
    for socket in side.endpoint.bound_sockets() {
        addr = addr.with_ip_addr(socket);
    }
    addr
}

/// What the test host did and what it should answer.
#[derive(Debug, Default)]
struct HostScript {
    /// Whether the host holds a connection that it has admitted until `close_now`, and then closes
    /// it with an application error code, as a host does that ends a connection.
    closes_when_told: std::sync::atomic::AtomicBool,
    /// Tells the host to close the connection that it holds for `closes_when_told`.
    close_now: tokio::sync::Notify,
    /// How many reads have arrived.
    reads: AtomicU64,
    /// The action identifiers the client submitted, in order.
    actions: Mutex<Vec<kr_protocol::ids::ActionId>>,
    /// The window identifiers the client presented, in order.
    windows: Mutex<Vec<String>>,
    /// Answer this many of the next reads with this error instead of a result.
    refuse_reads_with: Mutex<Option<(ErrorCode, u32)>>,
    /// Answer every read of this method with this error instead of a result: as a host that does
    /// not list the method does, or one whose worker does not serve it.
    refuse_method_with: Mutex<Option<(kr_protocol::method::Method, ErrorCode)>>,
    /// Answer every read of this method as a host of an earlier release does that does not list
    /// it: as not permitted, in the words of an unlisted method.
    unlist_method: Mutex<Option<kr_protocol::method::Method>>,
    /// Answer every mutation with a correlated protocol error instead of a receipt.
    refuse_mutations_with: Mutex<Option<ErrorCode>>,
    /// Every mutation the client sent, whole, in order.
    requests: Mutex<Vec<kr_protocol::envelope::MutationRequest>>,
    /// The window the host renews to, on the same stream and right after the answer, the next time
    /// it refuses a mutation.
    renew_after_refusing: Mutex<Option<kr_protocol::hello::ActionWindow>>,
    /// The window the host has ended: a mutation under it is a first admission the host cannot
    /// take, and it refuses it in its definite word.
    ended_window: Mutex<Option<String>>,
    /// Answer this many of the next mutations with the method's own result instead of a receipt.
    ///
    /// That is what a host does when it will not act until it has more: it answers the request it
    /// was sent with what it still needs, rather than with a receipt for work it has accepted.
    answer_mutations_with_result: Mutex<u32>,
    /// Answer every mutation with a receipt in this state instead of `accepted`.
    receipt_state: Mutex<Option<ReceiptState>>,
    /// The state the host's record of any action reads as, when a request reads it.
    record_state: Mutex<Option<ReceiptState>>,
    /// The action a record read answers about instead of the one asked, when a test sets one.
    record_of_another: Mutex<Option<kr_protocol::ids::ActionId>>,
    /// Answer nothing at all to this many of the next mutations.
    ///
    /// A host that took the frame and said nothing is what leaves an action whose outcome nobody
    /// knows, which is the state section 9 forbids forgetting.
    swallow_mutations: Mutex<u32>,
    /// Answer nothing at all to this many of the next reads, and remember the request identity of
    /// each, so that a test can send the answer later, as a host that was slow does.
    swallow_reads: Mutex<u32>,
    /// The identities of the reads that were swallowed, in order.
    swallowed: Mutex<Vec<kr_protocol::ids::RequestId>>,
    /// Refuse the connection, right after the hello is acknowledged, with an answer of request
    /// identifier zero that succeeds and then two errors with these codes, as a host does that
    /// refuses a connection it has admitted.
    refuse_the_connection_with: Mutex<Option<(ErrorCode, ErrorCode)>>,
    /// Whether a host reads nothing from a connection yet, as a peer that has stopped reading.
    unread: std::sync::atomic::AtomicBool,
    /// Told when `unread` changes.
    reading: tokio::sync::Notify,
    /// Told, once for each, when a connection the host served has ended.
    served_to_the_end: tokio::sync::Notify,
}

/// Tells the script that the serving of a connection has ended, when it is dropped.
struct ServedToTheEnd(Arc<HostScript>);

impl Drop for ServedToTheEnd {
    fn drop(&mut self) {
        self.0.served_to_the_end.notify_one();
    }
}

/// Serves one connection: handshake, then control frames until the client goes away.
///
/// Frames sent on `pushes` are written to the client's control stream, which is how the tests make
/// the host emit an event or renew a window over the wire rather than around it.
fn spawn_host(
    host: &Side,
    client_record: PairedPeer,
    script: Arc<HostScript>,
    pushes: Option<tokio::sync::mpsc::Receiver<ControlFrame>>,
) -> tokio::task::JoinHandle<()> {
    let endpoint = host.endpoint.clone();
    let identity = Arc::clone(&host.identity);
    let directory: Arc<dyn PairedDirectory> = Arc::new(OneDevice {
        endpoint_id: client_record.endpoint_id,
        record: client_record,
    });
    let pushes = Arc::new(Mutex::new(pushes));
    tokio::spawn(async move {
        loop {
            let Some(incoming) = endpoint.accept().await else {
                return;
            };
            let Ok(connection) = incoming.await else {
                continue;
            };
            let identity = Arc::clone(&identity);
            let directory = Arc::clone(&directory);
            let script = Arc::clone(&script);
            let pushes = Arc::clone(&pushes);
            tokio::spawn(async move {
                let clock = ManualClock::new();
                let clock: Arc<dyn ContinuousClock> = Arc::new(clock);
                let issuer = Arc::new(ActionWindowIssuer::new(clock, MAX_WINDOW_VALIDITY));
                let challenges = Arc::new(std::sync::Mutex::new(ChallengeLedger::with_limit(16)));
                let Ok(Admitted::Authorised(authorised)) = handshake::accept(
                    &connection,
                    &identity,
                    HostEpochs {
                        boot_epoch: BootEpoch::new(1),
                        clock_epoch: ClockEpoch::new(1),
                    },
                    directory.as_ref(),
                    &challenges,
                    &issuer,
                )
                .await
                else {
                    return;
                };
                let mut reader = authorised.control_reader;
                let writer = Arc::new(Mutex::new(authorised.control_writer));
                if script.closes_when_told.load(Ordering::Acquire) {
                    script.close_now.notified().await;
                    connection.close(7_u32.into(), b"the host closed the connection");
                    connection.closed().await;
                    return;
                }
                if let Some(mut pushes) = pushes.lock().await.take() {
                    let writer = Arc::clone(&writer);
                    tokio::spawn(async move {
                        while let Some(frame) = pushes.recv().await {
                            if writer.lock().await.write_message(&frame).await.is_err() {
                                return;
                            }
                        }
                    });
                }
                // A peer that has stopped reading takes nothing more until it is told to.
                loop {
                    let changed = script.reading.notified();
                    tokio::pin!(changed);
                    changed.as_mut().enable();
                    if !script.unread.load(Ordering::Acquire) {
                        break;
                    }
                    changed.await;
                }
                // However the serving of the connection ends: a read that failed, or an answer
                // that the ended connection would not take.
                let _served = ServedToTheEnd(Arc::clone(&script));
                loop {
                    let frame = match reader.read_message::<ControlFrame>().await {
                        Ok(Some(frame)) => frame,
                        _ => return,
                    };
                    let answer = match frame {
                        ControlFrame::Request(request) => {
                            script.reads.fetch_add(1, Ordering::AcqRel);
                            {
                                let mut swallow = script.swallow_reads.lock().await;
                                if *swallow > 0 {
                                    *swallow -= 1;
                                    script.swallowed.lock().await.push(request.request_id);
                                    continue;
                                }
                            }
                            let refusal = {
                                let mut held = script.refuse_reads_with.lock().await;
                                match held.as_mut() {
                                    Some((code, left)) if *left > 0 => {
                                        *left -= 1;
                                        Some(*code)
                                    }
                                    _ => None,
                                }
                            };
                            let refused_method = *script.refuse_method_with.lock().await;
                            let refusal = refusal.or_else(|| {
                                refused_method
                                    .filter(|(method, _)| {
                                        method.entry().name == request.method.as_str()
                                    })
                                    .map(|(_, code)| code)
                            });
                            let record = if request.method.as_str()
                                == kr_protocol::method::Method::ActionRead.entry().name
                            {
                                request
                                    .params
                                    .to_typed::<kr_protocol::receipt::ActionReadParams>()
                                    .ok()
                            } else {
                                None
                            };
                            let unlisted =
                                (*script.unlist_method.lock().await).is_some_and(|method| {
                                    method.entry().name == request.method.as_str()
                                });
                            let outcome = match (refusal, record) {
                                _ if unlisted => Outcome::Error(ProtocolError::new(
                                    ErrorCode::PermissionDenied,
                                    kr_transport::actor::METHOD_NOT_AVAILABLE,
                                )),
                                (Some(code), _) => {
                                    Outcome::Error(ProtocolError::new(code, "refused"))
                                }
                                (None, Some(read)) => Outcome::Ok(
                                    ParamsValue::from_typed(
                                        &kr_protocol::receipt::ActionReadResult {
                                            receipt: Receipt {
                                                action_id: (*script.record_of_another.lock().await)
                                                    .unwrap_or(read.action_id),
                                                actor_id: kr_protocol::ids::ActorId::new(
                                                    "device:test",
                                                )
                                                .expect("a principal"),
                                                method: kr_protocol::method::Method::SessionCreate
                                                    .into(),
                                                method_version: kr_protocol::method::MethodVersion(
                                                    1,
                                                ),
                                                revision: U64::new(2),
                                                state: (*script.record_state.lock().await)
                                                    .unwrap_or(ReceiptState::Unknown),
                                                reason: Nullable::null(),
                                                payload_digest: Digest256::from_bytes([0; 32]),
                                                accepted_deadline_ms: Nullable::null(),
                                                error: Nullable::null(),
                                                error_withheld: false,
                                                updated_at_ms: TimestampMs::new(0),
                                            },
                                            result: Nullable::null(),
                                        },
                                    )
                                    .expect("a record"),
                                ),
                                (None, None) => Outcome::Ok(answer_read(&request)),
                            };
                            ControlFrame::Response(Response {
                                request_id: request.request_id,
                                outcome,
                            })
                        }
                        ControlFrame::Mutation(mutation) => {
                            script.actions.lock().await.push(mutation.action_id);
                            script.requests.lock().await.push((*mutation).clone());
                            if let Some(code) = *script.refuse_mutations_with.lock().await {
                                let answer = ControlFrame::Response(Response {
                                    request_id: mutation.request_id,
                                    outcome: Outcome::Error(ProtocolError::new(code, "refused")),
                                });
                                if writer.lock().await.write_message(&answer).await.is_err() {
                                    return;
                                }
                                if let Some(window) =
                                    script.renew_after_refusing.lock().await.take()
                                {
                                    let renewed = ControlFrame::Event(
                                        ControlEvent::ActionWindowRenewed(window),
                                    );
                                    if writer.lock().await.write_message(&renewed).await.is_err() {
                                        return;
                                    }
                                }
                                continue;
                            }
                            if script.ended_window.lock().await.as_deref()
                                == Some(mutation.action_window_id.as_str())
                            {
                                let answer = ControlFrame::Response(Response {
                                    request_id: mutation.request_id,
                                    outcome: Outcome::Error(ProtocolError::new(
                                        ErrorCode::PermissionDenied,
                                        "this action window has expired",
                                    )),
                                });
                                if writer.lock().await.write_message(&answer).await.is_err() {
                                    return;
                                }
                                continue;
                            }
                            script
                                .windows
                                .lock()
                                .await
                                .push(mutation.action_window_id.to_string());
                            {
                                let mut swallow = script.swallow_mutations.lock().await;
                                if *swallow > 0 {
                                    *swallow -= 1;
                                    continue;
                                }
                            }
                            {
                                let mut left = script.answer_mutations_with_result.lock().await;
                                if *left > 0 {
                                    *left -= 1;
                                    drop(left);
                                    let answer = ControlFrame::Response(Response {
                                        request_id: mutation.request_id,
                                        outcome: Outcome::Ok(
                                            ParamsValue::from_typed(&Empty {})
                                                .expect("an empty result"),
                                        ),
                                    });
                                    if writer.lock().await.write_message(&answer).await.is_err() {
                                        return;
                                    }
                                    continue;
                                }
                            }
                            ControlFrame::Receipt(Box::new(kr_protocol::receipt::ReceiptResponse {
                                request_id: mutation.request_id,
                                receipt: Receipt {
                                    action_id: mutation.action_id,
                                    actor_id: kr_protocol::ids::ActorId::new("device:test")
                                        .expect("a principal"),
                                    method: mutation.method.clone(),
                                    method_version: mutation.method_version,
                                    revision: U64::new(1),
                                    state: (*script.receipt_state.lock().await)
                                        .unwrap_or(ReceiptState::Accepted),
                                    reason: Nullable::null(),
                                    payload_digest: Digest256::from_bytes([0; 32]),
                                    accepted_deadline_ms: Nullable::null(),
                                    error: Nullable::null(),
                                    error_withheld: false,
                                    updated_at_ms: TimestampMs::new(0),
                                },
                            }))
                        }
                        _ => continue,
                    };
                    if writer.lock().await.write_message(&answer).await.is_err() {
                        return;
                    }
                }
            });
        }
    })
}

/// What the host answers one read with.
///
/// A restoration asks for a subscription before it installs anything, so that one answer is the
/// protocol's own; everything else in these tests is a listing.
fn answer_read(request: &kr_protocol::envelope::Request) -> ParamsValue {
    if request.method.as_str() == kr_protocol::method::Method::EventsSubscribe.entry().name {
        return ParamsValue::from_typed(&kr_protocol::recovery::EventsSubscribeResult {
            stream_id: StreamId::new("session:1").expect("a stream identifier"),
            from_cursor: U64::ZERO,
            oldest_retained_cursor: U64::ZERO,
            gap: Nullable::null(),
            agent_resources: kr_protocol::projection::AgentResourceSnapshot {
                snapshot_id: U64::ZERO,
                stream_generation: U64::new(1),
                cursor: U64::ZERO,
                resources: Vec::new(),
                continue_after: Nullable::null(),
            },
            agent_instances: kr_protocol::projection::AgentInstanceList {
                sequence: U64::ZERO,
                instances: Vec::new(),
            },
        })
        .expect("a result");
    }
    if request.method.as_str() == kr_protocol::method::Method::SessionRead.entry().name {
        return ParamsValue::from_typed(&live_session()).expect("a result");
    }
    if request.method.as_str() == kr_protocol::method::Method::SessionImages.entry().name {
        // A page that holds no image and names the cursor it was asked from, so a case reads from
        // the answer that the request reached the host whole.
        let asked = request
            .params
            .to_typed::<kr_protocol::transfer::SessionImagesParams>()
            .expect("the parameters of the list");
        return ParamsValue::from_typed(&kr_protocol::transfer::SessionImagesResult {
            images: Vec::new(),
            next: asked.after,
        })
        .expect("a result");
    }
    if request.method.as_str() == kr_protocol::method::Method::ShellLaunchSurface.entry().name {
        return ParamsValue::from_typed(&launch_surface()).expect("a result");
    }
    if request.method.as_str()
        == kr_protocol::method::Method::ShellLaunchCommandsList
            .entry()
            .name
    {
        return ParamsValue::from_typed(&launch_commands()).expect("a result");
    }
    if request.method.as_str() == kr_protocol::method::Method::OrganisationList.entry().name {
        return ParamsValue::from_typed(&kr_protocol::organisation::OrganisationListResult {
            enrolments: Vec::new(),
            effective_adapter_allowlist: Nullable::null(),
            adapter_allowlist_in_force: Nullable::null(),
            exclusive: false,
            clock_trusted: true,
            exclusive_events: Vec::new(),
            host_device: kr_protocol::organisation::HostDeviceView {
                device_id: kr_protocol::ids::DeviceId::new(Uuid::from_bytes([9; 16])),
                authorisation_key: kr_protocol::scalars::AuthorisationKey::from_bytes([7; 32]),
            },
            workers_without_local_enforcement: Vec::new(),
        })
        .expect("a result");
    }
    ParamsValue::from_typed(&SessionList { count: 2 }).expect("a result")
}

/// The launch commands a host that serves them answers with.
fn launch_commands() -> kr_protocol::launch_commands::ShellLaunchCommandsListResult {
    kr_protocol::launch_commands::ShellLaunchCommandsListResult {
        revision: U64::new(41),
        commands: vec![kr_protocol::launch_commands::NamedLaunch {
            label: "Claude".to_owned(),
            program: "claude".to_owned(),
            arguments: vec!["--resume".to_owned(), String::new()],
        }],
    }
}

/// The session `session.read` answers about: live, with nothing set that a read here decides on.
fn live_session() -> kr_protocol::session::SessionReadResult {
    kr_protocol::session::SessionReadResult {
        session: kr_protocol::session::SessionSummary {
            session_id: SessionId::new(Uuid::from_bytes([5; 16])),
            session_epoch: kr_protocol::ids::SessionEpoch::V1,
            environment_id: EnvironmentId::new(Uuid::from_bytes([3; 16])),
            display_number: kr_protocol::session::DisplayNumber::new(1),
            state: kr_protocol::session::SessionState::Live,
            shell_mode: kr_protocol::session::ShellMode::NativeCompat,
            shell_path: "/bin/sh".to_owned(),
            cwd: "/".to_owned(),
            worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
            desktop: kr_protocol::identity::DesktopBinding::none(),
            created_at_ms: TimestampMs::new(1),
            dimensions: kr_protocol::session::Dimensions::new(80, 24),
            attachment_count: U64::ZERO,
            application_state: Nullable::null(),
            root_process: Nullable::null(),
            closure: Nullable::null(),
            environment_sources: None,
            root: None,
            application: None,
        },
        endpoint: Nullable::null(),
        launch_profile: Nullable::null(),
        last_command_block: Nullable::null(),
        outstanding_launches: Nullable::null(),
        metrics: None,
        held: false,
    }
}

/// The launch surface a host that serves it answers with.
fn launch_surface() -> kr_protocol::root::ShellLaunchSurfaceResult {
    kr_protocol::root::ShellLaunchSurfaceResult {
        session_id: SessionId::new(Uuid::from_bytes([5; 16])),
        editor: kr_protocol::root::LaunchEditor::Unverified {
            reason: kr_protocol::root::LaunchUnverified::StockShell,
        },
        input: kr_protocol::root::LaunchInput::Free,
        shell: Nullable::some(kr_protocol::root::LaunchShell::Sh),
        offers: Vec::new(),
        refuses_shadowed_command: false,
    }
}

#[derive(serde::Serialize, serde::Deserialize, schemars::JsonSchema, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct SessionList {
    count: u64,
}

#[derive(serde::Serialize, serde::Deserialize, Debug)]
struct Empty {}

/// How long a case lets a client try to reach its host before it takes the host for hung.
///
/// It ends a case that never connects and decides nothing else: a dial that is answered ends the
/// wait at once.
const REACH_DEADLINE: Duration = Duration::from_secs(300);

/// Whether the transport ended a dial because nothing answered it inside its inactivity threshold.
/// A failure of any other kind is the host's answer or something else.
fn gave_up_unanswered(error: &ClientError) -> bool {
    matches!(
        error,
        ClientError::Transport(kr_transport::TransportError::Connect(message))
            if *message == ConnectingError::from(ConnectionError::TimedOut).to_string()
    )
}

/// Connects `client` to `host` and returns the transport.
///
/// A dial the transport gave up on, because nothing answered it inside its 30-second inactivity
/// threshold, is made again on a new connection, as a client reconnects once the transport is
/// declared unavailable. The host has not read a frame of such a dial, so nothing it keeps depends
/// on it. Any other failure is the case's failure.
async fn dial(client: &Side, host: &Side) -> NetworkTransport {
    let mut attempts = 0_u32;
    let answered = tokio::time::timeout(REACH_DEADLINE, async {
        loop {
            attempts += 1;
            match NetworkTransport::connect(
                &client.endpoint,
                direct_addr(host),
                &client.identity,
                &host.record,
                SendLimits::default(),
            )
            .await
            {
                Err(error) if gave_up_unanswered(&error) => {}
                outcome => return outcome,
            }
        }
    })
    .await;
    answered
        .unwrap_or_else(|_| {
            panic!(
                "no dial of the host was answered in {REACH_DEADLINE:?}: {attempts} attempts, each \
                 ended by the transport's inactivity threshold"
            )
        })
        .expect("an authorised connection")
}

async fn connect(client: &Side, host: &Side) -> Session {
    Session::start(Arc::new(dial(client, host).await)).expect("a session")
}

/// KR-REQ-10.01: the native client library connects to a host over iroh in Rust.
#[tokio::test]
async fn one_connection_carries_one_session() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let serving = spawn_host(&host, client.record, Arc::new(HostScript::default()), None);

    let transport: Arc<dyn kr_client::transport::ControlTransport> =
        Arc::new(dial(&client, &host).await);
    let session = Session::start(Arc::clone(&transport)).expect("a session");
    // Two sessions on one control stream would divide its frames between them.
    assert!(
        Session::start(Arc::clone(&transport)).is_err(),
        "a connection carries one session"
    );

    session.close();
    serving.abort();
}

/// KR-REQ-11.44: the transport a client dials reports whether its host states that it writes the
/// placement reading under its own label, read from the capabilities the host selected in its
/// hello: a host built as this release builds one selects it, and a host whose hello offers none
/// does not, so a device takes the label in a statement for the host's only from the first.
#[tokio::test]
async fn a_dialled_transport_reports_whether_the_host_states_the_placement_reading() {
    use kr_client::transport::ControlTransport as _;
    let client = side(2, false).await;
    let current = side(1, true).await;
    let mut previous = side(3, true).await;
    Arc::get_mut(&mut previous.identity)
        .expect("a new identity has one owner")
        .capabilities = std::iter::empty().collect();
    let serving = [
        spawn_host(
            &current,
            client.record,
            Arc::new(HostScript::default()),
            None,
        ),
        spawn_host(
            &previous,
            client.record,
            Arc::new(HostScript::default()),
            None,
        ),
    ];

    assert!(
        dial(&client, &current)
            .await
            .host_states_placement_reading(),
        "the host selected the capability"
    );
    assert!(
        !dial(&client, &previous)
            .await
            .host_states_placement_reading(),
        "the host selected none"
    );
    for task in serving {
        task.abort();
    }
}

#[tokio::test]
async fn draft_revision_support_belongs_to_the_selected_connection() {
    fn omit_revision(side: &mut Side) {
        let identity = Arc::get_mut(&mut side.identity).expect("only the test holds this identity");
        identity.capabilities = identity
            .capabilities
            .iter()
            .filter(|name| name.as_str() != kr_protocol::action::DRAFT_REVISION_CAPABILITY)
            .cloned()
            .collect();
    }

    let mut client = side(2, false).await;
    let current = side(1, true).await;
    let mut previous = side(3, true).await;
    omit_revision(&mut previous);
    let serving = [
        spawn_host(
            &current,
            client.record,
            Arc::new(HostScript::default()),
            None,
        ),
        spawn_host(
            &previous,
            client.record,
            Arc::new(HostScript::default()),
            None,
        ),
    ];
    let first = connect(&client, &current).await;
    let old_host = connect(&client, &previous).await;
    assert!(first.transport().supports_draft_revision());
    assert!(!old_host.transport().supports_draft_revision());
    assert!(old_host.transport().supports_plugin_setup());

    // Another connection of the same two devices offers everything except the new guard.
    omit_revision(&mut client);
    let old_client = connect(&client, &current).await;
    assert!(!old_client.transport().supports_draft_revision());
    assert!(old_client.transport().supports_plugin_setup());
    assert!(first.transport().supports_draft_revision());
    for session in [first, old_host, old_client] {
        session.close();
    }
    for task in serving {
        task.abort();
    }
}

#[tokio::test]
async fn draft_clear_support_belongs_to_the_selected_connection() {
    fn omit_clear(side: &mut Side) {
        let identity = Arc::get_mut(&mut side.identity).expect("only the test holds this identity");
        identity.capabilities = identity
            .capabilities
            .iter()
            .filter(|name| name.as_str() != kr_protocol::action::DRAFT_CLEAR_CAPABILITY)
            .cloned()
            .collect();
    }

    let mut client = side(2, false).await;
    let current = side(1, true).await;
    let mut previous = side(3, true).await;
    omit_clear(&mut previous);
    let serving = [
        spawn_host(
            &current,
            client.record,
            Arc::new(HostScript::default()),
            None,
        ),
        spawn_host(
            &previous,
            client.record,
            Arc::new(HostScript::default()),
            None,
        ),
    ];
    let first = connect(&client, &current).await;
    let old_host = connect(&client, &previous).await;
    assert!(first.transport().supports_draft_clear());
    assert!(!old_host.transport().supports_draft_clear());
    assert!(old_host.transport().supports_draft_revision());

    // Another connection of the same two devices offers everything except the new guard.
    omit_clear(&mut client);
    let old_client = connect(&client, &current).await;
    assert!(!old_client.transport().supports_draft_clear());
    assert!(old_client.transport().supports_draft_revision());
    assert!(first.transport().supports_draft_clear());
    for session in [first, old_host, old_client] {
        session.close();
    }
    for task in serving {
        task.abort();
    }
}

#[tokio::test]
async fn paste_settlement_support_belongs_to_the_selected_connection() {
    fn omit_settlement(side: &mut Side) {
        let identity = Arc::get_mut(&mut side.identity).expect("only the test holds this identity");
        identity.capabilities = identity
            .capabilities
            .iter()
            .filter(|name| name.as_str() != kr_protocol::paste::PASTE_SETTLEMENT_CAPABILITY)
            .cloned()
            .collect();
    }

    let mut client = side(2, false).await;
    let current = side(1, true).await;
    let mut previous = side(3, true).await;
    omit_settlement(&mut previous);
    let serving = [
        spawn_host(
            &current,
            client.record,
            Arc::new(HostScript::default()),
            None,
        ),
        spawn_host(
            &previous,
            client.record,
            Arc::new(HostScript::default()),
            None,
        ),
    ];
    let first = connect(&client, &current).await;
    let old_host = connect(&client, &previous).await;
    assert!(first.transport().supports_paste_settlement());
    assert!(!old_host.transport().supports_paste_settlement());
    assert!(old_host.transport().host_states_placement_reading());
    assert!(old_host.transport().supports_plugin_setup());
    assert!(old_host.transport().supports_draft_revision());
    assert!(old_host.transport().supports_draft_clear());

    // Another connection of the same two devices offers everything except the new guard.
    omit_settlement(&mut client);
    let old_client = connect(&client, &current).await;
    assert!(!old_client.transport().supports_paste_settlement());
    assert!(old_client.transport().host_states_placement_reading());
    assert!(old_client.transport().supports_plugin_setup());
    assert!(old_client.transport().supports_draft_revision());
    assert!(old_client.transport().supports_draft_clear());
    assert!(first.transport().supports_paste_settlement());
    for session in [first, old_host, old_client] {
        session.close();
    }
    for task in serving {
        task.abort();
    }
}

/// An endpoint that is closed under a live connection (this device's pool does it when nothing holds
/// the endpoint) ends a session that reads the connection as a failure: the connection's cause then
/// is "closed by this side", but the wrapper's own close was not called, so it is no clean end, and
/// no close of the owner is involved.
#[tokio::test]
async fn an_endpoint_closed_under_a_live_session_ends_it_as_a_failure() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let serving = spawn_host(&host, client.record, Arc::new(HostScript::default()), None);

    let transport: Arc<dyn kr_client::transport::ControlTransport> =
        Arc::new(dial(&client, &host).await);
    let (session, mut events) =
        Session::start_ordered(Arc::clone(&transport), 4).expect("an ordered session");
    client.endpoint.close().await;
    let ended = tokio::time::timeout(Duration::from_secs(30), events.recv())
        .await
        .expect("the endpoint's close ends the session");
    assert!(
        matches!(
            ended,
            Some(kr_client::ordered::Ordered::Ended(
                kr_client::ordered::Ended::Failed(_)
            ))
        ),
        "an endpoint closed under a live session did not end it as a failure"
    );
    drop(session);
    serving.abort();
}

/// The endpoint's close and then the owner's close, the owner's after the read returned "closed by
/// this side" and before the read's end was classified. The connection had already ended when the
/// owner closed it, so the end is a failure and the owner does not lose it. The read is held
/// between its return and its classification, which holds the order with no wait.
#[tokio::test]
async fn an_owner_close_after_the_endpoints_close_and_the_read_returned_is_a_failure() {
    use kr_client::transport::ControlTransport;

    let host = side(1, true).await;
    let client = side(2, false).await;
    let serving = spawn_host(&host, client.record, Arc::new(HostScript::default()), None);

    let transport = Arc::new(dial(&client, &host).await);
    transport.read_seam().hold_next_failure();
    let reading = tokio::spawn({
        let transport = Arc::clone(&transport);
        async move { transport.recv().await }
    });
    // The endpoint is closed under the live connection, and the owner has closed nothing.
    let endpoint_close = tokio::spawn({
        let endpoint = client.endpoint.clone();
        async move { endpoint.close().await }
    });
    tokio::time::timeout(Duration::from_secs(30), transport.read_seam().held())
        .await
        .expect("the endpoint's close reached the read");
    // The read has returned its error and waits before its classification: the owner closes now.
    transport.close();
    transport.read_seam().resume();
    let read = tokio::time::timeout(Duration::from_secs(30), reading)
        .await
        .expect("the held read went on")
        .expect("the read task");
    assert!(
        matches!(
            read,
            Err(ClientError::Transport(
                kr_transport::TransportError::StreamLost(kr_transport::ConnectionEnd::ClosedBySelf)
            ))
        ),
        "the owner's close after the endpoint's close made the clean end of a read that returned a \
         failure: {read:?}"
    );
    tokio::time::timeout(Duration::from_secs(30), endpoint_close)
        .await
        .expect("the endpoint closed")
        .expect("the close task");
    serving.abort();
}

/// The host's close, read and returned, and then the owner's close, which comes before the read's
/// end was classified: the end keeps the host's cause. The read is held between its return and its
/// classification.
#[tokio::test]
async fn an_owner_close_after_the_hosts_close_and_the_read_returned_keeps_the_hosts_cause() {
    use kr_client::transport::ControlTransport;

    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    script.closes_when_told.store(true, Ordering::Release);
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);

    let transport = Arc::new(dial(&client, &host).await);
    transport.read_seam().hold_next_failure();
    let reading = tokio::spawn({
        let transport = Arc::clone(&transport);
        async move {
            loop {
                match transport.recv().await {
                    Ok(Some(_)) => {}
                    outcome => return outcome,
                }
            }
        }
    });
    script.close_now.notify_one();
    tokio::time::timeout(Duration::from_secs(30), transport.read_seam().held())
        .await
        .expect("the host's close reached the read");
    transport.close();
    transport.read_seam().resume();
    let read = tokio::time::timeout(Duration::from_secs(30), reading)
        .await
        .expect("the held read went on")
        .expect("the read task");
    assert!(
        matches!(
            read,
            Err(ClientError::Transport(
                kr_transport::TransportError::StreamLost(
                    kr_transport::ConnectionEnd::ClosedByPeer(_)
                )
            ))
        ),
        "the owner's close after the host's close took the host's cause from a read that returned \
         it: {read:?}"
    );
    serving.abort();
}

/// The host's close is on the connection's record, the owner closes after it, and only then does
/// the read go on, a read that had started and waited: the library has written this side's close
/// over the host's, so the read returns "closed by this side", and the owner's close came after the
/// connection's end, so the end is a failure. The case polls the read itself, once before and once
/// after, which keeps it from returning the host's close before the owner's.
#[tokio::test]
async fn an_owner_close_after_the_hosts_close_and_before_the_read_went_on_is_a_failure() {
    use kr_client::transport::ControlTransport;

    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    script.closes_when_told.store(true, Ordering::Release);
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);

    let transport = dial(&client, &host).await;
    let mut read = transport.recv();
    let first_poll = std::future::poll_fn(|cx| {
        std::task::Poll::Ready(std::future::Future::poll(read.as_mut(), cx))
    })
    .await;
    assert!(
        first_poll.is_pending(),
        "the read waits for the control stream"
    );
    script.close_now.notify_one();
    let recorded = tokio::time::timeout(Duration::from_secs(30), transport.closed())
        .await
        .expect("the host's close reached the connection");
    assert!(
        !matches!(recorded, ConnectionError::LocallyClosed),
        "the connection's record names the host's close: {recorded:?}"
    );
    transport.close();
    let read = tokio::time::timeout(Duration::from_secs(30), read)
        .await
        .expect("the read went on");
    assert!(
        matches!(
            read,
            Err(ClientError::Transport(
                kr_transport::TransportError::StreamLost(_)
            ))
        ),
        "the owner's close after the host's close made the clean end of a read: {read:?}"
    );
    serving.abort();
}

/// A read that starts after the owner's close is the clean end at its entry, and it does not touch
/// the connection: no read has returned from it.
#[tokio::test]
async fn a_read_that_starts_after_the_owners_close_is_the_clean_end_and_touches_nothing() {
    use kr_client::transport::ControlTransport;

    let host = side(1, true).await;
    let client = side(2, false).await;
    let serving = spawn_host(&host, client.record, Arc::new(HostScript::default()), None);

    let transport = dial(&client, &host).await;
    transport.close();
    for _ in 0..2 {
        let read = tokio::time::timeout(Duration::from_secs(30), transport.recv())
            .await
            .expect("the read ended at its entry");
        assert!(matches!(read, Ok(None)), "{read:?}");
    }
    assert_eq!(
        transport.read_seam().returned(),
        0,
        "a read that started after the owner's close touched the connection"
    );
    serving.abort();
}

/// This side's own close ends a read of the paired transport that waits, and the read returns the
/// clean end and no error: the transport says so by the cause that the read returned and by the
/// mark that its close stored before it closed the connection, so a session that reads the end
/// need not guess it from a flag raised afterwards. A connection that the host closed first stays a
/// failure that keeps its error (the case below).
#[tokio::test]
async fn this_sides_own_close_is_the_clean_end_of_a_paired_read() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let serving = spawn_host(&host, client.record, Arc::new(HostScript::default()), None);

    let transport = Arc::new(dial(&client, &host).await);
    let reading = tokio::spawn({
        let transport = Arc::clone(&transport);
        async move { kr_client::transport::ControlTransport::recv(&*transport).await }
    });
    // Time for the read to park on the control stream; the clean end does not depend on it.
    tokio::time::sleep(Duration::from_millis(200)).await;
    kr_client::transport::ControlTransport::close(&*transport);
    let read = tokio::time::timeout(Duration::from_secs(30), reading)
        .await
        .expect("the close ends the read")
        .expect("the read task");
    assert!(
        matches!(read, Ok(None)),
        "this side's own close was not the clean end of the read: {read:?}"
    );
    serving.abort();
}

/// The paired transport answers "closed" for this side's close alone, and "can send" for neither
/// side's close. A host that closes the connection is not this side closing it: the session's read
/// loop reads what the host sent first, a refusal included, and ends the session after it, so a
/// send that fails on such a connection must not record the end ahead of that. Nothing can be
/// written on that connection all the same, and a call is not admitted on it.
#[tokio::test]
async fn a_connection_that_the_host_closed_is_not_one_that_this_side_closed() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    script.closes_when_told.store(true, Ordering::Release);
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);

    let closed_by_the_host = dial(&client, &host).await;
    script.close_now.notify_one();
    let read_to_the_end = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            match kr_client::transport::ControlTransport::recv(&closed_by_the_host).await {
                Ok(Some(_)) => {}
                outcome => return outcome,
            }
        }
    })
    .await
    .expect("the host's close reaches the client");
    assert!(
        matches!(
            &read_to_the_end,
            Err(ClientError::Transport(
                kr_transport::TransportError::StreamLost(
                    kr_transport::ConnectionEnd::ClosedByPeer(_)
                )
            ))
        ),
        "the connection was lost under the control stream, closed by the host: {read_to_the_end:?}"
    );
    assert!(
        !kr_client::transport::ControlTransport::is_closed(&closed_by_the_host),
        "the host closed the connection and this side did not"
    );
    assert!(
        !kr_client::transport::ControlTransport::can_send(&closed_by_the_host),
        "nothing can be written on a connection that the host closed"
    );

    script.closes_when_told.store(false, Ordering::Release);
    let standing = dial(&client, &host).await;
    assert!(
        !kr_client::transport::ControlTransport::is_closed(&standing),
        "a connection that stands has not been closed"
    );
    assert!(
        kr_client::transport::ControlTransport::can_send(&standing),
        "a frame can be written on a connection that stands"
    );
    kr_client::transport::ControlTransport::close(&standing);
    assert!(
        kr_client::transport::ControlTransport::is_closed(&standing),
        "this side closed the connection"
    );
    assert!(
        !kr_client::transport::ControlTransport::can_send(&standing),
        "nothing can be written after this side closed the connection"
    );
    serving.abort();
}

/// The paired transport over a real connection, with its reader held until it is released: the
/// time between the library recording the host's close and the session's read loop reading to the
/// end of the control stream.
#[derive(Debug)]
struct HeldReader {
    inner: NetworkTransport,
    /// Lets the held reader read.
    release_reader: tokio::sync::Notify,
}

impl kr_client::transport::ControlTransport for HeldReader {
    fn connection_id(&self) -> kr_protocol::ids::ConnectionId {
        self.inner.connection_id()
    }

    fn limits(&self) -> kr_protocol::hello::ReceiveLimits {
        self.inner.limits()
    }

    fn initial_action_window(&self) -> kr_protocol::hello::ActionWindow {
        self.inner.initial_action_window()
    }

    fn ended_by_this_device(&self) -> Option<kr_client::transport::DeviceEnd> {
        self.inner.ended_by_this_device()
    }

    fn send<'a>(
        &'a self,
        frame: &'a ControlFrame,
    ) -> kr_client::transport::TransportFuture<'a, ()> {
        self.inner.send(frame)
    }

    fn send_before<'a>(
        &'a self,
        frame: &'a ControlFrame,
        not_after: tokio::time::Instant,
        wanted: &'a (dyn Fn() -> bool + Send + Sync),
    ) -> kr_client::transport::TransportFuture<'a, kr_client::transport::SendOutcome> {
        self.inner.send_before(frame, not_after, wanted)
    }

    fn claim_receiver(&self) -> kr_client::error::Result<()> {
        self.inner.claim_receiver()
    }

    fn recv(&self) -> kr_client::transport::TransportFuture<'_, Option<ControlFrame>> {
        Box::pin(async move {
            self.release_reader.notified().await;
            self.inner.recv().await
        })
    }

    fn stream_opener(&self) -> Option<Arc<dyn kr_client::transport::StreamOpener>> {
        self.inner.stream_opener()
    }

    fn revoke_streams(&self) {
        self.inner.revoke_streams();
    }

    fn host_states_placement_reading(&self) -> bool {
        self.inner.host_states_placement_reading()
    }

    fn close(&self) {
        self.inner.close();
    }

    fn is_closed(&self) -> bool {
        self.inner.is_closed()
    }

    fn can_send(&self) -> bool {
        self.inner.can_send()
    }
}

/// A call made after the host closed the connection, and before the session's read loop has read
/// to its end, is refused as not sent: the library refuses every write once it records the close,
/// so a call that was registered would be answered as not known. Nothing of the call is on the
/// book, the refusal records no end of the session, and the read loop still records it.
#[tokio::test]
async fn a_call_made_after_the_host_closed_the_connection_is_refused_as_not_sent() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    script.closes_when_told.store(true, Ordering::Release);
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);

    let transport = Arc::new(HeldReader {
        inner: dial(&client, &host).await,
        release_reader: tokio::sync::Notify::new(),
    });
    let session = Session::start(transport.clone()).expect("a session");
    let composed = padded_request(&session, 0x73, 16).await;

    script.close_now.notify_one();
    // The library records the host's close while the read loop is held. A transport that does not
    // say so leaves this wait to run out, and the call below shows what the session then does.
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        while kr_client::transport::ControlTransport::can_send(transport.as_ref()) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;

    let refused = session.send(&composed).await;
    assert!(
        matches!(refused, Err(ClientError::ConnectionEnded)),
        "a call made after the host closed the connection is refused as not sent: {refused:?}"
    );
    assert!(
        session.submitted_actions().await.is_empty(),
        "nothing of the refused call is on the book"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(300), session.closed())
            .await
            .is_err(),
        "the refusal at admission records no end of the session"
    );

    transport.release_reader.notify_one();
    tokio::time::timeout(Duration::from_secs(30), session.closed())
        .await
        .expect("the read loop records the end");
    session.close();
    serving.abort();
}

/// Polls a future once with a waker that wakes nothing, so that a case holds a write where the
/// connection takes no more of it and drops it where its caller would.
fn poll_once<F: std::future::Future>(future: std::pin::Pin<&mut F>) -> std::task::Poll<F::Output> {
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    std::future::Future::poll(future, &mut context)
}

/// The three requests that a case of a cut network write sends, and the host that reads nothing
/// until it is told to. A stream takes 1,250,000 bytes from a peer that reads nothing, so the first
/// request of about 900 KB goes whole and the second goes in part and then waits: no timing is
/// involved, the write stops where the stream has no more room.
struct StalledHost {
    /// The two devices' endpoints, which stay open for as long as the case runs.
    _host: Side,
    _client: Side,
    script: Arc<HostScript>,
    serving: tokio::task::JoinHandle<()>,
    session: Session,
    second: kr_client::session::ComposedMutation,
    later: kr_client::session::ComposedMutation,
}

impl StalledHost {
    /// A host that reads nothing until `reads_to_the_end`.
    async fn start(first: u8, second: u8, later: u8) -> Self {
        Self::start_saying(first, second, later, None).await
    }

    /// A host that reads nothing until `reads_to_the_end`, and writes to the client the frames
    /// that arrive on `says`, which it does whether or not it reads.
    async fn start_saying(
        first: u8,
        second: u8,
        later: u8,
        says: Option<tokio::sync::mpsc::Receiver<ControlFrame>>,
    ) -> Self {
        let host = side(1, true).await;
        let client = side(2, false).await;
        let script = Arc::new(HostScript::default());
        script.unread.store(true, Ordering::Release);
        let serving = spawn_host(&host, client.record, Arc::clone(&script), says);
        let session = connect(&client, &host).await;
        let first = padded_request(&session, first, 900_000).await;
        let second = padded_request(&session, second, 900_000).await;
        let later = padded_request(&session, later, 16).await;
        // The first frame takes the stream's room but a part of it, and is written whole.
        drop(
            session
                .send_whole(&first)
                .await
                .expect("the first frame was written whole"),
        );
        Self {
            _host: host,
            _client: client,
            script,
            serving,
            session,
            second,
            later,
        }
    }

    /// The host reads what it was sent, and learns that the connection ended.
    async fn reads_to_the_end(&self) {
        self.script.unread.store(false, Ordering::Release);
        self.script.reading.notify_waiters();
        bounded_send(
            "the host was not told that the connection ended",
            self.script.served_to_the_end.notified(),
        )
        .await;
    }

    /// The identities of the actions that the host read, as whole requests.
    async fn read_by_the_host(&self) -> Vec<kr_protocol::ids::ActionId> {
        self.script.actions.lock().await.clone()
    }
}

/// A send that its caller stops waiting for with part of its frame gone leaves the host the start
/// of a frame that will never be finished, so the connection ends with it, as the local link's
/// does: the transport says at once that it closed and can write no more, the session says that
/// it cannot write and then that it ended, a later call is refused as not sent, and the host acts
/// on none of the frame.
#[tokio::test]
async fn a_send_dropped_inside_a_frame_closes_the_network_connection() {
    let stalled = StalledHost::start(0x81, 0x82, 0x83).await;
    let session = &stalled.session;

    let mut sending = Box::pin(session.send(&stalled.second));
    assert!(
        poll_once(sending.as_mut()).is_pending(),
        "the second frame went whole to a host that reads nothing, so the premise of the case is not made"
    );
    assert!(
        session.can_write() && !session.transport().is_closed(),
        "a write that waits for room is not a cut one"
    );
    // The caller stops waiting: the drop is the cut. Nothing is awaited between it and what
    // follows, so the answers below are the connection's own and not the read loop's.
    drop(sending);
    assert!(
        session.transport().is_closed(),
        "the transport did not say that it closed the connection that the cut frame left in pieces"
    );
    assert!(
        !session.transport().can_send() && !session.can_write(),
        "a connection that holds the start of a frame says that it can still write"
    );

    bounded_send(
        "the session did not record the end of the connection that the cut closed",
        session.closed(),
    )
    .await;
    let refused = bounded_send("a later call", session.send(&stalled.later)).await;
    assert!(
        matches!(refused, Err(ClientError::ConnectionEnded)),
        "a later call is refused as not sent: {refused:?}"
    );
    assert!(
        session
            .submitted_actions()
            .await
            .iter()
            .all(|action| action.action_id != stalled.later.action_id()),
        "nothing of the refused call is on the book"
    );

    stalled.reads_to_the_end().await;
    let read = stalled.read_by_the_host().await;
    assert!(
        read.iter()
            .all(|action| *action != stalled.second.action_id()
                && *action != stalled.later.action_id()),
        "the host read a request from a frame that stops short: {read:?}"
    );
    session.close();
    stalled.serving.abort();
}

/// A bounded send that its wish stops after part of its frame went closes the connection in the
/// same way, and says so to its caller: the answer is that the connection ended, which is not the
/// answer of a frame that none of went (`Withheld`), so that a caller that may send again only
/// when nothing went reads the difference. The session records the end before the send's answer,
/// so it is ready on one poll, the book keeps nothing of the frame, and the host acts on none of
/// it.
#[tokio::test]
async fn a_bounded_send_stopped_inside_a_frame_closes_the_network_connection() {
    let stalled = StalledHost::start(0x84, 0x85, 0x86).await;
    let session = &stalled.session;

    let wanted = std::sync::atomic::AtomicBool::new(true);
    let still_wanted = || wanted.load(Ordering::Acquire);
    let mut sending = Box::pin(session.send_before(
        &stalled.second,
        tokio::time::Instant::now() + Duration::from_secs(3600),
        &still_wanted,
    ));
    assert!(
        poll_once(sending.as_mut()).is_pending(),
        "the second frame went whole to a host that reads nothing, so the premise of the case is not made"
    );
    // The stream has part of the frame and no room for the rest: the frame is no longer wanted.
    wanted.store(false, Ordering::Release);
    let stopped = poll_once(sending.as_mut());
    assert!(
        matches!(
            stopped,
            std::task::Poll::Ready(Err(ClientError::ConnectionEnded))
        ),
        "a frame stopped after part of it went was not answered as the connection's end: {stopped:?}"
    );
    assert!(
        session.transport().is_closed() && !session.can_write(),
        "the connection that the stopped frame left in pieces stands"
    );
    assert!(
        session
            .submitted_actions()
            .await
            .iter()
            .all(|action| action.action_id != stalled.second.action_id()),
        "a frame that was cut off is on the book"
    );
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(
        std::future::Future::poll(std::pin::pin!(session.closed()), &mut context).is_ready(),
        "the session did not record the end of the connection that the stop closed, before the send answered"
    );

    stalled.reads_to_the_end().await;
    let read = stalled.read_by_the_host().await;
    assert!(
        read.iter()
            .all(|action| *action != stalled.second.action_id()),
        "the host read a request from a frame that stops short: {read:?}"
    );
    session.close();
    stalled.serving.abort();
}

/// A bounded send whose time runs out after part of its frame went is cut off as one that its wish
/// stops is: the connection ends with it, and the answer says so and not that nothing was written.
/// The time is the send's own bound, so the case waits for it and for nothing else.
#[tokio::test]
async fn a_bounded_send_whose_time_runs_out_inside_a_frame_closes_the_network_connection() {
    let stalled = StalledHost::start(0x91, 0x92, 0x93).await;
    let session = &stalled.session;

    let cut = bounded_send(
        "a frame that the stream cannot take is not stopped by its time",
        session.send_before(
            &stalled.second,
            tokio::time::Instant::now() + Duration::from_millis(300),
            &|| true,
        ),
    )
    .await;
    assert!(
        matches!(cut, Err(ClientError::ConnectionEnded)),
        "a frame whose time ran out after part of it went was not answered as the connection's end: {cut:?}"
    );
    assert!(
        session.transport().is_closed() && !session.can_write(),
        "the connection that the stopped frame left in pieces stands"
    );
    assert!(
        session
            .submitted_actions()
            .await
            .iter()
            .all(|action| action.action_id != stalled.second.action_id()),
        "a frame that was cut off is on the book"
    );

    stalled.reads_to_the_end().await;
    let read = stalled.read_by_the_host().await;
    assert!(
        read.iter()
            .all(|action| *action != stalled.second.action_id()),
        "the host read a request from a frame that stops short: {read:?}"
    );
    session.close();
    stalled.serving.abort();
}

/// A bounded send that waits for the writer behind a frame that is then cut finds the writer in the
/// middle of that frame and the connection closed, and is withheld: none of its own frame went, so
/// its caller is told that, and not that what became of it is not known. The session's end is
/// recorded before the answer, the book keeps nothing of the frame, and the host acts on none of it.
#[tokio::test]
async fn a_bounded_send_that_waits_behind_a_cut_frame_is_withheld_with_none_of_it_written() {
    let stalled = StalledHost::start(0x8d, 0x8e, 0x8f).await;
    let session = &stalled.session;

    let mut cut = Box::pin(session.send(&stalled.second));
    assert!(
        poll_once(cut.as_mut()).is_pending(),
        "the second frame went whole to a host that reads nothing, so the premise of the case is not made"
    );
    let always = || true;
    let mut waiting = Box::pin(session.send_before(
        &stalled.later,
        tokio::time::Instant::now() + Duration::from_secs(3600),
        &always,
    ));
    assert!(
        poll_once(waiting.as_mut()).is_pending(),
        "the bounded send did not wait for the writer that the second frame holds"
    );
    // The caller of the second frame stops waiting, which cuts it and frees the writer.
    drop(cut);
    let withheld = poll_once(waiting.as_mut());
    assert!(
        matches!(withheld, std::task::Poll::Ready(Err(ClientError::Withheld))),
        "a frame that found the writer in the middle of another was not withheld: {withheld:?}"
    );
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(
        std::future::Future::poll(std::pin::pin!(session.closed()), &mut context).is_ready(),
        "the session did not record the end of the connection that the cut closed, before the send answered"
    );
    assert!(
        session
            .submitted_actions()
            .await
            .iter()
            .all(|action| action.action_id != stalled.later.action_id()),
        "a frame that was withheld is on the book"
    );

    stalled.reads_to_the_end().await;
    let read = stalled.read_by_the_host().await;
    assert!(
        read.iter()
            .all(|action| *action != stalled.second.action_id()
                && *action != stalled.later.action_id()),
        "the host read a request that was cut or withheld: {read:?}"
    );
    session.close();
    stalled.serving.abort();
}

/// A bounded send that waits for the writer behind a frame that is then cut meets a writer that
/// takes nothing. When the host has refused the connection in the meantime, that is not a plain
/// withholding: the send is answered with the host's refusal, which the caller reads as the
/// connection's, and not as `Withheld`, so that nobody sends the frame again on a refused
/// connection. The host acts on none of the frames.
#[tokio::test]
async fn a_bounded_send_that_takes_nothing_after_the_host_refused_the_connection_is_answered_with_the_refusal()
 {
    let (says, pushes) = tokio::sync::mpsc::channel(1);
    let stalled = StalledHost::start_saying(0x97, 0x98, 0x99, Some(pushes)).await;
    let session = &stalled.session;

    let mut cut = Box::pin(session.send(&stalled.second));
    assert!(
        poll_once(cut.as_mut()).is_pending(),
        "the second frame went whole to a host that reads nothing, so the premise of the case is not made"
    );
    let always = || true;
    let mut waiting = Box::pin(session.send_before(
        &stalled.later,
        tokio::time::Instant::now() + Duration::from_secs(3600),
        &always,
    ));
    assert!(
        poll_once(waiting.as_mut()).is_pending(),
        "the bounded send did not wait for the writer that the second frame holds"
    );
    // The host refuses the connection while the send waits, with the answer that names no request.
    says.send(ControlFrame::Response(Response {
        request_id: kr_protocol::ids::RequestId::new(0),
        outcome: Outcome::Error(ProtocolError::new(
            ErrorCode::PermissionDenied,
            "this connection is refused",
        )),
    }))
    .await
    .expect("the host takes the refusal to say");
    bounded_send(
        "the session did not record the host's refusal of the connection",
        session.closed(),
    )
    .await;
    assert!(
        session
            .connection_refusal()
            .is_some_and(|refusal| refusal.code == ErrorCode::PermissionDenied),
        "the session recorded no refusal of the connection"
    );
    // The caller of the second frame stops waiting, which cuts it and frees the writer: the
    // bounded send meets a writer in the middle of a frame.
    drop(cut);
    let answered = poll_once(waiting.as_mut());
    assert!(
        matches!(
            &answered,
            std::task::Poll::Ready(Err(ClientError::Host(refusal)))
                if refusal.code == ErrorCode::PermissionDenied
        ),
        "a frame that met a writer that takes nothing, after the host refused the connection, was not answered with the refusal: {answered:?}"
    );

    stalled.reads_to_the_end().await;
    let read = stalled.read_by_the_host().await;
    assert!(
        read.iter()
            .all(|action| *action != stalled.second.action_id()
                && *action != stalled.later.action_id()),
        "the host read a request that was cut or withheld: {read:?}"
    );
    session.close();
    stalled.serving.abort();
}

/// A bounded send that its wish stops before the stream took a byte of its frame takes the frame
/// back and leaves the connection standing, with its control stream whole: the next request is
/// written and answered, and the host never sees the one that was stopped.
#[tokio::test]
async fn a_bounded_send_stopped_before_a_byte_of_its_frame_went_leaves_the_network_connection_standing()
 {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;
    let unwanted = padded_request(&session, 0x8c, 16).await;
    let stopped = padded_request(&session, 0x87, 16).await;
    let next = padded_request(&session, 0x88, 16).await;

    // A frame that is no longer wanted when the connection holds the writer is refused at the
    // connection's own look, before it is started.
    let refused = bounded_send(
        "the send that is not wanted",
        session.send_before(
            &unwanted,
            tokio::time::Instant::now() + Duration::from_secs(3600),
            &|| false,
        ),
    )
    .await;
    assert!(
        matches!(refused, Err(ClientError::Withheld)),
        "the frame was written although it was not wanted: {refused:?}"
    );
    assert!(
        !session.transport().is_closed() && session.can_write(),
        "a frame that was refused before it was started closed the connection"
    );

    // The first look is the connection's, once it holds the writer; the second is the stream's own,
    // before it is handed a byte. The frame stops being wanted at the second.
    let looks = std::sync::atomic::AtomicUsize::new(0);
    let wanted_at_the_first_look = || looks.fetch_add(1, Ordering::AcqRel) < 1;
    let withheld = bounded_send(
        "the send that stops before a byte",
        session.send_before(
            &stopped,
            tokio::time::Instant::now() + Duration::from_secs(3600),
            &wanted_at_the_first_look,
        ),
    )
    .await;
    assert!(
        matches!(withheld, Err(ClientError::Withheld)),
        "the frame was written after it stopped being wanted: {withheld:?}"
    );
    assert_eq!(
        looks.load(Ordering::Acquire),
        2,
        "the frame was stopped at the stream's own look, before any byte went"
    );
    assert!(
        !session.transport().is_closed() && session.can_write(),
        "a frame that was taken back before a byte went closed the connection"
    );

    let settled = bounded_send("the next send", session.send(&next)).await;
    assert!(
        settled.is_ok(),
        "the connection stands and the next send is answered: {settled:?}"
    );
    assert_eq!(
        script.actions.lock().await.as_slice(),
        [next.action_id()],
        "the stopped frame never reached the host, and the next one did, whole"
    );
    session.close();
    serving.abort();
}

#[tokio::test]
async fn a_read_returns_a_typed_result_and_a_mutation_returns_what_settled_it() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;

    let listing: SessionList = session
        .read(Method::SessionList, &Empty {})
        .await
        .expect("a listing");
    assert_eq!(listing, SessionList { count: 2 });

    let settled = session
        .mutate(
            Method::SessionCreate,
            ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16]))),
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await
        .expect("a settlement");
    let receipt = settled.receipt().expect("this host answers with a receipt");
    assert_eq!(receipt.state, ReceiptState::Accepted);

    // The action identifier is the client's own, is a version 4 UUID, and the mutation carried the
    // connection's action window.
    let actions = script.actions.lock().await;
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0], receipt.action_id);
    assert_eq!(actions[0].get().version(), 4);
    let windows = script.windows.lock().await;
    assert_eq!(
        windows[0],
        session.action_window().await.action_window_id.to_string()
    );

    // The receipt is tracked and is not terminal, so a reconnecting client would report it.
    let receipts = session.receipts().await;
    assert_eq!(receipts.unresolved(), vec![receipt.action_id]);

    session.close();
    serving.abort();
}

#[tokio::test]
async fn evidence_a_host_asked_for_comes_back_as_the_action_it_asked_about() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    // The first mutation is answered the way a host answers when it will not act yet: with what it
    // still needs, correlated to the request, rather than with a receipt.
    *script.answer_mutations_with_result.lock().await = 1;
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;

    let target = ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16])));
    let asked = session
        .mutate(
            Method::SessionCreate,
            target.clone(),
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await
        .expect("a settlement");
    assert!(
        asked.result().is_some(),
        "this host answered by asking for more, not with a receipt"
    );
    let asked_about = script.actions.lock().await[0];

    // The evidence comes back as the action the host asked about, so the host finds the request it
    // challenged rather than a second intent.
    let continued = session
        .mutate_continuing(
            asked_about,
            Method::SessionCreate,
            target.clone(),
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await
        .expect("a settlement");
    assert_eq!(
        continued
            .receipt()
            .expect("this host answers with a receipt")
            .action_id,
        asked_about
    );

    // That action now has a receipt, and a receipt is something this client must go on reporting.
    // Continuing it again would replace the record that names it.
    let replaced = session
        .mutate_continuing(
            asked_about,
            Method::SessionCreate,
            target.clone(),
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await;
    assert!(
        matches!(replaced, Err(ClientError::Host(_))),
        "an action with a receipt cannot carry another request"
    );

    // Anything that is not a continuation is still a separate intent with its own identity.
    let separate = session
        .mutate(
            Method::SessionCreate,
            target,
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await
        .expect("a settlement")
        .receipt()
        .expect("this host answers with a receipt")
        .action_id;
    assert_ne!(separate, asked_about);

    let actions = script.actions.lock().await;
    assert_eq!(actions.as_slice(), [asked_about, asked_about, separate]);

    session.close();
    serving.abort();
}

#[tokio::test]
async fn an_action_whose_outcome_is_unknown_cannot_carry_another_request() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    // A host that takes the frame and says nothing, so the action stays on the unresolved list.
    let script = Arc::new(HostScript::default());
    *script.swallow_mutations.lock().await = 1;
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;

    let target = ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16])));
    let mutation = session.mutate(
        Method::InputInterrupt,
        target.clone(),
        None,
        &Empty {},
        &Empty {},
        DurationMs::new(120_000),
    );
    // Dropping the future before it resolves leaves the action submitted and unanswered, which is
    // exactly the state a person has to be able to ask about.
    let cancelled = tokio::time::timeout(Duration::from_millis(50), mutation).await;
    assert!(cancelled.is_err(), "the host answers nothing here");

    let submitted = session.submitted_actions().await;
    assert_eq!(submitted.len(), 1);
    let unknown = submitted[0].action_id;

    // Continuing it would overwrite the intent that names it and leave two requests settling one
    // action, so it is refused before anything reaches the wire.
    let replaced = session
        .mutate_continuing(
            unknown,
            Method::SessionCreate,
            target,
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await;
    assert!(
        matches!(replaced, Err(ClientError::Host(_))),
        "an action whose outcome is unknown cannot carry another request"
    );
    assert_eq!(session.submitted_actions().await.len(), 1);
    assert_eq!(script.actions.lock().await.len(), 1);

    session.close();
    serving.abort();
}

#[tokio::test]
async fn the_registry_decides_the_shape_of_a_call() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let serving = spawn_host(&host, client.record, Arc::new(HostScript::default()), None);
    let session = connect(&client, &host).await;

    // session.create is a mutation, so it cannot be read.
    let error = session
        .read::<_, SessionList>(Method::SessionCreate, &Empty {})
        .await
        .expect_err("a refusal");
    assert!(matches!(
        error,
        ClientError::WrongEffect {
            method: Method::SessionCreate,
            ..
        }
    ));

    // session.list is a read, so it cannot be submitted as a mutation.
    let error = session
        .mutate(
            Method::SessionList,
            ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16]))),
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await
        .expect_err("a refusal");
    assert!(matches!(
        error,
        ClientError::WrongEffect {
            method: Method::SessionList,
            ..
        }
    ));

    session.close();
    serving.abort();
}

#[tokio::test]
async fn a_resynchronisation_requirement_is_its_own_error() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    *script.refuse_reads_with.lock().await = Some((ErrorCode::ResyncRequired, 1));
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;

    let error = session
        .read::<_, SessionList>(Method::EventsSubscribe, &Empty {})
        .await
        .expect_err("a refusal");
    assert!(matches!(error, ClientError::ResyncRequired));
    assert_eq!(error.code(), ErrorCode::ResyncRequired);

    // The next read succeeds, which is what installing a fresh snapshot looks like from here.
    let listing: SessionList = session
        .read(Method::EventsSnapshot, &Empty {})
        .await
        .expect("a snapshot");
    assert_eq!(listing.count, 2);

    session.close();
    serving.abort();
}

#[tokio::test]
async fn a_reconnect_subscribes_from_its_cursor_before_installing_a_snapshot() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let (pushes, receiver) = tokio::sync::mpsc::channel(8);
    let serving = spawn_host(
        &host,
        client.record,
        Arc::new(HostScript::default()),
        Some(receiver),
    );
    let session = connect(&client, &host).await;

    // Nothing has been seen yet, so the first restoration starts from the beginning.
    let stream_id = StreamId::new("session:1").expect("a stream identifier");
    let first = Restoration::start(stream_id.clone(), &session.cursors().await);
    assert_eq!(first.step(), RestorationStep::SubscribeFromStart);

    // The host delivers two events. Receiving them is not applying them: until the consumer says
    // it folded them into its state, a reconnect has to ask for them again.
    deliver(&pushes, &session, &stream_id, &[1, 2]).await;
    assert_eq!(
        session.cursors().await.applied_cursor(&stream_id),
        None,
        "a received event establishes no position on its own"
    );
    session.applied(&stream_id, EventSequence::new(2)).await;
    session.applied_content(&stream_id, U64::new(4_096)).await;

    let mut carried = session.cursors().await;
    carried.reconnected();
    // The sequences belonged to the connection that produced them and are gone; the content
    // position is what the next subscription resumes from.
    assert_eq!(carried.received(&stream_id), None);
    assert_eq!(carried.applied_cursor(&stream_id), Some(U64::new(4_096)));
    let mut second = Restoration::start(stream_id.clone(), &carried);
    assert_eq!(
        second.step(),
        RestorationStep::SubscribeFrom(U64::new(4_096)),
        "a reconnect subscribes from the cursor"
    );
    // And the request it builds names exactly that cursor, in the protocol's own parameter type.
    let params = second
        .subscribe_params(
            SessionId::new(Uuid::from_bytes([7; 16])),
            AttachmentId::new(Uuid::from_bytes([8; 16])),
            &[EventStream::Output],
        )
        .expect("the stream is waiting to subscribe");
    assert_eq!(params.from_cursor, Nullable::some(U64::new(4_096)));
    assert!(
        second.installed().is_err(),
        "a snapshot cannot be installed before the subscription"
    );
    second.subscribed().expect("the subscription succeeded");
    assert_eq!(
        second.step(),
        RestorationStep::InstallSnapshot,
        "and only then installs the snapshot"
    );

    session.close();
    serving.abort();
}

/// Sends events to the client from a second connection the host opens for the purpose.
///
/// The test host answers requests on the control stream; this pushes notifications onto the same
/// stream from the client's own side of the loop, which is enough to move the cursor.
async fn deliver(
    pushes: &tokio::sync::mpsc::Sender<ControlFrame>,
    session: &Session,
    stream_id: &StreamId,
    sequences: &[u64],
) {
    let mut events = session.events();
    for sequence in sequences {
        pushes
            .send(ControlFrame::Notification(Notification {
                stream_id: stream_id.clone(),
                sequence: EventSequence::new(*sequence),
                event_type: EventType::new("terminal.output").expect("an event type"),
                payload: ParamsValue::empty(),
            }))
            .await
            .expect("the host accepted the event");
    }
    for _ in sequences {
        tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("an event arrived")
            .expect("the channel is open");
    }
}

#[tokio::test]
async fn an_action_window_renewal_replaces_the_current_one() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let (pushes, receiver) = tokio::sync::mpsc::channel(8);
    let serving = spawn_host(
        &host,
        client.record,
        Arc::new(HostScript::default()),
        Some(receiver),
    );
    let session = connect(&client, &host).await;

    let first = session.action_window().await;
    let renewed = kr_protocol::hello::ActionWindow {
        action_window_id: kr_protocol::ids::ActionWindowId::new("renewed").expect("an identifier"),
        connection_id: first.connection_id,
        boot_epoch: first.boot_epoch,
        issued_at_ms: TimestampMs::new(1),
        valid_for_ms: DurationMs::new(300_000),
    };
    pushes
        .send(ControlFrame::Event(ControlEvent::ActionWindowRenewed(
            renewed,
        )))
        .await
        .expect("the host accepted the renewal");

    // The renewal is a control frame like any other, so the test waits for the client to apply it.
    let applied = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if session.action_window().await.action_window_id.as_str() == "renewed" {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(applied.is_ok(), "the renewed window replaced the first one");

    session.close();
    serving.abort();
}

#[tokio::test]
async fn a_client_with_no_managed_service_reports_it() {
    assert!(ServiceClients::none().is_empty());
    let request = kr_client::services::LeaseRequest {
        source: EndpointKey::from_bytes([1; 32]),
        destination: EndpointKey::from_bytes([2; 32]),
        direction: kr_client::services::RelayDirection::Bidirectional,
        byte_ceiling: 8 * 1024 * 1024,
        duration_seconds: 300,
        region_preference: None,
        payer: None,
        lease_id: None,
    };
    let error = NullService
        .issue(&request)
        .await
        .expect_err("nothing is configured");
    assert_eq!(error.code(), ErrorCode::HostNotConfigured);
}

#[tokio::test]
async fn a_mutation_refused_by_the_host_is_not_a_lost_connection() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    *script.refuse_mutations_with.lock().await = Some(ErrorCode::PermissionDenied);
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;

    let error = session
        .mutate(
            Method::SessionCreate,
            ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16]))),
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await
        .expect_err("a refusal");
    assert_eq!(
        error.code(),
        ErrorCode::PermissionDenied,
        "the host's own code survives, rather than becoming a connection failure"
    );

    // The connection is still usable, which is what the distinction is for.
    let listing: SessionList = session
        .read(Method::SessionList, &Empty {})
        .await
        .expect("a listing");
    assert_eq!(listing.count, 2);

    session.close();
    serving.abort();
}

#[tokio::test]
async fn a_gap_in_the_event_sequence_does_not_stop_the_connection() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let (pushes, receiver) = tokio::sync::mpsc::channel(8);
    let serving = spawn_host(
        &host,
        client.record,
        Arc::new(HostScript::default()),
        Some(receiver),
    );
    let session = connect(&client, &host).await;
    let stream_id = StreamId::new("session:1").expect("a stream identifier");
    let mut events = session.events();

    // One event, then one that skips ahead. The gap discards this client's cursor for the stream.
    for sequence in [1u64, 5] {
        pushes
            .send(ControlFrame::Notification(Notification {
                stream_id: stream_id.clone(),
                sequence: EventSequence::new(sequence),
                event_type: EventType::new("terminal.output").expect("an event type"),
                payload: ParamsValue::empty(),
            }))
            .await
            .expect("the host accepted the event");
    }
    for _ in 0..2 {
        tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("an event arrived")
            .expect("the channel is open");
    }
    assert_eq!(
        session.cursors().await.position(&stream_id),
        None,
        "a gap discards the partial state for that stream"
    );

    // The reader is still routing, which is the point: a gap must not deadlock the connection.
    let listing: SessionList = tokio::time::timeout(
        Duration::from_secs(5),
        session.read(Method::SessionList, &Empty {}),
    )
    .await
    .expect("the read was answered")
    .expect("a listing");
    assert_eq!(listing.count, 2);

    session.close();
    serving.abort();
}

#[tokio::test]
async fn a_cancelled_mutation_returns_its_place_in_the_outstanding_bound() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    // A host that never answers, so every mutation stays outstanding until it is cancelled.
    let script = Arc::new(HostScript::default());
    *script.refuse_mutations_with.lock().await = None;
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;

    // Eight is the negotiated bound. Cancelling that many calls must not spend it permanently.
    for _ in 0..16 {
        let mutation = session.mutate(
            Method::InputInterrupt,
            ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16]))),
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        );
        // Dropping the future before it resolves is a cancellation.
        let cancelled = tokio::time::timeout(Duration::from_millis(1), mutation).await;
        assert!(cancelled.is_err() || cancelled.expect("a result").is_ok());
    }

    // The connection still admits a mutation, which it could not if the bound had leaked.
    let settled = tokio::time::timeout(
        Duration::from_secs(5),
        session.mutate(
            Method::SessionCreate,
            ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16]))),
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        ),
    )
    .await
    .expect("the mutation was answered")
    .expect("a settlement");
    assert_eq!(
        settled
            .receipt()
            .expect("this host answers with a receipt")
            .state,
        ReceiptState::Accepted
    );

    session.close();
    serving.abort();
}

#[tokio::test]
async fn an_unsettled_submission_carries_the_intent_it_was_made_for() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;

    let settled = session
        .mutate(
            Method::SessionCreate,
            ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16]))),
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await
        .expect("a settlement");
    let receipt = settled.receipt().expect("this host answers with a receipt");

    // The receipt was `accepted`, which is not terminal, so the action is still unsettled and the
    // record says which operation it was rather than only which identifier.
    let submitted = session.submitted_actions().await;
    assert_eq!(submitted.len(), 1);
    assert_eq!(submitted[0].action_id, receipt.action_id);
    assert_eq!(submitted[0].method, Method::SessionCreate);
    assert_eq!(
        submitted[0].target.environment_id,
        EnvironmentId::new(Uuid::from_bytes([9; 16]))
    );

    assert_eq!(unresolved_actions(&session).await, vec![receipt.action_id]);

    session.close();
    serving.abort();
}

#[tokio::test]
async fn a_transient_refusal_of_an_idempotent_read_is_sent_again_and_never_reaches_the_caller() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;

    // The host refuses the first read with a transient code and answers the next one.
    *script.refuse_reads_with.lock().await = Some((ErrorCode::ResourceUnavailable, 1));
    let listing: SessionList = session
        .read(Method::SessionList, &Empty {})
        .await
        .expect("the retry succeeded within the bound");
    assert_eq!(listing, SessionList { count: 2 });
    assert_eq!(
        script.reads.load(Ordering::Acquire),
        2,
        "the read was sent exactly once more"
    );

    session.close();
    serving.abort();
}

#[tokio::test]
async fn a_refusal_as_not_permitted_reaches_the_holder_unless_the_read_was_the_question() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;

    // A read the host refuses as not permitted is raised to the holder of the session.
    *script.refuse_reads_with.lock().await = Some((ErrorCode::PermissionDenied, 1));
    session
        .read::<_, SessionList>(Method::SessionList, &Empty {})
        .await
        .expect_err("a refusal");
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        session.standing_in_doubt(),
    )
    .await
    .expect("the refusal was raised");

    // A read made to ask whether the host withdrew the connection is refused the same way, and
    // raises nothing: its refusal is the answer, and must not start the question again.
    *script.refuse_reads_with.lock().await = Some((ErrorCode::PermissionDenied, 1));
    session
        .read_unsignalled::<_, SessionList>(Method::SessionList, &Empty {})
        .await
        .expect_err("a refusal");
    assert!(
        tokio::time::timeout(std::time::Duration::ZERO, session.standing_in_doubt())
            .await
            .is_err(),
        "nothing was raised for the question's own refusal"
    );

    session.close();
    serving.abort();
}

/// KR-REQ-09.09: a request the host answers as an outcome it does not know, which is what it says
/// of a request it carried out while the connection was withdrawn, is raised to the holder as a
/// refusal as not permitted is, and the mutation's action stays unresolved. A refusal on the
/// request's own account raises nothing, and neither word does for a read sent as the question.
#[tokio::test]
async fn an_unknown_outcome_reaches_the_holder_as_a_refusal_as_not_permitted_does() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;
    let send = || {
        session.mutate(
            Method::SessionCreate,
            ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16]))),
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
    };

    // A refusal on the request's own account says nothing of the connection.
    *script.refuse_mutations_with.lock().await = Some(ErrorCode::InvalidArgument);
    send().await.expect_err("a refusal");
    assert!(
        tokio::time::timeout(Duration::ZERO, session.standing_in_doubt())
            .await
            .is_err(),
        "an invalid argument raised nothing"
    );

    // An unknown outcome is raised, and the action it answers is neither settled nor forgotten.
    *script.refuse_mutations_with.lock().await = Some(ErrorCode::OutcomeUnknown);
    let error = send().await.expect_err("an unknown outcome");
    assert!(
        matches!(error, ClientError::OutcomeUnknown { .. }),
        "{error}"
    );
    tokio::time::timeout(Duration::ZERO, session.standing_in_doubt())
        .await
        .expect("the unknown outcome was raised");
    assert_eq!(session.submitted_actions().await.len(), 1);

    // A read is raised on the same word, unless it is sent as the question.
    *script.refuse_reads_with.lock().await = Some((ErrorCode::OutcomeUnknown, 1));
    session
        .read::<_, SessionList>(Method::SessionList, &Empty {})
        .await
        .expect_err("an unknown outcome");
    tokio::time::timeout(Duration::ZERO, session.standing_in_doubt())
        .await
        .expect("the unknown outcome of a read was raised");
    for code in [ErrorCode::PermissionDenied, ErrorCode::OutcomeUnknown] {
        *script.refuse_reads_with.lock().await = Some((code, 1));
        session
            .read_unsignalled::<_, SessionList>(Method::SessionList, &Empty {})
            .await
            .expect_err("a refusal");
        assert!(
            tokio::time::timeout(Duration::ZERO, session.standing_in_doubt())
                .await
                .is_err(),
            "{code:?} raised nothing for the question's own answer"
        );
    }

    session.close();
    serving.abort();
}

/// KR-REQ-13.11: a host that does not list the launch surface refuses it as it refuses any method it
/// does not list, as not permitted, while it answers `session.read` under the same right. The read
/// is then one the host does not serve, and nothing is raised to the holder: the connection was
/// not withdrawn.
#[tokio::test]
async fn a_host_that_does_not_list_the_launch_surface_does_not_serve_it_and_raises_nothing() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    *script.refuse_method_with.lock().await = Some((
        kr_protocol::method::Method::ShellLaunchSurface,
        ErrorCode::PermissionDenied,
    ));
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;
    let session_id = SessionId::new(Uuid::from_bytes([5; 16]));

    assert_eq!(
        session
            .read_launch_surface(session_id)
            .await
            .expect("the read is answered"),
        kr_client::LaunchSurfaceRead::NotServed
    );
    assert!(
        tokio::time::timeout(Duration::ZERO, session.standing_in_doubt())
            .await
            .is_err(),
        "a host too old for the method did not withdraw the connection"
    );

    session.close();
    serving.abort();
}

/// KR-REQ-13.11: a grant that has lost its right is refused the launch surface and `session.read`
/// alike. That is a refusal, returned as one, and it is raised to the holder as every refusal of
/// the right is.
#[tokio::test]
async fn a_launch_surface_refused_with_the_right_it_reads_under_is_a_refusal_and_is_raised() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    *script.refuse_reads_with.lock().await = Some((ErrorCode::PermissionDenied, 2));
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;

    let refused = session
        .read_launch_surface(SessionId::new(Uuid::from_bytes([5; 16])))
        .await
        .expect_err("the grant lost its right");
    assert!(
        matches!(&refused, ClientError::Host(error) if error.code == ErrorCode::PermissionDenied),
        "{refused:?}"
    );
    tokio::time::timeout(Duration::from_secs(5), session.standing_in_doubt())
        .await
        .expect("the refusal of the right was raised");

    session.close();
    serving.abort();
}

/// What a case asks of the image list: the first page of the session, or the page after a cursor.
fn images_after(
    after: Option<kr_protocol::transfer::SessionImagesCursor>,
) -> kr_protocol::transfer::SessionImagesParams {
    kr_protocol::transfer::SessionImagesParams {
        session_id: SessionId::new(Uuid::from_bytes([5; 16])),
        after: after.map_or_else(Nullable::null, Nullable::some),
    }
}

/// KR-REQ-13.22: a host that lists a session's images answers a page, and the request reaches it
/// whole, the cursor of a later page included.
#[tokio::test]
async fn a_session_image_list_is_read_a_page_at_a_time_from_the_host() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;

    let first = session
        .read_session_images(&images_after(None))
        .await
        .expect("the host served the first page");
    assert_eq!(
        first,
        kr_client::SessionImagesRead::Served(kr_protocol::transfer::SessionImagesResult {
            images: Vec::new(),
            next: Nullable::null(),
        }),
        "the first page names no cursor"
    );
    let cursor = kr_protocol::transfer::SessionImagesCursor {
        sent_at_ms: TimestampMs::new(1_700_000_000_000),
        transfer_id: kr_protocol::ids::TransferId::new(Uuid::from_bytes([8; 16])),
    };
    let later = session
        .read_session_images(&images_after(Some(cursor)))
        .await
        .expect("the host served the next page");
    assert_eq!(
        later,
        kr_client::SessionImagesRead::Served(kr_protocol::transfer::SessionImagesResult {
            images: Vec::new(),
            next: Nullable::some(cursor),
        }),
        "the host was asked for the page after the cursor"
    );

    session.close();
    serving.abort();
}

/// KR-REQ-13.22: a host of a release that does not list the method refuses it as an unlisted
/// method, and only that refusal is "the host does not serve the list". Nothing is raised to the
/// holder of the session: a host too old for the method did not withdraw the connection. The served
/// read of the same host before the refusal is the control.
#[tokio::test]
async fn a_host_that_does_not_list_the_session_images_does_not_serve_them_and_raises_nothing() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;

    assert!(
        matches!(
            session.read_session_images(&images_after(None)).await,
            Ok(kr_client::SessionImagesRead::Served(_))
        ),
        "the control: the host that lists the method serves it"
    );
    *script.unlist_method.lock().await = Some(kr_protocol::method::Method::SessionImages);
    assert_eq!(
        session
            .read_session_images(&images_after(None))
            .await
            .expect("the unlisted method is answered"),
        kr_client::SessionImagesRead::NotServed
    );
    assert!(
        tokio::time::timeout(Duration::ZERO, session.standing_in_doubt())
            .await
            .is_err(),
        "a host too old for the method did not withdraw the connection"
    );

    session.close();
    serving.abort();
}

/// KR-REQ-13.22: any other refusal as not permitted is a lost right, and is returned as the host's
/// refusal, not as "the host does not serve the list". The read is sent unsignalled, as the read of
/// `transfer.streams` is, so it raises nothing to the holder of the session whichever way it is
/// refused. The served read of the same host is the control.
#[tokio::test]
async fn a_session_image_list_refused_as_not_permitted_is_a_refusal_and_not_an_old_host() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;

    assert!(
        matches!(
            session.read_session_images(&images_after(None)).await,
            Ok(kr_client::SessionImagesRead::Served(_))
        ),
        "the control: the host serves the list"
    );
    *script.refuse_reads_with.lock().await = Some((ErrorCode::PermissionDenied, 1));
    let refused = session
        .read_session_images(&images_after(None))
        .await
        .expect_err("the grant lost its right");
    assert!(
        matches!(&refused, ClientError::Host(error) if error.code == ErrorCode::PermissionDenied && error.message == "refused"),
        "{refused:?}"
    );
    assert!(
        tokio::time::timeout(Duration::ZERO, session.standing_in_doubt())
            .await
            .is_err(),
        "the list's refusal started no review of the connection"
    );

    session.close();
    serving.abort();
}

/// KR-REQ-13.11: a host that refuses the launch surface once and then answers is served: the first
/// refusal was not about the method.
#[tokio::test]
async fn a_launch_surface_refused_once_and_then_answered_is_served() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    *script.refuse_reads_with.lock().await = Some((ErrorCode::PermissionDenied, 1));
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;

    assert_eq!(
        session
            .read_launch_surface(SessionId::new(Uuid::from_bytes([5; 16])))
            .await
            .expect("the read is answered"),
        kr_client::LaunchSurfaceRead::Served(launch_surface())
    );
    assert!(
        tokio::time::timeout(Duration::ZERO, session.standing_in_doubt())
            .await
            .is_err(),
        "nothing was raised"
    );

    session.close();
    serving.abort();
}

/// KR-REQ-13.11: a host that refuses the launch surface once as not permitted, answers the probe,
/// and then refuses it as an unsupported capability is a host whose worker does not serve the read:
/// not served, and nothing is raised.
#[tokio::test]
async fn a_launch_surface_refused_as_not_permitted_and_then_as_unsupported_is_not_served() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    *script.refuse_reads_with.lock().await = Some((ErrorCode::PermissionDenied, 1));
    *script.refuse_method_with.lock().await = Some((
        kr_protocol::method::Method::ShellLaunchSurface,
        ErrorCode::UnsupportedCapability,
    ));
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;

    assert_eq!(
        session
            .read_launch_surface(SessionId::new(Uuid::from_bytes([5; 16])))
            .await
            .expect("the read is answered"),
        kr_client::LaunchSurfaceRead::NotServed
    );
    assert!(
        tokio::time::timeout(Duration::ZERO, session.standing_in_doubt())
            .await
            .is_err(),
        "nothing was raised"
    );

    session.close();
    serving.abort();
}

/// KR-REQ-13.11: a host that refuses the launch surface as an unsupported capability is a host not
/// serving the read; any other refusal is returned as it is, and no probe is made for it.
#[tokio::test]
async fn a_launch_surface_refused_as_unsupported_is_not_served_and_any_other_refusal_is_returned() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;
    let session_id = SessionId::new(Uuid::from_bytes([5; 16]));

    *script.refuse_method_with.lock().await = Some((
        kr_protocol::method::Method::ShellLaunchSurface,
        ErrorCode::UnsupportedCapability,
    ));
    assert_eq!(
        session
            .read_launch_surface(session_id)
            .await
            .expect("the read is answered"),
        kr_client::LaunchSurfaceRead::NotServed
    );

    *script.refuse_method_with.lock().await = Some((
        kr_protocol::method::Method::ShellLaunchSurface,
        ErrorCode::UnknownSession,
    ));
    let before = script.reads.load(Ordering::Acquire);
    let refused = session
        .read_launch_surface(session_id)
        .await
        .expect_err("the host does not know the session");
    assert!(
        matches!(&refused, ClientError::Host(error) if error.code == ErrorCode::UnknownSession),
        "{refused:?}"
    );
    assert_eq!(
        script.reads.load(Ordering::Acquire),
        before + 1,
        "a refusal that is not about the method is not probed"
    );

    session.close();
    serving.abort();
}

/// KR-REQ-13.11: a host that serves the saved launch commands answers the read, and no probe is
/// made for it.
#[tokio::test]
async fn a_host_that_serves_the_launch_commands_answers_them_and_is_not_probed() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;

    assert_eq!(
        session
            .read_launch_commands()
            .await
            .expect("the read is answered"),
        kr_client::LaunchCommandsRead::Served(launch_commands())
    );
    assert_eq!(
        script.reads.load(Ordering::Acquire),
        1,
        "one read, no probe"
    );

    session.close();
    serving.abort();
}

/// KR-REQ-13.11: a host that does not list the method refuses it as not permitted while it answers
/// the host-level read under the same right. The commands are then not served, the first read was
/// asked once more, and nothing is raised to the holder: the connection was not withdrawn.
#[tokio::test]
async fn a_host_that_does_not_list_the_launch_commands_does_not_serve_them_and_raises_nothing() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    *script.refuse_method_with.lock().await = Some((
        kr_protocol::method::Method::ShellLaunchCommandsList,
        ErrorCode::PermissionDenied,
    ));
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;

    assert_eq!(
        session
            .read_launch_commands()
            .await
            .expect("the read is answered"),
        kr_client::LaunchCommandsRead::NotServed
    );
    assert_eq!(
        script.reads.load(Ordering::Acquire),
        3,
        "the read, the probe, and the read once more"
    );
    assert!(
        tokio::time::timeout(Duration::ZERO, session.standing_in_doubt())
            .await
            .is_err(),
        "a host too old for the method did not withdraw the connection"
    );

    session.close();
    serving.abort();
}

/// KR-REQ-13.11: a connection without the right is refused the commands and the host-level read
/// alike. That is the connection's own refusal, told as refused and never as an old host, and it
/// raises nothing: a device that holds a share only is refused every time it asks.
#[tokio::test]
async fn a_connection_without_the_right_is_refused_the_launch_commands_and_not_told_the_host_is_old()
 {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    *script.refuse_reads_with.lock().await = Some((ErrorCode::PermissionDenied, 2));
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;

    assert_eq!(
        session
            .read_launch_commands()
            .await
            .expect("the read is answered"),
        kr_client::LaunchCommandsRead::Refused
    );
    assert_eq!(
        script.reads.load(Ordering::Acquire),
        2,
        "the read and the probe"
    );
    assert!(
        tokio::time::timeout(Duration::ZERO, session.standing_in_doubt())
            .await
            .is_err(),
        "a refusal of a right the connection never held raises nothing"
    );

    session.close();
    serving.abort();
}

/// KR-REQ-13.11: a host that refuses the commands once and then answers is served: the first
/// refusal was not about the method.
#[tokio::test]
async fn launch_commands_refused_once_and_then_answered_are_served() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    *script.refuse_reads_with.lock().await = Some((ErrorCode::PermissionDenied, 1));
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;

    assert_eq!(
        session
            .read_launch_commands()
            .await
            .expect("the read is answered"),
        kr_client::LaunchCommandsRead::Served(launch_commands())
    );
    assert_eq!(
        script.reads.load(Ordering::Acquire),
        3,
        "the read, the probe, and the read once more"
    );

    session.close();
    serving.abort();
}

/// KR-REQ-13.11: any other refusal is returned as it is, and no probe is made for it.
#[tokio::test]
async fn a_refusal_of_the_launch_commands_that_is_not_about_the_right_is_returned_unprobed() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    *script.refuse_method_with.lock().await = Some((
        kr_protocol::method::Method::ShellLaunchCommandsList,
        ErrorCode::InvalidArgument,
    ));
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;

    let refused = session
        .read_launch_commands()
        .await
        .expect_err("the host refuses for another reason");
    assert!(
        matches!(&refused, ClientError::Host(error) if error.code == ErrorCode::InvalidArgument),
        "{refused:?}"
    );
    assert_eq!(script.reads.load(Ordering::Acquire), 1, "no probe");

    session.close();
    serving.abort();
}

/// A refusal as not permitted that arrives after the holder gave up on the question it answers is
/// still that question's own refusal: it raises nothing. The control is a read of any other kind,
/// whose refusal raises the signal however late it arrives.
#[tokio::test]
async fn a_refusal_that_arrives_after_the_question_was_given_up_raises_nothing() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let (pushes, receiver) = tokio::sync::mpsc::channel(8);
    let serving = spawn_host(&host, client.record, Arc::clone(&script), Some(receiver));
    let session = Arc::new(connect(&client, &host).await);

    for (question, raises) in [(true, false), (false, true)] {
        *script.swallow_reads.lock().await = 1;
        let swallowed_before = script.swallowed.lock().await.len();
        let asking = {
            let session = Arc::clone(&session);
            tokio::spawn(async move {
                if question {
                    session
                        .read_unsignalled::<_, SessionList>(Method::SessionList, &Empty {})
                        .await
                } else {
                    session
                        .read::<_, SessionList>(Method::SessionList, &Empty {})
                        .await
                }
            })
        };
        // The host has the read and says nothing; the holder gives up on it.
        let request_id = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(id) = script.swallowed.lock().await.get(swallowed_before) {
                    return *id;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the host received the read");
        asking.abort();
        let _ = asking.await;

        // The host's refusal arrives after that. A window renewal follows it on the same stream, so
        // once the window shows it the refusal has been read.
        pushes
            .send(ControlFrame::Response(Response {
                request_id,
                outcome: Outcome::Error(ProtocolError::new(ErrorCode::PermissionDenied, "refused")),
            }))
            .await
            .expect("the host accepted the refusal");
        let first = session.action_window().await;
        let name = if question {
            "after-question"
        } else {
            "after-read"
        };
        pushes
            .send(ControlFrame::Event(ControlEvent::ActionWindowRenewed(
                kr_protocol::hello::ActionWindow {
                    action_window_id: kr_protocol::ids::ActionWindowId::new(name)
                        .expect("an identifier"),
                    connection_id: first.connection_id,
                    boot_epoch: first.boot_epoch,
                    issued_at_ms: TimestampMs::new(1),
                    valid_for_ms: DurationMs::new(300_000),
                },
            )))
            .await
            .expect("the host accepted the renewal");
        tokio::time::timeout(Duration::from_secs(5), async {
            while session.action_window().await.action_window_id.as_str() != name {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the renewal was applied, so the refusal before it was read");

        let raised = tokio::time::timeout(Duration::ZERO, session.standing_in_doubt())
            .await
            .is_ok();
        assert_eq!(
            raised, raises,
            "a late refusal of the question raises nothing, and one of any other read does"
        );
    }

    session.close();
    serving.abort();
}

#[tokio::test]
async fn a_refusal_that_a_retry_cannot_change_comes_straight_back_with_its_action() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;

    // A configuration failure. Sending it again cannot change the answer, so the library does not,
    // even though the host would have answered the second attempt.
    *script.refuse_reads_with.lock().await = Some((ErrorCode::PermissionDenied, 1));
    let error = session
        .read::<_, SessionList>(Method::SessionList, &Empty {})
        .await
        .expect_err("a refusal");
    assert_eq!(error.code(), ErrorCode::PermissionDenied);
    assert_eq!(script.reads.load(Ordering::Acquire), 1);
    assert_eq!(error.user_action(), UserAction::FixConfiguration);
    let decision = error.decision(RequestClass::IdempotentRead);
    assert_eq!(decision.recovery, Recovery::Stop);
    assert!(!decision.retries_automatically());

    session.close();
    serving.abort();
}

/// KR-REQ-09.08: an action its caller holds is not dropped from the unresolved book by a terminal
/// receipt, whatever the receipt says: only its caller settles it. An ordinary mutation is settled
/// by the same receipt, as it always has been, so the book does not fill.
#[tokio::test]
async fn a_terminal_receipt_does_not_drop_an_action_its_caller_holds() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    *script.receipt_state.lock().await = Some(ReceiptState::Refused);
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;
    let target = ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16])));

    let composed = session
        .compose(
            Method::SessionCreate,
            kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x44; 16])),
            target.clone(),
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await
        .expect("composed");
    let settled = session.send(&composed).await.expect("the host answers");
    assert_eq!(
        settled.receipt().expect("a receipt").state,
        ReceiptState::Refused
    );
    assert_eq!(
        session.submitted_actions().await.len(),
        1,
        "a terminal receipt does not settle what its caller holds"
    );
    session.settle(composed.action_id()).await;
    assert!(session.submitted_actions().await.is_empty());

    // The same receipt settles an ordinary mutation by itself.
    session
        .mutate(
            Method::SessionCreate,
            target,
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await
        .expect("a settlement");
    assert!(
        session.submitted_actions().await.is_empty(),
        "an ordinary mutation is settled by its terminal receipt"
    );
    session.close();
    serving.abort();
}

#[tokio::test]
async fn a_mutation_is_never_sent_again_by_the_library() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;

    // A transient code, which is the one case an automatic retry would be legal for a read. A
    // mutation may already have been dispatched, so the library hands the decision back instead.
    *script.refuse_mutations_with.lock().await = Some(ErrorCode::ResourceUnavailable);
    let error = session
        .mutate(
            Method::SessionCreate,
            ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16]))),
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await
        .expect_err("a refusal");
    assert_eq!(error.code(), ErrorCode::ResourceUnavailable);
    assert_eq!(
        script.actions.lock().await.len(),
        1,
        "one intent reached the host once"
    );
    assert!(
        !error
            .decision(RequestClass::Dispatchable)
            .retries_automatically()
    );

    session.close();
    serving.abort();
}

/// How many of the sends the host refused for now the client keeps.
const KEPT_FOR_NOW: usize = 64;

/// A host that keeps refusing for now decides nothing of what it refuses, and the book keeps the
/// newest of those sends beside every send whose outcome it could not establish: it does not fill
/// with sends the host recorded nothing of, so the client can still submit.
#[tokio::test]
async fn a_host_that_keeps_refusing_for_now_does_not_fill_the_book() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;
    let target = ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16])));

    // One send the host could not establish stays, whatever follows it.
    *script.refuse_mutations_with.lock().await = Some(ErrorCode::OutcomeUnknown);
    session
        .mutate(
            Method::SessionCreate,
            target.clone(),
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await
        .expect_err("an uncertain outcome");
    let unknown = session.submitted_actions().await[0].action_id;

    *script.refuse_mutations_with.lock().await = Some(ErrorCode::ResourceUnavailable);
    for _ in 0..(KEPT_FOR_NOW + 6) {
        let refused = session
            .mutate(
                Method::SessionCreate,
                target.clone(),
                None,
                &Empty {},
                &Empty {},
                DurationMs::new(120_000),
            )
            .await
            .expect_err("a refusal for now");
        assert_eq!(refused.code(), ErrorCode::ResourceUnavailable);
    }
    let kept = session.submitted_actions().await;
    assert_eq!(
        kept.len(),
        KEPT_FOR_NOW + 1,
        "the newest sends refused for now, and the one nobody could establish"
    );
    assert!(
        kept.iter().any(|action| action.action_id == unknown),
        "an unknown outcome is never let go to make room"
    );

    session.close();
    serving.abort();
}

/// The bound on unresolved actions is for the sends nobody could establish: the ones the host
/// refused for now have a bound of their own and do not use it up, and the book marks them so a
/// caller can tell which it may send again.
#[tokio::test]
async fn sends_refused_for_now_do_not_use_up_the_bound_on_unresolved_actions() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;
    let target = ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16])));
    let send = || async {
        session
            .mutate(
                Method::SessionCreate,
                target.clone(),
                None,
                &Empty {},
                &Empty {},
                DurationMs::new(120_000),
            )
            .await
            .expect_err("the host refuses every send")
    };

    *script.refuse_mutations_with.lock().await = Some(ErrorCode::ResourceUnavailable);
    for _ in 0..KEPT_FOR_NOW {
        send().await;
    }
    *script.refuse_mutations_with.lock().await = Some(ErrorCode::OutcomeUnknown);
    for _ in 0..MAX_UNRESOLVED_ACTIONS {
        let unknown = send().await;
        assert_eq!(unknown.code(), ErrorCode::OutcomeUnknown, "{unknown:?}");
    }
    let refused = send().await;
    assert!(
        matches!(refused, ClientError::TooManyUnresolvedActions { .. }),
        "the bound is reached by the sends nobody could establish: {refused:?}"
    );
    let kept = session.submitted_actions().await;
    assert_eq!(kept.len(), MAX_UNRESOLVED_ACTIONS + KEPT_FOR_NOW);
    assert_eq!(
        kept.iter().filter(|action| action.refused_for_now).count(),
        KEPT_FOR_NOW,
        "the sends refused for now are marked"
    );
    assert_eq!(
        unresolved_actions(&session).await.len(),
        MAX_UNRESOLVED_ACTIONS,
        "a send refused for now is not one whose outcome is unresolved"
    );

    // Sending a marked one again counts it again, so at the bound it is refused and stays marked.
    let marked = kept
        .iter()
        .find(|action| action.refused_for_now)
        .expect("a marked action")
        .action_id;
    let again = session
        .mutate_continuing(
            marked,
            Method::SessionCreate,
            target.clone(),
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await
        .expect_err("the bound is reached");
    assert!(
        matches!(again, ClientError::TooManyUnresolvedActions { .. }),
        "{again:?}"
    );
    assert_eq!(
        session
            .submitted_actions()
            .await
            .iter()
            .filter(|action| action.refused_for_now)
            .count(),
        KEPT_FOR_NOW,
        "the refused send stays marked"
    );

    session.close();
    serving.abort();
}

/// A caller that knows the host's own word ended an action for good lets it go, and the place the
/// action held is free: at the bound a new send is refused, and after the release of one unknown
/// action the next send goes, and the bound is reached again with it.
#[tokio::test]
async fn settling_an_unknown_action_frees_its_place_at_the_bound_on_unresolved_actions() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;
    let target = ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16])));
    let send = || async {
        session
            .mutate(
                Method::SessionCreate,
                target.clone(),
                None,
                &Empty {},
                &Empty {},
                DurationMs::new(120_000),
            )
            .await
            .expect_err("the host cannot establish any send")
    };

    *script.refuse_mutations_with.lock().await = Some(ErrorCode::OutcomeUnknown);
    for _ in 0..MAX_UNRESOLVED_ACTIONS {
        send().await;
    }
    let refused = send().await;
    assert!(
        matches!(refused, ClientError::TooManyUnresolvedActions { .. }),
        "the bound is reached: {refused:?}"
    );

    let released = session
        .submitted_actions()
        .await
        .first()
        .expect("an unresolved action")
        .action_id;
    session.settle(released).await;
    let kept = session.submitted_actions().await;
    assert_eq!(kept.len(), MAX_UNRESOLVED_ACTIONS - 1);
    assert!(
        kept.iter().all(|action| action.action_id != released),
        "the book let go of the action the caller named"
    );
    let taken = send().await;
    assert_eq!(
        taken.code(),
        ErrorCode::OutcomeUnknown,
        "the freed place is used by the next send: {taken:?}"
    );
    let full = send().await;
    assert!(
        matches!(full, ClientError::TooManyUnresolvedActions { .. }),
        "and the bound is reached again: {full:?}"
    );

    session.close();
    serving.abort();
}

/// A send the host refused for now is sent again as it first went, window included. The host
/// keys its record of an action by the request, so the same send under the window it has issued
/// since is another request under the identifier, and the host refuses it. The renewal is read by
/// the client before the send goes again: the host writes it behind the refusal, and a read made
/// afterwards is answered behind it on the same stream.
#[tokio::test]
async fn a_send_refused_for_now_goes_again_with_the_window_it_first_carried() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;
    let target = ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16])));

    let first = session.action_window().await;
    *script.renew_after_refusing.lock().await = Some(kr_protocol::hello::ActionWindow {
        action_window_id: kr_protocol::ids::ActionWindowId::new("renewed").expect("an identifier"),
        connection_id: first.connection_id,
        boot_epoch: first.boot_epoch,
        issued_at_ms: TimestampMs::new(1),
        valid_for_ms: DurationMs::new(300_000),
    });
    *script.refuse_mutations_with.lock().await = Some(ErrorCode::StorageUnavailable);
    let refused = session
        .mutate(
            Method::SessionCreate,
            target.clone(),
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await
        .expect_err("the host cannot take the send now");
    assert_eq!(refused.code(), ErrorCode::StorageUnavailable);
    let kept = session.submitted_actions().await;
    assert_eq!(kept.len(), 1);
    assert!(kept[0].refused_for_now);

    session
        .read::<_, SessionList>(Method::SessionList, &Empty {})
        .await
        .expect("a read behind the renewal");
    assert_eq!(
        session.action_window().await.action_window_id.as_str(),
        "renewed",
        "the client holds the renewed window when it sends again"
    );

    *script.refuse_mutations_with.lock().await = None;
    session
        .mutate_continuing(
            kept[0].action_id,
            Method::SessionCreate,
            target,
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await
        .expect("the same send lands");

    let requests = script.requests.lock().await;
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].action_id, requests[0].action_id);
    assert_ne!(
        requests[1].request_id, requests[0].request_id,
        "it correlates its own answer"
    );
    let mut again = requests[1].clone();
    again.request_id = requests[0].request_id;
    assert_eq!(
        again, requests[0],
        "the request is the one the host refused, window included"
    );
    assert_ne!(requests[1].action_window_id.as_str(), "renewed");

    session.close();
    serving.abort();
}

/// A request under the identifier of a send refused for now that differs from it in more than the
/// window is another send, composed now and carrying the window the host has issued since: the
/// evidence a host asked for is one.
#[tokio::test]
async fn another_send_under_the_identifier_of_one_refused_for_now_is_composed_now() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;
    let target = ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16])));

    let first = session.action_window().await;
    *script.renew_after_refusing.lock().await = Some(kr_protocol::hello::ActionWindow {
        action_window_id: kr_protocol::ids::ActionWindowId::new("renewed").expect("an identifier"),
        connection_id: first.connection_id,
        boot_epoch: first.boot_epoch,
        issued_at_ms: TimestampMs::new(1),
        valid_for_ms: DurationMs::new(300_000),
    });
    *script.refuse_mutations_with.lock().await = Some(ErrorCode::StorageUnavailable);
    session
        .mutate(
            Method::SessionCreate,
            target.clone(),
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await
        .expect_err("the host cannot take the send now");
    let action_id = session.submitted_actions().await[0].action_id;
    session
        .read::<_, SessionList>(Method::SessionList, &Empty {})
        .await
        .expect("a read behind the renewal");

    *script.refuse_mutations_with.lock().await = None;
    session
        .mutate_continuing(
            action_id,
            Method::SessionCreate,
            target,
            None,
            &Empty {},
            &SessionList { count: 7 },
            DurationMs::new(120_000),
        )
        .await
        .expect("the other send lands");

    let requests = script.requests.lock().await;
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].action_id, action_id);
    assert_eq!(requests[1].action_window_id.as_str(), "renewed");
    assert_ne!(requests[1].params, requests[0].params);

    session.close();
    serving.abort();
}

/// A send the host refused for now, sent again once the window it kept has ended, is a question to
/// the host and nothing more: a host that holds no answer for the action cannot first-admit it
/// under an ended window and says so in its definite word, which settles the send as not taken.
/// The library composes nothing anew by itself, since replacing a window changes the request and is
/// never an automatic retry; a caller that still wants the action sends a new request, under the
/// window the host has issued since, and that lands.
#[tokio::test]
async fn a_send_refused_for_now_asked_again_after_its_window_ended_settles_as_not_taken() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;
    let target = ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16])));

    let first = session.action_window().await;
    *script.renew_after_refusing.lock().await = Some(kr_protocol::hello::ActionWindow {
        action_window_id: kr_protocol::ids::ActionWindowId::new("renewed").expect("an identifier"),
        connection_id: first.connection_id,
        boot_epoch: first.boot_epoch,
        issued_at_ms: TimestampMs::new(1),
        valid_for_ms: DurationMs::new(300_000),
    });
    *script.refuse_mutations_with.lock().await = Some(ErrorCode::StorageUnavailable);
    session
        .mutate(
            Method::SessionCreate,
            target.clone(),
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await
        .expect_err("the host cannot take the send now");
    let kept = session.submitted_actions().await;
    assert!(kept.len() == 1 && kept[0].refused_for_now);
    session
        .read::<_, SessionList>(Method::SessionList, &Empty {})
        .await
        .expect("a read behind the renewal");

    // The host ends the window the send first carried, and holds no answer for the action.
    *script.refuse_mutations_with.lock().await = None;
    *script.ended_window.lock().await = Some(first.action_window_id.to_string());
    let asked = session
        .mutate_continuing(
            kept[0].action_id,
            Method::SessionCreate,
            target.clone(),
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await
        .expect_err("the host cannot first-admit the kept request");
    assert_eq!(asked.code(), ErrorCode::PermissionDenied, "{asked:?}");
    assert!(
        session.submitted_actions().await.is_empty(),
        "the host's definite word settles the send as not taken"
    );
    assert_eq!(
        script.requests.lock().await[1].action_window_id.as_str(),
        first.action_window_id.as_str(),
        "the question went as the send first did, and nothing was composed anew"
    );

    session
        .mutate(
            Method::SessionCreate,
            target,
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await
        .expect("a new request lands");
    let requests = script.requests.lock().await;
    assert_eq!(requests.len(), 3);
    assert_ne!(requests[2].action_id, requests[0].action_id);
    assert_eq!(requests[2].action_window_id.as_str(), "renewed");

    session.close();
    serving.abort();
}

#[tokio::test]
async fn an_unknown_outcome_is_never_retried_and_names_the_action_to_ask_about() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;

    *script.refuse_mutations_with.lock().await = Some(ErrorCode::OutcomeUnknown);
    let error = session
        .mutate(
            Method::SessionCreate,
            ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16]))),
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await
        .expect_err("an uncertain outcome");
    assert_eq!(error.code(), ErrorCode::OutcomeUnknown);
    assert_eq!(script.actions.lock().await.len(), 1);
    // The host's answer names no action; the client holds the identifier it recorded before it
    // sent, and carries it with what the host said.
    let sent = script.actions.lock().await[0];
    assert!(
        matches!(&error, ClientError::OutcomeUnknown { action_id, .. } if *action_id == sent),
        "the answer carries the action it is about: {error}"
    );
    let decision = error.decision(RequestClass::Dispatchable);
    assert_eq!(decision.recovery, Recovery::QueryOutcome);
    assert_eq!(error.user_action(), UserAction::CheckTheOutcome);

    // The action stays on the unresolved list, because nothing decided what became of it.
    let submitted = session.submitted_actions().await;
    assert_eq!(submitted.len(), 1);
    assert_eq!(submitted[0].action_id, script.actions.lock().await[0]);

    session.close();
    serving.abort();
}

/// Section 9: an action the host could not establish stays on the unresolved list until the host's
/// own record says what became of it. A record that is applied, refused or rejected settles it; a
/// record that says less does not; and an action its caller holds stays until the caller settles
/// it.
#[tokio::test]
async fn a_definite_record_of_an_action_nobody_knew_the_end_of_settles_it() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;
    let target = ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16])));

    *script.refuse_mutations_with.lock().await = Some(ErrorCode::OutcomeUnknown);
    let error = session
        .mutate(
            Method::SessionCreate,
            target.clone(),
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await
        .expect_err("an uncertain outcome");
    let ClientError::OutcomeUnknown { action_id, .. } = error else {
        panic!("the host could not establish it: {error}");
    };
    let read = kr_protocol::receipt::ActionReadParams {
        action_id,
        session_id: None,
    };

    // A record that still says unknown settles nothing.
    *script.record_state.lock().await = Some(ReceiptState::Unknown);
    assert_eq!(
        session
            .read_receipt(&read)
            .await
            .expect("read")
            .receipt
            .state,
        ReceiptState::Unknown
    );
    assert_eq!(session.submitted_actions().await.len(), 1);
    // Nor does one that says the host only has it.
    *script.record_state.lock().await = Some(ReceiptState::Dispatching);
    session.read_receipt(&read).await.expect("read");
    assert_eq!(session.submitted_actions().await.len(), 1);

    // A record of another action settles nothing of this one.
    *script.record_state.lock().await = Some(ReceiptState::Applied);
    *script.record_of_another.lock().await = Some(kr_protocol::ids::ActionId::new(
        Uuid::from_bytes([0x47; 16]),
    ));
    session.read_receipt(&read).await.expect("read");
    assert_eq!(session.submitted_actions().await.len(), 1);
    *script.record_of_another.lock().await = None;

    // A record that says it was applied does.
    session.read_receipt(&read).await.expect("read");
    assert!(session.submitted_actions().await.is_empty());
    assert_eq!(
        session
            .receipts()
            .await
            .get(&action_id)
            .map(|receipt| receipt.state),
        Some(ReceiptState::Applied)
    );

    // An action its caller holds stays until the caller settles it, whatever the record says.
    let named = kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x46; 16]));
    let composed = session
        .compose(
            Method::SessionCreate,
            named,
            target,
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await
        .expect("composed");
    session
        .send(&composed)
        .await
        .expect_err("an uncertain outcome");
    session
        .read_receipt(&kr_protocol::receipt::ActionReadParams {
            action_id: named,
            session_id: None,
        })
        .await
        .expect("read");
    assert_eq!(session.submitted_actions().await.len(), 1);
    session.settle(named).await;
    assert!(session.submitted_actions().await.is_empty());

    session.close();
    serving.abort();
}

/// KR-REQ-11.63: the answering surface settles the action of a send once the host's record of it is
/// conclusive. An answer whose outcome the host could not establish is held by its caller, so the
/// record of it keeps the answer's parameters and takes one of the unresolved actions a connection
/// allows; the read of its receipt lets both go when the host says it was applied, and not before.
#[tokio::test]
async fn a_conclusive_receipt_of_an_answer_lets_the_connection_forget_it() {
    use kr_client::answers::{Dispatch, QuestionHost, answer_over};
    use kr_protocol::ids::{QuestionId, QuestionRevision};
    use kr_protocol::question::{QuestionAnswer, QuestionAnswerParams};

    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;
    let target = ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16])));
    let session_id = SessionId::new(Uuid::from_bytes([8; 16]));
    let send = kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x48; 16]));

    *script.refuse_mutations_with.lock().await = Some(ErrorCode::OutcomeUnknown);
    let failure = answer_over(
        &session,
        None,
        target,
        QuestionAnswerParams {
            session_id,
            question_id: QuestionId::new(Uuid::from_bytes([7; 16])),
            expected_revision: QuestionRevision::new(1),
            answer: QuestionAnswer::Decision { decided: true },
        },
        Dispatch {
            action_id: send,
            quote: None,
        },
    )
    .await
    .expect_err("the host could not establish the outcome");
    assert!(!failure.settled(), "an uncertain outcome settles nothing");
    assert_eq!(session.submitted_actions().await.len(), 1);

    // A record that says less than the end of the action settles nothing.
    *script.record_state.lock().await = Some(ReceiptState::Unknown);
    let receipt = QuestionHost::receipt(&session, session_id, send)
        .await
        .expect("read");
    assert_eq!(receipt.state, ReceiptState::Unknown);
    assert_eq!(session.submitted_actions().await.len(), 1);

    // A record that says it was applied does.
    *script.record_state.lock().await = Some(ReceiptState::Applied);
    let receipt = QuestionHost::receipt(&session, session_id, send)
        .await
        .expect("read");
    assert_eq!(receipt.state, ReceiptState::Applied);
    assert!(
        session.submitted_actions().await.is_empty(),
        "the answer's parameters are not kept for an action the host has ended"
    );

    session.close();
    serving.abort();
}

/// KR-REQ-11.63: only a result is the host's word that an answer's action ended. A receipt says the
/// host holds the action and has not finished with it, so the answer cannot be read and the action
/// stays on the connection's book, where the read of its receipt settles it. An answer that is a
/// result settles the action whether or not it can be read.
#[tokio::test]
async fn a_receipt_for_an_answer_leaves_its_action_on_the_connections_book() {
    use kr_client::answers::{Dispatch, QuestionHost, answer_over};
    use kr_protocol::ids::{QuestionId, QuestionRevision};
    use kr_protocol::question::{QuestionAnswer, QuestionAnswerParams};

    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;
    let target = ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16])));
    let session_id = SessionId::new(Uuid::from_bytes([8; 16]));
    let params = || QuestionAnswerParams {
        session_id,
        question_id: QuestionId::new(Uuid::from_bytes([7; 16])),
        expected_revision: QuestionRevision::new(1),
        answer: QuestionAnswer::Decision { decided: true },
    };
    let held = kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x49; 16]));

    // The host answers with a receipt, in the state of an action it has accepted.
    let failure = answer_over(
        &session,
        None,
        target.clone(),
        params(),
        Dispatch {
            action_id: held,
            quote: None,
        },
    )
    .await
    .expect_err("a receipt is no result to read");
    assert!(
        !failure.settled(),
        "an answer that is not a result settles nothing"
    );
    assert_eq!(
        session
            .submitted_actions()
            .await
            .iter()
            .map(|action| action.action_id)
            .collect::<Vec<_>>(),
        vec![held],
        "the action stays on the book"
    );
    *script.record_state.lock().await = Some(ReceiptState::Applied);
    QuestionHost::receipt(&session, session_id, held)
        .await
        .expect("read");
    assert!(
        session.submitted_actions().await.is_empty(),
        "and the read of its receipt lets it go"
    );

    // The control: a result settles the action, though this one is not an answer's result.
    *script.answer_mutations_with_result.lock().await = 1;
    answer_over(
        &session,
        None,
        target,
        params(),
        Dispatch {
            action_id: kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x4a; 16])),
            quote: None,
        },
    )
    .await
    .expect_err("the result is not an answer's");
    assert!(
        session.submitted_actions().await.is_empty(),
        "a result is the host's word that the action ended"
    );

    session.close();
    serving.abort();
}

/// A request composed first and sent for the first time carries the same unknown as a mutation: the
/// action its caller named, with what the host said, and it stays held until the caller settles it.
#[tokio::test]
async fn a_composed_send_the_host_cannot_establish_carries_the_action_its_caller_named() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;

    let named = kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x45; 16]));
    let composed = session
        .compose(
            Method::SessionCreate,
            named,
            ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16]))),
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await
        .expect("composed");
    *script.refuse_mutations_with.lock().await = Some(ErrorCode::OutcomeUnknown);
    let error = session
        .send(&composed)
        .await
        .expect_err("the host cannot say what became of it");
    assert!(
        matches!(&error, ClientError::OutcomeUnknown { action_id, .. } if *action_id == named),
        "the answer carries the action its caller named: {error}"
    );
    assert_eq!(
        session.submitted_actions().await.len(),
        1,
        "and the action stays held until its caller settles it"
    );
    session.settle(named).await;
    assert!(session.submitted_actions().await.is_empty());

    session.close();
    serving.abort();
}

/// A synchronisation service that holds one generation and one object per collection.
///
/// It is the service's half of section 20's compare and swap and of section 9's receipt: it stores
/// opaque bytes, refuses a write whose expected generation is not the one it holds, never decides
/// which of two writers was right, and records the reply it gave each request identity so it can
/// be asked about that request afterwards.
#[derive(Debug, Default)]
struct RemoteObjects {
    objects: Mutex<std::collections::HashMap<String, (SyncPosition, Vec<u8>)>>,
    /// What each request identity was answered, including the fences. One map under one lock,
    /// because a fence and an exchange decide the same thing about the same identity: two locks
    /// would let an exchange pass a check a fence took a moment later and then run anyway.
    receipts: Mutex<std::collections::HashMap<(String, Uuid), RequestReceipt>>,
    /// The copies it kept of refused writes, until the person chooses about them.
    copies: Mutex<std::collections::HashSet<SyncConflictId>>,
    /// Whether the next exchange is applied and its answer lost on the way back.
    lose_the_next_answer: Mutex<bool>,
    /// The recovery the service's last restore recorded, which every answer names.
    recovery: Mutex<Option<SyncRecoveryId>>,
}

impl RemoteObjects {
    /// Puts the service back from an export under a recovery of its own: each collection holds the
    /// bytes the export held, at the place the export held them, in the history the restore began,
    /// and nothing the export did not hold.
    async fn put_back(&self, held: Vec<(String, u64, Vec<u8>)>, recovery: SyncRecoveryId) {
        *self.recovery.lock().await = Some(recovery);
        *self.objects.lock().await = held
            .into_iter()
            .map(|(collection, write_sequence, bytes)| {
                (
                    collection,
                    (
                        SyncPosition {
                            recovery: Nullable::some(recovery),
                            ..at(write_sequence)
                        },
                        bytes,
                    ),
                )
            })
            .collect();
        self.receipts.lock().await.clear();
    }
}

/// What every fence this suite's service records says about the past.
///
/// One answer, because this suite never asks what a fence establishes about the past: it asks
/// whether the barrier releases, which a fence does whichever way that answer falls.
const FENCE_FOUND_NO_RUN: bool = true;

/// The object a comparison names, which is the only part of a position the wire carries.
fn expected_object(expected: Option<SyncPosition>) -> Option<SyncRevision> {
    expected.and_then(|position| position.revision.0)
}

/// The reply one request was given, kept under the identity that request presented.
#[derive(Clone, Debug)]
struct RequestReceipt {
    /// The request the reply answered, as the wire carried it: the revision the comparison named
    /// and the bytes. The deployed service records a digest of those fields, and its own order is
    /// not one of them. A fence answers no request, so it holds none.
    request: Option<(Option<SyncRevision>, Vec<u8>)>,
    /// The reply itself, or nothing for an identity a fence ended before anything ran under it.
    answered: Option<SyncExchanged>,
}

impl kr_client::services::SyncBackupService for RemoteObjects {
    fn compare_exchange<'a>(
        &'a self,
        collection: &'a str,
        request_id: Uuid,
        _signed_at_ms: u64,
        expected: Option<SyncPosition>,
        ciphertext: &'a [u8],
    ) -> kr_client::services::ServiceFuture<'a, SyncExchanged> {
        Box::pin(async move {
            let key = (collection.to_owned(), request_id);
            // The comparison the wire carries is the object the caller expects, not the order
            // beside it, and a position whose revision is null names no object exactly as no
            // position at all does.
            let request = (expected_object(expected), ciphertext.to_vec());
            // One hold decides the identity: what a fence recorded is in the same map, so an
            // exchange cannot pass a check a fence takes a moment later and run anyway.
            let mut receipts = self.receipts.lock().await;
            if let Some(receipt) = receipts.get(&key) {
                // An identity a fence ended runs nothing afterwards, whatever it carries.
                let Some(answered) = receipt.answered else {
                    return Err(ClientError::Host(ProtocolError::new(
                        ErrorCode::PermissionDenied,
                        "that request was fenced",
                    )));
                };
                // An exact retry is answered from the receipt and applied no second time; the same
                // identity carrying different content is a second request wearing the first's name.
                if receipt.request.as_ref() != Some(&request) {
                    return Err(ClientError::Host(ProtocolError::new(
                        ErrorCode::IdConflict,
                        "that identity already answered a different request",
                    )));
                }
                return Ok(answered);
            }
            let recovery = *self.recovery.lock().await;
            let mut objects = self.objects.lock().await;
            let current = objects.get(collection).map(|(position, _)| *position);
            // The comparison is against the revision the caller named, which is the only part of a
            // position the exchange carries.
            let answered =
                if current.and_then(|position| position.revision.0) == expected_object(expected) {
                    // The service's own order: each applied write of an object takes the next
                    // place.
                    let next = SyncPosition {
                        recovery: Nullable::from(recovery),
                        ..at(current.map_or(1, |position| position.write_sequence + 1))
                    };
                    objects.insert(collection.to_owned(), (next, ciphertext.to_vec()));
                    SyncExchanged::Applied { position: next }
                } else {
                    // The service keeps the rejected write as a copy of its own, and names it here.
                    let kept = SyncConflictId::new(
                        kr_transport::random::fresh_uuid_v4().expect("a fresh identity"),
                    );
                    self.copies.lock().await.insert(kept);
                    SyncExchanged::Refused {
                        retained: Some(kept),
                        current,
                        recovery,
                    }
                };
            receipts.insert(
                key,
                RequestReceipt {
                    request: Some(request),
                    answered: Some(answered),
                },
            );
            if std::mem::take(&mut *self.lose_the_next_answer.lock().await) {
                return Err(ClientError::Host(ProtocolError::new(
                    ErrorCode::UpstreamUnavailable,
                    "the answer never came back",
                )));
            }
            Ok(answered)
        })
    }

    fn request_status<'a>(
        &'a self,
        collection: &'a str,
        request_id: Uuid,
    ) -> kr_client::services::ServiceFuture<'a, SyncRequestStatus> {
        Box::pin(async move {
            let recovery = *self.recovery.lock().await;
            Ok(
                match self
                    .receipts
                    .lock()
                    .await
                    .get(&(collection.to_owned(), request_id))
                    .map(|receipt| receipt.answered)
                {
                    Some(Some(SyncExchanged::Applied { position })) => {
                        SyncRequestStatus::Applied { position }
                    }
                    Some(Some(SyncExchanged::Refused { retained, .. })) => {
                        SyncRequestStatus::Refused { retained, recovery }
                    }
                    // A receipt that holds no reply is the one a fence wrote, and it carries what
                    // that fence established about the past.
                    Some(None) => SyncRequestStatus::Fenced {
                        never_ran: FENCE_FOUND_NO_RUN,
                        recovery,
                    },
                    // An attempt refused as signed before the cutoff leaves no receipt, and this
                    // service records none for it.
                    Some(Some(SyncExchanged::SignedBeforeCutoff)) | None => {
                        SyncRequestStatus::Unknown { recovery }
                    }
                },
            )
        })
    }

    fn fence_request<'a>(
        &'a self,
        collection: &'a str,
        request_id: Uuid,
        _first_signed_at_ms: u64,
        _last_signed_at_ms: u64,
    ) -> kr_client::services::ServiceFuture<'a, SyncRequestFence> {
        Box::pin(async move {
            // A request the service has already decided keeps its outcome; one it has not is
            // fenced, and nothing runs under that identity afterwards. The fence is recorded under
            // the same lock an exchange decides under, so one of the two happens and not both.
            let recovery = *self.recovery.lock().await;
            let mut receipts = self.receipts.lock().await;
            let recorded = receipts
                .entry((collection.to_owned(), request_id))
                .or_insert(RequestReceipt {
                    request: None,
                    answered: None,
                })
                .answered;
            Ok(match recorded {
                Some(SyncExchanged::Applied { position }) => SyncRequestFence::Applied { position },
                Some(SyncExchanged::Refused { retained, .. }) => {
                    SyncRequestFence::Refused { retained, recovery }
                }
                // No receipt holds a refusal before the cutoff, which records nothing.
                Some(SyncExchanged::SignedBeforeCutoff) | None => SyncRequestFence::Fenced {
                    never_ran: FENCE_FOUND_NO_RUN,
                    recovery,
                },
            })
        })
    }

    fn fetch<'a>(
        &'a self,
        collection: &'a str,
    ) -> kr_client::services::ServiceFuture<'a, SyncFetched> {
        Box::pin(async move {
            // A collection that holds nothing says so in the history the service answers from.
            let recovery = *self.recovery.lock().await;
            Ok(self.objects.lock().await.get(collection).map_or(
                SyncFetched::Absent { recovery },
                |(position, ciphertext)| SyncFetched::Held {
                    position: *position,
                    ciphertext: ciphertext.clone(),
                },
            ))
        })
    }

    fn resolve<'a>(
        &'a self,
        _collection: &'a str,
        retained: SyncConflictId,
    ) -> kr_client::services::ServiceFuture<'a, bool> {
        Box::pin(async move { Ok(self.copies.lock().await.remove(&retained)) })
    }
}

/// A stand-in for a device's own sealing, so the test exercises the seam rather than a cipher.
///
/// It is not encryption and does not pretend to be: what it establishes is that the service only
/// ever sees bytes this device transformed, and that the same device reads them back.
#[derive(Debug)]
struct ReversingSealer;

impl DraftSealer for ReversingSealer {
    fn seal(&self, plaintext: &[u8]) -> kr_client::Result<Vec<u8>> {
        Ok(plaintext.iter().rev().copied().collect())
    }

    fn open(&self, ciphertext: &[u8]) -> kr_client::Result<Vec<u8>> {
        Ok(ciphertext.iter().rev().copied().collect())
    }

    fn epoch(&self) -> u64 {
        0
    }
}

/// KR-REQ-24.13: a draft outlives its attachment, its connection and another device's write; it is
/// never replaced by remote content, and nothing a reconnect, a rebind or a settlement does
/// submits it.
#[tokio::test]
async fn a_draft_outlives_its_attachment_its_connection_and_another_devices_write() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);

    let directory = tempfile::tempdir().expect("a directory");
    let device = DeviceId::new(Uuid::from_bytes([2; 16]));
    let store = DraftStore::open(directory.path().join("mine"), device).expect("a store");
    let session_id = SessionId::new(Uuid::from_bytes([3; 16]));
    let target = DraftTarget::session(session_id).in_application(
        ApplicationInstanceId::new(Uuid::from_bytes([4; 16])),
        AgentBindingRevision::new(1),
    );
    let draft = store
        .create(
            target.clone(),
            "the message I have not sent".to_owned(),
            TimestampMs::new(1),
        )
        .expect("a draft");

    // A connection, and an attachment presenting the draft.
    let session = connect(&client, &host).await;
    let mut associations = Associations::new();
    let first = AttachmentId::new(Uuid::from_bytes([11; 16]));
    associations.bind(draft.draft_id, first);

    // The attachment is replaced. The association moves; the draft does not.
    let second = AttachmentId::new(Uuid::from_bytes([12; 16]));
    assert_eq!(associations.bind(draft.draft_id, second), Some(first));
    assert_eq!(store.load(draft.draft_id).expect("the draft"), draft);

    // The connection goes. Every association goes with it, and the draft is untouched on disk.
    session.close();
    associations.connection_lost();
    assert!(associations.is_empty());
    assert_eq!(store.load(draft.draft_id).expect("the draft"), draft);

    // The same device reconnects and binds the draft to a new attachment. Nothing is submitted.
    let session = connect(&client, &host).await;
    let third = AttachmentId::new(Uuid::from_bytes([13; 16]));
    assert_eq!(associations.bind(draft.draft_id, third), None);
    let mut rebound = store.load(draft.draft_id).expect("the draft");
    assert_eq!(rebound.rebind(Some(&target)), DraftState::Open);
    assert_eq!(rebound, draft, "a rebind changes nothing about the draft");
    // A round trip first, so the host has answered everything this connection sent before the
    // count is read: an empty list on a connection the host had not reached yet would pass for the
    // wrong reason.
    let _: SessionList = session
        .read(Method::SessionList, &Empty {})
        .await
        .expect("a listing");
    assert!(
        script.actions.lock().await.is_empty(),
        "no action reached the host: a draft is submitted by a person, not by a reconnect"
    );

    // Another device wrote to the shared object first. One collection holds one draft, so what it
    // holds is this draft under that device's own revision and text.
    let theirs = Draft {
        device_id: DeviceId::new(Uuid::from_bytes([9; 16])),
        revision: DraftRevision::new(3),
        text: "what the other device had".to_owned(),
        updated_at_ms: TimestampMs::new(2),
        ..draft.clone()
    };
    let service = Arc::new(RemoteObjects::default());
    let sealer = ReversingSealer;
    let sealed = sealer
        .seal(&DraftStore::encode_payload(&theirs).expect("canonical bytes"))
        .expect("sealed");
    service
        .compare_exchange(
            &draft_collection(draft.draft_id),
            kr_transport::random::fresh_uuid_v4().expect("an identity"),
            1,
            None,
            &sealed,
        )
        .await
        .expect("the other device's write");

    // The device's synchronisation store, where each publication keeps its one record.
    let sync = DraftSync::new(
        Arc::clone(&service) as Arc<_>,
        Arc::new(ReversingSealer),
        SyncStore::open(directory.path().join("sync")).expect("a sync store"),
    );
    let published = sync
        .publish(&store, draft.draft_id, draft.revision, TimestampMs::new(3))
        .await
        .expect("an answer");
    let Published::Conflicted {
        copy,
        remote_revision,
        position,
    } = published
    else {
        panic!("this device was overtaken: {published:?}");
    };
    assert_eq!(
        position,
        at(1),
        "the note now names where the object stands"
    );
    assert_eq!(
        remote_revision, theirs.revision,
        "the revision reported is the other device's, not the copy's"
    );

    // The person's own draft is exactly as it was, and the other device's content is beside it.
    assert_eq!(store.load(draft.draft_id).expect("the draft"), draft);
    let kept = store.load(copy).expect("the copy");
    assert_eq!(kept.text, "what the other device had");
    assert_eq!(kept.conflict_of, Nullable::some(draft.draft_id));
    assert_ne!(kept.draft_id, draft.draft_id);
    let listing = store.list().expect("a listing");
    assert!(listing.unreadable.is_empty());
    assert_eq!(listing.drafts.len(), 2);

    // An object that opens to a different draft is not this draft's, whatever opened it.
    let misfiled = sealer
        .seal(
            &DraftStore::encode_payload(&Draft {
                draft_id: DraftId::new(Uuid::from_bytes([200; 16])),
                ..theirs.clone()
            })
            .expect("canonical bytes"),
        )
        .expect("sealed");
    service
        .compare_exchange(
            &draft_collection(draft.draft_id),
            kr_transport::random::fresh_uuid_v4().expect("an identity"),
            2,
            Some(at(1)),
            &misfiled,
        )
        .await
        .expect("a misfiled write");
    let error = sync
        .fetch_beside(&store, draft.draft_id, TimestampMs::new(4))
        .await
        .expect_err("a misfiled object");
    assert!(error.to_string().contains("could not be read"), "{error}");
    assert_eq!(
        store.list().expect("a listing").drafts.len(),
        2,
        "nothing was kept from an object that is not this draft's"
    );

    // A draft this device edited offline is published against the generation this device last saw,
    // which is none: its own revision counter has nothing to do with the service's.
    let fresh = store
        .create(
            target.clone(),
            "a second draft".to_owned(),
            TimestampMs::new(4),
        )
        .expect("a draft");
    let fresh = store
        .update(
            &Draft {
                text: "a second draft, edited".to_owned(),
                ..fresh
            },
            TimestampMs::new(5),
        )
        .expect("an edit");
    assert_eq!(fresh.revision, DraftRevision::new(2));
    assert_eq!(
        sync.publish(&store, fresh.draft_id, fresh.revision, TimestampMs::new(6))
            .await
            .expect("an answer"),
        Published::Accepted { position: at(1) }
    );
    // The note records where it reached, so the next publication names that generation.
    assert_eq!(
        store
            .checkpoint(fresh.draft_id)
            .expect("a note")
            .expect("published once"),
        SyncCheckpoint {
            position: at(1),
            published_revision: Nullable::some(fresh.revision),
        }
    );
    assert_eq!(
        sync.publish(&store, fresh.draft_id, fresh.revision, TimestampMs::new(7))
            .await
            .expect("an answer"),
        Published::Accepted { position: at(2) }
    );

    // An older revision of this device's own draft is refused rather than sent. The service would
    // take it, because its generation is right and a draft revision means nothing to it, and the
    // newest text would be gone from the object every other device reads. What decides it is the
    // store's own record.
    let error = sync
        .publish(
            &store,
            fresh.draft_id,
            DraftRevision::new(1),
            TimestampMs::new(8),
        )
        .await
        .expect_err("an older revision");
    assert!(
        error.to_string().contains("is not what this device holds"),
        "{error}"
    );

    // A store opened for another device does not publish this one's drafts, the way it does not
    // change or remove them.
    let other_device = DraftStore::open(
        directory.path().join("mine"),
        DeviceId::new(Uuid::from_bytes([9; 16])),
    )
    .expect("a store");
    let error = sync
        .publish(
            &other_device,
            fresh.draft_id,
            fresh.revision,
            TimestampMs::new(8),
        )
        .await
        .expect_err("another device's draft");
    assert!(error.to_string().contains("belongs to device"), "{error}");

    // A device that lost its note compares against nothing, is overtaken by what is already there,
    // keeps that content beside its own and learns the generation. The next publication works.
    store
        .forget_checkpoint(fresh.draft_id)
        .expect("the note is gone");
    let published = sync
        .publish(&store, fresh.draft_id, fresh.revision, TimestampMs::new(9))
        .await
        .expect("an answer");
    assert!(
        matches!(published, Published::Conflicted { position, .. } if position == at(2)),
        "{published:?}"
    );
    // The local draft is exactly as it was. What came down is beside it.
    assert_eq!(
        store.load(fresh.draft_id).expect("the draft").text,
        "a second draft, edited"
    );
    // The fetch cleared the revision on the note, and the older revision is still refused: what
    // decides that is the stored draft rather than the note.
    let error = sync
        .publish(
            &store,
            fresh.draft_id,
            DraftRevision::new(1),
            TimestampMs::new(9),
        )
        .await
        .expect_err("an older revision, after a fetch");
    assert!(
        error.to_string().contains("is not what this device holds"),
        "{error}"
    );
    assert_eq!(
        store
            .checkpoint(fresh.draft_id)
            .expect("a note")
            .expect("a fetch wrote one")
            .published_revision,
        Nullable::null(),
        "the note names no revision of this device's after a fetch"
    );
    assert_eq!(
        sync.publish(&store, fresh.draft_id, fresh.revision, TimestampMs::new(10))
            .await
            .expect("an answer"),
        Published::Accepted { position: at(3) },
        "the note the fetch wrote is what the next comparison names"
    );

    // A publication whose answer is lost is settled by asking the service about the request, with
    // the host still connected. The draft comes out of it exactly as it went in, and settling it is
    // not a way towards a submission either.
    let third = store
        .create(target, "a third draft".to_owned(), TimestampMs::new(11))
        .expect("a draft");
    *service.lose_the_next_answer.lock().await = true;
    sync.publish(&store, third.draft_id, third.revision, TimestampMs::new(12))
        .await
        .expect_err("the answer never came back");
    let reconciled = sync
        .reconcile_unsettled(&store, TimestampMs::new(13))
        .await
        .expect("reconciled");
    assert_eq!(reconciled.settled, 1);
    assert_eq!(reconciled.unsettled, 0);
    assert_eq!(
        store
            .checkpoint(third.draft_id)
            .expect("a note")
            .expect("the settlement wrote one"),
        SyncCheckpoint {
            position: at(1),
            published_revision: Nullable::some(third.revision),
        }
    );
    assert_eq!(store.load(third.draft_id).expect("the draft"), third);

    // The whole exercise, with the host still there: a draft was written, presented, re-presented,
    // carried across a reconnect, overtaken, synchronised and settled after a lost answer, and
    // nothing was ever submitted.
    let _: SessionList = session
        .read(Method::SessionList, &Empty {})
        .await
        .expect("a listing");
    assert!(script.actions.lock().await.is_empty());
    session.close();
    serving.abort();
}

/// KR-REQ-24.13 across a restore: a draft whose collection was put back from an archive is still
/// the person's own. What the restored collection holds comes down beside it, never over it, the
/// next publication lands in the restored history, and nothing submits the draft.
#[tokio::test]
async fn a_draft_whose_collection_was_put_back_is_kept_beside_and_never_submitted() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;

    let directory = tempfile::tempdir().expect("a directory");
    let device = DeviceId::new(Uuid::from_bytes([2; 16]));
    let store = DraftStore::open(directory.path().join("mine"), device).expect("a store");
    let target = DraftTarget::session(SessionId::new(Uuid::from_bytes([3; 16]))).in_application(
        ApplicationInstanceId::new(Uuid::from_bytes([4; 16])),
        AgentBindingRevision::new(1),
    );
    let draft = store
        .create(
            target,
            "the message I have not sent".to_owned(),
            TimestampMs::new(1),
        )
        .expect("a draft");
    let service = Arc::new(RemoteObjects::default());
    let sync = DraftSync::new(
        Arc::clone(&service) as Arc<_>,
        Arc::new(ReversingSealer),
        SyncStore::open(directory.path().join("sync")).expect("a sync store"),
    );

    // Published, then edited and published again.
    assert_eq!(
        sync.publish(&store, draft.draft_id, draft.revision, TimestampMs::new(2))
            .await
            .expect("an answer"),
        Published::Accepted { position: at(1) }
    );
    let edited = store
        .update(
            &Draft {
                text: "the message I have not sent, edited".to_owned(),
                ..draft.clone()
            },
            TimestampMs::new(3),
        )
        .expect("an edit");
    assert_eq!(
        sync.publish(
            &store,
            edited.draft_id,
            edited.revision,
            TimestampMs::new(4)
        )
        .await
        .expect("an answer"),
        Published::Accepted { position: at(2) }
    );

    // The service is put back from an archive taken after the first publication, under a recovery
    // of its own: the collection holds the draft as it was then.
    let restored = SyncRecoveryId::new(Uuid::from_bytes([0xb0; 16]));
    let in_restored = |write_sequence| SyncPosition {
        recovery: Nullable::some(restored),
        ..at(write_sequence)
    };
    service
        .put_back(
            vec![(
                draft_collection(draft.draft_id),
                1,
                ReversingSealer
                    .seal(&DraftStore::encode_payload(&draft).expect("canonical bytes"))
                    .expect("sealed"),
            )],
            restored,
        )
        .await;

    // What the restored collection holds comes down beside the person's draft, never over it.
    let fetched = sync
        .fetch_beside(&store, draft.draft_id, TimestampMs::new(5))
        .await
        .expect("the collection put back is followed");
    assert_eq!(fetched.position, in_restored(1));
    assert_eq!(fetched.remote.text, "the message I have not sent");
    assert_eq!(fetched.copy.conflict_of, Nullable::some(draft.draft_id));
    assert_eq!(
        store.load(draft.draft_id).expect("the draft"),
        edited,
        "the person's draft is untouched"
    );

    // The person publishes: the comparison is against the collection as it now stands, and the
    // write lands after it in the restored history.
    assert_eq!(
        sync.publish(
            &store,
            edited.draft_id,
            edited.revision,
            TimestampMs::new(6)
        )
        .await
        .expect("an answer"),
        Published::Accepted {
            position: in_restored(2)
        }
    );

    // Nothing reached the host. A round trip first, so an empty list is not one the host had not
    // reached yet.
    let _: SessionList = session
        .read(Method::SessionList, &Empty {})
        .await
        .expect("a listing");
    assert!(
        script.actions.lock().await.is_empty(),
        "a draft is submitted by a person, not by a restore, a fetch or a publication"
    );
    session.close();
    serving.abort();
}

/// A host on this machine: a local socket that answers the opening exchange and then control
/// frames, which is all a local endpoint is.
///
/// Section 23 puts local endpoints and network connections on the same typed frames, with local
/// peer authentication instead of a device proof. This is the local half of that, small on purpose:
/// what the tests below check is that everything above the transport is the same either way.
fn spawn_local_host(
    listener: kr_ipc::endpoint::Listener,
    script: Arc<HostScript>,
) -> tokio::task::JoinHandle<()> {
    spawn_local_host_with_hello(
        listener,
        script,
        kr_protocol::local::LocalRole::Controller,
        kr_protocol::scalars::CanonicalSet::new(),
    )
}

fn spawn_local_host_with_hello(
    listener: kr_ipc::endpoint::Listener,
    script: Arc<HostScript>,
    role: kr_protocol::local::LocalRole,
    capabilities: kr_protocol::scalars::CanonicalSet<kr_protocol::ids::CapabilityId>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let Ok((connection, peer)) = listener.accept().await else {
                return;
            };
            let script = Arc::clone(&script);
            let capabilities = capabilities.clone();
            tokio::spawn(async move {
                let (mut reader, mut writer) =
                    kr_ipc::framed::split(connection, kr_protocol::frame::StreamKind::Control);
                let Ok(ControlFrame::Hello(hello)) = reader.read_message::<ControlFrame>().await
                else {
                    return;
                };
                if kr_protocol::action::supports_draft_clear(&capabilities) {
                    assert!(kr_protocol::action::supports_draft_clear(
                        &hello.capabilities
                    ));
                }
                let connection_id = kr_protocol::ids::ConnectionId::new(Uuid::from_bytes([42; 16]));
                let acknowledgement = kr_protocol::local::LocalHelloAck {
                    selected_version: kr_protocol::hello::PROTOCOL_VERSION,
                    role,
                    connection_id,
                    environment_id: EnvironmentId::new(Uuid::from_bytes([5; 16])),
                    boot_identity: kr_protocol::identity::BootIdentity {
                        source: kr_protocol::identity::BootIdentitySource::BootTime,
                        value: kr_protocol::scalars::Bytes::new(vec![1, 2, 3, 4]),
                    },
                    peer: kr_protocol::local::LocalPeer {
                        uid: U64::new(u64::from(peer.uid)),
                        gid: U64::new(u64::from(peer.gid)),
                        pid: Nullable::null(),
                    },
                    action_window: kr_protocol::hello::ActionWindow {
                        action_window_id: kr_protocol::ids::ActionWindowId::new("window-1")
                            .expect("a literal window identifier"),
                        connection_id,
                        boot_epoch: BootEpoch::new(1),
                        issued_at_ms: TimestampMs::new(0),
                        valid_for_ms: DurationMs::new(60_000),
                    },
                    capabilities,
                    max_receive: hello.max_receive,
                    build: None,
                };
                if writer
                    .write_message(&ControlFrame::HelloAck(Box::new(acknowledgement)))
                    .await
                    .is_err()
                {
                    return;
                }
                if let Some((first, second)) = *script.refuse_the_connection_with.lock().await {
                    for outcome in [
                        Outcome::Ok(ParamsValue::empty()),
                        Outcome::Error(ProtocolError::new(first, "this connection is refused")),
                        Outcome::Error(ProtocolError::new(second, "and then again")),
                    ] {
                        let _ = writer
                            .write_message(&ControlFrame::Response(Response {
                                request_id: kr_protocol::ids::RequestId::new(0),
                                outcome,
                            }))
                            .await;
                    }
                }
                // A peer that has stopped reading takes nothing more until it is told to.
                loop {
                    let changed = script.reading.notified();
                    tokio::pin!(changed);
                    changed.as_mut().enable();
                    if !script.unread.load(Ordering::Acquire) {
                        break;
                    }
                    changed.await;
                }
                loop {
                    let Ok(frame) = reader.read_message::<ControlFrame>().await else {
                        script.served_to_the_end.notify_one();
                        return;
                    };
                    let answer = match frame {
                        ControlFrame::Request(request) => {
                            script.reads.fetch_add(1, Ordering::AcqRel);
                            ControlFrame::Response(Response {
                                request_id: request.request_id,
                                outcome: Outcome::Ok(
                                    ParamsValue::from_typed(&SessionList { count: 2 })
                                        .expect("a result"),
                                ),
                            })
                        }
                        ControlFrame::Mutation(mutation) => {
                            script.actions.lock().await.push(mutation.action_id);
                            script
                                .windows
                                .lock()
                                .await
                                .push(mutation.action_window_id.to_string());
                            ControlFrame::Receipt(Box::new(kr_protocol::receipt::ReceiptResponse {
                                request_id: mutation.request_id,
                                receipt: Receipt {
                                    action_id: mutation.action_id,
                                    actor_id: kr_protocol::ids::ActorId::new("device:local")
                                        .expect("a principal"),
                                    method: mutation.method.clone(),
                                    method_version: mutation.method_version,
                                    revision: U64::new(1),
                                    state: ReceiptState::Accepted,
                                    reason: Nullable::null(),
                                    payload_digest: Digest256::from_bytes([0; 32]),
                                    accepted_deadline_ms: Nullable::null(),
                                    error: Nullable::null(),
                                    error_withheld: false,
                                    updated_at_ms: TimestampMs::new(0),
                                },
                            }))
                        }
                        _ => continue,
                    };
                    if writer.write_message(&answer).await.is_err() {
                        return;
                    }
                }
            });
        }
    })
}

#[tokio::test]
async fn draft_revision_support_requires_the_local_controllers_own_acknowledgement() {
    use kr_protocol::action::DRAFT_REVISION_CAPABILITY;
    use kr_protocol::ids::CapabilityId;
    use kr_protocol::local::LocalRole::{Controller, Rendezvous, Worker};

    for (role, name, supported) in [
        (Controller, Some(DRAFT_REVISION_CAPABILITY), true),
        (Controller, None, false),
        (Controller, Some("draft.revision/1"), false),
        (Worker, Some(DRAFT_REVISION_CAPABILITY), false),
        (Rendezvous, Some(DRAFT_REVISION_CAPABILITY), false),
    ] {
        let tree = kr_ipc::testing::TempHost::create();
        let endpoint = tree
            .paths()
            .environment(tree.environment_id())
            .controller_endpoint()
            .expect("a controller endpoint");
        let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("a local endpoint");
        let capabilities = name
            .into_iter()
            .map(|value| CapabilityId::new(value).expect("a capability"))
            .collect();
        let serving = spawn_local_host_with_hello(
            listener,
            Arc::new(HostScript::default()),
            role,
            capabilities,
        );
        let link = tokio::time::timeout(
            REACH_DEADLINE,
            kr_client::ipc::IpcTransport::connect_app(&endpoint, kr_cli_build_id()),
        )
        .await
        .expect("the local hello finished")
        .expect("a local connection");
        let session = Session::start(link.shared()).expect("a session");
        assert_eq!(
            session.transport().supports_draft_revision(),
            supported,
            "{role:?} {name:?}"
        );
        session.close();
        serving.abort();
    }
}

#[tokio::test]
async fn draft_clear_support_requires_the_local_controllers_own_acknowledgement() {
    use kr_protocol::action::DRAFT_CLEAR_CAPABILITY;
    use kr_protocol::ids::CapabilityId;
    use kr_protocol::local::LocalRole::{Controller, Rendezvous, Worker};

    for (role, name, supported) in [
        (Controller, Some(DRAFT_CLEAR_CAPABILITY), true),
        (Controller, None, false),
        (
            Controller,
            Some(kr_protocol::action::DRAFT_REVISION_CAPABILITY),
            false,
        ),
        (Controller, Some("draft.clear/1"), false),
        (Worker, Some(DRAFT_CLEAR_CAPABILITY), false),
        (Rendezvous, Some(DRAFT_CLEAR_CAPABILITY), false),
    ] {
        let tree = kr_ipc::testing::TempHost::create();
        let endpoint = tree
            .paths()
            .environment(tree.environment_id())
            .controller_endpoint()
            .expect("a controller endpoint");
        let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("a local endpoint");
        let capabilities = name
            .into_iter()
            .map(|value| CapabilityId::new(value).expect("a capability"))
            .collect();
        let serving = spawn_local_host_with_hello(
            listener,
            Arc::new(HostScript::default()),
            role,
            capabilities,
        );
        let link = tokio::time::timeout(
            REACH_DEADLINE,
            kr_client::ipc::IpcTransport::connect_app(&endpoint, kr_cli_build_id()),
        )
        .await
        .expect("the local hello finished")
        .expect("a local connection");
        let session = Session::start(link.shared()).expect("a session");
        assert_eq!(
            session.transport().supports_draft_clear(),
            supported,
            "{role:?} {name:?}"
        );
        session.close();
        serving.abort();
    }
}

#[tokio::test]
async fn the_local_path_is_a_socket_and_the_remote_path_is_iroh_behind_one_seam() {
    // The local path. A command line on this machine reaches its host through kr-ipc: a socket or
    // a named pipe, peer authentication instead of a device proof, and the host's own stamp of the
    // connection's freshness context.
    let tree = kr_ipc::testing::TempHost::create();
    let endpoint = tree
        .paths()
        .environment(tree.environment_id())
        .controller_endpoint()
        .expect("a controller endpoint");
    let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("a local endpoint");
    let local_script = Arc::new(HostScript::default());
    let serving_locally = spawn_local_host(listener, Arc::clone(&local_script));

    let local = kr_client::ipc::IpcTransport::connect(&endpoint, kr_cli_build_id())
        .await
        .expect("a local connection");
    assert_eq!(
        local.context().role,
        kr_protocol::local::LocalRole::Controller
    );
    assert_eq!(
        local.context().peer.uid.get(),
        u64::from(kr_ipc::paths::current_uid()),
        "the host authenticated the operating-system caller rather than a device"
    );
    let local: Arc<dyn kr_client::transport::ControlTransport> = local.shared();

    // The remote path. A device off this machine reaches the same host through kr-client over
    // iroh: the same typed frames, with the connection proofs a network peer owes.
    let host = side(1, true).await;
    let client = side(2, false).await;
    let network_script = Arc::new(HostScript::default());
    let serving_remotely = spawn_host(&host, client.record, Arc::clone(&network_script), None);
    let remote: Arc<dyn kr_client::transport::ControlTransport> =
        Arc::new(dial(&client, &host).await);

    // One seam. The session is written against `ControlTransport` and nothing else, so the same
    // calls produce the same answers whichever way the client connected.
    for (name, transport, script) in [
        ("the local socket", local, Arc::clone(&local_script)),
        ("iroh", remote, Arc::clone(&network_script)),
    ] {
        let session = Session::start(transport).expect("a session");
        let listing: SessionList = session
            .read(Method::SessionList, &Empty {})
            .await
            .unwrap_or_else(|error| panic!("a listing over {name}: {error}"));
        assert_eq!(listing, SessionList { count: 2 }, "over {name}");
        let settled = session
            .mutate(
                Method::SessionCreate,
                ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16]))),
                None,
                &Empty {},
                &Empty {},
                DurationMs::new(120_000),
            )
            .await
            .unwrap_or_else(|error| panic!("a settlement over {name}: {error}"));
        let receipt = settled.receipt().expect("a receipt");
        assert_eq!(receipt.state, ReceiptState::Accepted, "over {name}");
        // The client generated the action identifier and presented the window the host issued on
        // this connection, whichever transport carried it.
        let actions = script.actions.lock().await;
        assert_eq!(actions.len(), 1, "over {name}");
        assert_eq!(actions[0].get().version(), 4, "over {name}");
        drop(actions);
        assert_eq!(
            script.windows.lock().await[0],
            session.action_window().await.action_window_id.to_string(),
            "over {name}"
        );
        session.close();
    }

    serving_locally.abort();
    serving_remotely.abort();
}

/// KR-REQ-19.08: a refusal and an end are told apart by the host's answer. An error answered with
/// request identifier zero, which no request of the client carries, is the host's refusal of the
/// connection itself: the session ends with it at once, whatever the host goes on to do, and every
/// call, one waiting for its answer and one made after, gets that error in the form of a host's
/// answer, with its code, retry category and text, and not a connection that ended. Only the first
/// such error counts, and an answer with that identifier that succeeds is not one. Both doors of a
/// host speak to the same session code: the connection a host serves locally, and the paired one.
#[tokio::test]
async fn a_refusal_the_host_gives_at_connection_reaches_the_session_with_its_code() {
    let tree = kr_ipc::testing::TempHost::create();
    let endpoint = tree
        .paths()
        .environment(tree.environment_id())
        .controller_endpoint()
        .expect("a controller endpoint");
    let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("a local endpoint");
    let script = Arc::new(HostScript::default());
    *script.refuse_the_connection_with.lock().await =
        Some((ErrorCode::ResourceUnavailable, ErrorCode::PermissionDenied));
    let serving = spawn_local_host(listener, Arc::clone(&script));

    let transport = kr_client::ipc::IpcTransport::connect(&endpoint, kr_cli_build_id())
        .await
        .expect("a local connection");
    let session = Session::start(transport.shared()).expect("a session");
    let ended = tokio::time::timeout(Duration::from_secs(10), session.closed()).await;
    assert!(ended.is_ok(), "the session ends with the refusal");
    let error = session
        .read::<_, SessionList>(Method::SessionList, &Empty {})
        .await
        .expect_err("the host refused the connection");
    assert_eq!(
        error.code(),
        ErrorCode::ResourceUnavailable,
        "the first error counts"
    );
    assert!(
        matches!(&error, ClientError::Host(refusal) if refusal.retry == kr_protocol::error::RetryCategory::Transient
            && refusal.message == "this connection is refused"),
        "the error is the host's answer, with its retry category and its words: {error:?}"
    );
    serving.abort();
}

/// A transport whose writes are held until released and then fail, and whose reader delivers the
/// host's refusal of the connection when it is told to: a host that refused the connection and
/// closed it while a call's own write was still under way.
#[derive(Debug, Default)]
struct HeldWrite {
    /// Told when a write has started and waits.
    write_started: tokio::sync::Notify,
    /// Releases the held write, which then fails.
    release_write: tokio::sync::Notify,
    /// Has the reader deliver the refusal, and then the end of the stream.
    deliver_refusal: tokio::sync::Notify,
    delivered: std::sync::atomic::AtomicBool,
}

impl kr_client::transport::ControlTransport for HeldWrite {
    fn host_states_placement_reading(&self) -> bool {
        false
    }

    fn connection_id(&self) -> kr_protocol::ids::ConnectionId {
        kr_protocol::ids::ConnectionId::new(Uuid::from_bytes([42; 16]))
    }

    fn limits(&self) -> kr_protocol::hello::ReceiveLimits {
        kr_protocol::hello::ReceiveLimits::default()
    }

    fn initial_action_window(&self) -> kr_protocol::hello::ActionWindow {
        kr_protocol::hello::ActionWindow {
            action_window_id: kr_protocol::ids::ActionWindowId::new("window-1")
                .expect("a literal window identifier"),
            connection_id: self.connection_id(),
            boot_epoch: BootEpoch::new(1),
            issued_at_ms: TimestampMs::new(0),
            valid_for_ms: DurationMs::new(60_000),
        }
    }

    fn ended_by_this_device(&self) -> Option<kr_client::transport::DeviceEnd> {
        None
    }

    fn send<'a>(
        &'a self,
        _frame: &'a ControlFrame,
    ) -> kr_client::transport::TransportFuture<'a, ()> {
        Box::pin(async move {
            self.write_started.notify_one();
            self.release_write.notified().await;
            Err(ClientError::ConnectionEnded)
        })
    }

    fn claim_receiver(&self) -> kr_client::error::Result<()> {
        Ok(())
    }

    fn recv(&self) -> kr_client::transport::TransportFuture<'_, Option<ControlFrame>> {
        Box::pin(async move {
            if self.delivered.swap(true, Ordering::SeqCst) {
                return Ok(None);
            }
            self.deliver_refusal.notified().await;
            Ok(Some(ControlFrame::Response(Response {
                request_id: kr_protocol::ids::RequestId::new(0),
                outcome: Outcome::Error(ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    "this connection is refused",
                )),
            })))
        })
    }

    fn stream_opener(&self) -> Option<Arc<dyn kr_client::transport::StreamOpener>> {
        None
    }

    fn revoke_streams(&self) {}

    fn close(&self) {}

    fn is_closed(&self) -> bool {
        false
    }
}

/// Starts a session over a transport whose first write is held, makes `call` on it, and, with the
/// write still held, has the host's refusal of the connection arrive and end the session. Then the
/// write is released and fails. Returns what the call answered.
async fn call_whose_write_fails_after_the_refusal<T, F, Fut>(call: F) -> kr_client::error::Result<T>
where
    T: Send + 'static,
    F: FnOnce(Arc<Session>) -> Fut,
    Fut: std::future::Future<Output = kr_client::error::Result<T>> + Send + 'static,
{
    let transport = Arc::new(HeldWrite::default());
    let session = Arc::new(Session::start(transport.clone()).expect("a session"));
    let calling = tokio::spawn(call(Arc::clone(&session)));
    tokio::time::timeout(Duration::from_secs(10), transport.write_started.notified())
        .await
        .expect("the call's write started");
    transport.deliver_refusal.notify_one();
    tokio::time::timeout(Duration::from_secs(10), session.closed())
        .await
        .expect("the session ends with the refusal");
    transport.release_write.notify_one();
    tokio::time::timeout(Duration::from_secs(10), calling)
        .await
        .expect("the call ends")
        .expect("the call's task")
}

/// KR-REQ-19.08: a call whose own write fails after the host's refusal of the connection arrived is
/// answered with that refusal, as a call that was waiting and one made later are, and not with the
/// transport's failure. The write is held while the refusal arrives, which a call made after the
/// session ended cannot show.
#[tokio::test]
async fn a_read_whose_write_fails_after_the_refusal_is_answered_with_it() {
    let error = call_whose_write_fails_after_the_refusal(|session| async move {
        session
            .read::<_, SessionList>(Method::SessionList, &Empty {})
            .await
    })
    .await
    .expect_err("the host refused the connection");
    assert!(
        matches!(&error, ClientError::Host(refusal)
            if refusal.code == ErrorCode::PermissionDenied
                && refusal.message == "this connection is refused"),
        "the refusal, not the failed write: {error:?}"
    );
}

/// KR-REQ-19.08: a mutation whose write fails after the refusal is answered with the refusal and not
/// with an outcome that is unknown: the host refused the connection, so nothing was submitted on it.
#[tokio::test]
async fn a_mutation_whose_write_fails_after_the_refusal_is_answered_with_it() {
    let error = call_whose_write_fails_after_the_refusal(|session| async move {
        session
            .mutate(
                Method::SessionCreate,
                ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16]))),
                None,
                &Empty {},
                &Empty {},
                DurationMs::new(120_000),
            )
            .await
            .map(|_| ())
    })
    .await
    .expect_err("the host refused the connection");
    assert!(
        !matches!(error, ClientError::SubmissionUncertain { .. }),
        "the host refused the connection, so nothing was submitted on it: {error:?}"
    );
    assert_eq!(error.code(), ErrorCode::PermissionDenied);
}

/// A connection the caller opened itself, as a client that has a session's worker prove its key
/// before anything else crosses the connection does, carries the same session a connection the
/// library opened carries: the host's own stamp of the caller, and reads and mutations over it.
#[tokio::test]
async fn a_connection_the_caller_opened_and_checked_carries_a_session() {
    let tree = kr_ipc::testing::TempHost::create();
    let endpoint = tree
        .paths()
        .environment(tree.environment_id())
        .controller_endpoint()
        .expect("a controller endpoint");
    let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("a local endpoint");
    let script = Arc::new(HostScript::default());
    let serving = spawn_local_host(listener, Arc::clone(&script));

    let client = kr_ipc::client::LocalClient::connect(
        &endpoint,
        kr_protocol::local::LocalClientKind::Cli,
        kr_cli_build_id(),
    )
    .await
    .expect("a local connection");
    let transport = kr_client::ipc::IpcTransport::over(client);
    assert_eq!(
        transport.context().peer.uid.get(),
        u64::from(kr_ipc::paths::current_uid()),
        "the host's stamp of the caller travels with the connection it was made on"
    );

    let session = Session::start(transport.shared()).expect("a session");
    let listing: SessionList = session
        .read(Method::SessionList, &Empty {})
        .await
        .expect("a listing over the handed-over connection");
    assert_eq!(listing, SessionList { count: 2 });
    let settled = session
        .mutate(
            Method::SessionCreate,
            ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16]))),
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await
        .expect("a settlement over the handed-over connection");
    assert_eq!(
        settled.receipt().expect("a receipt").state,
        ReceiptState::Accepted
    );
    session.close();
    serving.abort();
}

/// A send whose time has run out, or that is no longer wanted, by the moment the connection can
/// write it writes nothing and leaves nothing on the book: the same request, under the same
/// action, then goes out once.
#[tokio::test]
async fn a_send_whose_time_has_run_out_writes_nothing_and_leaves_nothing_on_the_book() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;
    let target = ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16])));
    let composed = session
        .compose(
            Method::SessionCreate,
            kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x47; 16])),
            target,
            None,
            &Empty {},
            &Empty {},
            DurationMs::new(120_000),
        )
        .await
        .expect("composed");

    let late = tokio::time::Instant::now() - Duration::from_millis(1);
    let in_time = tokio::time::Instant::now() + Duration::from_secs(60);
    for (not_after, wanted) in [(late, true), (in_time, false)] {
        let withheld = session.send_before(&composed, not_after, &|| wanted).await;
        assert!(
            matches!(withheld, Err(ClientError::Withheld)),
            "nothing is written once the time has run out or the send is not wanted"
        );
        assert!(
            session.submitted_actions().await.is_empty(),
            "an action that never left is not one to account for"
        );
    }
    assert!(
        script.actions.lock().await.is_empty(),
        "the host read nothing"
    );

    // The request is as it was, and the action is free: sent in time, it reaches the host once.
    session
        .send_before(&composed, in_time, &|| true)
        .await
        .expect("the host answers");
    assert_eq!(
        script.actions.lock().await.len(),
        1,
        "one request reached the host"
    );
    session.settle(composed.action_id()).await;

    session.close();
    serving.abort();
}

/// The longest a test waits for a send that is bounded by its time: the bounds of these cases are a
/// fraction of a second, so a send that is not bounded fails the test at this, by an assertion of
/// its own, within seconds.
const BOUNDED_SEND_OBSERVATION: Duration = Duration::from_secs(8);

/// Waits for a send that its own time bounds, for the observation limit at most, and fails with
/// `what` when it is still going: a send that its time did not stop is the fault, and the case says
/// so in its own words.
async fn bounded_send<T>(what: &str, send: impl std::future::Future<Output = T>) -> T {
    match tokio::time::timeout(BOUNDED_SEND_OBSERVATION, send).await {
        Ok(sent) => sent,
        Err(_) => panic!("{what}: the send was still going after {BOUNDED_SEND_OBSERVATION:?}"),
    }
}

/// A request composed with `padding` bytes of params, which fills a local socket whose peer reads
/// nothing.
async fn padded_request(
    session: &Session,
    action: u8,
    padding: usize,
) -> kr_client::session::ComposedMutation {
    session
        .compose(
            Method::SessionCreate,
            kr_protocol::ids::ActionId::new(Uuid::from_bytes([action; 16])),
            ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16]))),
            None,
            &Empty {},
            &"x".repeat(padding),
            DurationMs::new(120_000),
        )
        .await
        .expect("composed")
}

/// The local connection's writer is held by a frame that waits for a peer that reads nothing: a
/// second request whose time runs out while it waits for its turn is not written and is not on the
/// book, and when the peer reads again the first request reaches it whole and the second, sent
/// again in time, after it. The peer never sees the second request until it is sent in time.
#[tokio::test]
async fn a_request_that_waits_for_the_connections_writer_past_its_time_is_never_written() {
    let tree = kr_ipc::testing::TempHost::create();
    let endpoint = tree
        .paths()
        .environment(tree.environment_id())
        .controller_endpoint()
        .expect("a controller endpoint");
    let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("a local endpoint");
    let script = Arc::new(HostScript::default());
    script.unread.store(true, Ordering::Release);
    let serving = spawn_local_host(listener, Arc::clone(&script));
    let transport = kr_client::ipc::IpcTransport::connect(&endpoint, kr_cli_build_id())
        .await
        .expect("a local connection");
    let session = Arc::new(Session::start(transport.shared()).expect("a session"));

    // The first request is bigger than the socket holds, and is in its first write, which holds the
    // connection's turn, when it has asked whether it is still wanted.
    let first = padded_request(&session, 0x61, 900_000).await;
    let began = Arc::new(tokio::sync::Notify::new());
    let writing = {
        let (session, began) = (Arc::clone(&session), Arc::clone(&began));
        tokio::spawn(async move {
            let began_writing = move || {
                began.notify_one();
                true
            };
            session
                .send_before(
                    &first,
                    tokio::time::Instant::now() + Duration::from_secs(600),
                    &began_writing,
                )
                .await
        })
    };
    began.notified().await;

    let second = padded_request(&session, 0x62, 10).await;
    let withheld = bounded_send(
        "a request waiting for the connection's writer is not stopped by its time",
        session.send_before(
            &second,
            tokio::time::Instant::now() + Duration::from_millis(300),
            &|| true,
        ),
    )
    .await;
    assert!(
        matches!(withheld, Err(ClientError::Withheld)),
        "the writer was held past the time"
    );
    let submitted = session.submitted_actions().await;
    assert_eq!(submitted.len(), 1, "only the first request is on the book");
    assert!(
        script.actions.lock().await.is_empty(),
        "the peer has read nothing"
    );

    // The peer reads again: the first request arrives whole, then the second, sent in time.
    script.unread.store(false, Ordering::Release);
    script.reading.notify_waiters();
    writing
        .await
        .expect("the first send ran")
        .expect("the host answers the first request");
    session
        .send_before(
            &second,
            tokio::time::Instant::now() + Duration::from_secs(60),
            &|| true,
        )
        .await
        .expect("the host answers the second request");
    let reached = script.actions.lock().await.clone();
    assert_eq!(
        reached,
        vec![
            kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x61; 16])),
            kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x62; 16])),
        ],
        "each request reached the peer once, in order, and the second only when it was sent in time"
    );
    session.close();
    serving.abort();
}

/// A request that the socket cannot take whole before its time runs out is cut off: the connection
/// ends with it and says so (it is not withheld, for part of the frame went), nothing of it is on
/// the book, and the peer, which reads what part of it went and then the end of the connection, acts
/// on none of it.
#[tokio::test]
async fn a_request_the_socket_cannot_take_before_its_time_runs_out_is_cut_off_and_acted_on_by_nobody()
 {
    let tree = kr_ipc::testing::TempHost::create();
    let endpoint = tree
        .paths()
        .environment(tree.environment_id())
        .controller_endpoint()
        .expect("a controller endpoint");
    let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("a local endpoint");
    let script = Arc::new(HostScript::default());
    script.unread.store(true, Ordering::Release);
    let serving = spawn_local_host(listener, Arc::clone(&script));
    let transport = kr_client::ipc::IpcTransport::connect(&endpoint, kr_cli_build_id())
        .await
        .expect("a local connection");
    let session = Session::start(transport.shared()).expect("a session");

    let request = padded_request(&session, 0x63, 900_000).await;
    let cut = bounded_send(
        "a request that the socket cannot take is not stopped by its time",
        session.send_before(
            &request,
            tokio::time::Instant::now() + Duration::from_millis(300),
            &|| true,
        ),
    )
    .await;
    assert!(
        matches!(cut, Err(ClientError::ConnectionEnded)),
        "the socket held part of the frame and took no more before the time ran out: {cut:?}"
    );
    // The transport says at once that it closed, so the session's end is ready on one poll, before
    // anything is awaited and before its read loop has run.
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(
        std::future::Future::poll(std::pin::pin!(session.closed()), &mut context).is_ready(),
        "the session did not record the end of the connection that the cut closed"
    );
    assert!(session.submitted_actions().await.is_empty());

    // The peer reads now: part of the frame, and then the end of the connection.
    script.unread.store(false, Ordering::Release);
    script.reading.notify_waiters();
    script.served_to_the_end.notified().await;
    assert!(
        script.actions.lock().await.is_empty(),
        "the peer read no request: the frame it was given stops short"
    );
    assert!(
        session
            .read::<_, SessionList>(Method::SessionList, &Empty {})
            .await
            .is_err(),
        "the connection ended with the frame"
    );
    session.close();
    serving.abort();
}

/// A send that its caller stops waiting for with part of its frame gone leaves the peer the start of
/// a frame that will never be finished, so the connection ends with it, as it does when the time
/// cuts a frame: the session says that the connection ended, a later call is told so, and the peer
/// acts on none of it.
///
/// The case needs a socket that takes part of a frame of 900,000 bytes from a peer that reads
/// nothing, which a Unix socket does. A Windows named pipe does not: its write takes the whole slice
/// it is offered, and a send without a limit offers the whole frame as one slice, so the frame goes
/// whole there and the premise cannot be made. It is for Unix alone; the rule holds on every
/// platform by
/// `a_bounded_send_dropped_after_part_of_its_frame_went_ends_the_connection`.
#[cfg(unix)]
#[tokio::test]
async fn a_send_dropped_inside_a_frame_ends_the_connection() {
    let tree = kr_ipc::testing::TempHost::create();
    let endpoint = tree
        .paths()
        .environment(tree.environment_id())
        .controller_endpoint()
        .expect("a controller endpoint");
    let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("a local endpoint");
    let script = Arc::new(HostScript::default());
    script.unread.store(true, Ordering::Release);
    let serving = spawn_local_host(listener, Arc::clone(&script));
    let transport = kr_client::ipc::IpcTransport::connect(&endpoint, kr_cli_build_id())
        .await
        .expect("a local connection");
    let session = Session::start(transport.shared()).expect("a session");

    let request = padded_request(&session, 0x65, 900_000).await;
    let waited = tokio::time::timeout(Duration::from_millis(300), session.send(&request)).await;
    assert!(
        waited.is_err(),
        "a frame this size does not fit the socket of a peer that reads nothing, so its send was still going when the caller stopped waiting"
    );
    assert!(
        tokio::time::timeout(BOUNDED_SEND_OBSERVATION, session.closed())
            .await
            .is_ok(),
        "the session did not record the end of the connection after its frame was dropped part way"
    );
    let read = bounded_send(
        "a later call on a connection that ended",
        session.read::<_, SessionList>(Method::SessionList, &Empty {}),
    )
    .await;
    assert!(
        matches!(read, Err(ClientError::ConnectionEnded)),
        "a later call is told that the connection ended: {read:?}"
    );

    // The peer reads now: part of the frame, and then the end of the connection.
    script.unread.store(false, Ordering::Release);
    script.reading.notify_waiters();
    assert!(
        tokio::time::timeout(
            BOUNDED_SEND_OBSERVATION,
            script.served_to_the_end.notified()
        )
        .await
        .is_ok(),
        "the peer was not told that the connection ended"
    );
    assert!(
        script.actions.lock().await.is_empty(),
        "the peer read no request: the frame it was given stops short"
    );
    serving.abort();
}

/// A call that is made at once after a send was dropped inside a frame, with no wait for the
/// session's end, is refused as not sent: the transport lost its writing side with the drop, and
/// the session's own record of the end has not been made yet. The call is not registered, nothing
/// of it is on the book, and its caller is told what the session tells for an ended connection,
/// not that what became of it is not known.
///
/// The case needs a socket that takes part of a frame of 900,000 bytes from a peer that reads
/// nothing, which a Unix socket does. A Windows named pipe does not: its write takes the whole slice
/// it is offered, and a send without a limit offers the whole frame as one slice, so the frame goes
/// whole there, nothing is lost with the drop, and the next call waits behind it. It is for Unix
/// alone; the rule holds on every platform by
/// `a_call_made_at_once_after_a_bounded_send_was_dropped_after_part_of_its_frame_went_is_refused_as_not_sent`.
#[cfg(unix)]
#[tokio::test]
async fn a_call_made_at_once_after_a_send_was_dropped_inside_a_frame_is_refused_as_not_sent() {
    let tree = kr_ipc::testing::TempHost::create();
    let endpoint = tree
        .paths()
        .environment(tree.environment_id())
        .controller_endpoint()
        .expect("a controller endpoint");
    let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("a local endpoint");
    let script = Arc::new(HostScript::default());
    script.unread.store(true, Ordering::Release);
    let serving = spawn_local_host(listener, Arc::clone(&script));
    let transport = kr_client::ipc::IpcTransport::connect(&endpoint, kr_cli_build_id())
        .await
        .expect("a local connection");
    let session = Session::start(transport.shared()).expect("a session");

    // Both requests are composed before the first is sent, so that nothing is awaited between the
    // drop of the first and the call of the second.
    let first = padded_request(&session, 0x71, 900_000).await;
    let second = padded_request(&session, 0x72, 16).await;
    let waited = tokio::time::timeout(Duration::from_millis(300), session.send(&first)).await;
    assert!(
        waited.is_err(),
        "the frame does not fit the socket of a peer that reads nothing, so its send was still going when the caller stopped waiting"
    );
    let refused = bounded_send(
        "a call made after the writing side was lost",
        session.send(&second),
    )
    .await;
    assert!(
        matches!(refused, Err(ClientError::ConnectionEnded)),
        "a call made after the writing side was lost is refused as not sent: {refused:?}"
    );
    let book = session.submitted_actions().await;
    assert!(
        book.iter()
            .all(|action| action.action_id == first.action_id()),
        "nothing of the refused call is on the book"
    );
    session.close();
    serving.abort();
}

/// A bounded send whose task is dropped after part of its frame went ends the connection, on every
/// platform: the session says that the connection ended, a later call is told so, and the peer
/// acts on none of it.
///
/// The bounded write hands a frame to the connection in pieces and asks whether it is still wanted
/// before each, so a frame of 900,000 bytes is part way to a peer that reads nothing whatever a
/// socket or a pipe holds. The case drops the send at the third look: the first is the
/// connection's, once it holds the turn, the second comes before the first piece goes, and the third
/// before the next, so a piece is with the peer and the frame is not finished. A send dropped before
/// a byte of its frame went leaves the connection standing, which
/// `a_send_dropped_before_a_byte_of_its_frame_went_leaves_the_connection_standing` holds.
#[tokio::test]
async fn a_bounded_send_dropped_after_part_of_its_frame_went_ends_the_connection() {
    let tree = kr_ipc::testing::TempHost::create();
    let endpoint = tree
        .paths()
        .environment(tree.environment_id())
        .controller_endpoint()
        .expect("a controller endpoint");
    let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("a local endpoint");
    let script = Arc::new(HostScript::default());
    script.unread.store(true, Ordering::Release);
    let serving = spawn_local_host(listener, Arc::clone(&script));
    let transport = kr_client::ipc::IpcTransport::connect(&endpoint, kr_cli_build_id())
        .await
        .expect("a local connection");
    let session = Arc::new(Session::start(transport.shared()).expect("a session"));

    let request = padded_request(&session, 0x68, 900_000).await;
    let looks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let dropped_inside_the_frame = {
        let looks = Arc::clone(&looks);
        move || {
            if looks.fetch_add(1, Ordering::AcqRel) >= 2 {
                std::panic::resume_unwind(Box::new("the send is dropped inside its frame"));
            }
            true
        }
    };
    let sending = {
        let session = Arc::clone(&session);
        tokio::spawn(async move {
            session
                .send_before(
                    &request,
                    tokio::time::Instant::now() + Duration::from_secs(60),
                    &dropped_inside_the_frame,
                )
                .await
        })
    };
    let joined = bounded_send("the send that is dropped inside its frame", sending).await;
    assert!(
        joined.is_err_and(|error| error.is_panic()),
        "the send ran past its third look"
    );
    assert_eq!(
        looks.load(Ordering::Acquire),
        3,
        "the send was dropped at the look after the first piece"
    );
    assert!(
        tokio::time::timeout(BOUNDED_SEND_OBSERVATION, session.closed())
            .await
            .is_ok(),
        "the session did not record the end of the connection after its frame was dropped part way"
    );
    let read = bounded_send(
        "a later call on a connection that ended",
        session.read::<_, SessionList>(Method::SessionList, &Empty {}),
    )
    .await;
    assert!(
        matches!(read, Err(ClientError::ConnectionEnded)),
        "a later call is told that the connection ended: {read:?}"
    );

    // The peer reads now: part of the frame, and then the end of the connection.
    script.unread.store(false, Ordering::Release);
    script.reading.notify_waiters();
    assert!(
        tokio::time::timeout(
            BOUNDED_SEND_OBSERVATION,
            script.served_to_the_end.notified()
        )
        .await
        .is_ok(),
        "the peer was not told that the connection ended"
    );
    assert!(
        script.actions.lock().await.is_empty(),
        "the peer read no request: the frame it was given stops short"
    );
    serving.abort();
}

/// A call that is made at once after a bounded send was dropped after part of its frame went, with
/// no wait for the session's end, is refused as not sent, on every platform: the transport lost its
/// writing side with the drop, the call is not registered, nothing of it is on the book, and its
/// caller is told what the session tells for an ended connection. The send is dropped as
/// `a_bounded_send_dropped_after_part_of_its_frame_went_ends_the_connection` drops it.
#[tokio::test]
async fn a_call_made_at_once_after_a_bounded_send_was_dropped_after_part_of_its_frame_went_is_refused_as_not_sent()
 {
    let tree = kr_ipc::testing::TempHost::create();
    let endpoint = tree
        .paths()
        .environment(tree.environment_id())
        .controller_endpoint()
        .expect("a controller endpoint");
    let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("a local endpoint");
    let script = Arc::new(HostScript::default());
    script.unread.store(true, Ordering::Release);
    let serving = spawn_local_host(listener, Arc::clone(&script));
    let transport = kr_client::ipc::IpcTransport::connect(&endpoint, kr_cli_build_id())
        .await
        .expect("a local connection");
    let session = Arc::new(Session::start(transport.shared()).expect("a session"));

    // Both requests are composed before the first is sent, so that nothing is awaited between the
    // drop of the first and the call of the second.
    let first = padded_request(&session, 0x75, 900_000).await;
    let first_action = first.action_id();
    let second = padded_request(&session, 0x76, 16).await;
    let looks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let dropped_inside_the_frame = {
        let looks = Arc::clone(&looks);
        move || {
            if looks.fetch_add(1, Ordering::AcqRel) >= 2 {
                std::panic::resume_unwind(Box::new("the send is dropped inside its frame"));
            }
            true
        }
    };
    let sending = {
        let session = Arc::clone(&session);
        tokio::spawn(async move {
            session
                .send_before(
                    &first,
                    tokio::time::Instant::now() + Duration::from_secs(60),
                    &dropped_inside_the_frame,
                )
                .await
        })
    };
    let joined = bounded_send("the send that is dropped inside its frame", sending).await;
    assert!(
        joined.is_err_and(|error| error.is_panic()),
        "the send ran past its third look"
    );
    assert_eq!(
        looks.load(Ordering::Acquire),
        3,
        "the send was dropped at the look after the first piece"
    );
    let refused = bounded_send(
        "a call made after the writing side was lost",
        session.send(&second),
    )
    .await;
    assert!(
        matches!(refused, Err(ClientError::ConnectionEnded)),
        "a call made after the writing side was lost is refused as not sent: {refused:?}"
    );
    let book = session.submitted_actions().await;
    assert!(
        book.iter().all(|action| action.action_id == first_action),
        "nothing of the refused call is on the book"
    );
    session.close();
    serving.abort();
}

/// A send that is dropped before a byte of its frame went takes the frame back and leaves the
/// connection standing: the next send is written and answered as usual. The drop is made by
/// unwinding at the write's first look at whether the frame is still wanted, which is before the
/// socket has taken anything.
#[tokio::test]
async fn a_send_dropped_before_a_byte_of_its_frame_went_leaves_the_connection_standing() {
    let tree = kr_ipc::testing::TempHost::create();
    let endpoint = tree
        .paths()
        .environment(tree.environment_id())
        .controller_endpoint()
        .expect("a controller endpoint");
    let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("a local endpoint");
    let script = Arc::new(HostScript::default());
    let serving = spawn_local_host(listener, Arc::clone(&script));
    let transport = kr_client::ipc::IpcTransport::connect(&endpoint, kr_cli_build_id())
        .await
        .expect("a local connection");
    let session = Arc::new(Session::start(transport.shared()).expect("a session"));

    // The first look is the connection's, once it holds the turn. The second is the write's own,
    // before it hands the socket a byte; the send is dropped there.
    let looks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let dropped_at_the_write = {
        let looks = Arc::clone(&looks);
        move || {
            if looks.fetch_add(1, Ordering::AcqRel) >= 1 {
                std::panic::resume_unwind(Box::new("the send is dropped before a byte went"));
            }
            true
        }
    };
    let first = padded_request(&session, 0x66, 10).await;
    let sending = {
        let session = Arc::clone(&session);
        tokio::spawn(async move {
            session
                .send_before(
                    &first,
                    tokio::time::Instant::now() + Duration::from_secs(60),
                    &dropped_at_the_write,
                )
                .await
        })
    };
    let joined = sending.await;
    assert!(
        joined.is_err_and(|error| error.is_panic()),
        "the send ran past its first look at the write"
    );
    assert_eq!(
        looks.load(Ordering::Acquire),
        2,
        "the send was dropped at the write's own look, before any byte went"
    );

    let next = padded_request(&session, 0x67, 10).await;
    let settled = bounded_send("the next send after a dropped one", session.send(&next)).await;
    assert!(
        settled.is_ok(),
        "the connection stands and the next send is answered: {settled:?}"
    );
    assert_eq!(
        script.actions.lock().await.as_slice(),
        [kr_protocol::ids::ActionId::new(Uuid::from_bytes(
            [0x67; 16]
        ))],
        "the dropped send's frame never reached the peer, and the next one did, whole"
    );
    session.close();
    serving.abort();
}

/// A request whose last write is made just as its time passes is told as sent, and the connection
/// stands: the time is looked at before every write to the socket and never after the last one, so
/// a write that completes is never cut. The check before the only write blocks until the time has
/// passed and then allows the write, which the socket takes whole.
#[tokio::test]
async fn a_request_whose_last_byte_goes_as_its_time_passes_is_sent_and_the_connection_stands() {
    let tree = kr_ipc::testing::TempHost::create();
    let endpoint = tree
        .paths()
        .environment(tree.environment_id())
        .controller_endpoint()
        .expect("a controller endpoint");
    let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("a local endpoint");
    let script = Arc::new(HostScript::default());
    let serving = spawn_local_host(listener, Arc::clone(&script));
    let transport = kr_client::ipc::IpcTransport::connect(&endpoint, kr_cli_build_id())
        .await
        .expect("a local connection");
    let session = Session::start(transport.shared()).expect("a session");

    let request = padded_request(&session, 0x64, 10).await;
    let not_after = tokio::time::Instant::now() + Duration::from_millis(50);
    // The first look is the connection's, once it holds the turn; the second is the write's own,
    // made just before the one write that a frame this small takes. It returns once the time has
    // passed.
    let looks = std::sync::atomic::AtomicUsize::new(0);
    let wanted = || {
        if looks.fetch_add(1, Ordering::AcqRel) >= 1 {
            while tokio::time::Instant::now() <= not_after {
                std::thread::yield_now();
            }
        }
        true
    };
    let settled = bounded_send(
        "a request whose last write goes as its time passes does not end",
        session.send_before(&request, not_after, &wanted),
    )
    .await;
    assert!(
        settled.is_ok(),
        "a write that completed as the time passed is not cut: {settled:?}"
    );
    assert!(
        tokio::time::Instant::now() > not_after,
        "the time had passed when the write completed"
    );
    assert_eq!(
        script.actions.lock().await.len(),
        1,
        "the peer read the request whole"
    );
    assert!(
        session
            .read::<_, SessionList>(Method::SessionList, &Empty {})
            .await
            .is_ok(),
        "the connection stands"
    );
    session.close();
    serving.abort();
}

/// The build identity a command line presents. It is a client build, not a host's.
fn kr_cli_build_id() -> BuildId {
    BuildId::new("kr/0.1.0+test").expect("a build identity")
}

/// KR-REQ-17.14: the local product needs no managed service, and replacing every service client
/// changes nothing it does. A session's read and mutation, a draft and a control decide the same
/// with nothing configured and with all five service clients replaced, a client being replaced that
/// none of that work is given; availability is explained service by service. That nothing reads
/// availability before local work is read from the code: its callers are the account sheet's report
/// and the daemon's doctor check.
#[tokio::test]
async fn a_session_a_draft_and_a_control_need_no_managed_service_and_do_not_change_with_one() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let directory = tempfile::tempdir().expect("a directory");
    let device = DeviceId::new(Uuid::from_bytes([2; 16]));

    // The same work, twice: once with nothing configured, once with every service replaced by a
    // client that answers nothing. Section 17 says the local product is complete without any of
    // them, so what a session, a draft store and a control decide has to be the same both times.
    // None of this work is given a service client, which is the claim: not that every observable
    // in the library is unchanged, but that this work has no client to ask.
    let mut observed = Vec::new();
    for (round, clients) in [
        ("nothing configured", ServiceClients::none()),
        (
            "every service replaced",
            ServiceClients {
                account: Some(Arc::new(NullService)),
                membership_leases: Some(Arc::new(NullService)),
                relay_leases: Some(Arc::new(NullService)),
                push: Some(Arc::new(NullService)),
                sync_backup: Some(Arc::new(NullService)),
                storage: Some(Arc::new(NullService)),
                backup_manifest: Some(Arc::new(NullService)),
                managed_inference: Some(Arc::new(NullService)),
            },
        ),
    ] {
        let script = Arc::new(HostScript::default());
        let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
        let session = connect(&client, &host).await;

        // A read and a mutation against the host.
        let listing: SessionList = session
            .read(Method::SessionList, &Empty {})
            .await
            .unwrap_or_else(|error| panic!("a listing with {round}: {error}"));
        let settled = session
            .mutate(
                Method::SessionCreate,
                ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16]))),
                None,
                &Empty {},
                &Empty {},
                DurationMs::new(120_000),
            )
            .await
            .unwrap_or_else(|error| panic!("a settlement with {round}: {error}"));

        // A draft on this device, which needs no service at all.
        let store = DraftStore::open(directory.path().join(round.replace(' ', "-")), device)
            .expect("a store");
        let draft = store
            .create(
                DraftTarget::session(SessionId::new(Uuid::from_bytes([3; 16]))),
                "written with nothing managed".to_owned(),
                TimestampMs::new(1),
            )
            .expect("a draft");
        let edited = store
            .update(
                &Draft {
                    text: "and edited".to_owned(),
                    ..draft
                },
                TimestampMs::new(2),
            )
            .expect("an edit");

        // A control, decided from what this client knows.
        let shown = kr_client::controls::evaluate(
            &kr_plugin_sdk::predicate::Predicate::Flag {
                flag: kr_plugin_sdk::predicate::PresentationFlag::DraftNotEmpty,
            },
            &kr_client::controls::ControlState::new().with_flag(
                kr_plugin_sdk::predicate::PresentationFlag::DraftNotEmpty,
                true,
            ),
        );

        observed.push((
            listing,
            settled.receipt().expect("a receipt").state,
            edited.text.clone(),
            edited.revision,
            shown.is_shown(),
            clients.is_empty(),
        ));

        // Availability is explained service by service, in one shape, and every explanation names
        // its service. It explains; the work above is given no client and reads no availability.
        let availability = clients.availability();
        assert_eq!(availability.len(), ManagedService::ALL.len(), "{round}");
        for report in &availability {
            assert_eq!(
                report.configured,
                clients.holds(report.service),
                "{round}: {report:?}"
            );
            assert!(
                report.explanation.contains(report.service.as_str()),
                "{round}: an explanation that does not name its service: {report:?}"
            );
        }
        if clients.is_empty() {
            // Nothing configured: each report says so and says what to do instead.
            assert!(
                availability.iter().all(|report| !report.configured),
                "{round}"
            );
            assert!(
                availability
                    .iter()
                    .all(|report| report.explanation.contains("You can")),
                "{round}"
            );
        } else {
            // A service replaced by one that answers nothing is configured, and says which service
            // it is refusing for when it is called. Neither is a claim that anything is entitled.
            assert!(
                availability.iter().all(|report| report.configured),
                "{round}"
            );
            let refusal = clients
                .account
                .as_ref()
                .expect("an account client")
                .revoke(
                    &kr_client::services::account::RefreshToken::new("a-refresh-token")
                        .expect("a token"),
                    kr_client::services::account::Client::Desktop,
                )
                .await
                .expect_err("a service that answers nothing");
            assert_eq!(refusal.code(), ErrorCode::HostNotConfigured);
            assert!(
                refusal
                    .to_string()
                    .contains(ManagedService::AccountLogin.as_str()),
                "{refusal}"
            );
            assert_eq!(refusal.user_action(), UserAction::FixConfiguration);
        }

        session.close();
        serving.abort();
    }

    let (first, second) = (&observed[0], &observed[1]);
    assert_eq!(first.0, second.0, "the listing differed");
    assert_eq!(first.1, second.1, "the receipt differed");
    assert_eq!(first.2, second.2, "the draft differed");
    assert_eq!(first.3, second.3, "the draft revision differed");
    assert_eq!(first.4, second.4, "the control decision differed");
    // The one thing that does differ is whether anything is configured, which is the point.
    assert!(first.5 && !second.5);
}

/// A fork's own client for every managed service, as a fork would write one against its own
/// infrastructure: each call is recorded and answered with what the fork's service decides, which
/// here is that the account's allowance is spent.
#[derive(Debug, Default)]
struct ForkServices {
    calls: std::sync::Mutex<Vec<&'static str>>,
}

impl ForkServices {
    /// The fork's service refusing `call`, once it has recorded it.
    fn refuses<T: Send + 'static>(
        &self,
        call: &'static str,
    ) -> kr_client::services::ServiceFuture<'static, T> {
        self.calls.lock().expect("the record").push(call);
        Box::pin(async {
            Err(ClientError::refusal(
                ErrorCode::QuotaExceeded,
                kr_client::shown::Shown::said(
                    "the fork's service says this account has no allowance left",
                ),
            ))
        })
    }

    fn calls(&self) -> Vec<&'static str> {
        self.calls.lock().expect("the record").clone()
    }
}

impl kr_client::services::MembershipLeaseService for ForkServices {
    fn account_now(&self) -> kr_client::Result<kr_client::services::AccountNow> {
        Ok(kr_client::services::AccountNow::Same)
    }

    fn lease<'a>(
        &'a self,
        _organisation: kr_protocol::ids::OrganisationId,
        _device_key: kr_protocol::scalars::AuthorisationKey,
        _token: kr_client::services::Token,
    ) -> kr_client::services::ServiceFuture<'a, kr_client::services::IssuedLease> {
        self.refuses("membership.lease")
    }

    fn authority<'a>(
        &'a self,
        _organisation: kr_protocol::ids::OrganisationId,
        _token: kr_client::services::Token,
    ) -> kr_client::services::ServiceFuture<'a, kr_protocol::account::PolicyAuthority> {
        self.refuses("membership.authority")
    }
}

impl kr_client::services::AccountService for ForkServices {
    fn exchange<'a>(
        &'a self,
        _grant: &'a kr_client::services::account::AuthorisationGrant,
    ) -> kr_client::services::ServiceFuture<'a, kr_client::services::account::Exchanged> {
        self.refuses("account.exchange")
    }

    fn refresh<'a>(
        &'a self,
        _stored: &'a kr_client::services::account::StoredGrant,
    ) -> kr_client::services::ServiceFuture<'a, kr_client::services::account::Refreshed> {
        self.refuses("account.refresh")
    }

    fn revoke<'a>(
        &'a self,
        _refresh: &'a kr_client::services::account::RefreshToken,
        _client: kr_client::services::account::Client,
    ) -> kr_client::services::ServiceFuture<'a, ()> {
        self.refuses("account.revoke")
    }

    fn identity<'a>(
        &'a self,
        _access: &'a kr_client::services::AccountToken,
    ) -> kr_client::services::ServiceFuture<'a, kr_client::services::account::AccountIdentity> {
        self.refuses("account.identity")
    }

    fn usage<'a>(
        &'a self,
        _access: &'a kr_client::services::AccountToken,
    ) -> kr_client::services::ServiceFuture<'a, kr_client::services::account::AccountUsage> {
        self.refuses("account.usage")
    }
}

impl RelayLeaseService for ForkServices {
    fn issue<'a>(
        &'a self,
        _request: &'a kr_client::services::LeaseRequest,
    ) -> kr_client::services::ServiceFuture<'a, kr_client::services::RelayLeaseAnswer> {
        self.refuses("relay.issue")
    }

    fn revoke<'a>(
        &'a self,
        _lease_id: kr_protocol::ids::RelayLeaseId,
        _reason: kr_client::services::LeaseEndReason,
    ) -> kr_client::services::ServiceFuture<'a, kr_client::services::RelayLeaseEnding> {
        self.refuses("relay.revoke")
    }

    fn sign_in_payer<'a>(
        &'a self,
        _account_id: &'a str,
        _token: &'a kr_client::services::AccountToken,
    ) -> kr_client::services::ServiceFuture<'a, kr_client::services::RelayPayerAuthorisation> {
        self.refuses("relay.payer.sign_in")
    }
}

impl kr_client::services::PushService for ForkServices {
    fn propose<'a>(
        &'a self,
        _proposal: kr_protocol::push::PushRegistrationProposal,
    ) -> kr_client::services::ServiceFuture<'a, kr_client::services::push::Registration> {
        self.refuses("push.propose")
    }

    fn answer<'a>(
        &'a self,
        _answer: kr_protocol::push::PushRegistrationAnswer,
    ) -> kr_client::services::ServiceFuture<'a, kr_client::services::push::Registration> {
        self.refuses("push.answer")
    }

    fn issue<'a>(
        &'a self,
        _request: kr_protocol::push::PushSenderIssueRequest,
    ) -> kr_client::services::ServiceFuture<'a, kr_client::services::push::Issued> {
        self.refuses("push.issue")
    }
}

impl SyncBackupService for ForkServices {
    fn compare_exchange<'a>(
        &'a self,
        _collection: &'a str,
        _request_id: Uuid,
        _signed_at_ms: u64,
        _expected: Option<SyncPosition>,
        _ciphertext: &'a [u8],
    ) -> kr_client::services::ServiceFuture<'a, SyncExchanged> {
        self.refuses("sync.compare_exchange")
    }

    fn request_status<'a>(
        &'a self,
        _collection: &'a str,
        _request_id: Uuid,
    ) -> kr_client::services::ServiceFuture<'a, SyncRequestStatus> {
        self.refuses("sync.request_status")
    }

    fn fence_request<'a>(
        &'a self,
        _collection: &'a str,
        _request_id: Uuid,
        _first_signed_at_ms: u64,
        _last_signed_at_ms: u64,
    ) -> kr_client::services::ServiceFuture<'a, SyncRequestFence> {
        self.refuses("sync.fence_request")
    }

    fn fetch<'a>(
        &'a self,
        _collection: &'a str,
    ) -> kr_client::services::ServiceFuture<'a, SyncFetched> {
        self.refuses("sync.fetch")
    }

    fn resolve<'a>(
        &'a self,
        _collection: &'a str,
        _retained: SyncConflictId,
    ) -> kr_client::services::ServiceFuture<'a, bool> {
        self.refuses("sync.resolve")
    }
}

impl kr_client::services::StorageService for ForkServices {
    fn status(&self) -> kr_client::services::ServiceFuture<'_, kr_client::services::StorageStatus> {
        self.refuses("storage.status")
    }

    fn set_retention<'a>(
        &'a self,
        _change: &'a kr_client::services::RetentionChange,
    ) -> kr_client::services::ServiceFuture<'a, kr_client::services::RetentionAnswer> {
        self.refuses("storage.set_retention")
    }

    fn create_upload<'a>(
        &'a self,
        _upload: &'a kr_client::services::NewUpload,
    ) -> kr_client::services::ServiceFuture<
        'a,
        kr_client::services::ArchiveAnswer<kr_client::services::UploadCreated>,
    > {
        self.refuses("storage.create_upload")
    }

    fn upload_part<'a>(
        &'a self,
        _upload_id: &'a kr_client::services::UploadId,
        _part: kr_client::services::UploadPart<'a>,
    ) -> kr_client::services::ServiceFuture<
        'a,
        kr_client::services::ArchiveAnswer<kr_client::services::PartStored>,
    > {
        self.refuses("storage.upload_part")
    }

    fn complete_upload<'a>(
        &'a self,
        _upload_id: &'a kr_client::services::UploadId,
        _table: &'a kr_client::services::PartTable,
    ) -> kr_client::services::ServiceFuture<
        'a,
        kr_client::services::ArchiveAnswer<kr_client::services::UploadCompleted>,
    > {
        self.refuses("storage.complete_upload")
    }

    fn abort_upload<'a>(
        &'a self,
        _upload_id: &'a kr_client::services::UploadId,
    ) -> kr_client::services::ServiceFuture<
        'a,
        kr_client::services::ArchiveAnswer<kr_client::services::UploadAborted>,
    > {
        self.refuses("storage.abort_upload")
    }

    fn read_object(
        &self,
        _archive_id: kr_protocol::ids::ArchiveId,
        _object_id: kr_protocol::ids::BackupObjectId,
        _offset: u64,
        _length: u64,
    ) -> kr_client::services::ServiceFuture<'_, kr_client::services::ObjectRange> {
        self.refuses("storage.read_object")
    }

    fn delete_object(
        &self,
        _archive_id: kr_protocol::ids::ArchiveId,
        _object_id: kr_protocol::ids::BackupObjectId,
    ) -> kr_client::services::ServiceFuture<'_, kr_client::services::ObjectDeleted> {
        self.refuses("storage.delete_object")
    }
}

impl kr_client::services::BackupManifestService for ForkServices {
    fn enrol<'a>(
        &'a self,
        _record: &'a kr_protocol::archive::BackupWriterRecord,
    ) -> kr_client::services::ServiceFuture<'a, kr_client::services::Enrolled> {
        self.refuses("manifest.enrol")
    }

    fn publish<'a>(
        &'a self,
        _publication: &'a kr_protocol::archive::BackupGenerationPublication,
    ) -> kr_client::services::ServiceFuture<
        'a,
        kr_client::services::ArchiveAnswer<kr_client::services::Published>,
    > {
        self.refuses("manifest.publish")
    }

    fn fetch<'a>(
        &'a self,
        _archive_id: kr_protocol::ids::ArchiveId,
        _generation: Option<kr_protocol::ids::BackupGeneration>,
        _checkpoint: Option<&'a kr_protocol::pairing::GenerationCheckpoint>,
    ) -> kr_client::services::ServiceFuture<'a, Option<kr_client::services::FetchedGeneration>>
    {
        self.refuses("manifest.fetch")
    }
}

impl kr_client::services::VoiceProviderService for ForkServices {
    fn terms(
        &self,
    ) -> kr_client::services::ServiceFuture<'_, kr_client::services::voice::VoiceProviderTerms>
    {
        self.refuses("voice.metadata")
    }

    fn account_bound(&self) -> bool {
        true
    }

    fn call_is_open<'a>(
        &'a self,
        _call_id: &'a str,
    ) -> kr_client::services::ServiceFuture<'a, bool> {
        self.refuses("voice.call_is_open")
    }

    fn provider(&self) -> String {
        "the fork's own".to_owned()
    }

    fn begin<'a>(
        &'a self,
        _request: &'a kr_client::services::VoiceSessionRequest,
    ) -> kr_client::services::ServiceFuture<'a, kr_client::services::StartAttempt> {
        Box::pin(async { Ok(kr_client::services::StartAttempt::none()) })
    }

    fn abandon<'a>(
        &'a self,
        _attempt: kr_client::services::StartAttempt,
    ) -> kr_client::services::ServiceFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn dispatch<'a>(
        &'a self,
        _attempt: kr_client::services::StartAttempt,
        _request: &'a kr_client::services::VoiceSessionRequest,
    ) -> kr_client::services::ServiceFuture<'a, kr_client::services::VoiceStart> {
        self.refuses("voice.start")
    }

    fn close<'a>(
        &'a self,
        _call_id: &'a str,
    ) -> kr_client::services::ServiceFuture<'a, kr_client::services::VoiceClosure> {
        self.refuses("voice.close")
    }
}

/// A registration proposal for the push client of a fork to refuse.
fn a_push_proposal() -> kr_protocol::push::PushRegistrationProposal {
    kr_protocol::push::PushRegistrationProposal {
        installation_key: kr_protocol::scalars::AuthorisationKey::from_bytes([8; 32]),
        platform: kr_protocol::push::PushPlatform::Android,
        registration_id: kr_protocol::ids::PushRegistrationId::new(Uuid::from_bytes([9; 16])),
        registration_token: kr_protocol::push::RegistrationToken::new("a-push-token")
            .expect("a registration token"),
    }
}

/// KR-REQ-17.14: every managed service a client uses is a replaceable client, and what a client
/// knows of its services explains availability and protects nothing. A fork puts its own client in
/// each of the places: account login, relay leases, push, sync and backup (settings sync, managed
/// storage and the backup manifest), and managed inference. Each call made through those places
/// reaches the fork's client, and what the fork's service decides, here that the allowance is
/// spent, is what the caller is told, with nothing of this library's own between them. Availability
/// says each service is configured and claims no entitlement, and a refusal from the service leaves
/// it as it was: it explains, and the service enforces.
#[tokio::test]
async fn a_fork_replaces_every_service_client_and_availability_only_explains_it() {
    let fork = Arc::new(ForkServices::default());
    let clients = ServiceClients {
        account: Some(Arc::clone(&fork) as _),
        membership_leases: Some(Arc::clone(&fork) as _),
        relay_leases: Some(Arc::clone(&fork) as _),
        push: Some(Arc::clone(&fork) as _),
        sync_backup: Some(Arc::clone(&fork) as _),
        storage: Some(Arc::clone(&fork) as _),
        backup_manifest: Some(Arc::clone(&fork) as _),
        managed_inference: Some(Arc::clone(&fork) as _),
    };
    let before = clients.availability();
    assert_eq!(before.len(), ManagedService::ALL.len());
    for report in &before {
        assert!(report.configured, "{report:?}");
        let name = report.service.as_str();
        let article = if name.starts_with('a') { "An" } else { "A" };
        assert_eq!(
            report.explanation,
            format!("{article} {name} service is configured.")
        );
    }

    let lease = kr_client::services::LeaseRequest {
        source: EndpointKey::from_bytes([1; 32]),
        destination: EndpointKey::from_bytes([2; 32]),
        direction: kr_client::services::RelayDirection::Bidirectional,
        byte_ceiling: 8 * 1024 * 1024,
        duration_seconds: 300,
        region_preference: None,
        payer: None,
        lease_id: None,
    };
    let refusals = [
        clients
            .account
            .as_ref()
            .expect("the fork's account client")
            .revoke(
                &kr_client::services::account::RefreshToken::new("a-refresh-token")
                    .expect("a token"),
                kr_client::services::account::Client::Desktop,
            )
            .await
            .err(),
        clients
            .membership_leases
            .as_ref()
            .expect("the fork's membership lease client")
            .lease(
                kr_protocol::ids::OrganisationId::new(Uuid::from_bytes([5; 16])),
                kr_protocol::scalars::AuthorisationKey::from_bytes([6; 32]),
                kr_client::services::Token::Held,
            )
            .await
            .err(),
        clients
            .relay_leases
            .as_ref()
            .expect("the fork's relay client")
            .issue(&lease)
            .await
            .err(),
        clients
            .push
            .as_ref()
            .expect("the fork's push client")
            .propose(a_push_proposal())
            .await
            .err(),
        clients
            .sync_backup
            .as_ref()
            .expect("the fork's sync client")
            .fetch("settings/00000000-0000-4000-8000-000000000001")
            .await
            .err(),
        clients
            .storage
            .as_ref()
            .expect("the fork's storage client")
            .status()
            .await
            .err(),
        clients
            .backup_manifest
            .as_ref()
            .expect("the fork's backup manifest client")
            .fetch(
                kr_protocol::ids::ArchiveId::new(Uuid::from_bytes([7; 16])),
                None,
                None,
            )
            .await
            .err(),
        clients
            .managed_inference
            .as_ref()
            .expect("the fork's inference client")
            .terms()
            .await
            .err(),
    ];
    assert_eq!(
        fork.calls(),
        [
            "account.revoke",
            "membership.lease",
            "relay.issue",
            "push.propose",
            "sync.fetch",
            "storage.status",
            "manifest.fetch",
            "voice.metadata"
        ],
        "each call reached the fork's own client"
    );
    for refusal in refusals {
        let refusal = refusal.expect("the fork's service decided");
        assert_eq!(refusal.code(), ErrorCode::QuotaExceeded);
        assert!(
            refusal.to_string().contains("the fork's service says"),
            "{refusal}"
        );
    }
    assert_eq!(
        clients
            .managed_inference
            .as_ref()
            .expect("the fork's inference client")
            .provider(),
        "the fork's own"
    );
    assert!(
        clients.availability() == before,
        "a refusal from the service changes nothing the client explains"
    );
}

// KR-PERF-006's measurement ends in the painter's bytes for the restored screen, and the painter
// is the terminal feature's, so the measurement and everything only it uses need that feature.

/// The canonical size KR-PERF-006 names.
#[cfg(feature = "terminal")]
const PERF_ROWS: u64 = 40;
#[cfg(feature = "terminal")]
const PERF_COLUMNS: u64 = 120;

/// The state half of a projected screen of that size.
#[cfg(feature = "terminal")]
fn perf_snapshot() -> Box<kr_protocol::projection::ProjectionSnapshot> {
    use kr_protocol::projection::{
        CharsetState, KittyKeyboardState, MarginState, PaletteProvenance, PaletteState,
        ProjectedBuffer, ProjectedCursor, ProjectedKeyboard, ProjectedMode, ProjectedModeKind,
        ProjectedTitle, ProjectedViewport, ProjectionSnapshot, Rgb,
    };

    let colour = Rgb {
        red: 1,
        green: 2,
        blue: 3,
    };
    Box::new(ProjectionSnapshot {
        projection_generation: U64::new(1),
        output_cursor: U64::new(1),
        window_revision: U64::ZERO,
        active_buffer: ProjectedBuffer::Primary,
        dimensions: kr_protocol::session::Dimensions::new(PERF_COLUMNS, PERF_ROWS),
        viewport: ProjectedViewport {
            screen_top_row: U64::ZERO,
            top_row: U64::ZERO,
            rows: U64::new(PERF_ROWS),
            left_column: U64::ZERO,
            columns: U64::new(PERF_COLUMNS),
        },
        cursor: ProjectedCursor {
            column: U64::ZERO,
            row: U64::ZERO,
            visible: true,
            style: U64::new(1),
            pending_wrap: false,
        },
        saved_cursors: Vec::new(),
        margins: MarginState {
            top: U64::ZERO,
            bottom: U64::new(PERF_ROWS - 1),
            left: U64::ZERO,
            right: U64::new(PERF_COLUMNS - 1),
        },
        rendition: kr_protocol::projection::CellRendition::PLAIN,
        tab_stops: vec![U64::ZERO],
        charsets: CharsetState {
            g0: "Ascii".to_owned(),
            g1: "Ascii".to_owned(),
            shift_out: false,
        },
        modes: vec![ProjectedMode {
            kind: ProjectedModeKind::Dec,
            mode: U64::new(7),
            enabled: true,
        }],
        keypad_application: false,
        keyboard: ProjectedKeyboard {
            modify_other_keys: U64::ZERO,
            primary: KittyKeyboardState {
                flags: Nullable::null(),
                stack: Vec::new(),
            },
            alternate: KittyKeyboardState {
                flags: Nullable::null(),
                stack: Vec::new(),
            },
        },
        title: ProjectedTitle::default(),
        title_stack: Vec::new(),
        hyperlink: Nullable::null(),
        palette: PaletteState {
            source: PaletteProvenance::DarkPreset,
            foreground: colour,
            background: colour,
            cursor: colour,
            pointer_foreground: colour,
            pointer_background: colour,
            selection_background: colour,
            selection_foreground: colour,
            overrides: Vec::new(),
        },
        oldest_retained_row: U64::ZERO,
        evicted: false,
        degraded: false,
    })
}

/// Every row of that screen, full width.
#[cfg(feature = "terminal")]
fn perf_rows() -> kr_protocol::projection::ProjectionRowPage {
    use kr_protocol::projection::{
        CellRendition, CellRun, ProjectedBuffer, ProjectedRow, ProjectionRowPage,
    };

    let rows = (0..PERF_ROWS)
        .map(|row| ProjectedRow {
            row: U64::new(row),
            soft_wrapped: false,
            truncated: false,
            runs: vec![CellRun {
                column: U64::ZERO,
                cells: U64::new(PERF_COLUMNS),
                text: "x".repeat(usize::try_from(PERF_COLUMNS).expect("a column count")),
                rendition: CellRendition::PLAIN,
                hyperlink: Nullable::null(),
            }],
        })
        .collect();
    ProjectionRowPage {
        projection_generation: U64::new(1),
        output_cursor: U64::new(1),
        buffer: ProjectedBuffer::Primary,
        rows,
        oldest_retained_row: U64::ZERO,
        evicted: false,
        more: false,
    }
}

/// Sends one projection event as the notification a host publishes it as.
#[cfg(feature = "terminal")]
async fn push_projection(
    pushes: &tokio::sync::mpsc::Sender<ControlFrame>,
    stream_id: &StreamId,
    sequence: u64,
    event: &kr_protocol::projection::ProjectionEvent,
) {
    let payload = match event {
        kr_protocol::projection::ProjectionEvent::Snapshot(snapshot) => {
            ParamsValue::from_typed(snapshot.as_ref()).expect("a snapshot")
        }
        kr_protocol::projection::ProjectionEvent::Rows(page) => {
            ParamsValue::from_typed(page).expect("a page")
        }
        _ => unreachable!("these tests publish a snapshot and its rows"),
    };
    pushes
        .send(ControlFrame::Notification(Notification {
            stream_id: stream_id.clone(),
            sequence: EventSequence::new(sequence),
            event_type: EventType::new(event.event_type()).expect("an event type"),
            payload,
        }))
        .await
        .expect("the host accepted the event");
}

/// Restores a projected screen the way a reconnecting client does, and returns how long it took.
///
/// The clock starts where KR-PERF-006 starts it: the transport has returned, and nothing has been
/// asked for yet. It stops when there is a screen a terminal can draw.
#[cfg(feature = "terminal")]
async fn restore_a_screen(
    session: &Session,
    pushes: &tokio::sync::mpsc::Sender<ControlFrame>,
    stream_id: &StreamId,
) -> (Duration, usize) {
    use kr_client::projection::paint::{Keyboard, Window};
    use kr_client::projection::{Applied, Projection};
    use kr_protocol::projection::ProjectionEvent;

    let mut events = session.events();
    let started = std::time::Instant::now();

    // Subscribe from the cursor, before anything is installed.
    let mut restoration = Restoration::start(stream_id.clone(), &session.cursors().await);
    let params = restoration
        .subscribe_params(
            SessionId::new(Uuid::from_bytes([7; 16])),
            AttachmentId::new(Uuid::from_bytes([8; 16])),
            &[EventStream::Output],
        )
        .expect("the stream is waiting to subscribe");
    let subscribed = session
        .subscribe_events(&params)
        .await
        .expect("the subscription succeeded");
    assert_eq!(subscribed.stream_id, *stream_id);
    restoration
        .subscribed()
        .expect("the subscription succeeded");

    // The host publishes the screen it holds, and the client folds it in.
    push_projection(
        pushes,
        stream_id,
        1,
        &ProjectionEvent::Snapshot(perf_snapshot()),
    )
    .await;
    push_projection(pushes, stream_id, 2, &ProjectionEvent::Rows(perf_rows())).await;

    let mut projection = Projection::new();
    let mut installed = false;
    while !installed {
        let notification = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("an event arrived")
            .expect("the channel is open");
        let Some(event) =
            kr_client::projection::decode(notification.event_type.as_str(), &notification.payload)
        else {
            continue;
        };
        installed = matches!(projection.apply(event), Applied::Installed);
    }
    restoration.installed().expect("the snapshot is installed");

    // And there is a screen to draw.
    let screen = projection.screen().expect("a screen");
    assert_eq!(screen.dimensions.rows.get(), PERF_ROWS);
    assert_eq!(screen.dimensions.columns.get(), PERF_COLUMNS);
    let painted =
        kr_client::projection::paint::install(screen, Window::of(screen), Keyboard::EVERYTHING);
    let elapsed = started.elapsed();

    // Every row of the screen is in what a terminal would be sent, which is what "usable state"
    // means: not that bytes were produced, but that the screen is in them.
    let drawn = String::from_utf8(painted.bytes).expect("the paint is text and escapes");
    let row = "x".repeat(usize::try_from(PERF_COLUMNS).expect("a column count"));
    (elapsed, drawn.matches(&row).count())
}

#[cfg(feature = "terminal")]
#[tokio::test]
async fn a_reconnect_reaches_a_screen_a_terminal_can_draw_inside_the_budget() {
    // KR-PERF-006: usable state within two seconds for a 120x40 screen, measured from where the
    // transport returns. What is measured here is the client's own half against a host that answers
    // at once: the round trip it makes, the retry policy that goes through, folding the screen in
    // and painting every row of it. What a real host spends answering, and the attach that precedes
    // a subscription, are not in this figure, so passing it is a necessary condition for the row
    // rather than the row's own measurement.
    let client = side(2, false).await;
    let stream_id = StreamId::new("session:1").expect("a stream identifier");

    // One host answers at once.
    let first_host = side(1, true).await;
    let (pushes, receiver) = tokio::sync::mpsc::channel(8);
    let first_serving = spawn_host(
        &first_host,
        client.record,
        Arc::new(HostScript::default()),
        Some(receiver),
    );
    let session = connect(&client, &first_host).await;
    let (elapsed, rows_drawn) = restore_a_screen(&session, &pushes, &stream_id).await;
    assert_eq!(
        u64::try_from(rows_drawn).expect("a row count"),
        PERF_ROWS,
        "every row of the screen is in what a terminal would be sent"
    );
    assert!(
        elapsed < kr_client::retry::RECONNECT_BUDGET,
        "a restoration took {elapsed:?}, over the {:?} budget",
        kr_client::retry::RECONNECT_BUDGET
    );
    session.close();
    first_serving.abort();

    // Another refuses the restoration's read once, so the policy's own delay is inside the
    // measurement rather than beside it.
    let second_host = side(3, true).await;
    let script = Arc::new(HostScript::default());
    *script.refuse_reads_with.lock().await = Some((ErrorCode::ResourceUnavailable, 1));
    let (pushes, receiver) = tokio::sync::mpsc::channel(8);
    let second_serving = spawn_host(
        &second_host,
        client.record,
        Arc::clone(&script),
        Some(receiver),
    );
    let session = connect(&client, &second_host).await;
    let (with_retries, rows_drawn) = restore_a_screen(&session, &pushes, &stream_id).await;
    assert_eq!(u64::try_from(rows_drawn).expect("a row count"), PERF_ROWS);
    assert_eq!(
        script.reads.load(Ordering::Acquire),
        2,
        "the read was refused once and sent again"
    );
    assert!(
        with_retries >= kr_client::retry::RETRY_BACKOFF_MIN,
        "the refusal and its delay were not in the measurement: {with_retries:?}"
    );
    assert!(
        with_retries < kr_client::retry::RECONNECT_BUDGET,
        "a restoration that retried took {with_retries:?}, over the {:?} budget",
        kr_client::retry::RECONNECT_BUDGET
    );

    session.close();
    second_serving.abort();
}

/// What the delegation of a spoken request is as the device first sends it, and with the
/// device's confirmation of the host's challenge on it: the same delegation, a changed payload.
fn spoken_close(confirmed: bool) -> kr_protocol::voice::VoiceDelegateParams {
    use kr_protocol::scalars::{Digest256, Nonce256, TimestampMs};
    use kr_protocol::voice::{
        FragmentText, TranscriptFragment, VoiceAction, VoiceConfirmationRequest,
        VoiceDelegateParams, VoiceDelegationId,
    };

    let mut params = VoiceDelegateParams {
        voice_session_id: kr_protocol::ids::VoiceSessionId::new(Uuid::from_bytes([0x21; 16])),
        delegation_id: VoiceDelegationId::new("d-1").expect("an identifier"),
        offset_ms: kr_protocol::scalars::U64::new(6_000),
        fragments: vec![TranscriptFragment {
            start_ms: kr_protocol::scalars::U64::new(5_000),
            end_ms: kr_protocol::scalars::U64::new(5_600),
            text: FragmentText::new(" close session 1").expect("words"),
        }],
        confirmation: Nullable::null(),
    };
    if confirmed {
        let key = kr_crypto::keys::AuthorisationKeyPair::generate().expect("a device key");
        let challenge = VoiceConfirmationRequest {
            confirmation_id: kr_protocol::ids::ConfirmationId::new(Uuid::from_bytes([0x22; 16])),
            voice_session_id: params.voice_session_id,
            action: VoiceAction::CloseSession,
            action_digest: Digest256::from_bytes([0x23; 32]),
            action_id: kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x61; 16])),
            host_device_id: kr_protocol::ids::DeviceId::new(Uuid::from_bytes([0x24; 16])),
            device_id: kr_protocol::ids::DeviceId::new(Uuid::from_bytes([0x25; 16])),
            nonce: Nonce256::from_bytes([0x26; 32]),
            expires_at_ms: TimestampMs::new(1_700_000_000_000),
        };
        params.confirmation = Nullable::some(
            kr_client::services::voice_confirm::sign_voice_confirmation(&key, &challenge)
                .expect("the device signs"),
        );
    }
    params
}

/// The continuation of a spoken request that needed a confirmation goes out under the action the
/// delegation first went out under, with the confirmation on it, once the first request is settled:
/// until the caller settles the action the client is still accounting for it and sends nothing, and
/// after it the changed request is composed on the connection and sent, as the host takes it.
#[tokio::test]
async fn a_changed_request_goes_under_the_same_action_once_the_first_was_settled() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;
    let target = ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16])));
    let action = kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x61; 16]));
    let compose = |params: kr_protocol::voice::VoiceDelegateParams| {
        let (session, target) = (&session, target.clone());
        async move {
            session
                .compose(
                    Method::VoiceDelegate,
                    action,
                    target,
                    None,
                    &Empty {},
                    &params,
                    DurationMs::new(120_000),
                )
                .await
                .expect("composed")
        }
    };

    *script.answer_mutations_with_result.lock().await = 1;
    let first = compose(spoken_close(false)).await;
    session
        .send(&first)
        .await
        .expect("the host answers with its challenge");
    let signed = compose(spoken_close(true)).await;
    assert!(
        matches!(
            session.send(&signed).await,
            Err(ClientError::StillAccounting)
        ),
        "until the caller settles the action, nothing is sent under it"
    );

    session.settle(action).await;
    *script.answer_mutations_with_result.lock().await = 1;
    session
        .send(&signed)
        .await
        .expect("the changed request goes under the same action");

    let requests = script.requests.lock().await;
    assert_eq!(requests.len(), 2, "the refused send reached nobody");
    assert_eq!(requests[0].action_id, requests[1].action_id);
    assert_ne!(
        requests[0].params, requests[1].params,
        "the payload is the one that changed"
    );
    drop(requests);
    session.close();
    serving.abort();
}

/// A host that answers a spoken request with a receipt in a result's place has decided nothing: the
/// receipt stays on the connection's book, and settling the action does not clear it, so a request
/// with a changed payload under the same action is refused and nothing is sent.
#[tokio::test]
async fn a_receipt_held_for_an_action_stops_a_changed_request_under_it() {
    let host = side(1, true).await;
    let client = side(2, false).await;
    let script = Arc::new(HostScript::default());
    let serving = spawn_host(&host, client.record, Arc::clone(&script), None);
    let session = connect(&client, &host).await;
    let target = ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16])));
    let action = kr_protocol::ids::ActionId::new(Uuid::from_bytes([0x61; 16]));
    let compose = |params: kr_protocol::voice::VoiceDelegateParams| {
        let (session, target) = (&session, target.clone());
        async move {
            session
                .compose(
                    Method::VoiceDelegate,
                    action,
                    target,
                    None,
                    &Empty {},
                    &params,
                    DurationMs::new(120_000),
                )
                .await
                .expect("composed")
        }
    };

    let first = compose(spoken_close(false)).await;
    let settled = session.send(&first).await.expect("the host answers");
    assert!(settled.receipt().is_some(), "a receipt, and no result");
    session.settle(action).await;
    let signed = compose(spoken_close(true)).await;

    assert!(
        matches!(
            session.send(&signed).await,
            Err(ClientError::StillAccounting)
        ),
        "a receipt that is held is an action still accounted for"
    );
    assert_eq!(
        script.requests.lock().await.len(),
        1,
        "nothing more was sent"
    );
    session.close();
    serving.abort();
}

/// The actions whose outcome the session has not seen settled: those whose receipt is not terminal
/// and those sent with no receipt back. A send refused for now is not one of them, because the
/// host decided nothing of it.
async fn unresolved_actions(session: &Session) -> Vec<kr_protocol::ids::ActionId> {
    let (receipts, submitted) = session.outcomes().await;
    let mut actions = receipts.unresolved();
    for action in submitted.iter().filter(|action| !action.refused_for_now) {
        if !actions.contains(&action.action_id) {
            actions.push(action.action_id);
        }
    }
    actions.sort_unstable();
    actions
}
