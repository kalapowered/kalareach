//! The agent mutations through the real dispatch path: the receipt each refusal writes, and where
//! the transport work happens relative to the session boundary.
//!
//! The suites beside this one drive the broker directly, which is where the decisions live. What
//! this one establishes is the half that only the service can show: that a refusal the host can
//! make is a rejection with a receipt rather than an outcome nobody can establish, and that an
//! upstream that is slow to answer does not hold the session's own lock while it thinks.

use std::sync::Arc;

use kr_ipc::client::{BoundLink, Client, Codec, LocalClient};
use kr_ipc::endpoint::Listener;
use kr_ipc::verify::{ControllerIdentity, WorkerIdentity};
use kr_protocol::agent::{AgentMutationTarget, AgentPromptParams, PromptText};
use kr_protocol::broker::{BrokerGrant, BrokerGrants, IntegrationMode};
use kr_protocol::envelope::{
    ActionTarget, ControlFrame, MutationRequest, Outcome, ParamsValue, Request,
};
use kr_protocol::error::ErrorCode;
use kr_protocol::hello::PROTOCOL_VERSION;
use kr_protocol::identity::{
    DesktopBinding, ProcessStartIdentity, ProcessStartSource, WorkerProfile,
};
use kr_protocol::ids::{
    ActionId, AgentBindingRevision, ApplicationInstanceId, BrokerBindingId, BuildId, CapabilityId,
    CapabilityRevision, ControllerGeneration, DraftId, PluginId, PublisherId, RequestId,
    SessionEpoch, SessionId,
};
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::receipt::ReceiptState;
use kr_protocol::scalars::{Digest256, DurationMs, Nullable, TimestampMs, Uuid};
use kr_protocol::session::{ClosureReason, Dimensions, DisplayNumber, ShellMode};
use kr_worker::broker::{
    BrokerError, BrokerTransport, Credential, ManagedProcess, PendingTransmission, TransportHandle,
    UpstreamDispatch, UpstreamOutcome, UpstreamRequest, subject,
};
use kr_worker::runtime::SessionRuntime;
use kr_worker::service::{ServiceBinding, WorkerService};
use kr_worker::session::{Session, SessionConfig};

mod common;
#[path = "common/shutdown.rs"]
mod shutdown;

use common::LIVENESS_DEADLINE;

struct Host {
    service: Arc<WorkerService>,
    session_id: SessionId,
    endpoint: kr_ipc::paths::Endpoint,
    environment_id: kr_protocol::ids::EnvironmentId,
    journal_path: std::path::PathBuf,
    /// The control daemon's identity, to forward a paired device's request as the daemon does.
    controller: Arc<ControllerIdentity>,
    /// The boot the daemon proves its generation against.
    boot: kr_protocol::identity::BootIdentity,
    _shutdown: shutdown::Shutdown,
    // Declared last: the directory is removed after every field above has let go of its files.
    _temp: kr_ipc::testing::TempHost,
}

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

fn instance() -> ApplicationInstanceId {
    ApplicationInstanceId::new(Uuid::from_bytes([2; 16]))
}

fn binding() -> BrokerBindingId {
    BrokerBindingId::new(Uuid::from_bytes([9; 16]))
}

fn capability(name: &str) -> CapabilityId {
    CapabilityId::new(name).expect("valid")
}

/// A transport whose upstream answers the first prompt only once a second prompt has been
/// transmitted, and which records at each transmission whether the session boundary was free.
///
/// The first prompt's answer is what an upstream that is slow to answer looks like from here: the
/// bytes have gone and the answer has not come. It is a pending outcome rather than a call that
/// does not return, because that is what a transport hands back, and because a call that does not
/// return holds the runtime thread it was made on.
#[derive(Debug)]
struct RendezvousUpstream {
    /// The session whose boundary each transmission is checked against.
    runtime: Arc<SessionRuntime>,
    /// How long a wait for what the check expects is given before it counts as not having
    /// happened.
    patience: std::time::Duration,
    /// Whether this transport takes the session boundary itself as it transmits the first prompt,
    /// and keeps it until that prompt is answered. That is the negative control: from outside the
    /// worker, it is what a transmission made inside the boundary looks like.
    keeps_the_boundary: bool,
    /// How many prompts have been transmitted.
    carried: std::sync::atomic::AtomicUsize,
    /// Whether the session boundary could be taken while each transmission was being made, by the
    /// order in which the transmissions began.
    boundary_free: std::sync::Mutex<std::collections::BTreeMap<usize, bool>>,
    /// Told once the first prompt has been transmitted, and the negative control's boundary is
    /// held.
    first_transmitted: tokio::sync::Notify,
    /// Set once the second prompt has been transmitted.
    second_transmitted: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    /// Whether the second prompt was transmitted before the first prompt's answer was given, once
    /// that answer has been given.
    second_during_first: Arc<std::sync::Mutex<Option<bool>>>,
}

impl RendezvousUpstream {
    fn new(
        runtime: Arc<SessionRuntime>,
        patience: std::time::Duration,
        keeps_the_boundary: bool,
    ) -> Self {
        Self {
            runtime,
            patience,
            keeps_the_boundary,
            carried: std::sync::atomic::AtomicUsize::new(0),
            boundary_free: std::sync::Mutex::new(std::collections::BTreeMap::new()),
            first_transmitted: tokio::sync::Notify::new(),
            second_transmitted: Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new())),
            second_during_first: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    /// Whether the session boundary can be taken while this transmission is being made.
    ///
    /// It is taken from another thread. The transport is called on the worker's own, so a boundary
    /// this transmission was inside would be held by the caller waiting here, and the other thread
    /// would wait for it until the patience ran out.
    fn boundary_is_free(&self) -> bool {
        let (taken, told) = std::sync::mpsc::channel();
        let runtime = Arc::clone(&self.runtime);
        std::thread::spawn(move || {
            drop(runtime.session());
            let _ = taken.send(());
        });
        told.recv_timeout(self.patience).is_ok()
    }

    /// Takes the session boundary on a thread of its own, and keeps it until the returned sender
    /// is dropped.
    ///
    /// `None` when the boundary could not be taken within the liveness bound. A worker that left
    /// the boundary before transmitting never gets here; a worker that transmits from inside it
    /// holds it, and this ends rather than waiting for it. The thread gives the boundary back as
    /// soon as it has it once nobody is waiting for it.
    fn keep_the_boundary(&self) -> Option<std::sync::mpsc::Sender<()>> {
        let (held, holding) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let runtime = Arc::clone(&self.runtime);
        std::thread::spawn(move || {
            let session = runtime.session();
            if held.send(()).is_ok() {
                let _ = released.recv();
            }
            drop(session);
        });
        holding
            .recv_timeout(LIVENESS_DEADLINE)
            .ok()
            .map(|()| release)
    }

    /// What the two transmissions showed.
    fn seen(&self) -> (Vec<bool>, Option<bool>) {
        (
            self.boundary_free
                .lock()
                .expect("the record is not poisoned")
                .values()
                .copied()
                .collect(),
            *self
                .second_during_first
                .lock()
                .expect("the record is not poisoned"),
        )
    }
}

impl UpstreamDispatch for RendezvousUpstream {
    fn admit(&self, _request: &UpstreamRequest) -> Result<(), BrokerError> {
        Ok(())
    }

    fn submit(&self, request: &UpstreamRequest) -> Result<PendingTransmission, BrokerError> {
        let index = self
            .carried
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let first = index == 0;
        let kept = (first && self.keeps_the_boundary)
            .then(|| self.keep_the_boundary())
            .flatten();
        if first {
            // The first prompt has been handed over, so the second may go.
            self.first_transmitted.notify_one();
        }
        let free = self.boundary_is_free();
        self.boundary_free
            .lock()
            .expect("the record is not poisoned")
            .insert(index, free);
        let outcome = UpstreamOutcome {
            upstream_request_id: None,
            turn_id: request.turn_id.clone(),
            provenance: kr_protocol::broker::ActionProvenance::UpstreamTypedRpc,
        };
        if !first {
            let (transmitted, changed) = &*self.second_transmitted;
            *transmitted.lock().expect("the flag is not poisoned") = true;
            changed.notify_all();
            return Ok(PendingTransmission::settled(Ok(outcome)));
        }
        let second = Arc::clone(&self.second_transmitted);
        let during = Arc::clone(&self.second_during_first);
        let patience = self.patience;
        Ok(PendingTransmission::carried(async move {
            // Waited for on the runtime's blocking pool, so no worker thread is held while this
            // upstream has not answered.
            let met = tokio::task::spawn_blocking(move || {
                let (transmitted, changed) = &*second;
                let flag = transmitted.lock().expect("the flag is not poisoned");
                let (flag, _) = changed
                    .wait_timeout_while(flag, patience, |transmitted| !*transmitted)
                    .expect("the flag is not poisoned");
                *flag
            })
            .await
            .unwrap_or(false);
            *during.lock().expect("the record is not poisoned") = Some(met);
            drop(kept);
            Ok(outcome)
        }))
    }
}

async fn host() -> Host {
    host_on(None).await
}

/// A host whose worker decides its deadlines on `clock`, where one is given.
async fn host_on(clock: Option<Arc<dyn kr_transport::clock::ContinuousClock>>) -> Host {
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
        // A shell that ends only on end of input, on a signal or when the session closes it, so no
        // case here decides by how long the shell lasts.
        shell: kr_worker::testing::posix_script("while read -r _; do :; done"),
        shell_mode: ShellMode::NativeCompat,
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
    let journal_path_for_tests = journal_path.clone();
    if let Some(parent) = journal_path.parent() {
        std::fs::create_dir_all(parent).expect("the journal directory");
    }
    let mut session = Session::open(config).expect("opens the session");
    session.launch().expect("launches the shell");
    let runtime = Arc::new(
        SessionRuntime::start(session, Arc::new(kr_ipc::clock::SystemSharedClock))
            .expect("starts the runtime"),
    );
    let endpoint = environment
        .worker_endpoint(DisplayNumber::new(1))
        .expect("an endpoint");
    let listener = Listener::bind(&endpoint).expect("binds the endpoint");
    let service = WorkerService::new(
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
    .expect("a worker service");
    let service = Arc::new(match clock {
        Some(clock) => service.on_clock(clock),
        None => service,
    });
    let serving = kr_ipc::testing::Serving::spawn(Arc::clone(&service).serve(listener));
    Host {
        _shutdown: shutdown::Shutdown::new(&temp, service.runtime(), Some(serving)),
        _temp: temp,
        service,
        session_id,
        endpoint,
        environment_id,
        journal_path: journal_path_for_tests,
        controller,
        boot,
    }
}

/// Waits until the host's journal is healthy, asking its maintenance to recover it where it is not.
///
/// A store can refuse a write the first thing the host does, and the journal is then faulted until
/// the host's own maintenance writes the gap that explains it, which it does once a minute.
/// Binding a component is refused meanwhile, for a reason that has nothing to do with the
/// connector: so the tests that act on one start from a journal that works, and ask for the
/// recovery the host would make rather than wait for its cadence. A fault that is there when the
/// test begins is printed, before the recovery clears it, with the store's own answer and result
/// code (a run that shows what its passing tests printed has it); a store that stays faulted is
/// the one thing that ends the wait.
fn until_the_journal_is_healthy(host: &Host) {
    let started = std::time::Instant::now();
    {
        let session = host.service.runtime().session();
        if !session.health().is_healthy() {
            eprintln!(
                "the journal was faulted when the test began: {:?}",
                session.journal_failure()
            );
        }
    }
    loop {
        host.service.recover_storage_now();
        let session = host.service.runtime().session();
        if session.health().is_healthy() {
            return;
        }
        assert!(
            started.elapsed() < common::LIVENESS_DEADLINE,
            "the journal stayed faulted for {:?}: {:?}",
            started.elapsed(),
            session.journal_failure()
        );
        drop(session);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Asks the host's maintenance to finish a recovery, as often as it takes, until the broker admits
/// rich work again.
///
/// The broker's half of a recovery writes with the store's lock taken only if it is free, and a
/// pass that finds another connection writing leaves what remains to the next one. The host's own
/// maintenance is such a connection, on its first pass or when a pass of its own meets this one,
/// so this asks again, as the next pass does, until the recovery has finished.
async fn until_rich_work_is_back(host: &Host) {
    let started = std::time::Instant::now();
    loop {
        // On a thread of its own, so that the wait can end at the deadline even when the pass is
        // held on a lock; a thread that is held that way is left to the end of the process. The
        // mode is read on that thread too, for it takes the broker's lock.
        let (done, finished) = tokio::sync::oneshot::channel();
        let service = Arc::clone(&host.service);
        std::thread::spawn(move || {
            service.recover_storage_now();
            let _ = done.send(service.broker().mode());
        });
        let mode = tokio::time::timeout(
            common::LIVENESS_DEADLINE.saturating_sub(started.elapsed()),
            finished,
        )
        .await
        .unwrap_or_else(|_| {
            panic!(
                "the recovery pass did not return in {:?}",
                started.elapsed()
            )
        })
        .expect("the recovery pass ended without finishing");
        if mode == kr_protocol::gateway::GatewayMode::Normal {
            return;
        }
        assert!(
            started.elapsed() < common::LIVENESS_DEADLINE,
            "with nothing owed, rich work is back: the gateway is still {mode} after {:?}",
            started.elapsed()
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// Whether the store refused a request.
fn refused_by_the_store(outcome: &Outcome) -> bool {
    matches!(outcome, Outcome::Error(error) if error.code == ErrorCode::StorageUnavailable)
}

/// The receipt an action has, or none when the host never admitted it.
///
/// A read the store refuses is asked again once the host has recovered, inside the caller's
/// deadline ([`send_until_decided`]).
async fn receipt_if_admitted<C: Codec>(
    client: &mut Client<C>,
    host: &Host,
    action_id: ActionId,
) -> Option<kr_protocol::receipt::Receipt> {
    loop {
        client
            .send(&ControlFrame::Request(Request {
                request_id: RequestId::new(901),
                method: Method::ActionRead.into(),
                method_version: MethodVersion::V1,
                params: ParamsValue::from_typed(&kr_protocol::receipt::ActionReadParams {
                    action_id,
                    session_id: None,
                })
                .expect("encodes"),
            }))
            .await
            .expect("writes the request");
        let outcome = loop {
            match client.recv().await.expect("the worker answers") {
                ControlFrame::Response(response) => break response.outcome,
                ControlFrame::Notification(_) | ControlFrame::Event(_) => {}
                other => panic!("the worker answered {other:?}"),
            }
        };
        match outcome {
            Outcome::Ok(value) => {
                let result: kr_protocol::receipt::ActionReadResult =
                    value.to_typed().expect("the result decodes");
                return Some(result.receipt);
            }
            Outcome::Error(error)
                if error.code == ErrorCode::InvalidArgument
                    && error.message.starts_with("no receipt for action") =>
            {
                return None;
            }
            other if refused_by_the_store(&other) => until_rich_work_is_back(host).await,
            other => panic!("the receipt is readable or absent: {other:?}"),
        }
    }
}

/// Sends the request `build` makes, and returns what the host answered and the action it was.
///
/// A store can refuse a write on a loaded machine. The journal is then faulted until the host's own
/// maintenance writes the gap that explains it, and a request is refused for that before the host
/// admits it, with no receipt. That says nothing of what a case asks the host to decide, so the
/// host recovers and the request is sent again under a new action, as a client sends it again. An
/// action the host admitted before the store refused it is a result and is returned as it is.
///
/// One deadline, the suite's hung-test bound, covers the sends, the reads of receipts and the
/// recoveries together; a store that refuses every request fails the case at it with the last
/// outcome.
async fn send_until_decided<C: Codec>(
    client: &mut Client<C>,
    host: &Host,
    mut build: impl FnMut(&Client<C>) -> MutationRequest,
) -> (Outcome, ActionId) {
    let mut last = None;
    let decided = tokio::time::timeout(LIVENESS_DEADLINE, async {
        loop {
            let mutation = build(client);
            let action_id = mutation.action_id;
            let outcome = send(client, mutation).await;
            if !refused_by_the_store(&outcome) {
                return (outcome, action_id);
            }
            last = Some(outcome.clone());
            if receipt_if_admitted(client, host, action_id).await.is_some() {
                return (outcome, action_id);
            }
            until_rich_work_is_back(host).await;
        }
    })
    .await;
    decided.unwrap_or_else(|_| {
        panic!("the host decided nothing in {LIVENESS_DEADLINE:?}: the last answer was {last:?}")
    })
}

/// Registers the instance every test here acts on, with the capability a prompt needs.
fn register(host: &Host, dispatch: Option<Arc<dyn UpstreamDispatch>>) {
    register_launched_as(
        host,
        dispatch,
        ProcessStartIdentity::new(41, ProcessStartSource::MacosProcBsdInfo, 900),
    );
}

/// As [`register`], for an agent the worker launched as `process`: a helper that is `process`, or
/// below it, is placed under the agent's instance.
fn register_launched_as(
    host: &Host,
    dispatch: Option<Arc<dyn UpstreamDispatch>>,
    process: ProcessStartIdentity,
) {
    until_the_journal_is_healthy(host);
    let broker = host.service.broker();
    broker
        .register_instance(
            instance(),
            IntegrationMode::Gateway,
            None,
            Some(ManagedProcess::new(
                instance(),
                process.clone(),
                TransportHandle {
                    transport: BrokerTransport::PrivateSocket,
                    application_instance_id: instance(),
                    executable_digest: Digest256::from_bytes([3; 32]),
                    process,
                },
                Credential::from_bytes([9; 32]),
                TimestampMs::new(1),
            )),
        )
        .expect("the instance is registered");
    broker
        .bind_descriptor(
            binding(),
            instance(),
            PluginId::new("kalareach.codex").expect("valid"),
            PublisherId::new("kalareach").expect("valid"),
            Digest256::from_bytes([5; 32]),
            BrokerGrants::granted([BrokerGrant::UpstreamAction]),
            None,
            TimestampMs::new(1),
        )
        .expect("the binding is recorded");
    broker
        .record_capability(kr_protocol::broker::InstanceCapabilityRecord {
            capability_id: capability("agent.prompt"),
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
        .expect("the capability is recorded");
    if let Some(dispatch) = dispatch {
        broker
            .bind_dispatch(instance(), dispatch)
            .expect("the transport is bound");
    }
}

async fn cli(host: &Host) -> LocalClient {
    LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects")
}

use kr_protocol::local::LocalClientKind;

/// A connection a process bridge's helper made, which is the one kind that is sent a keepalive
/// on a clock.
async fn bridged(host: &Host) -> LocalClient {
    LocalClient::connect_for_bridge(
        &host.endpoint,
        build(),
        kr_protocol::local::BridgeOrigin {
            environment_id: host.environment_id,
            ingress: kr_protocol::actor::ActorIngress::LocalIpc,
            clipboard_writes: true,
        },
    )
    .await
    .expect("connects")
}

fn prompt_mutation(client: &LocalClient, host: &Host, request_id: u64) -> MutationRequest {
    MutationRequest {
        request_id: RequestId::new(request_id),
        method: Method::AgentPromptSubmit.into(),
        method_version: MethodVersion::V1,
        action_id: ActionId::new(kr_ipc::new_uuid()),
        grant_id: Nullable::null(),
        target: ActionTarget {
            environment_id: host.environment_id,
            session_id: Nullable::some(host.session_id),
            session_epoch: Nullable::some(SessionEpoch::V1),
            application_instance_id: Nullable::some(instance()),
            agent_binding_revision: Nullable::some(AgentBindingRevision::new(1)),
        },
        expected: ParamsValue::empty(),
        action_window_id: client.action_window().action_window_id.clone(),
        requested_ttl_ms: DurationMs::new(60_000),
        params: ParamsValue::from_typed(&AgentPromptParams {
            target: AgentMutationTarget {
                subject: subject(host.session_id, instance()),
                binding_revision: AgentBindingRevision::new(1),
            },
            draft_id: Nullable::null(),
            text: Nullable::some(PromptText::new("hello").expect("valid")),
        })
        .expect("encodes"),
    }
}

async fn send(client: &mut Client<impl Codec>, mutation: MutationRequest) -> Outcome {
    write_mutation(client, mutation).await;
    outcome_of(client).await
}

/// Writes `mutation` and does not wait for its answer, which [`outcome_of`] reads.
async fn write_mutation(client: &mut Client<impl Codec>, mutation: MutationRequest) {
    client
        .send(&ControlFrame::Mutation(Box::new(mutation)))
        .await
        .expect("writes the mutation");
}

/// What the worker answers the mutation that was written last.
async fn outcome_of(client: &mut Client<impl Codec>) -> Outcome {
    loop {
        match client.recv().await.expect("the worker answers") {
            ControlFrame::Response(response) => return response.outcome,
            ControlFrame::Notification(_) | ControlFrame::Event(_) => {}
            other => panic!("the worker answered {other:?}"),
        }
    }
}

/// The receipt an action has, read from the worker this client is connected to.
///
/// The worker refuses a receipt read with the code for an unavailable store (`STORAGE_UNAVAILABLE`)
/// when it cannot take its session within the take's bound, when its store does not answer within
/// the store's bound, and when the store faults; a store fault also marks the journal as faulted,
/// and a later mutation of the case meets that fault. Every one of these refusals is asked again
/// ([`until_not_refused_as_transient`]) until the suite's hung-test bound.
async fn receipt(
    client: &mut Client<impl Codec>,
    action_id: ActionId,
) -> kr_protocol::receipt::Receipt {
    receipt_by(
        client,
        action_id,
        tokio::time::Instant::now() + LIVENESS_DEADLINE,
    )
    .await
}

/// As [`receipt`], for a caller that has a deadline of its own to keep: no ask starts after
/// `deadline`, and a read that is not answered by it fails the wait.
async fn receipt_by(
    client: &mut Client<impl Codec>,
    action_id: ActionId,
    deadline: tokio::time::Instant,
) -> kr_protocol::receipt::Receipt {
    let outcome = until_not_refused_as_transient("the receipt read", deadline, async || {
        receipt_answer(client, action_id).await
    })
    .await;
    let Outcome::Ok(value) = outcome else {
        panic!("the receipt is readable: {outcome:?}");
    };
    let result: kr_protocol::receipt::ActionReadResult =
        value.to_typed().expect("the result decodes");
    result.receipt
}

/// What the worker answers one read of an action's receipt.
async fn receipt_answer(client: &mut Client<impl Codec>, action_id: ActionId) -> Outcome {
    client
        .send(&ControlFrame::Request(Request {
            request_id: RequestId::new(900),
            method: Method::ActionRead.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(&kr_protocol::receipt::ActionReadParams {
                action_id,
                session_id: None,
            })
            .expect("encodes"),
        }))
        .await
        .expect("writes the request");
    loop {
        match client.recv().await.expect("the worker answers") {
            ControlFrame::Response(response) => return response.outcome,
            ControlFrame::Notification(_) | ControlFrame::Event(_) => {}
            other => panic!("the worker answered {other:?}"),
        }
    }
}

/// Where the pause between two asks starts. It doubles up to [`TRANSIENT_PAUSE_CEILING`].
const TRANSIENT_PAUSE_FIRST: std::time::Duration = std::time::Duration::from_millis(20);

/// The longest pause between two asks.
const TRANSIENT_PAUSE_CEILING: std::time::Duration = std::time::Duration::from_millis(250);

/// A span of refusals above this is offered to the log even when the read was answered in the end.
/// The line is a record that can be lost, since the writer may drop it, and not evidence that no
/// longer span came.
const TRANSIENT_SPAN_SHOWN: std::time::Duration = std::time::Duration::from_secs(1);

/// Asks `read` again while the worker's only answer is `STORAGE_UNAVAILABLE`, and returns the first
/// other answer.
///
/// The protocol puts that code under `Transient`: an idempotent read may be asked again for it,
/// under a backoff with jitter (`RetryCategory::Transient`). Every refusal of the read with this
/// code is asked again, whatever caused it: the take's bound, the store's bound or a store fault.
/// The pause between two asks is drawn from the upper half of a ceiling that doubles from 20 ms to
/// 250 ms, so it is 10 ms to 250 ms, and it is cut short where it would end after the deadline.
/// Any other answer, an error that is not this one included, is returned at once and is the
/// caller's to judge.
///
/// `deadline` is a point on the runtime's clock that holds for each ask and each pause, not a time
/// left that is worked out first and started later. It is the suite's hung-test bound or a bound
/// the caller keeps. No ask starts once it has come, an ask not answered by it is given up there,
/// no pause ends after it, and an answer that comes after it does not pass. The wait then fails,
/// and its text gives the count of the refusals, the span they covered and what the last one said.
/// A read that is answered after a span of refusals above [`TRANSIENT_SPAN_SHOWN`] offers one line
/// with the same to the log.
///
/// A read is given up only where it yields: a timeout cancels a future at its next await and
/// cannot stop a read that blocks its thread. The answer of such a read is judged late once it
/// returns, and the deadline then holds for no more than that.
async fn until_not_refused_as_transient(
    what: &str,
    deadline: tokio::time::Instant,
    read: impl AsyncFnMut() -> Outcome,
) -> Outcome {
    match try_until_not_refused_as_transient(what, deadline, read).await {
        Ok(outcome) => outcome,
        Err(failure) => panic!("{failure}"),
    }
}

/// [`until_not_refused_as_transient`] with its failure returned as text, so that a case can judge
/// the failure itself.
async fn try_until_not_refused_as_transient(
    what: &str,
    deadline: tokio::time::Instant,
    mut read: impl AsyncFnMut() -> Outcome,
) -> Result<Outcome, String> {
    use std::hash::BuildHasher;

    let mut refusals = 0_u32;
    let mut first_ask: Option<tokio::time::Instant> = None;
    let mut last_refusal = String::from("none");
    let mut ceiling = TRANSIENT_PAUSE_FIRST;
    loop {
        // No ask starts once the deadline has come, the first one included.
        if tokio::time::Instant::now() >= deadline {
            return Err(format!(
                "{what}: the deadline came before the read was asked ({})",
                account_of_refusals(refusals, first_ask, &last_refusal)
            ));
        }
        let asked = tokio::time::Instant::now();
        // An ask that is not answered by the deadline is given up there. The timer is set to the
        // deadline itself, so a delay before it is set cannot move the point it ends at.
        let Ok(outcome) = tokio::time::timeout_at(deadline, read()).await else {
            return Err(format!(
                "{what}: no answer came by the deadline ({})",
                account_of_refusals(refusals, first_ask, &last_refusal)
            ));
        };
        if !refused_by_the_store(&outcome) {
            // An answer that comes after the deadline does not pass, whatever it says.
            if tokio::time::Instant::now() >= deadline {
                return Err(format!(
                    "{what}: the answer came after the deadline ({})",
                    account_of_refusals(refusals, first_ask, &last_refusal)
                ));
            }
            if let Some(first) = first_ask
                && first.elapsed() > TRANSIENT_SPAN_SHOWN
            {
                // Offered to the process's own standard error, which a passing case's output
                // capture does not hold back. The writer may drop the line, so it is a record that
                // can be lost. The test thread's name is the case's name.
                let thread = std::thread::current();
                kr_worker::diagnostics::tell(format_args!(
                    "{what} in {}: the worker refused {refusals} asks as transient over {:?} \
                     before it answered; the last refusal said: {last_refusal}",
                    thread.name().unwrap_or("a thread with no name"),
                    first.elapsed()
                ));
            }
            return Ok(outcome);
        }
        refusals += 1;
        first_ask.get_or_insert(asked);
        if let Outcome::Error(error) = &outcome {
            last_refusal.clone_from(&error.message);
        }
        let half = ceiling / 2;
        let jitter = std::time::Duration::from_nanos(
            std::collections::hash_map::RandomState::new().hash_one(refusals)
                % u64::try_from(half.as_nanos()).expect("a pause fits"),
        );
        let pause = half + jitter;
        // The pause is counted from the time the answer came, not from the time that was left
        // before the read, and it ends no later than the deadline.
        tokio::time::sleep_until((tokio::time::Instant::now() + pause).min(deadline)).await;
        ceiling = (ceiling * 2).min(TRANSIENT_PAUSE_CEILING);
    }
}

/// What a wait says of the refusals it has met: how many, over what span, and what the last one
/// said.
fn account_of_refusals(
    refusals: u32,
    first_ask: Option<tokio::time::Instant>,
    last_refusal: &str,
) -> String {
    format!(
        "refused as transient {refusals} times over {:?}, the last time with: {last_refusal}",
        first_ask.map_or(std::time::Duration::ZERO, |first| first.elapsed())
    )
}

/// KR-REQ-12.06: a mutation with no upstream to reach is refused with a receipt that says it was
/// refused, not one that says nobody can tell.
#[tokio::test(flavor = "multi_thread")]
async fn kr_req_12_06_a_mutation_with_no_upstream_is_refused_before_its_marker() {
    let host = host().await;
    register(&host, None);
    let mut client = cli(&host).await;
    let mutation = prompt_mutation(&client, &host, 11);
    let action_id = mutation.action_id;
    let outcome = send(&mut client, mutation).await;
    let Outcome::Error(error) = outcome else {
        panic!("a prompt with no transport is refused: {outcome:?}");
    };
    assert_eq!(error.code, ErrorCode::UnsupportedCapability);
    let receipt = receipt(&mut client, action_id).await;
    assert_eq!(
        receipt.state,
        ReceiptState::Rejected,
        "a refusal this host can decide is a rejection rather than an outcome nobody can \
         establish"
    );
}

/// A worker that cannot take its session within the read's bound refuses the read as transient, and
/// the protocol lets an idempotent read ask again. The thread of the first read stands before the
/// take, as one does that a loaded host starts late, so the worker's own refusal is the answer to
/// it; the next read is made by a thread that is not held and gives the receipt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_receipt_read_the_worker_refuses_as_transient_is_asked_again() {
    let host = host().await;
    register(&host, None);
    let mut client = cli(&host).await;
    let mutation = prompt_mutation(&client, &host, 11);
    let action_id = mutation.action_id;
    let outcome = send(&mut client, mutation).await;
    assert!(
        matches!(outcome, Outcome::Error(_)),
        "a prompt with no transport is refused: {outcome:?}"
    );

    let (thread_reached, let_the_thread_go) = host.service.pause_receipt_before_the_take();
    let read = receipt(&mut client, action_id).await;
    tokio::time::timeout(common::LIVENESS_DEADLINE, thread_reached)
        .await
        .expect("the first read's thread was held before its take")
        .expect("the stop was not dropped");
    assert_eq!(
        read.state,
        ReceiptState::Rejected,
        "the read that followed the refusal gave the receipt"
    );
    let _ = let_the_thread_go.send(());
    // The held thread takes the session once it is let go and ends: none is left reading.
    let began = std::time::Instant::now();
    while host.service.receipt_threads_alive() != 0 {
        assert!(
            began.elapsed() < common::LIVENESS_DEADLINE,
            "the held read's thread was still alive after it was let go"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

/// Only the worker's transient refusal is asked again. A read that the worker answers with another
/// error, here that no receipt exists for the action, is the answer of the ask that got it, and the
/// case that reads it judges it. The worker may refuse an earlier ask as transient under load, and
/// that ask is asked again; what the helper must not do is ask again after the worker has answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_receipt_read_the_worker_answers_with_another_error_is_not_asked_again() {
    let host = host().await;
    register(&host, None);
    let mut client = cli(&host).await;
    let action_id = ActionId::new(kr_ipc::new_uuid());
    let mut answered = false;
    let outcome = until_not_refused_as_transient(
        "the receipt read",
        tokio::time::Instant::now() + common::LIVENESS_DEADLINE,
        async || {
            assert!(
                !answered,
                "the read was asked again after the worker answered it"
            );
            let outcome = receipt_answer(&mut client, action_id).await;
            // Matched on the code here and not through the helper's own test of a refusal, so the
            // case does not share the predicate it checks.
            answered = !matches!(
                &outcome,
                Outcome::Error(error) if error.code == ErrorCode::StorageUnavailable
            );
            outcome
        },
    )
    .await;
    let Outcome::Error(error) = outcome else {
        panic!("an action nobody made has no receipt: {outcome:?}");
    };
    assert_eq!(error.code, ErrorCode::InvalidArgument);
    assert!(
        error.message.starts_with("no receipt for action"),
        "{}",
        error.message
    );
}

/// What a read that the worker answers, with an error that is not the transient refusal, gives the
/// wait for the cases of the helper below.
fn an_answer() -> Outcome {
    Outcome::Error(kr_protocol::error::ProtocolError::new(
        ErrorCode::InvalidArgument,
        "an answer",
    ))
}

/// The wait for a read the worker may refuse as transient keeps its deadline: a deadline that has
/// come starts no ask. The read here would answer at once, so an ask that was made shows.
#[tokio::test]
async fn a_read_is_not_asked_once_its_deadline_has_come() {
    let mut asks = 0_u32;
    let outcome =
        try_until_not_refused_as_transient("the probe", tokio::time::Instant::now(), async || {
            asks += 1;
            an_answer()
        })
        .await;
    assert_eq!(asks, 0, "a read was asked after its deadline had come");
    let Err(failure) = outcome else {
        panic!("a wait whose deadline had come ended with an answer: {outcome:?}");
    };
    assert!(
        failure.starts_with("the probe: the deadline came before the read was asked"),
        "{failure}"
    );
}

/// A read that is not answered by the deadline is given up there, not waited for: the first ask is
/// refused as transient and the second would answer long after the deadline, which is one second
/// ahead here. The runtime's clock is paused, so it moves only when every task waits and the case
/// waits for no real time: a loaded host cannot move the deadline across the case. The failure says
/// how many refusals came, over what span, and what the last one said.
#[tokio::test(start_paused = true)]
async fn a_read_that_is_not_answered_by_its_deadline_is_given_up_there() {
    let mut asks = 0_u32;
    let mut run_to_its_end = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
    let outcome = try_until_not_refused_as_transient("the probe", deadline, async || {
        asks += 1;
        if asks == 1 {
            return Outcome::Error(kr_protocol::error::ProtocolError::new(
                ErrorCode::StorageUnavailable,
                "the probe's session did not answer",
            ));
        }
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        run_to_its_end = true;
        an_answer()
    })
    .await;
    assert!(
        !run_to_its_end,
        "the read that was not answered was left to run past its deadline"
    );
    let Err(failure) = outcome else {
        panic!("a read answered after its deadline ended the wait with its answer: {outcome:?}");
    };
    assert!(
        failure.starts_with("the probe: no answer came by the deadline"),
        "{failure}"
    );
    assert!(
        failure.contains("refused as transient 1 times"),
        "{failure}"
    );
    assert!(
        !failure.contains("times over 0ns"),
        "the span the refusals covered is counted: {failure}"
    );
    assert!(
        failure.contains("the probe's session did not answer"),
        "{failure}"
    );
}

/// An answer that comes after the deadline does not pass, whatever it says. The runtime's clock is
/// paused and the read moves it to 0.7 s, past the deadline at 0.5 s, and then answers. A timeout
/// polls its future before its timer, so an answer that is ready when the timer has expired is the
/// wait's to judge, and it is late. The clock is the case's own, so no host delay can change which
/// of the two comes first.
#[tokio::test(start_paused = true)]
async fn an_answer_that_comes_after_its_deadline_does_not_pass() {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(500);
    let outcome = try_until_not_refused_as_transient("the probe", deadline, async || {
        tokio::time::advance(std::time::Duration::from_millis(700)).await;
        an_answer()
    })
    .await;
    let Err(failure) = outcome else {
        panic!("an answer that came after its deadline passed: {outcome:?}");
    };
    assert!(
        failure.starts_with("the probe: the answer came after the deadline"),
        "{failure}"
    );
}

/// A transient answer that uses up the time that is left is not followed by a pause that goes past
/// the deadline: the pause ends there and the wait fails there. The read takes 99 ms of the 100 ms
/// that are left and is refused as transient. The first pause is 10 to 20 ms, so a pause counted
/// from the time that was left before the read ends 9 to 19 ms past the deadline. The clock is the
/// runtime's own and paused, so the case waits for no real time and no host delay moves it.
#[tokio::test(start_paused = true)]
async fn a_transient_answer_that_uses_the_time_left_is_not_followed_by_a_pause_past_the_deadline() {
    let mut asks = 0_u32;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(100);
    let outcome = try_until_not_refused_as_transient("the probe", deadline, async || {
        asks += 1;
        tokio::time::sleep(std::time::Duration::from_millis(99)).await;
        Outcome::Error(kr_protocol::error::ProtocolError::new(
            ErrorCode::StorageUnavailable,
            "the probe's session did not answer",
        ))
    })
    .await;
    let ended = tokio::time::Instant::now();
    assert_eq!(asks, 1, "a read was asked again after its deadline");
    let Err(failure) = outcome else {
        panic!("a wait that had no time left ended with an answer: {outcome:?}");
    };
    assert!(
        failure.starts_with("the probe: the deadline came before the read was asked"),
        "{failure}"
    );
    let past = ended.saturating_duration_since(deadline);
    assert!(
        past < std::time::Duration::from_millis(5),
        "the wait went on {past:?} past its deadline"
    );
}

/// KR-REQ-14.11: a prompt that names a draft is refused on the worker's own socket and is taken only
/// from the control daemon, which records where the draft's attachments go before it forwards the
/// prompt. A prompt that carries its text inline is not held to that.
#[tokio::test(flavor = "multi_thread")]
async fn kr_req_14_11_a_prompt_naming_a_draft_is_refused_on_the_workers_own_socket() {
    let host = host().await;
    register(&host, None);
    let mut client = cli(&host).await;

    let mut mutation = prompt_mutation(&client, &host, 21);
    mutation.params = ParamsValue::from_typed(&AgentPromptParams {
        target: AgentMutationTarget {
            subject: subject(host.session_id, instance()),
            binding_revision: AgentBindingRevision::new(1),
        },
        draft_id: Nullable::some(DraftId::new(kr_ipc::new_uuid())),
        text: Nullable::null(),
    })
    .expect("encodes");
    let mut forwarded = mutation.clone();
    forwarded.action_id = ActionId::new(kr_ipc::new_uuid());
    let Outcome::Error(error) = send(&mut client, mutation).await else {
        panic!("a prompt naming a draft is refused on the worker's own socket");
    };
    assert_eq!(error.code, ErrorCode::PermissionDenied);

    // The same prompt from the control daemon is decided on its merits, which here is that this
    // worker has no upstream to send it to.
    let mut daemon = daemon(&host).await;
    forwarded.expected = revision_precondition(7);
    let error = forward_as_device(&mut daemon, &forwarded, &[])
        .await
        .expect_err("a worker with no upstream refuses the prompt");
    assert_eq!(error.code, ErrorCode::UnsupportedCapability);

    // The same prompt with its text inline is decided on its merits: this worker has no upstream.
    let inline = prompt_mutation(&client, &host, 22);
    let Outcome::Error(error) = send(&mut client, inline).await else {
        panic!("a prompt with no transport is refused");
    };
    assert_eq!(error.code, ErrorCode::UnsupportedCapability);
}

/// KR-REQ-12.06: a prompt that names a draft is held to the instance's binding as one that carries
/// its text is. A binding that moved after the prompt was prepared is `STALE_SESSION`, an instance
/// whose rich mutations are suspended is `DRAFT_CONFLICT`, and neither reaches the upstream; the
/// same prompt at the binding's revision is carried.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_06_a_prompt_naming_a_draft_is_held_to_the_instances_binding() {
    for (cause, expected) in [
        ("a moved binding", Some(ErrorCode::StaleSession)),
        ("a suspended instance", Some(ErrorCode::DraftConflict)),
        ("neither", None),
    ] {
        let host = host().await;
        let upstream = Arc::new(CountingUpstream::default());
        register(
            &host,
            Some(Arc::clone(&upstream) as Arc<dyn UpstreamDispatch>),
        );
        let client = cli(&host).await;
        let mut daemon = daemon(&host).await;
        let mut mutation = prompt_mutation(&client, &host, 31);
        mutation.expected = revision_precondition(7);
        mutation.params = ParamsValue::from_typed(&AgentPromptParams {
            target: AgentMutationTarget {
                subject: subject(host.session_id, instance()),
                binding_revision: AgentBindingRevision::new(1),
            },
            draft_id: Nullable::some(DraftId::new(kr_ipc::new_uuid())),
            text: Nullable::null(),
        })
        .expect("encodes");
        match cause {
            "a moved binding" => {
                host.service
                    .broker()
                    .advance_binding(
                        instance(),
                        Some(kr_protocol::ids::AgentThreadId::new("thread-2").expect("a thread")),
                        TimestampMs::new(5),
                    )
                    .expect("the binding moves");
            }
            "a suspended instance" => host
                .service
                .broker()
                .suspend_rich_mutations(instance(), "a frame the table does not classify arrived")
                .expect("the instance is held"),
            _ => {}
        }
        let answer = forward_as_device(&mut daemon, &mutation, &[]).await;
        match expected {
            Some(code) => {
                let error = answer.expect_err(cause);
                assert_eq!(error.code, code, "{cause}");
                assert_eq!(
                    upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
                    0,
                    "{cause}: nothing reached the upstream"
                );
            }
            None => {
                answer.expect("a prompt at the binding's revision is carried");
                assert_eq!(
                    upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
                    1,
                    "and reaches the upstream"
                );
            }
        }
    }
}

/// KR-REQ-14.11: a prompt the control daemon forwards for a local caller with no lifetime left is
/// answered only from a receipt the worker holds, which is how the daemon learns whether a draft
/// the prompt names was recorded for an earlier attempt: the receipt as it stands for the same
/// payload, `ID_CONFLICT` for the action identifier used with another, and a refusal that keeps
/// nothing where the worker holds none.
#[tokio::test(flavor = "multi_thread")]
async fn kr_req_14_11_a_prompt_with_no_lifetime_is_answered_only_from_a_receipt() {
    let host = host().await;
    register(&host, None);
    let client = cli(&host).await;
    let mut daemon = daemon(&host).await;
    let owner = kr_protocol::actor::ActorEnvelope {
        actor_id: kr_protocol::ids::ActorId::new("local:a-test-owner").expect("an actor"),
        ingress: kr_protocol::actor::ActorIngress::LocalIpc,
        device_id: Nullable::null(),
        grant_id: Nullable::null(),
        grant_revision: Nullable::null(),
        controller_generation: ControllerGeneration::new(1),
        connection_id: kr_protocol::ids::ConnectionId::new(Uuid::from_bytes([6; 16])),
    };
    let mutation = prompt_mutation(&client, &host, 23);
    let mut another = prompt_mutation(&client, &host, 24);
    another.action_id = mutation.action_id;
    another.params = ParamsValue::from_typed(&AgentPromptParams {
        target: AgentMutationTarget {
            subject: subject(host.session_id, instance()),
            binding_revision: AgentBindingRevision::new(1),
        },
        draft_id: Nullable::null(),
        text: Nullable::some(PromptText::new("something else").expect("valid")),
    })
    .expect("encodes");

    let mut forward = async |mutation: &MutationRequest, lifetime_ms: u64| {
        let deadline = if lifetime_ms == 0 {
            0
        } else {
            kr_ipc::clock::boot_elapsed_ms() + lifetime_ms
        };
        daemon
            .forward(
                mutation,
                &owner,
                &kr_protocol::scalars::CanonicalSet::new(),
                kr_protocol::scalars::U64::new(deadline),
                None,
            )
            .await
            .expect("the forward reaches the worker")
    };

    let unheld = forward(&mutation, 0).await.expect_err("no receipt is held");
    assert_eq!(unheld.code, ErrorCode::PermissionDenied);
    let sent = forward(&mutation, 30_000)
        .await
        .expect_err("a worker with no upstream refuses the prompt");
    assert_eq!(sent.code, ErrorCode::UnsupportedCapability);

    let held = forward(&mutation, 0)
        .await
        .expect("the receipt the refusal left answers");
    let held: kr_protocol::receipt::ReceiptResponse = held.to_typed().expect("a receipt");
    assert_eq!(held.receipt.action_id, mutation.action_id);
    let reused = forward(&another, 0)
        .await
        .expect_err("the identifier belongs to another payload");
    assert_eq!(reused.code, ErrorCode::IdConflict);
}

/// What two prompts sent through the worker to a [`RendezvousUpstream`] came to.
#[derive(Debug)]
struct TwoPrompts {
    /// Whether the session boundary could be taken while each transmission was being made, in the
    /// order the transmissions began.
    boundary_free: Vec<bool>,
    /// Whether the second prompt was transmitted while the first was with its upstream, once the
    /// first prompt's answer was given.
    second_during_first: Option<bool>,
    /// What each prompt was answered with, the first prompt's first.
    answers: [Outcome; 2],
    /// How many prompts reached the upstream.
    carried: usize,
}

impl TwoPrompts {
    fn both_applied(&self) -> bool {
        self.answers
            .iter()
            .all(|answer| matches!(answer, Outcome::Ok(_)))
    }
}

/// Sends two prompts through the worker to a [`RendezvousUpstream`], the second once the first has
/// been transmitted, and returns what came of them.
///
/// Its own waits are three liveness bounds, so they outlast every wait of the transport's own: at
/// most two waits of `patience` in the check, or the negative control's bounded wait for the
/// boundary and two short ones. A worker that holds the boundary across a transmission is then
/// reported by the check rather than by one of these waits running out.
async fn two_prompts(patience: std::time::Duration, keeps_the_boundary: bool) -> TwoPrompts {
    let outlasting = LIVENESS_DEADLINE * 3;
    let host = host().await;
    let upstream = Arc::new(RendezvousUpstream::new(
        Arc::clone(host.service.runtime()),
        patience,
        keeps_the_boundary,
    ));
    register(
        &host,
        Some(Arc::clone(&upstream) as Arc<dyn UpstreamDispatch>),
    );

    // Both clients are connected first, so what they wait for is each other and not a handshake.
    let mut first = cli(&host).await;
    let mut second = cli(&host).await;
    let one = prompt_mutation(&first, &host, 12);
    let two = prompt_mutation(&second, &host, 13);

    let answered_first =
        tokio::spawn(async move { tokio::time::timeout(outlasting, send(&mut first, one)).await });
    // The second prompt goes once the first has been transmitted, so it arrives while the first
    // is with its upstream rather than before it got there.
    tokio::time::timeout(outlasting, upstream.first_transmitted.notified())
        .await
        .expect("the first prompt was transmitted");
    let answered_second = tokio::time::timeout(outlasting, send(&mut second, two))
        .await
        .expect("the second prompt was answered");
    let answered_first = answered_first
        .await
        .expect("the first prompt's task finishes")
        .expect("the first prompt was answered");
    let (boundary_free, second_during_first) = upstream.seen();
    TwoPrompts {
        boundary_free,
        second_during_first,
        answers: [answered_first, answered_second],
        carried: upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
    }
}

/// An admitted operation leaves the session boundary before its bytes go, so two of them overlap
/// instead of queueing behind one another. The case shows the order of two prompts only: it does not
/// show which instance, session or turn an observation is recorded under, nor which thread a
/// selection binds.
///
/// What is checked is an order, not a duration. At each transmission the transport takes the
/// session boundary from another thread, which it can do only if the worker left the boundary
/// before it transmitted: terminal ingestion needs the same mutex, so a slow upstream would
/// otherwise stop a person typing. And the first prompt's upstream answers only once a second
/// prompt has been transmitted. That second prompt is sent after the first has gone, and it can be
/// admitted and transmitted while the first is still with its upstream only if neither the
/// session boundary nor the dispatch barrier is held for the length of a transmission. The waits
/// are liveness bounds; a host of any speed passes or fails this the same way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_admitted_operation_leaves_the_session_boundary_before_it_transmits() {
    let seen = two_prompts(LIVENESS_DEADLINE, false).await;
    assert_eq!(
        seen.boundary_free,
        [true, true],
        "the session boundary was free while each prompt was being transmitted: {seen:?}"
    );
    assert_eq!(
        seen.second_during_first,
        Some(true),
        "the second prompt was admitted and transmitted while the first was with its upstream: \
         {seen:?}"
    );
    assert!(seen.both_applied(), "both prompts were applied: {seen:?}");
    assert_eq!(seen.carried, 2, "both prompts reached the upstream");
}

/// The check above against a transport that takes the session boundary as it transmits the first
/// prompt, and keeps it until that prompt is answered: what a transmission made inside the
/// boundary looks like from outside the worker. Both halves of the check see it. The boundary
/// could not be taken during that transmission, and the second prompt could not be admitted until
/// the first had been answered.
///
/// Neither result depends on the wait it comes from. The boundary is kept until the first prompt
/// is answered, and that answer is given only after both waits have ended, so nothing either wait
/// looks for can happen however long it lasts. That is why a second is enough here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_transmission_that_keeps_the_session_boundary_fails_the_same_check() {
    let seen = two_prompts(std::time::Duration::from_secs(1), true).await;
    assert_eq!(
        seen.boundary_free.first(),
        Some(&false),
        "the boundary could not be taken during the first transmission: {seen:?}"
    );
    assert_eq!(
        seen.second_during_first,
        Some(false),
        "the second prompt was not transmitted while the first was with its upstream: {seen:?}"
    );
    assert!(
        seen.both_applied(),
        "both prompts were applied once the boundary was given back: {seen:?}"
    );
    assert_eq!(seen.carried, 2, "both prompts reached the upstream");
}

/// A transport that makes the receipt journal unwritable while the operation is being admitted.
///
/// It takes the journal's own write lock from a second connection, which is what a journal that
/// has stopped accepting writes looks like from inside this host: the admission has been taken and
/// the dispatch marker cannot be committed.
#[derive(Debug)]
struct JournalHoldingUpstream {
    journal: std::path::PathBuf,
    held: std::sync::Mutex<Option<rusqlite::Connection>>,
    carried: std::sync::atomic::AtomicUsize,
}

impl JournalHoldingUpstream {
    fn release(&self) {
        drop(
            self.held
                .lock()
                .expect("the lock record is not poisoned")
                .take(),
        );
    }
}

impl UpstreamDispatch for JournalHoldingUpstream {
    fn admit(&self, _request: &UpstreamRequest) -> Result<(), BrokerError> {
        let connection = rusqlite::Connection::open(&self.journal).expect("the journal opens");
        connection
            .execute_batch("BEGIN IMMEDIATE;")
            .expect("the write lock is taken");
        *self.held.lock().expect("the lock record is not poisoned") = Some(connection);
        Ok(())
    }

    fn submit(&self, request: &UpstreamRequest) -> Result<PendingTransmission, BrokerError> {
        self.carried
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(PendingTransmission::settled(Ok(UpstreamOutcome {
            upstream_request_id: None,
            turn_id: request.turn_id.clone(),
            provenance: kr_protocol::broker::ActionProvenance::UpstreamTypedRpc,
        })))
    }
}

/// Section 9 and KR-REQ-12.06: a dispatch marker this host could not write leaves nothing
/// executable behind it.
///
/// The admission is taken before the marker, so the window this closes is the one between them.
/// The journal stops accepting writes inside it: the marker fails, the admission is given up, and
/// nothing reaches the upstream. What the caller is told is a storage failure, and the receipt does
/// not say the prompt was applied.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_06_a_marker_that_could_not_be_written_leaves_nothing_to_transmit() {
    let host = host().await;
    let upstream = Arc::new(JournalHoldingUpstream {
        journal: host.journal_path.clone(),
        held: std::sync::Mutex::new(None),
        carried: std::sync::atomic::AtomicUsize::new(0),
    });
    register(
        &host,
        Some(Arc::clone(&upstream) as Arc<dyn UpstreamDispatch>),
    );
    let mut client = cli(&host).await;
    let mutation = prompt_mutation(&client, &host, 14);
    let action_id = mutation.action_id;

    let outcome = send(&mut client, mutation).await;
    let Outcome::Error(error) = outcome else {
        panic!("a marker that could not be written is not an applied prompt: {outcome:?}");
    };
    assert_eq!(error.code, ErrorCode::StorageUnavailable);
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the admission was given up, so nothing carried the operation"
    );

    // Storage comes back, and what the receipt says is that the intent was committed and no
    // dispatch marker was ever written for it.
    upstream.release();
    let receipt = receipt(&mut client, action_id).await;
    assert_eq!(
        receipt.state,
        ReceiptState::Accepted,
        "the marker was never written, so the receipt has not moved past acceptance"
    );
}

/// A transport that answers at once and counts what it was asked to carry.
#[derive(Debug, Default)]
struct CountingUpstream {
    carried: std::sync::atomic::AtomicUsize,
}

impl UpstreamDispatch for CountingUpstream {
    fn admit(&self, _request: &UpstreamRequest) -> Result<(), BrokerError> {
        Ok(())
    }

    fn submit(&self, request: &UpstreamRequest) -> Result<PendingTransmission, BrokerError> {
        self.carried
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(PendingTransmission::settled(Ok(UpstreamOutcome {
            upstream_request_id: None,
            turn_id: request.turn_id.clone(),
            provenance: kr_protocol::broker::ActionProvenance::UpstreamTypedRpc,
        })))
    }
}

/// The installed package this suite's tables are pinned with and its bindings run.
fn installed() -> kr_worker::broker::PackageIdentity {
    kr_worker::broker::PackageIdentity {
        plugin_id: PluginId::new("kalareach.codex").expect("valid"),
        publisher_id: PublisherId::new("kalareach").expect("valid"),
        package_digest: Digest256::from_bytes([5; 32]),
    }
}

fn approval_table() -> kr_protocol::gateway::DeclarativeTable {
    let mut table = kr_protocol::gateway::DeclarativeTable {
        plugin_id: PluginId::new("kalareach.codex").expect("valid"),
        publisher_id: PublisherId::new("kalareach").expect("valid"),
        table_version: kr_protocol::ids::MethodTableVersion::new(1),
        upstream_protocol_version: "1".to_owned(),
        digest: Digest256::from_bytes([1; 32]),
        framing: kr_protocol::gateway::NativeFraming::JsonLines,
        request_id_field: "id".to_owned(),
        response_id_field: "id".to_owned(),
        method_field: "method".to_owned(),
        params_field: "params".to_owned(),
        result_field: "result".to_owned(),
        error_field: "error".to_owned(),
        entries: vec![kr_protocol::gateway::DeclarativeEntry {
            method: kr_protocol::ids::UpstreamMethod::new("session/request_permission")
                .expect("valid"),
            class: kr_protocol::gateway::NativeMethodClass::Mutation,
            expects_response: true,
            approval_option_field: Nullable::some("option_id".to_owned()),
            reverse: Nullable::null(),
        }],
    };
    table.digest = table.canonical_digest().expect("encodable");
    table
}

/// Gives the session's binding the grant and the trust to give meaning to the approvals the
/// upstream asks, and records the evidence that this installation answers them.
fn trust_approval_interpreter(host: &Host) {
    let broker = host.service.broker();
    broker
        .bind_descriptor(
            binding(),
            instance(),
            PluginId::new("kalareach.codex").expect("valid"),
            PublisherId::new("kalareach").expect("valid"),
            Digest256::from_bytes([5; 32]),
            BrokerGrants::granted([
                BrokerGrant::UpstreamAction,
                BrokerGrant::ApprovalInterpreter,
            ]),
            Some(kr_protocol::broker::DecodingTrust {
                plugin_id: PluginId::new("kalareach.codex").expect("valid"),
                publisher_id: PublisherId::new("kalareach").expect("valid"),
                package_digest: Digest256::from_bytes([5; 32]),
                methods: [
                    kr_protocol::ids::UpstreamMethod::new("session/request_permission")
                        .expect("valid"),
                ]
                .into_iter()
                .collect(),
                // What a component proposes, and what the connector's own table gives.
                schema_versions: [
                    "kr-approval/1".to_owned(),
                    kr_worker::broker::connectors::DECISION_SCHEMA.to_owned(),
                ]
                .into_iter()
                .collect(),
                max_decisions: kr_protocol::scalars::U64::new(4),
                may_encode_response: true,
                granted_at: TimestampMs::new(1),
            }),
            TimestampMs::new(1),
        )
        .expect("the binding carries the interpreter grant");
    record_evidence(
        host,
        "agent.approval",
        CapabilityRevision::new(1),
        kr_protocol::broker::InstanceCapabilityState::QualifiedAvailable,
    );
}

/// Opens the gateway this host's approvals arrive on, and offers one interpreted approval.
///
/// The host set up by `register` is the rich half. This is the native half: the qualified table,
/// the authenticated connection, the transport that would carry an answer out, and one request a
/// decoder has given meaning to.
fn offer_approval<U: UpstreamDispatch + 'static>(
    host: &Host,
    upstream: Arc<U>,
) -> kr_protocol::ids::PendingResourceId {
    offer_approval_until(host, upstream, None)
}

/// The same, for a request whose upstream stops waiting for an answer at `deadline`, where it has
/// one.
fn offer_approval_until<U: UpstreamDispatch + 'static>(
    host: &Host,
    upstream: Arc<U>,
    deadline: Option<TimestampMs>,
) -> kr_protocol::ids::PendingResourceId {
    trust_approval_interpreter(host);
    let broker = host.service.broker();
    broker
        .pin_table(
            instance(),
            installed(),
            approval_table(),
            kr_protocol::gateway::RichMethodTable {
                table_version: kr_protocol::ids::MethodTableVersion::new(1),
                upstream_protocol_version: "1".to_owned(),
                entries: vec![kr_protocol::gateway::RichMethodEntry {
                    method: kr_protocol::ids::UpstreamMethod::new("session/cancel").expect("valid"),
                    class: kr_protocol::gateway::NativeMethodClass::Mutation,
                    required_right: kr_protocol::rights::ActionRight::AgentCancel,
                    operation: Nullable::some(kr_protocol::gateway::RichOperation::TurnCancel),
                    provenance: kr_protocol::broker::ActionProvenance::UpstreamTypedRpc,
                }],
            },
        )
        .expect("the installed tables are pinned");
    // The first connection of a worker is numbered one; a restarted worker numbers its own above
    // what the one before it wrote.
    let connection = broker
        .open_native_connection(
            instance(),
            &[9; 32],
            &ProcessStartIdentity::new(41, ProcessStartSource::MacosProcBsdInfo, 900),
            &PluginId::new("kalareach.codex").expect("valid"),
            "1",
        )
        .expect("the native connection is authenticated");
    broker.bind_connection_dispatch(connection, upstream as Arc<dyn UpstreamDispatch>);
    let opaque = broker
        .forward_native(
            connection,
            br#"{"id":11,"method":"session/request_permission"}"#,
            TimestampMs::new(2),
        )
        .expect("forwarded")
        .1
        .expect("it expects a response");
    broker
        .interpret(
            binding(),
            opaque.resource_id,
            kr_protocol::broker::DecodedProjection {
                schema_version: "kr-approval/1".to_owned(),
                summary: "the agent wants to write a file".to_owned(),
                decisions: vec![kr_protocol::broker::OfferedDecision {
                    option_id: "allow".to_owned(),
                    label: "Allow".to_owned(),
                }],
            },
            deadline,
            TimestampMs::new(3),
        )
        .expect("interpreted")
        .resource_id
}

fn record_evidence(
    host: &Host,
    name: &str,
    revision: CapabilityRevision,
    state: kr_protocol::broker::InstanceCapabilityState,
) {
    host.service
        .broker()
        .record_capability(kr_protocol::broker::InstanceCapabilityRecord {
            capability_id: capability(name),
            capability_version: "1".to_owned(),
            application_instance_id: instance(),
            identity: kr_protocol::broker::InstanceCapabilityIdentity::default(),
            revision,
            state,
            source: kr_protocol::broker::InstanceEvidenceSource::HostProbe,
            invalidated_by: [kr_protocol::broker::InstanceInvalidation::BindingChanged]
                .into_iter()
                .collect(),
            disabled_reason: if state.is_usable() {
                Nullable::null()
            } else {
                Nullable::some("this installation cannot do it".to_owned())
            },
            observed_at: TimestampMs::new(1),
        })
        .expect("the evidence is recorded");
}

fn approval_mutation(
    client: &LocalClient,
    host: &Host,
    request_id: u64,
    resource_id: kr_protocol::ids::PendingResourceId,
) -> MutationRequest {
    MutationRequest {
        request_id: RequestId::new(request_id),
        method: Method::AgentApprovalRespond.into(),
        method_version: MethodVersion::V1,
        action_id: ActionId::new(kr_ipc::new_uuid()),
        grant_id: Nullable::null(),
        target: ActionTarget {
            environment_id: host.environment_id,
            session_id: Nullable::some(host.session_id),
            session_epoch: Nullable::some(SessionEpoch::V1),
            application_instance_id: Nullable::some(instance()),
            agent_binding_revision: Nullable::some(AgentBindingRevision::new(1)),
        },
        expected: ParamsValue::empty(),
        action_window_id: client.action_window().action_window_id.clone(),
        requested_ttl_ms: DurationMs::new(60_000),
        params: ParamsValue::from_typed(&kr_protocol::agent::AgentApprovalRespondParams {
            target: AgentMutationTarget {
                subject: subject(host.session_id, instance()),
                binding_revision: AgentBindingRevision::new(1),
            },
            resource_id,
            option_id: "allow".to_owned(),
        })
        .expect("encodes"),
    }
}

/// KR-REQ-11.33 and section 9: a resource the native path resolved first leaves the rich answer a
/// rejection with a receipt, not an outcome nobody can establish.
///
/// Here the resource is already resolved when the mutation is sent. The harder case, where it is
/// resolved *inside* the interval between the receipt acceptance and the admission, is the test
/// below this one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_11_33_a_natively_resolved_resource_leaves_the_rich_answer_a_rejection() {
    let host = host().await;
    let upstream = Arc::new(CountingUpstream::default());
    register(&host, None);
    let resource_id = offer_approval(&host, Arc::clone(&upstream));

    // The person answers in the terminal. That answer takes the resource's one transmission.
    host.service
        .broker()
        .native_answer_through(
            kr_protocol::ids::GatewayConnectionId::new(1),
            br#"{"id":11,"result":{"option_id":"allow"}}"#,
            TimestampMs::new(4),
            |_| Ok(()),
        )
        .expect("the native answer is carried");

    let mut client = cli(&host).await;
    let mutation = approval_mutation(&client, &host, 15, resource_id);
    let action_id = mutation.action_id;
    let outcome = send(&mut client, mutation).await;
    let Outcome::Error(error) = outcome else {
        panic!("a resolved resource takes no second answer: {outcome:?}");
    };
    assert_eq!(error.code, ErrorCode::QuestionResolved);
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the rich path wrote no frame"
    );
    let receipt = receipt(&mut client, action_id).await;
    assert_eq!(
        receipt.state,
        ReceiptState::Rejected,
        "a refusal this host can decide is a rejection, and it never reached the marker"
    );
}

/// KR-REQ-11.33 and section 9: evidence withdrawn before the service admits is a rejection too.
///
/// The other door: the capability the answer needs is invalidated rather than the resource being
/// resolved. Again the interval version follows below.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_11_33_evidence_withdrawn_before_the_service_admits_is_a_rejection() {
    let host = host().await;
    let upstream = Arc::new(CountingUpstream::default());
    register(&host, None);
    let resource_id = offer_approval(&host, Arc::clone(&upstream));

    // The probe that said this installation can answer approvals is superseded by one that says
    // it cannot.
    record_evidence(
        &host,
        "agent.approval",
        CapabilityRevision::new(2),
        kr_protocol::broker::InstanceCapabilityState::TemporarilyUnavailable,
    );

    let mut client = cli(&host).await;
    let mutation = approval_mutation(&client, &host, 16, resource_id);
    let action_id = mutation.action_id;
    let outcome = send(&mut client, mutation).await;
    let Outcome::Error(error) = outcome else {
        panic!("an answer needs evidence that this installation can give it: {outcome:?}");
    };
    assert_eq!(error.code, ErrorCode::UnsupportedCapability);
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the rich path wrote no frame"
    );
    let receipt = receipt(&mut client, action_id).await;
    assert_eq!(receipt.state, ReceiptState::Rejected);
    assert_eq!(
        host.service
            .broker()
            .pending(resource_id)
            .expect("retained")
            .state,
        kr_protocol::gateway::PendingState::Pending,
        "and the resource is left answerable, with nothing reserved against it"
    );
}

/// Reads one receipt's durable state, and every state its event log holds, from a second reader.
///
/// The service's own answer is not evidence about what is on disk. This opens the journal file
/// beside it, which is how a test can say what a restart would read back.
fn durable(host: &Host, action_id: ActionId) -> (Option<String>, Vec<String>) {
    let connection = rusqlite::Connection::open(&host.journal_path).expect("the journal opens");
    let state = connection
        .query_row(
            "SELECT state FROM receipts WHERE action_id = ?1",
            rusqlite::params![action_id.get().as_bytes().as_slice()],
            |row| row.get::<_, String>(0),
        )
        .ok();
    let mut statement = connection
        .prepare("SELECT state FROM receipt_events WHERE action_id = ?1 ORDER BY revision")
        .expect("the event log is readable");
    let events = statement
        .query_map(
            rusqlite::params![action_id.get().as_bytes().as_slice()],
            |row| row.get::<_, String>(0),
        )
        .expect("the event log is readable")
        .map(|row| row.expect("a row"))
        .collect();
    (state, events)
}

/// KR-REQ-11.33 and section 9: what changes inside the interval between the durable
/// acceptance and the broker's admission is still a rejection, and still sends nothing.
///
/// This is the window the admission was moved across. The service used to finish its own checks
/// before the receipt marker and admit the mutation afterwards, so a native resolution or an
/// invalidation arriving in between produced a zero-send refusal recorded as an outcome nobody
/// could establish. The service pauses here with its receipt committed as `accepted` and no
/// dispatch marker written, the interference lands, and the refusal is a rejection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_11_33_what_changes_inside_the_admission_interval_is_still_a_rejection() {
    for door in ["the native answer", "the evidence"] {
        let host = host().await;
        let upstream = Arc::new(CountingUpstream::default());
        register(&host, None);
        let resource_id = offer_approval(&host, Arc::clone(&upstream));
        let mut client = cli(&host).await;
        let mutation = approval_mutation(&client, &host, 17, resource_id);
        let action_id = mutation.action_id;

        let (arrived, release) = host.service.pause_before_admission();
        let sending = tokio::spawn(async move {
            let outcome = send(&mut client, mutation).await;
            (outcome, client)
        });
        // Bounded, because the service keeps the other end of this channel: a request that
        // answered without reaching the pause would leave an unbounded wait rather than a failure.
        tokio::task::spawn_blocking(move || {
            arrived
                .recv_timeout(LIVENESS_DEADLINE)
                .expect("the service reached the pause before its admission")
        })
        .await
        .expect("the wait finishes");

        // The receipt is durably accepted and nothing has been marked for dispatch.
        let (state, events) = durable(&host, action_id);
        assert_eq!(state.as_deref(), Some("accepted"), "{door}");
        assert!(
            !events.iter().any(|event| event == "dispatching"),
            "{door}: no dispatch marker has been written"
        );

        let expected = if door == "the native answer" {
            host.service
                .broker()
                .native_answer_through(
                    kr_protocol::ids::GatewayConnectionId::new(1),
                    br#"{"id":11,"result":{"option_id":"allow"}}"#,
                    TimestampMs::new(5),
                    |_| Ok(()),
                )
                .expect("the native answer is carried");
            ErrorCode::QuestionResolved
        } else {
            record_evidence(
                &host,
                "agent.approval",
                CapabilityRevision::new(2),
                kr_protocol::broker::InstanceCapabilityState::TemporarilyUnavailable,
            );
            ErrorCode::UnsupportedCapability
        };
        release.send(()).expect("the service is let go");

        let (outcome, client) = sending.await.expect("the mutation is answered");
        let mut client = client;
        let Outcome::Error(error) = outcome else {
            panic!("{door}: this answer cannot go: {outcome:?}");
        };
        assert_eq!(error.code, expected, "{door}");
        assert_eq!(
            upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "{door}: the rich path wrote no frame"
        );
        let receipt = receipt(&mut client, action_id).await;
        assert_eq!(
            receipt.state,
            ReceiptState::Rejected,
            "{door}: a refusal decided before the marker is a rejection"
        );
        let (state, events) = durable(&host, action_id);
        assert_eq!(state.as_deref(), Some("rejected"), "{door}");
        assert!(
            !events.iter().any(|event| event == "dispatching"),
            "{door}: and no dispatch marker was ever written"
        );
    }
}

/// KR-REQ-09.09 and KR-REQ-12.06: a live application's binding revision that moves between the
/// durable acceptance of an answer and its dispatch is refused at the dispatch with a rejection:
/// the receipt is `rejected`, no dispatch marker was ever written, and nothing reaches the
/// upstream. The binding the answer was admitted under is not the one it is dispatched under.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_09_09_a_binding_that_moves_between_acceptance_and_dispatch_is_a_rejection() {
    let host = host().await;
    let upstream = Arc::new(CountingUpstream::default());
    register(&host, None);
    let resource_id = offer_approval(&host, Arc::clone(&upstream));
    let mut client = cli(&host).await;
    let mutation = approval_mutation(&client, &host, 18, resource_id);
    let action_id = mutation.action_id;

    let (arrived, release) = host.service.pause_before_admission();
    let sending = tokio::spawn(async move {
        let outcome = send(&mut client, mutation).await;
        (outcome, client)
    });
    tokio::task::spawn_blocking(move || {
        arrived
            .recv_timeout(LIVENESS_DEADLINE)
            .expect("the service reached the pause before its admission")
    })
    .await
    .expect("the wait finishes");

    // The receipt is durably accepted and nothing has been marked for dispatch.
    let (state, events) = durable(&host, action_id);
    assert_eq!(state.as_deref(), Some("accepted"));
    assert!(!events.iter().any(|event| event == "dispatching"));

    host.service
        .broker()
        .advance_binding(
            instance(),
            Some(kr_protocol::ids::AgentThreadId::new("thread-2").expect("a thread")),
            TimestampMs::new(5),
        )
        .expect("the binding moves");
    release.send(()).expect("the service is let go");

    let (outcome, mut client) = sending.await.expect("the mutation is answered");
    let Outcome::Error(error) = outcome else {
        panic!("an answer admitted under a binding that moved is not dispatched: {outcome:?}");
    };
    assert_eq!(error.code, ErrorCode::StaleSession);
    assert_eq!(
        receipt(&mut client, action_id).await.state,
        ReceiptState::Rejected,
        "a refusal decided before the marker is a rejection"
    );
    let (state, events) = durable(&host, action_id);
    assert_eq!(state.as_deref(), Some("rejected"));
    assert!(
        !events.iter().any(|event| event == "dispatching"),
        "and no dispatch marker was ever written"
    );
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "nothing reached the upstream"
    );
}

/// KR-REQ-11.33 and section 9: a native answer that takes the resource's transmission after a rich
/// answer was admitted and its receipt marked, and before the broker's own marker, leaves the rich
/// answer a refusal the caller can read as one: nothing of it went, so its receipt is `refused` and
/// its error says the request was settled, not that its outcome is unknown. Asked again with the
/// same action identity it is answered from the receipt, and nothing reaches the upstream.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_11_33_a_rich_answer_a_native_answer_overtakes_before_its_marker_is_a_refusal() {
    let host = host().await;
    let upstream = Arc::new(CountingUpstream::default());
    register(&host, None);
    let resource_id = offer_approval(&host, Arc::clone(&upstream));
    let mut client = cli(&host).await;
    let mutation = approval_mutation(&client, &host, 19, resource_id);
    let action_id = mutation.action_id;
    let again = mutation.clone();

    let (arrived, release) = host.service.broker().pause_before_marker();
    let sending = tokio::spawn(async move {
        let outcome = send(&mut client, mutation).await;
        (outcome, client)
    });
    tokio::time::timeout(LIVENESS_DEADLINE, arrived)
        .await
        .expect("the answer reached the pause before its marker")
        .expect("the pause is armed");
    // The receipt is marked as about to be dispatched and the resource is reserved for the rich
    // answer; the terminal's answer takes the transmission now.
    let (state, events) = durable(&host, action_id);
    assert_eq!(state.as_deref(), Some("dispatching"));
    assert!(events.iter().any(|event| event == "dispatching"));
    host.service
        .broker()
        .native_answer_through(
            kr_protocol::ids::GatewayConnectionId::new(1),
            br#"{"id":11,"result":{"option_id":"allow"}}"#,
            TimestampMs::new(5),
            |_| Ok(()),
        )
        .expect("the terminal's answer takes the reserved transmission");
    release.send(()).expect("the answer is let go");

    let (outcome, mut client) = sending.await.expect("the mutation is answered");
    let Outcome::Error(error) = outcome else {
        panic!("an answer that was overtaken did not apply: {outcome:?}");
    };
    assert_eq!(
        error.code,
        ErrorCode::QuestionResolved,
        "nothing went, so the caller is told the request was settled and not that its outcome is unknown"
    );
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the rich answer wrote no frame"
    );
    assert_eq!(
        receipt(&mut client, action_id).await.state,
        ReceiptState::Refused,
        "a refusal established before any byte was queued"
    );
    assert_eq!(
        host.service
            .broker()
            .pending(resource_id)
            .expect("retained")
            .state,
        kr_protocol::gateway::PendingState::Resolved,
        "the terminal's answer is the one that resolved it"
    );

    // The same action identity again: its receipt is what answers, so it is the retained refusal
    // and not an admission against the resolved resource, and nothing goes upstream.
    let outcome = send(&mut client, again).await;
    let Outcome::Ok(value) = outcome else {
        panic!("the retained receipt answers a repeated identity: {outcome:?}");
    };
    let retained: kr_protocol::receipt::ReceiptResponse = value
        .to_typed()
        .expect("what answers a repeated identity is its receipt");
    assert_eq!(retained.receipt.state, ReceiptState::Refused);
    assert_eq!(retained.receipt.action_id, action_id);
    assert_eq!(
        retained.receipt.error.0.as_ref().map(|error| error.code),
        Some(ErrorCode::QuestionResolved),
        "with the refusal it recorded"
    );
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "and nothing reached the upstream a second time"
    );
    assert_eq!(
        receipt(&mut client, action_id).await.state,
        ReceiptState::Refused
    );
}

/// KR-REQ-12.06, KR-REQ-09.09 and section 9: a rich answer stopped at its take by something that came after its
/// admission (a suspension, a moved binding) sent nothing, so its receipt is `refused` and its
/// error is the cause's own, not an outcome nobody can establish. The resource stays answerable.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_06_a_rich_answer_stopped_at_its_take_is_refused_with_its_cause() {
    for (cause, expected) in [
        ("a suspension", ErrorCode::DraftConflict),
        ("a moved binding", ErrorCode::StaleSession),
    ] {
        let host = host().await;
        let upstream = Arc::new(CountingUpstream::default());
        register(&host, None);
        let resource_id = offer_approval(&host, Arc::clone(&upstream));
        let mut client = cli(&host).await;
        let mutation = approval_mutation(&client, &host, 21, resource_id);
        let action_id = mutation.action_id;

        let (arrived, release) = host.service.broker().pause_before_marker();
        let sending = tokio::spawn(async move {
            let outcome = send(&mut client, mutation).await;
            (outcome, client)
        });
        tokio::time::timeout(LIVENESS_DEADLINE, arrived)
            .await
            .expect("the answer reached the pause before its marker")
            .expect("the pause is armed");
        if cause == "a suspension" {
            host.service
                .broker()
                .suspend_rich_mutations(instance(), "a frame the table does not classify arrived")
                .expect("the instance is held");
        } else {
            host.service
                .broker()
                .advance_binding(
                    instance(),
                    Some(kr_protocol::ids::AgentThreadId::new("thread-2").expect("a thread")),
                    TimestampMs::new(5),
                )
                .expect("the binding moves");
        }
        release.send(()).expect("the answer is let go");

        let (outcome, mut client) = sending.await.expect("the mutation is answered");
        let Outcome::Error(error) = outcome else {
            panic!("{cause}: an answer stopped at its take did not apply: {outcome:?}");
        };
        assert_eq!(error.code, expected, "{cause}");
        assert_eq!(
            upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "{cause}: the rich answer wrote no frame"
        );
        assert_eq!(
            receipt(&mut client, action_id).await.state,
            ReceiptState::Refused,
            "{cause}: a refusal established before any byte was queued"
        );
        assert_eq!(
            host.service
                .broker()
                .pending(resource_id)
                .expect("retained")
                .state,
            kr_protocol::gateway::PendingState::Pending,
            "{cause}: the claim was given back"
        );
    }
}

/// KR-REQ-09.09: the binding revision the answer was admitted under is compared again where its
/// permit is taken, and there alone decides here. The admission compared it before and passed: the
/// binding moves only after the service has admitted the answer and marked its receipt, at the
/// pause before the broker's marker, so nothing earlier can refuse. The answer sends nothing, its
/// receipt is `refused` (nothing was queued, so no outcome is in doubt) and the resource stays
/// answerable. The control: with the binding where it was the same answer is carried.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_09_09_a_binding_that_moves_after_the_admission_is_refused_at_the_permit() {
    for moved in [false, true] {
        let host = host().await;
        let upstream = Arc::new(CountingUpstream::default());
        register(&host, None);
        let resource_id = offer_approval(&host, Arc::clone(&upstream));
        let mut client = cli(&host).await;
        let mutation = approval_mutation(&client, &host, 22, resource_id);
        let action_id = mutation.action_id;

        let (arrived, release) = host.service.broker().pause_before_marker();
        let sending = tokio::spawn(async move {
            let outcome = send(&mut client, mutation).await;
            (outcome, client)
        });
        tokio::time::timeout(LIVENESS_DEADLINE, arrived)
            .await
            .expect("the answer reached the pause before its marker")
            .expect("the pause is armed");
        if moved {
            host.service
                .broker()
                .advance_binding(
                    instance(),
                    Some(kr_protocol::ids::AgentThreadId::new("thread-2").expect("a thread")),
                    TimestampMs::new(5),
                )
                .expect("the binding moves");
        }
        release.send(()).expect("the answer is let go");

        let (outcome, mut client) = sending.await.expect("the mutation is answered");
        if moved {
            let Outcome::Error(error) = outcome else {
                panic!("an answer whose binding moved after its admission applied: {outcome:?}");
            };
            assert_eq!(error.code, ErrorCode::StaleSession);
            assert_eq!(
                upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "the rich answer wrote no frame"
            );
            assert_eq!(
                receipt(&mut client, action_id).await.state,
                ReceiptState::Refused,
                "a refusal established before any byte was queued"
            );
            assert_eq!(
                host.service
                    .broker()
                    .pending(resource_id)
                    .expect("retained")
                    .state,
                kr_protocol::gateway::PendingState::Pending,
                "the claim was given back"
            );
        } else {
            assert!(
                matches!(outcome, Outcome::Ok(_)),
                "the control is carried: {outcome:?}"
            );
            assert_eq!(
                upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "the control reached the upstream"
            );
        }
    }
}

/// A step the test gives a transport's admission, with the number of the admission that runs it.
type AdmissionStep = (usize, Box<dyn FnOnce() + Send>);

/// A transport whose own admission runs a step the test gives it at the admission it names, as a
/// wait for the transport's locks does for a binding that moves meanwhile, and that counts what it
/// was asked to carry.
#[derive(Default)]
struct MovingBindingUpstream {
    carried: std::sync::atomic::AtomicUsize,
    admissions: std::sync::atomic::AtomicUsize,
    in_its_admission: std::sync::Mutex<Option<AdmissionStep>>,
}

impl std::fmt::Debug for MovingBindingUpstream {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("MovingBindingUpstream")
    }
}

impl UpstreamDispatch for MovingBindingUpstream {
    fn admit(&self, _request: &UpstreamRequest) -> Result<(), BrokerError> {
        let call = self
            .admissions
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        let step = {
            let mut slot = self
                .in_its_admission
                .lock()
                .expect("the record is not poisoned");
            match slot.take() {
                Some((at, step)) if at == call => Some(step),
                other => {
                    *slot = other;
                    None
                }
            }
        };
        if let Some(step) = step {
            step();
        }
        Ok(())
    }

    fn submit(&self, request: &UpstreamRequest) -> Result<PendingTransmission, BrokerError> {
        self.carried
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(PendingTransmission::settled(Ok(UpstreamOutcome {
            upstream_request_id: None,
            turn_id: request.turn_id.clone(),
            provenance: kr_protocol::broker::ActionProvenance::UpstreamTypedRpc,
        })))
    }
}

/// KR-REQ-09.09: the binding revision is compared again after the transport's own admission, which
/// takes locks of its own. The binding moves inside the permit's admission (the second the transport
/// is asked: the first is the broker's own, made under its lock), after the broker's first
/// comparison passed: the answer sends nothing, its receipt is `refused` and the resource stays
/// answerable. The control: with the binding where it was, the same answer is carried.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_09_09_a_binding_that_moves_in_the_transports_admission_is_refused_at_the_permit() {
    for moved in [false, true] {
        let host = host().await;
        let upstream = Arc::new(MovingBindingUpstream::default());
        register(&host, None);
        let resource_id = offer_approval(&host, Arc::clone(&upstream));
        if moved {
            let broker = Arc::clone(host.service.broker());
            *upstream
                .in_its_admission
                .lock()
                .expect("the record is not poisoned") = Some((
                2,
                Box::new(move || {
                    broker
                        .advance_binding(
                            instance(),
                            Some(
                                kr_protocol::ids::AgentThreadId::new("thread-2").expect("a thread"),
                            ),
                            TimestampMs::new(5),
                        )
                        .expect("the binding moves");
                }),
            ));
        }
        let mut client = cli(&host).await;
        let mutation = approval_mutation(&client, &host, 22, resource_id);
        let action_id = mutation.action_id;
        let outcome = send(&mut client, mutation).await;
        if moved {
            let Outcome::Error(error) = outcome else {
                panic!("an answer whose binding moved in the admission applied: {outcome:?}");
            };
            assert_eq!(error.code, ErrorCode::StaleSession);
            assert_eq!(
                upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "the rich answer wrote no frame"
            );
            assert_eq!(
                receipt(&mut client, action_id).await.state,
                ReceiptState::Refused,
                "a refusal established before any byte was queued"
            );
            assert_eq!(
                host.service
                    .broker()
                    .pending(resource_id)
                    .expect("retained")
                    .state,
                kr_protocol::gateway::PendingState::Pending,
                "the claim was given back"
            );
        } else {
            assert!(
                matches!(outcome, Outcome::Ok(_)),
                "the control is carried: {outcome:?}"
            );
            assert_eq!(
                upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "the control reached the upstream"
            );
        }
    }
}

/// KR-REQ-09.09: the broker's checks are asked once more on the thread that makes the transport's
/// call, immediately before it, because the hop to that thread waits for the blocking pool. The
/// binding moves while the call waits there, after the permit was taken and the marker written: the
/// transport is never asked to carry the answer. The control: with the binding where it was, the
/// same answer is carried once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_09_09_a_binding_that_moves_before_the_transports_call_is_refused_there() {
    for moved in [false, true] {
        let host = host().await;
        let upstream = Arc::new(CountingUpstream::default());
        register(&host, None);
        let resource_id = offer_approval(&host, Arc::clone(&upstream));
        let mut client = cli(&host).await;
        let mutation = approval_mutation(&client, &host, 22, resource_id);

        let (arrived, release) = host.service.broker().pause_before_submit();
        let sending = tokio::spawn(async move {
            let outcome = send(&mut client, mutation).await;
            (outcome, client)
        });
        tokio::task::spawn_blocking(move || arrived.recv_timeout(LIVENESS_DEADLINE))
            .await
            .expect("the wait ends")
            .expect("the call reaches the thread that makes the transport's call");
        if moved {
            host.service
                .broker()
                .advance_binding(
                    instance(),
                    Some(kr_protocol::ids::AgentThreadId::new("thread-2").expect("a thread")),
                    TimestampMs::new(5),
                )
                .expect("the binding moves");
        }
        release.send(()).expect("the call is let go");

        let (outcome, _client) = sending.await.expect("the mutation is answered");
        if moved {
            let Outcome::Error(error) = outcome else {
                panic!("an answer whose binding moved before the call applied: {outcome:?}");
            };
            assert_eq!(error.code, ErrorCode::StaleSession);
            assert_eq!(
                upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "the transport was never asked to carry the answer"
            );
        } else {
            assert!(
                matches!(outcome, Outcome::Ok(_)),
                "the control is carried: {outcome:?}"
            );
            assert_eq!(
                upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "the control reached the upstream once"
            );
        }
    }
}

/// Section 9 and KR-REQ-11.27: an approval whose dispatch marker the receipt journal refused
/// leaves its reservation back where it was.
///
/// The marker is the receipt's, and the reservation is the broker's. They live in one journal
/// file, so the failure here is made specific rather than file-wide: a trigger on the receipt
/// table refuses exactly the `accepted → dispatching` update of an approval, and every broker
/// table stays writable. The service abandons the admission it took, which gives the resource's
/// one transmission back — and the proof of that is the answer that goes afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_11_27_an_approval_whose_marker_was_refused_leaves_the_resource_answerable() {
    let host = host().await;
    let upstream = Arc::new(CountingUpstream::default());
    register(&host, None);
    let resource_id = offer_approval(&host, Arc::clone(&upstream));

    // The receipt journal refuses this one transition, and nothing else.
    let journal = rusqlite::Connection::open(&host.journal_path).expect("the journal opens");
    journal
        .execute_batch(
            "CREATE TRIGGER refuse_approval_dispatch BEFORE UPDATE ON receipts
             WHEN OLD.state = 'accepted' AND NEW.state = 'dispatching'
                  AND OLD.method = 'agent.approval.respond'
             BEGIN SELECT RAISE(ABORT, 'this dispatch marker cannot be written'); END;",
        )
        .expect("the trigger is installed");

    let mut client = cli(&host).await;
    let mutation = approval_mutation(&client, &host, 18, resource_id);
    let action_id = mutation.action_id;
    let outcome = send(&mut client, mutation).await;
    let Outcome::Error(error) = outcome else {
        panic!("a marker that could not be written is not an applied answer: {outcome:?}");
    };
    assert_eq!(error.code, ErrorCode::StorageUnavailable);
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the admission was given up, so nothing carried the answer"
    );

    let (state, events) = durable(&host, action_id);
    assert_eq!(state.as_deref(), Some("accepted"));
    assert!(!events.iter().any(|event| event == "dispatching"));
    assert_eq!(
        host.service
            .broker()
            .pending(resource_id)
            .expect("retained")
            .state,
        kr_protocol::gateway::PendingState::Pending,
        "the reservation went back with the admission"
    );
    let dispatched: i64 = journal
        .query_row(
            "SELECT dispatched FROM broker_pending WHERE resource_id = ?1",
            rusqlite::params![resource_id.get().as_bytes().as_slice()],
            |row| row.get(0),
        )
        .expect("the broker's own row is readable and its tables are writable");
    assert_eq!(dispatched, 0, "and no broker dispatch marker was written");

    // Which the next answer proves: the resource is still answerable, and it settles once.
    host.service
        .broker()
        .native_answer_through(
            kr_protocol::ids::GatewayConnectionId::new(1),
            br#"{"id":11,"result":{"option_id":"allow"}}"#,
            TimestampMs::new(6),
            |_| Ok(()),
        )
        .expect("the resource was left answerable");
    assert_eq!(
        host.service
            .broker()
            .pending(resource_id)
            .expect("retained")
            .state,
        kr_protocol::gateway::PendingState::Resolved,
        "and answering it once is what ends it"
    );
}

/// A transport that takes the operation and does not say what came of it until it is let go.
///
/// This is what a real upstream looks like between the bytes leaving this host and the upstream
/// answering: the operation is with it, and nothing about its outcome is known.
#[derive(Debug)]
struct WaitingUpstream {
    release: std::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    carried: std::sync::atomic::AtomicUsize,
}

impl UpstreamDispatch for WaitingUpstream {
    fn admit(&self, _request: &UpstreamRequest) -> Result<(), BrokerError> {
        Ok(())
    }

    fn submit(&self, request: &UpstreamRequest) -> Result<PendingTransmission, BrokerError> {
        self.carried
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let waiting = self
            .release
            .lock()
            .expect("the record is not poisoned")
            .take();
        let turn_id = request.turn_id.clone();
        Ok(PendingTransmission::carried(async move {
            if let Some(waiting) = waiting {
                let _ = waiting.await;
            }
            Ok(UpstreamOutcome {
                upstream_request_id: None,
                turn_id,
                provenance: kr_protocol::broker::ActionProvenance::UpstreamTypedRpc,
            })
        }))
    }
}

/// KR-REQ-12.11 and KR-REQ-11.32: one connection goes on serving its client while that client's
/// own mutation is still with the upstream.
///
/// Section 12 has the same socket carry this client's keystrokes, its interrupt and its keepalive.
/// The client is a process bridge's helper, since only that kind of connection is sent a keepalive
/// on a clock. The prompt is admitted, the marker is committed and the operation is with the
/// upstream, which has not answered. Everything else this connection asks for is answered while
/// that is true, and the prompt's own answer arrives when the upstream speaks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_11_32_input_interrupt_and_keepalive_are_served_during_a_pending_mutation() {
    let host = host().await;
    // The prompt stays with the upstream until the connection's keepalive, which is sent ten
    // seconds after the connection was made, has been read. The worker's shipped bound for an
    // operation with its upstream is also ten seconds, so a host that is slow to serve this
    // connection's other requests would use up the margin and the prompt would end unknown before
    // the upstream was let go. This case is about what the connection serves while the prompt is
    // outstanding, not about the bound, so the worker takes the longest wait this suite allows.
    host.service
        .set_upstream_deadline_for_tests(LIVENESS_DEADLINE);
    let (release, waiting) = tokio::sync::oneshot::channel();
    let mut release = Some(release);
    let upstream = Arc::new(WaitingUpstream {
        release: std::sync::Mutex::new(Some(waiting)),
        carried: std::sync::atomic::AtomicUsize::new(0),
    });
    register(
        &host,
        Some(Arc::clone(&upstream) as Arc<dyn UpstreamDispatch>),
    );
    let mut client = bridged(&host).await;
    // A real terminal attachment on this connection, taken before anything is outstanding. Its
    // identifier is what the lease, the keystrokes and the interrupt all name.
    let attached: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            action_target(&host),
            &terminal_attachment(host.session_id),
        )
        .await
        .expect("reaches the worker")
        .expect("the terminal attaches")
        .to_typed()
        .expect("decodes");
    let attachment_id = attached.attachment.attachment_id;

    // The connection's own keepalive runs on its own timer, started when the connection was
    // established, so the beat this test waits for falls inside the window in which the prompt is
    // outstanding: the upstream is not let go until it has been read.
    let mutation = prompt_mutation(&client, &host, 21);
    let action_id = mutation.action_id;

    // The prompt goes, and nothing is read for it yet: it is with the upstream.
    client
        .send(&ControlFrame::Mutation(Box::new(mutation)))
        .await
        .expect("writes the prompt");
    // The transport has the operation before anything else is asked of this connection.
    let deadline = tokio::time::Instant::now() + LIVENESS_DEADLINE;
    while tokio::time::Instant::now() < deadline {
        if upstream.carried.load(std::sync::atomic::Ordering::SeqCst) == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the prompt reached the transport"
    );

    // The same connection takes the input lease, types, interrupts and reads its own receipt, and
    // every one of those succeeds while the prompt is still outstanding.
    let lease = MutationRequest {
        request_id: RequestId::new(22),
        method: Method::InputAcquire.into(),
        method_version: MethodVersion::V1,
        action_id: ActionId::new(kr_ipc::new_uuid()),
        grant_id: Nullable::null(),
        target: action_target(&host),
        expected: ParamsValue::empty(),
        action_window_id: client.action_window().action_window_id.clone(),
        requested_ttl_ms: DurationMs::new(60_000),
        params: ParamsValue::from_typed(&kr_protocol::input::InputAcquireParams {
            session_id: host.session_id,
            attachment_id,
            expected_epoch: Nullable::null(),
        })
        .expect("encodes"),
    };
    client
        .send(&ControlFrame::Mutation(Box::new(lease)))
        .await
        .expect("writes the lease request");

    let deadline = tokio::time::Instant::now() + LIVENESS_DEADLINE;
    let leased: kr_protocol::input::InputAcquireResult =
        answer_to(&mut client, RequestId::new(22), deadline)
            .await
            .expect("the lease is granted while the prompt is outstanding")
            .to_typed()
            .expect("decodes");
    let epoch = leased.lease.epoch;

    // Keystrokes, under the lease this connection holds.
    client
        .send(&ControlFrame::Request(Request {
            request_id: RequestId::new(24),
            method: Method::InputWrite.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(&kr_protocol::input::InputWriteParams {
                session_id: host.session_id,
                attachment_id,
                epoch,
                sequence: kr_protocol::ids::InputSequence::new(0),
                input: kr_protocol::input::InputContent::Bytes {
                    bytes: kr_protocol::scalars::Bytes::new(b"hello".to_vec()),
                },
            })
            .expect("encodes"),
        }))
        .await
        .expect("writes the input");
    let written: kr_protocol::input::InputWriteResult =
        answer_to(&mut client, RequestId::new(24), deadline)
            .await
            .expect("the keystrokes are accepted while the prompt is outstanding")
            .to_typed()
            .expect("decodes");
    assert_eq!(
        written.forwarded_bytes.get(),
        5,
        "every byte the person typed reached the terminal"
    );

    // An interrupt on the same connection, which is the other thing section 12 has this socket
    // carry while a mutation is outstanding.
    let interrupt = MutationRequest {
        request_id: RequestId::new(23),
        method: Method::InputInterrupt.into(),
        method_version: MethodVersion::V1,
        action_id: ActionId::new(kr_ipc::new_uuid()),
        grant_id: Nullable::null(),
        target: action_target(&host),
        expected: ParamsValue::empty(),
        action_window_id: client.action_window().action_window_id.clone(),
        requested_ttl_ms: DurationMs::new(60_000),
        params: ParamsValue::from_typed(&kr_protocol::input::InputInterruptParams {
            session_id: host.session_id,
            attachment_id,
            epoch,
            action: kr_protocol::input::InterruptAction::NativeInterrupt,
        })
        .expect("encodes"),
    };
    client
        .send(&ControlFrame::Mutation(Box::new(interrupt)))
        .await
        .expect("writes the interrupt");
    let interrupted: kr_protocol::input::InputLeaseResult =
        answer_to(&mut client, RequestId::new(23), deadline)
            .await
            .expect("the interrupt is carried out while the prompt is outstanding")
            .to_typed()
            .expect("decodes");
    assert_eq!(
        interrupted.lease.epoch, epoch,
        "the interrupt ran under the lease this connection holds"
    );

    assert_eq!(
        receipt(&mut client, action_id).await.state,
        kr_protocol::receipt::ReceiptState::Dispatching,
        "and the prompt's receipt still says the operation is with the upstream"
    );

    // The connection's own keepalive is read straight off the socket, because the ordinary client
    // absorbs one on its caller's behalf and this test is about the worker still sending it. The
    // upstream is let go once the beat has been seen, and the prompt's own response follows on the
    // same connection.
    let (mut reader, _writer, _acknowledgement) = client.into_halves();
    let mut beat = false;
    let answered = loop {
        let frame: ControlFrame = tokio::time::timeout_at(deadline, reader.read_message())
            .await
            .expect("this connection keeps answering")
            .expect("the worker answers");
        match frame {
            ControlFrame::Event(kr_protocol::envelope::ControlEvent::Keepalive) => {
                beat = true;
                release_once(&mut release);
            }
            ControlFrame::Response(response) if response.request_id == RequestId::new(21) => {
                break response.outcome;
            }
            _ => {}
        }
    };
    assert!(
        beat,
        "the connection's keepalive went out while the prompt was outstanding"
    );
    assert!(matches!(answered, Outcome::Ok(_)), "{answered:?}");

    // And the operation the upstream acknowledged is applied, which is what the receipt the caller
    // reads has to say once its own answer has arrived.
    let mut client = cli(&host).await;
    assert_eq!(
        receipt(&mut client, action_id).await.state,
        kr_protocol::receipt::ReceiptState::Applied,
        "the upstream acknowledged it, so the receipt says so"
    );
}

/// The target every mutation of this connection acts on.
fn action_target(host: &Host) -> ActionTarget {
    ActionTarget {
        environment_id: host.environment_id,
        session_id: Nullable::some(host.session_id),
        session_epoch: Nullable::some(SessionEpoch::V1),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    }
}

/// A terminal attachment that asks to observe and to type.
fn terminal_attachment(session_id: SessionId) -> kr_protocol::attachment::SessionAttachParams {
    let mut requested = kr_protocol::scalars::CanonicalSet::new();
    requested.insert(kr_protocol::attachment::AttachmentCapability::ObserveTerminal);
    requested.insert(kr_protocol::attachment::AttachmentCapability::Input);
    kr_protocol::attachment::SessionAttachParams {
        session_id,
        mode: kr_protocol::attachment::AttachMode::Terminal,
        claim_geometry: false,
        dimensions: Nullable::some(Dimensions::new(80, 24)),
        // Declared, because the worker has to know what this terminal's keys mean before it will
        // carry a person's keystrokes to the application.
        terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
        requested,
    }
}

/// Reads this connection's answer to one request, ignoring everything else it carries.
async fn answer_to(
    client: &mut Client<impl Codec>,
    request_id: RequestId,
    deadline: tokio::time::Instant,
) -> Result<ParamsValue, kr_protocol::error::ProtocolError> {
    loop {
        let frame = tokio::time::timeout_at(deadline, client.recv())
            .await
            .expect("this connection keeps answering")
            .expect("the worker answers");
        match frame {
            ControlFrame::Response(response) if response.request_id == request_id => {
                return match response.outcome {
                    Outcome::Ok(value) => Ok(value),
                    Outcome::Error(failure) => Err(failure),
                };
            }
            ControlFrame::Response(_)
            | ControlFrame::Notification(_)
            | ControlFrame::Event(_)
            | ControlFrame::Receipt(_) => {}
            other => panic!("the worker answered {other:?}"),
        }
    }
}

/// Lets the transport go once, from a loop that may come round again.
fn release_once(release: &mut Option<tokio::sync::oneshot::Sender<()>>) {
    if let Some(release) = release.take() {
        let _ = release.send(());
    }
}

/// The connector table this host pins for the real transport below.
fn upstream_table() -> kr_protocol::gateway::DeclarativeTable {
    let mut table = kr_protocol::gateway::DeclarativeTable {
        plugin_id: PluginId::new("kalareach.codex").expect("valid"),
        publisher_id: PublisherId::new("kalareach").expect("valid"),
        table_version: kr_protocol::ids::MethodTableVersion::new(1),
        upstream_protocol_version: "1".to_owned(),
        digest: Digest256::from_bytes([1; 32]),
        framing: kr_protocol::gateway::NativeFraming::JsonLines,
        request_id_field: "id".to_owned(),
        response_id_field: "id".to_owned(),
        method_field: "method".to_owned(),
        params_field: "params".to_owned(),
        result_field: "result".to_owned(),
        error_field: "error".to_owned(),
        entries: vec![kr_protocol::gateway::DeclarativeEntry {
            method: kr_protocol::ids::UpstreamMethod::new("session/prompt").expect("valid"),
            class: kr_protocol::gateway::NativeMethodClass::Mutation,
            expects_response: true,
            approval_option_field: Nullable::null(),
            reverse: Nullable::null(),
        }],
    };
    table.digest = table.canonical_digest().expect("encodable");
    table
}

/// The closed rich table that names the method a prompt goes out as.
fn upstream_rich() -> kr_protocol::gateway::RichMethodTable {
    kr_protocol::gateway::RichMethodTable {
        table_version: kr_protocol::ids::MethodTableVersion::new(1),
        upstream_protocol_version: "1".to_owned(),
        entries: vec![kr_protocol::gateway::RichMethodEntry {
            method: kr_protocol::ids::UpstreamMethod::new("session/prompt").expect("valid"),
            class: kr_protocol::gateway::NativeMethodClass::Mutation,
            required_right: kr_protocol::rights::ActionRight::AgentPrompt,
            operation: Nullable::some(kr_protocol::gateway::RichOperation::PromptSubmit),
            provenance: kr_protocol::broker::ActionProvenance::UpstreamTypedRpc,
        }],
    }
}

/// The closed rich table that names the methods a prompt and a cancellation of the running turn go
/// out as.
fn upstream_rich_cancelling() -> kr_protocol::gateway::RichMethodTable {
    let mut table = upstream_rich();
    table.entries.push(kr_protocol::gateway::RichMethodEntry {
        method: kr_protocol::ids::UpstreamMethod::new("turn/interrupt").expect("valid"),
        class: kr_protocol::gateway::NativeMethodClass::Mutation,
        required_right: kr_protocol::rights::ActionRight::AgentCancel,
        operation: Nullable::some(kr_protocol::gateway::RichOperation::TurnCancel),
        provenance: kr_protocol::broker::ActionProvenance::UpstreamTypedRpc,
    });
    table
}

/// One end of a connected pair of local sockets: a Unix socket pair where the platform has one,
/// and otherwise a loopback connection. This suite needs two connected streams and nothing of the
/// endpoint they stand in for: a launched agent's endpoint on Windows is a named pipe, and the
/// `windows_endpoint` suite runs that.
#[cfg(unix)]
type SocketStream = tokio::net::UnixStream;
#[cfg(not(unix))]
type SocketStream = tokio::net::TcpStream;

/// Makes one connected pair of local sockets.
#[cfg(unix)]
fn socket_pair() -> (SocketStream, SocketStream) {
    tokio::net::UnixStream::pair().expect("a socket pair is made")
}

/// Makes one connected pair of local sockets, over loopback.
#[cfg(not(unix))]
fn socket_pair() -> (SocketStream, SocketStream) {
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .expect("a loopback listener binds");
    let here = std::net::TcpStream::connect(listener.local_addr().expect("it has an address"))
        .expect("the loopback connection is made");
    let (there, _) = listener
        .accept()
        .expect("the loopback connection is accepted");
    let ready = |stream: std::net::TcpStream| {
        stream
            .set_nodelay(true)
            .expect("the connection sends at once");
        stream
            .set_nonblocking(true)
            .expect("the connection is made non-blocking");
        tokio::net::TcpStream::from_std(stream).expect("the runtime takes the connection")
    };
    (ready(here), ready(there))
}

/// The real transport of a session's one gateway connection, over a socket pair, to an upstream
/// the test plays: it reads everything the connection writes to it, and says only what the test has
/// the connection's owner read.
struct RealTransport {
    owner: Arc<kr_worker::broker::Duplex>,
    /// Everything the upstream has read, in the lines it was written in.
    read: Arc<std::sync::Mutex<String>>,
    driving: tokio::task::JoinHandle<()>,
    reading: tokio::task::JoinHandle<()>,
    /// The terminal's end, kept open.
    _client: SocketStream,
}

impl Drop for RealTransport {
    fn drop(&mut self) {
        self.reading.abort();
        self.driving.abort();
    }
}

/// Opens the connection and binds its transport to the session's instance.
async fn real_transport(host: &Host) -> RealTransport {
    real_transport_with(host, upstream_rich()).await
}

/// Opens the connection and binds its transport to the session's instance, over a rich table that
/// lists the operations `rich` does.
async fn real_transport_with(
    host: &Host,
    rich: kr_protocol::gateway::RichMethodTable,
) -> RealTransport {
    let reading = kr_worker::broker::reading::Reading::spelling(&rich);
    real_transport_over(host, upstream_table(), rich, reading).await
}

/// Opens the connection and binds its transport to the session's instance, as the program's own
/// gateway socket does: the connection carries the answers to its own requests, and the instance's
/// operations. The tables are the ones pinned, and `reading` is what the core reads out of the
/// stream and how it answers.
async fn real_transport_over(
    host: &Host,
    table: kr_protocol::gateway::DeclarativeTable,
    rich: kr_protocol::gateway::RichMethodTable,
    reading: kr_worker::broker::reading::Reading,
) -> RealTransport {
    let broker = host.service.broker();
    broker
        .pin_table(instance(), installed(), table, rich)
        .expect("the installed tables are pinned");
    broker
        .pin_reading(
            instance(),
            &PluginId::new("kalareach.codex").expect("valid"),
            reading,
        )
        .expect("what the connector spells is pinned");
    let connection = broker
        .open_native_connection(
            instance(),
            &[9; 32],
            &ProcessStartIdentity::new(41, ProcessStartSource::MacosProcBsdInfo, 900),
            &PluginId::new("kalareach.codex").expect("valid"),
            "1",
        )
        .expect("the native connection is authenticated");
    let (upstream_here, upstream_there) = socket_pair();
    let (client_here, client_there) = socket_pair();
    let (owner, writes) = kr_worker::broker::Duplex::new(
        Arc::clone(broker),
        connection,
        kr_worker::broker::Framing::new(kr_protocol::gateway::NativeFraming::JsonLines),
        upstream_here,
        tokio::io::split(client_here).1,
        kr_protocol::ids::EnvironmentId::new(Uuid::from_bytes([4; 16])),
        "agent-user",
    );
    let driving = tokio::spawn(writes);
    let carrying = owner.dispatch().expect("it carries operations");
    broker.bind_connection_dispatch(
        connection,
        Arc::clone(&carrying) as Arc<dyn UpstreamDispatch>,
    );
    broker
        .bind_dispatch(instance(), carrying)
        .expect("the transport is bound");

    // An upstream that reads everything and answers nothing.
    let read = Arc::new(std::sync::Mutex::new(String::new()));
    let reading = {
        let read = Arc::clone(&read);
        tokio::spawn(async move {
            let (reader, _writer) = tokio::io::split(upstream_there);
            let mut reader = tokio::io::BufReader::new(reader);
            loop {
                let mut line = String::new();
                match tokio::io::AsyncBufReadExt::read_line(&mut reader, &mut line).await {
                    Ok(0) | Err(_) => return,
                    Ok(_) => read
                        .lock()
                        .expect("the record is not poisoned")
                        .push_str(&line),
                }
            }
        })
    };
    RealTransport {
        owner,
        read,
        driving,
        reading,
        _client: client_there,
    }
}

impl RealTransport {
    /// The identifier the host sent its `number`th request under, as the upstream read it, once
    /// the upstream has read that many.
    async fn identifier_of(&self, number: usize) -> String {
        let started = std::time::Instant::now();
        loop {
            let line = self
                .read
                .lock()
                .expect("the record is not poisoned")
                .lines()
                .nth(number - 1)
                .map(str::to_owned);
            if let Some(line) = line {
                let frame: serde_json::Value = serde_json::from_str(&line).expect("a frame");
                return frame["id"].to_string();
            }
            assert!(
                started.elapsed() < LIVENESS_DEADLINE,
                "the upstream read {number} requests by now"
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }

    /// The upstream says something to the connection's owner, as its reader would hand it over.
    async fn says(&self, frame: &str) -> Result<kr_worker::broker::Carried, BrokerError> {
        self.owner
            .from_upstream(frame.as_bytes(), TimestampMs::new(5))
            .await
    }
}

/// Section 9 and KR-REQ-11.33: a request that went in full and was never answered leaves a receipt
/// nobody can read as applied.
///
/// The transport here is the real one, over a real socket pair. The upstream reads the whole frame
/// and says nothing, which is the case a queue-shaped transport cannot tell from success: the
/// bytes went, so nothing failed, and the upstream never acted, so nothing succeeded. What the
/// caller is told and what the receipt says is that nobody can establish it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_09_a_request_that_went_and_was_never_answered_leaves_an_unknown_receipt() {
    let host = host().await;
    register(&host, None);
    let transport = real_transport(&host).await;
    let read = Arc::clone(&transport.read);
    let mut client = cli(&host).await;
    let mutation = prompt_mutation(&client, &host, 31);
    let action_id = mutation.action_id;
    let outcome = tokio::time::timeout(LIVENESS_DEADLINE, send(&mut client, mutation))
        .await
        .expect("the worker answers within its own deadline");
    let Outcome::Error(failure) = outcome else {
        panic!("an operation nobody acknowledged is not a success: {outcome:?}");
    };
    assert_eq!(
        failure.code,
        ErrorCode::OutcomeUnknown,
        "the frame went and the upstream did not answer, which is an outcome nobody can establish"
    );
    assert!(
        read.lock()
            .expect("the record is not poisoned")
            .contains("session/prompt"),
        "and the whole frame did reach the upstream: {}",
        read.lock().expect("the record is not poisoned")
    );
    assert_eq!(
        receipt(&mut client, action_id).await.state,
        ReceiptState::Unknown,
        "a frame that went and was never acknowledged is never applied and never refused"
    );
    let carried = read
        .lock()
        .expect("the record is not poisoned")
        .matches("session/prompt")
        .count();
    assert_eq!(carried, 1, "the operation went exactly once");

    // The same action again. Its receipt is the one this host already wrote, and nothing about it
    // reaches the upstream a second time: an outcome nobody can establish is never retried.
    let mut repeat = prompt_mutation(&client, &host, 32);
    repeat.action_id = action_id;
    let repeated = tokio::time::timeout(LIVENESS_DEADLINE, send(&mut client, repeat))
        .await
        .expect("the worker answers");
    // The worker answers with the receipt it already wrote rather than carrying the action out
    // again, which is what makes repeating one safe.
    let Outcome::Ok(value) = repeated else {
        panic!("the recorded receipt is what a repeat is answered with: {repeated:?}");
    };
    let replayed = format!("{:?}", value.as_value());
    assert!(
        replayed.contains("unknown"),
        "the receipt this host already wrote is what a repeat is answered with: {replayed}"
    );
    assert_eq!(
        read.lock()
            .expect("the record is not poisoned")
            .matches("session/prompt")
            .count(),
        carried,
        "and nothing of it went a second time"
    );
    assert_eq!(
        receipt(&mut client, action_id).await.state,
        ReceiptState::Unknown,
        "its receipt still says what it said"
    );

    drop(transport);
}

/// What the journal holds of the observations made about one action.
fn observations_of(
    host: &Host,
    receipt: &kr_protocol::receipt::Receipt,
) -> Vec<kr_protocol::action::ActionObservation> {
    host.service
        .runtime()
        .session()
        .journal_mut()
        .expect("the session journals")
        .observations(&receipt.actor_id, receipt.action_id)
        .expect("the observations are read")
}

/// Waits until the journal holds an observation about the action, and returns what it holds.
async fn until_observed(
    host: &Host,
    receipt: &kr_protocol::receipt::Receipt,
) -> Vec<kr_protocol::action::ActionObservation> {
    let started = std::time::Instant::now();
    loop {
        let seen = observations_of(host, receipt);
        if !seen.is_empty() {
            return seen;
        }
        assert!(
            started.elapsed() < LIVENESS_DEADLINE,
            "the journal holds no observation of the action by now"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

/// Waits until the action's receipt says `state`.
async fn until_receipt(
    client: &mut Client<impl Codec>,
    action_id: ActionId,
    state: ReceiptState,
) -> kr_protocol::receipt::Receipt {
    let started = tokio::time::Instant::now();
    loop {
        // A read the worker refuses as transient is asked again inside this wait's own bound, not
        // in a second bound of its own.
        let read = receipt_by(client, action_id, started + LIVENESS_DEADLINE).await;
        // The time is judged before the state: a state that is read after the bound does not pass.
        assert!(
            started.elapsed() < LIVENESS_DEADLINE,
            "the receipt did not say {state} within the bound: the read that came after it says {}",
            read.state
        );
        if read.state == state {
            return read;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

/// Sends a prompt the upstream does not answer within the shortened deadline, and returns the
/// action whose receipt says nobody can establish what became of it.
async fn unanswered_prompt(
    client: &mut LocalClient,
    host: &Host,
    request_id: u64,
) -> kr_protocol::receipt::Receipt {
    let mutation = prompt_mutation(client, host, request_id);
    let action_id = mutation.action_id;
    let Outcome::Error(failure) = send(client, mutation).await else {
        panic!("an operation nobody acknowledged is not a success");
    };
    assert_eq!(failure.code, ErrorCode::OutcomeUnknown);
    let unknown = receipt(client, action_id).await;
    assert_eq!(unknown.state, ReceiptState::Unknown);
    unknown
}

/// Section 9 and KR-REQ-09.05: an upstream that answers an operation after the host stopped
/// waiting has said, by the identifier the host sent the operation under, what became of it. That
/// is correlation evidence the receipt contract lets settle an unknown outcome: a success reply
/// makes it applied, an error that proves the operation was not acted on makes it refused, and any
/// other error is recorded and settles nothing. Whatever the evidence says, the receipt stays what
/// it was when it is not unknown, and a screen the host parsed never settles it (section 9).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_09_05_a_reply_after_the_deadline_is_correlation_evidence_that_settles_an_unknown_receipt()
 {
    use kr_protocol::action::{ActionObservation, ObservationProvenance, ObservedResult};

    let host = host().await;
    register(&host, None);
    let transport = real_transport(&host).await;
    transport
        .owner
        .set_acknowledgement_deadline(std::time::Duration::from_millis(20));
    let mut client = cli(&host).await;

    // A success reply, late: the operation was acted on.
    let unknown = unanswered_prompt(&mut client, &host, 31).await;
    let id = transport.identifier_of(1).await;
    transport
        .says(&format!(r#"{{"id":{id},"result":{{}}}}"#))
        .await
        .expect("the reply is carried");
    let applied = until_receipt(&mut client, unknown.action_id, ReceiptState::Applied).await;
    assert!(
        !applied.error.is_present(),
        "an applied receipt does not keep the failure of the wait: {:?}",
        applied.error
    );
    let seen = observations_of(&host, &applied);
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0].provenance,
        ObservationProvenance::UpstreamCorrelation
    );
    assert_eq!(seen[0].claimed_result, ObservedResult::Applied);
    // The same reply again settles nothing and records nothing more.
    let _ = transport
        .says(&format!(r#"{{"id":{id},"result":{{}}}}"#))
        .await;
    assert_eq!(observations_of(&host, &applied).len(), 1);
    // The receipt a retry is answered with is the settled one, and the result the retry returns is
    // the one a mutation answered on time has: it names the identifier the prompt was sent under.
    assert_eq!(
        receipt(&mut client, unknown.action_id).await.state,
        ReceiptState::Applied
    );
    let mut retry = prompt_mutation(&client, &host, 34);
    retry.action_id = unknown.action_id;
    let Outcome::Ok(replayed) = send(&mut client, retry).await else {
        panic!("a retry of a settled prompt is answered with its result");
    };
    let result: kr_protocol::agent::AgentMutationResult = replayed
        .to_typed()
        .expect("the result is the one a mutation has");
    assert_eq!(
        result.provenance,
        kr_protocol::broker::ActionProvenance::UpstreamTypedRpc
    );
    assert_eq!(
        result.upstream_request_id.as_ref().map(ToString::to_string),
        Some(id.clone())
    );

    // An error that says the frame was never a call the upstream could make: the operation was
    // not acted on.
    let unknown = unanswered_prompt(&mut client, &host, 32).await;
    let id = transport.identifier_of(2).await;
    transport
        .says(&format!(
            r#"{{"id":{id},"error":{{"code":-32602,"message":"no such parameter"}}}}"#
        ))
        .await
        .expect("the reply is carried");
    let refused = until_receipt(&mut client, unknown.action_id, ReceiptState::Refused).await;
    assert!(
        refused.error.is_present(),
        "a refused receipt says what the upstream refused"
    );
    assert_eq!(
        observations_of(&host, &refused)[0].claimed_result,
        ObservedResult::Refused
    );

    // An error that says the operation failed and not that it did not happen: recorded, and the
    // receipt stays unknown.
    let unknown = unanswered_prompt(&mut client, &host, 33).await;
    let id = transport.identifier_of(3).await;
    transport
        .says(&format!(
            r#"{{"id":{id},"error":{{"code":-32603,"message":"internal error"}}}}"#
        ))
        .await
        .expect("the reply is carried");
    let seen = until_observed(&host, &unknown).await;
    assert_eq!(seen.len(), 1, "the evidence is recorded");
    assert_eq!(seen[0].claimed_result, ObservedResult::Indeterminate);
    assert_eq!(
        receipt(&mut client, unknown.action_id).await.state,
        ReceiptState::Unknown
    );

    // Control: a screen the host parsed that claims the same operation was applied is recorded and
    // changes nothing, however clearly it reads.
    let screen = ActionObservation {
        action_id: unknown.action_id,
        provenance: ObservationProvenance::InferredScreen,
        subject: "agent.prompt:screen".to_owned(),
        subject_revision: Nullable::null(),
        source_cursor: Nullable::null(),
        claimed_result: ObservedResult::Applied,
        observed_at_ms: TimestampMs::new(9),
    };
    let after = host
        .service
        .runtime()
        .session()
        .journal_mut()
        .expect("the session journals")
        .record_observation(&unknown.actor_id, &screen)
        .expect("the observation is recorded");
    assert_eq!(after.state, ReceiptState::Unknown);
    assert_eq!(observations_of(&host, &unknown).len(), 2);
}

/// KR-REQ-09.05: the host's own deadline for an operation can pass before the transport's wait for
/// the upstream's answer has ended. The receipt then says unknown, and the reply that comes later
/// still settles it. The case passes the worker's deadline itself, at its wait for the answer once
/// the upstream has read the request, so what decides is that order and not a delay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_09_05_a_reply_after_the_workers_own_deadline_still_settles_the_receipt() {
    let host = host().await;
    register(&host, None);
    let transport = real_transport(&host).await;
    transport
        .owner
        .set_acknowledgement_deadline(std::time::Duration::from_secs(3_600));
    host.service
        .set_upstream_deadline_for_tests(LIVENESS_DEADLINE);
    let mut client = cli(&host).await;
    let mutation = prompt_mutation(&client, &host, 31);
    let action_id = mutation.action_id;
    write_mutation(&mut client, mutation).await;
    // The upstream has read the request, which the call queued. The deadline passes at the wait for
    // the answer, which is held until the call has returned and so exists only then.
    let id = transport.identifier_of(1).await;
    host.service.pass_the_answers_deadline_for_tests();
    let Outcome::Error(failure) = outcome_of(&mut client).await else {
        panic!("an operation nobody acknowledged is not a success");
    };
    assert_eq!(failure.code, ErrorCode::OutcomeUnknown);
    let unknown = receipt(&mut client, action_id).await;
    assert_eq!(unknown.state, ReceiptState::Unknown);
    transport
        .says(&format!(r#"{{"id":{id},"result":{{}}}}"#))
        .await
        .expect("the reply is carried");
    until_receipt(&mut client, unknown.action_id, ReceiptState::Applied).await;
}

/// KR-REQ-12.09: a prompt the upstream answers over the program's own gateway connection ends with
/// a typed result. The word is the transport's, taken from the answer the real connection carried:
/// it is in the result the caller is given, and in the result the applied receipt keeps and a retry
/// is answered with. An applied receipt keeps no channel mark, so the journal stores none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_09_a_prompt_the_upstream_answers_ends_with_a_typed_result() {
    let host = host().await;
    register(&host, None);
    let transport = real_transport(&host).await;
    // Neither wait ends before the reply the case sends, whatever the machine's load.
    transport
        .owner
        .set_acknowledgement_deadline(std::time::Duration::from_secs(3_600));
    host.service
        .set_upstream_deadline_for_tests(LIVENESS_DEADLINE);
    let mut client = cli(&host).await;
    let mutation = prompt_mutation(&client, &host, 31);
    let action_id = mutation.action_id;
    let mut retry = prompt_mutation(&client, &host, 32);
    retry.action_id = action_id;

    write_mutation(&mut client, mutation).await;
    let id = transport.identifier_of(1).await;
    transport
        .says(&format!(r#"{{"id":{id},"result":{{}}}}"#))
        .await
        .expect("the reply is carried");
    let Outcome::Ok(answered) = outcome_of(&mut client).await else {
        panic!("a prompt the upstream answered in time is applied");
    };
    let result: kr_protocol::agent::AgentMutationResult = answered
        .to_typed()
        .expect("the result is the one a mutation has");
    assert_eq!(
        result.provenance,
        kr_protocol::broker::ActionProvenance::UpstreamTypedRpc,
        "a result of the typed connection says it came by a typed request"
    );
    assert_eq!(
        result.upstream_request_id.as_ref().map(ToString::to_string),
        Some(id),
        "and it names the identifier the prompt was sent under"
    );
    assert_eq!(
        receipt(&mut client, action_id).await.state,
        ReceiptState::Applied
    );

    // The receipt keeps the result, so a retry is answered with the same word.
    let Outcome::Ok(kept) = send(&mut client, retry).await else {
        panic!("a retry of an applied prompt is answered with its result");
    };
    let kept: kr_protocol::agent::AgentMutationResult =
        kept.to_typed().expect("the kept result is a mutation's");
    assert_eq!(
        kept.provenance,
        kr_protocol::broker::ActionProvenance::UpstreamTypedRpc,
        "the receipt keeps the word the result had"
    );
    assert_eq!(
        stored_provenance(&host, action_id),
        None,
        "an applied receipt keeps no channel mark, and the journal stores none"
    );
}

/// KR-REQ-12.09: a prompt admitted while the program's own gateway connection carries the
/// instance's operations holds the typed word. The admission takes it from the connection's
/// transport, which keeps the trait's default. The result of a prompt carries the word the
/// transport sets when it answers, not the admission's, so the admission's is read on the
/// admission itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_09_a_prompt_admitted_on_the_connection_records_a_typed_word() {
    let host = host().await;
    register(&host, None);
    let _transport = real_transport(&host).await;
    let broker = host.service.broker();
    let caller = kr_worker::broker::Caller {
        actor_id: kr_protocol::ids::ActorId::new("automation-1").expect("valid"),
        grant_id: None,
        ingress: kr_protocol::actor::ActorIngress::Workflow,
        device_id: None,
    };
    let params = AgentPromptParams {
        target: AgentMutationTarget {
            subject: subject(host.session_id, instance()),
            binding_revision: AgentBindingRevision::new(1),
        },
        draft_id: Nullable::null(),
        text: Nullable::some(PromptText::new("run the checks").expect("valid")),
    };
    let admitted = broker
        .admit_prompt(&caller, &params, None, false, TimestampMs::new(5))
        .expect("the connection's transport admits the prompt");
    assert_eq!(
        admitted.provenance(),
        kr_protocol::broker::ActionProvenance::UpstreamTypedRpc,
        "the admission of a prompt the typed connection will carry holds the typed word"
    );
    broker.abandon(&admitted);
}

/// KR-REQ-12.09: an approval the upstream asks over the program's own gateway connection, and a
/// person answers, is answered over the same connection and ends with a typed result. The request
/// arrives through the connection's owner and is given its meaning by the connector's table; the
/// answer is the frame the upstream reads, and the word is in the result the caller is given and in
/// the one the applied receipt keeps.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_09_an_approval_answered_over_the_connection_ends_with_a_typed_result() {
    let host = host().await;
    register(&host, None);
    trust_approval_interpreter(&host);
    let method =
        kr_protocol::ids::UpstreamMethod::new("session/request_permission").expect("valid");
    let reading = kr_worker::broker::reading::Reading {
        answers: Some(kr_worker::broker::reading::AnswerShape {
            methods: [method].into_iter().collect(),
            result_member: "option_id".to_owned(),
            values: [("allow".to_owned(), "allow".to_owned())]
                .into_iter()
                .collect(),
            offered: vec![kr_protocol::broker::OfferedDecision {
                option_id: "allow".to_owned(),
                label: "Allow".to_owned(),
            }],
        }),
        ..Default::default()
    };
    let transport = real_transport_over(&host, approval_table(), upstream_rich(), reading).await;

    // The upstream asks, and the connection's own table gives the request its meaning.
    let carried = transport
        .says(r#"{"id":21,"method":"session/request_permission"}"#)
        .await
        .expect("the request is carried");
    let kr_worker::broker::Carried::UpstreamRequest {
        resource_id: Some(resource_id),
        ..
    } = carried
    else {
        panic!("the request is recorded as one that expects an answer: {carried:?}");
    };
    host.service
        .set_upstream_deadline_for_tests(LIVENESS_DEADLINE);
    let mut client = cli(&host).await;
    let mutation = approval_mutation(&client, &host, 51, resource_id);
    let action_id = mutation.action_id;
    let mut retry = approval_mutation(&client, &host, 52, resource_id);
    retry.action_id = action_id;

    let outcome = send(&mut client, mutation).await;
    let Outcome::Ok(answered) = outcome else {
        panic!("an answer the connection carried is applied: {outcome:?}");
    };
    let result: kr_protocol::agent::AgentApprovalRespondResult = answered
        .to_typed()
        .expect("the result is the one an approval has");
    assert_eq!(
        result.mutation.provenance,
        kr_protocol::broker::ActionProvenance::UpstreamTypedRpc,
        "an answer the connection carried is a typed result"
    );
    assert_eq!(
        result.state,
        kr_protocol::gateway::PendingState::Resolved,
        "the request is resolved by the answer"
    );

    // The upstream read the answer, under the identifier it asked with.
    let id = transport.identifier_of(1).await;
    assert_eq!(id, "21", "the answer carries the identifier of the request");
    let line = transport
        .read
        .lock()
        .expect("the record is not poisoned")
        .lines()
        .next()
        .map(str::to_owned)
        .expect("the upstream read a frame");
    let frame: serde_json::Value = serde_json::from_str(&line).expect("a frame");
    assert_eq!(
        frame["result"]["option_id"], "allow",
        "the answer names the decision: {line}"
    );
    assert!(
        frame.get("method").is_none(),
        "an answer is not a request: {line}"
    );
    assert_eq!(
        receipt(&mut client, action_id).await.state,
        ReceiptState::Applied
    );

    // The receipt keeps the result, so a retry is answered with the same word.
    let Outcome::Ok(kept) = send(&mut client, retry).await else {
        panic!("a retry of an applied answer is answered with its result");
    };
    let kept: kr_protocol::agent::AgentApprovalRespondResult =
        kept.to_typed().expect("the kept result is an approval's");
    assert_eq!(
        kept.mutation.provenance,
        kr_protocol::broker::ActionProvenance::UpstreamTypedRpc,
        "the receipt keeps the word the result had"
    );
}

/// KR-REQ-09.05: the reply that comes after the deadline to an action of a package settles its
/// receipt with the result that action has. A retry of the call is answered with the result of an
/// action, which names the action, the identifier it was sent under and the turn it acted on, as
/// the result of a cancellation answered on time does, and not with the result of a plain mutation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_09_05_a_reply_after_the_deadline_to_a_package_action_is_kept_as_that_actions_result()
 {
    let host = host().await;
    register(&host, None);
    record_evidence(
        &host,
        "agent.cancel",
        CapabilityRevision::new(1),
        kr_protocol::broker::InstanceCapabilityState::QualifiedAvailable,
    );
    let refused = host
        .service
        .broker()
        .register_actions(binding(), &[cancel_declaration()])
        .expect("the action is registered");
    assert!(refused.is_empty(), "{refused:?}");
    let transport = real_transport_with(&host, upstream_rich_cancelling()).await;
    transport
        .owner
        .set_acknowledgement_deadline(std::time::Duration::from_millis(20));
    host.service
        .broker()
        .set_turn(
            instance(),
            Some(kr_protocol::ids::AgentTurnId::new("turn-1").expect("valid")),
        )
        .expect("a turn is running");
    let mut client = cli(&host).await;
    let window_id = client.action_window().action_window_id.clone();
    let mutation = plugin_invocation(&host, 40, window_id, "turn.cancel", Nullable::null(), b"{}");
    let action_id = mutation.action_id;
    let mut retry = mutation.clone();
    retry.request_id = RequestId::new(41);

    let Outcome::Error(failure) = send(&mut client, mutation).await else {
        panic!("a cancellation nobody acknowledged is not a success");
    };
    assert_eq!(failure.code, ErrorCode::OutcomeUnknown);
    assert_eq!(
        receipt(&mut client, action_id).await.state,
        ReceiptState::Unknown
    );
    // Waits until the upstream has read the request, whose record the reader task keeps.
    let id = transport.identifier_of(1).await;
    assert!(
        transport
            .read
            .lock()
            .expect("the record is not poisoned")
            .contains("turn/interrupt"),
        "the cancellation reached the upstream"
    );
    transport
        .says(&format!(r#"{{"id":{id},"result":{{}}}}"#))
        .await
        .expect("the reply is carried");
    until_receipt(&mut client, action_id, ReceiptState::Applied).await;

    let Outcome::Ok(replayed) = send(&mut client, retry).await else {
        panic!("a retry of a settled action is answered with its result");
    };
    let result: kr_protocol::agent::PluginActionInvokeResult = replayed
        .to_typed()
        .expect("the result is the one an action has");
    assert_eq!(result.action.as_str(), "turn.cancel");
    let mutation = result
        .mutation
        .as_ref()
        .expect("the cancellation went upstream");
    assert_eq!(
        mutation.provenance,
        kr_protocol::broker::ActionProvenance::UpstreamTypedRpc
    );
    assert_eq!(
        mutation
            .upstream_request_id
            .as_ref()
            .map(ToString::to_string),
        Some(id),
        "it names the identifier the cancellation was sent under"
    );
    assert_eq!(
        mutation
            .turn_id
            .as_ref()
            .map(kr_protocol::ids::AgentTurnId::as_str),
        Some("turn-1"),
        "and the turn it cancelled"
    );
}

/// KR-REQ-23.30 and KR-REQ-11.28: the cancellation a package declares, which the host carries out
/// itself, is held to the package's grant until its call. The grant is withdrawn by a narrower
/// installation while the call waits for the thread that makes it, with the binding's revision
/// where it was: nothing reaches the upstream, the receipt says refused and the caller is told
/// `PERMISSION_DENIED`. The control, a component fault, disables the binding's rich capabilities
/// and lets the admitted cancellation finish: it reaches the upstream.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_23_30_a_declared_cancellation_whose_grant_is_withdrawn_before_its_call_is_refused_there()
 {
    for withdrawn in [true, false] {
        let host = host().await;
        register(&host, None);
        record_evidence(
            &host,
            "agent.cancel",
            CapabilityRevision::new(1),
            kr_protocol::broker::InstanceCapabilityState::QualifiedAvailable,
        );
        let refused = host
            .service
            .broker()
            .register_actions(binding(), &[cancel_declaration()])
            .expect("the action is registered");
        assert!(refused.is_empty(), "{refused:?}");
        let transport = real_transport_with(&host, upstream_rich_cancelling()).await;
        transport
            .owner
            .set_acknowledgement_deadline(std::time::Duration::from_millis(20));
        host.service
            .broker()
            .set_turn(
                instance(),
                Some(kr_protocol::ids::AgentTurnId::new("turn-1").expect("valid")),
            )
            .expect("a turn is running");
        let mut client = cli(&host).await;
        let window_id = client.action_window().action_window_id.clone();
        let mutation =
            plugin_invocation(&host, 50, window_id, "turn.cancel", Nullable::null(), b"{}");
        let action_id = mutation.action_id;

        let (arrived, release) = host.service.broker().pause_before_submit();
        let sending = tokio::spawn(async move {
            let outcome = send(&mut client, mutation).await;
            (outcome, client)
        });
        tokio::task::spawn_blocking(move || arrived.recv_timeout(LIVENESS_DEADLINE))
            .await
            .expect("the wait ends")
            .expect("the call reaches the thread that makes the transport's call");
        if withdrawn {
            host.service
                .broker()
                .withdraw_grant(binding(), BrokerGrant::UpstreamAction)
                .expect("the installation narrows");
        } else {
            host.service
                .broker()
                .disable_rich(binding(), "the component faulted");
        }
        release.send(()).expect("the call is let go");

        let (outcome, mut client) = sending.await.expect("the mutation is answered");
        if withdrawn {
            let Outcome::Error(error) = outcome else {
                panic!("a cancellation whose grant was withdrawn was carried: {outcome:?}");
            };
            assert_eq!(error.code, ErrorCode::PermissionDenied, "{error:?}");
            assert_eq!(
                receipt(&mut client, action_id).await.state,
                ReceiptState::Refused
            );
            assert!(
                !transport
                    .read
                    .lock()
                    .expect("the record is not poisoned")
                    .contains("turn/interrupt"),
                "nothing reached the upstream"
            );
        } else {
            let id = transport.identifier_of(1).await;
            assert!(
                transport
                    .read
                    .lock()
                    .expect("the record is not poisoned")
                    .contains("turn/interrupt"),
                "a fault lets what was admitted finish: the cancellation reached the upstream"
            );
            transport
                .says(&format!(r#"{{"id":{id},"result":{{}}}}"#))
                .await
                .expect("the reply is carried");
            until_receipt(&mut client, action_id, ReceiptState::Applied).await;
        }
    }
}

/// The suite's instance with a package bound to it from the admissions, so that a snapshot reaches
/// its binding as it reaches any installed one: the descriptor's binding is forgotten and the
/// package's takes its place, with the declared cancellation registered on it.
struct Installed {
    admissions: kr_worker::broker::catalogue::Admissions,
    sources: kr_worker::broker::connectors::ConnectorSources,
    package: kr_protocol::admission::AdmittedPackage,
    _packages: tempfile::TempDir,
}

impl Installed {
    fn bind(host: &Host) -> Self {
        use kr_worker::broker::catalogue::testing;
        use kr_worker::broker::connectors::fixture;
        let packages = tempfile::tempdir().expect("a directory on the internal disk");
        let source = fixture::package(
            packages.path(),
            std::path::Path::new(fixture::FORWARDER),
            &fixture::Shape::claude_code(),
        )
        .expect("the package is written");
        let package = testing::admitted(&source);
        let admissions = kr_worker::broker::catalogue::Admissions::new();
        let sources = kr_worker::broker::connectors::ConnectorSources::new();
        let broker = host.service.broker();
        let frame = testing::hand_over(
            &admissions,
            &sources,
            broker,
            testing::Snapshot::admitting(1, vec![package.clone()]),
        );
        broker.forget_binding(binding());
        broker
            .bind(
                binding(),
                instance(),
                source.package_digest,
                frame,
                kr_worker::broker::binder::MatchedExecutable {
                    path: "/usr/local/bin/claude".to_owned(),
                    digest: Digest256::from_bytes(fixture::QUALIFIED_DIGEST),
                },
                kr_ipc::now_ms(),
            )
            .expect("the package binds from the admissions");
        let refused = broker
            .register_actions(binding(), &[cancel_declaration()])
            .expect("the action is registered");
        assert!(refused.is_empty(), "{refused:?}");
        Self {
            admissions,
            sources,
            package,
            _packages: packages,
        }
    }

    /// A snapshot that revokes the package's release under the policy that disables at once.
    fn revoke(&self, host: &Host, round: u64) {
        use kr_worker::broker::catalogue::testing;
        testing::hand_over(
            &self.admissions,
            &self.sources,
            host.service.broker(),
            testing::Snapshot {
                policy: kr_protocol::admission::RevocationPolicy::DisableAtOnce,
                releases: vec![kr_protocol::admission::ReleaseState {
                    revocation: Nullable::some(kr_protocol::admission::AdmissionRevocation {
                        reason: "compromised".to_owned(),
                        revoked_at: TimestampMs::new(5),
                        statement: "Do not run this release.".to_owned(),
                    }),
                    ..testing::release_of(&self.package)
                }],
                ..testing::Snapshot::admitting(round, Vec::new())
            },
        );
    }
}

/// KR-REQ-25.22 and KR-REQ-23.30: the count that keeps a binding that is due to end belongs to the
/// thread that makes the transport's call, and not to the future that waits for it. The service's
/// deadline stops the caller's wait while that thread stands at its pause; a revocation lands, and
/// the binding stays, ending, while the call is still to be made. When the call has been made the
/// action has reached the upstream, and the binding closes at a snapshot after it.
///
/// The case waits for the thread's pause through a blocking thread of its own and never through a
/// timer of the runtime, which is what the deadline runs on. The deadline starts before the thread
/// is made, so a short one could pass before the thread reaches its pause on a loaded runner. The
/// service's deadline is therefore the longest wait this suite allows, and the case ends the wait
/// itself, as the deadline ends it, once the signal of the pause has come: the caller is told only
/// after the thread stands at its pause.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_25_22_an_ending_binding_stays_while_the_thread_of_a_cancellation_whose_deadline_passed_still_stands()
 {
    let host = host().await;
    register(&host, None);
    let installed = Installed::bind(&host);
    // The evidence is recorded for the binding that stands now: a binding that changed would have
    // invalidated what was recorded before it.
    record_evidence(
        &host,
        "agent.cancel",
        CapabilityRevision::new(1),
        kr_protocol::broker::InstanceCapabilityState::QualifiedAvailable,
    );
    let transport = real_transport_with(&host, upstream_rich_cancelling()).await;
    host.service
        .set_upstream_deadline_for_tests(LIVENESS_DEADLINE);
    host.service
        .broker()
        .set_turn(
            instance(),
            Some(kr_protocol::ids::AgentTurnId::new("turn-1").expect("valid")),
        )
        .expect("a turn is running");
    let mut client = cli(&host).await;
    let window_id = client.action_window().action_window_id.clone();
    let mut mutation =
        plugin_invocation(&host, 60, window_id, "turn.cancel", Nullable::null(), b"{}");
    let mut params: kr_protocol::agent::PluginActionInvokeParams =
        mutation.params.to_typed().expect("the parameters decode");
    params.plugin_id = installed.package.plugin_id.clone();
    mutation.params = ParamsValue::from_typed(&params).expect("encodes");

    let (arrived, release) = host.service.broker().pause_before_submit();
    let sending = tokio::spawn(async move {
        let outcome = send(&mut client, mutation).await;
        (outcome, client)
    });
    // The thread's arrival at its pause comes first; the wait for the upstream cannot end before
    // it, since nothing but the case ends it.
    let reached = tokio::task::spawn_blocking(move || arrived.recv_timeout(LIVENESS_DEADLINE))
        .await
        .expect("the wait ends");
    if reached.is_err() {
        // A refusal before the call is one the case did not mean to make: say what it was.
        assert!(
            sending.is_finished(),
            "the call never reached the thread that makes the transport's call"
        );
        panic!(
            "the caller was answered before the call reached its thread: {:?}",
            sending.await.expect("the mutation is answered").0
        );
    }
    // The service's wait for the call ends now, as its deadline ends it, while the thread stands at
    // its pause: the caller is told that the outcome cannot be established, and the future that
    // waited for the thread is gone.
    host.service.pass_the_calls_deadline_for_tests();
    let (outcome, _client) = sending.await.expect("the mutation is answered");
    let Outcome::Error(error) = outcome else {
        panic!("a cancellation whose call has not been made is not an applied one: {outcome:?}");
    };
    assert_eq!(error.code, ErrorCode::OutcomeUnknown, "{error:?}");

    installed.revoke(&host, 2);
    let record = host.service.broker().binding_record(binding());
    assert!(
        record.is_some(),
        "the binding stays while the thread's call is still to be made"
    );
    let ending = record.expect("the binding is there");
    assert!(ending.ending, "and is ending");
    assert!(
        !transport
            .read
            .lock()
            .expect("the record is not poisoned")
            .contains("turn/interrupt"),
        "nothing has reached the upstream yet"
    );

    release.send(()).expect("the call is let go");
    let _identifier = transport.identifier_of(1).await;
    assert!(
        transport
            .read
            .lock()
            .expect("the record is not poisoned")
            .contains("turn/interrupt"),
        "a revocation lets what was admitted finish: the cancellation reached the upstream"
    );
    // The thread ends its work just after its call, so the first snapshots after the call may
    // still find it; one that finds it ended closes the binding, and none closes it before.
    let started = std::time::Instant::now();
    let mut round = 2;
    while host.service.broker().binding_record(binding()).is_some() {
        assert!(
            started.elapsed() < LIVENESS_DEADLINE,
            "the binding closes once the thread's call has ended"
        );
        round += 1;
        installed.revoke(&host, round);
        tokio::task::spawn_blocking(|| std::thread::sleep(std::time::Duration::from_millis(20)))
            .await
            .expect("the pause ends");
    }
}

/// KR-REQ-09.05: a connection that has ended carries no evidence: a reply the upstream wrote
/// before the connection went is not read afterwards, and the receipt stays unknown.
///
/// The reply is refused where the connection reads, so it never reaches a claim. That the end of a
/// connection lets go of the claims and the answers it kept is the connection's own unit case in
/// the library.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_09_05_a_connection_that_ended_settles_nothing() {
    let host = host().await;
    register(&host, None);
    let transport = real_transport(&host).await;
    transport
        .owner
        .set_acknowledgement_deadline(std::time::Duration::from_millis(20));
    let mut client = cli(&host).await;
    let unknown = unanswered_prompt(&mut client, &host, 31).await;
    let id = transport.identifier_of(1).await;
    transport.owner.shutdown();
    transport
        .says(&format!(r#"{{"id":{id},"result":{{}}}}"#))
        .await
        .expect_err("a connection that ended reads nothing");
    assert_eq!(
        receipt(&mut client, unknown.action_id).await.state,
        ReceiptState::Unknown
    );
    assert!(observations_of(&host, &unknown).is_empty());
}

/// KR-REQ-11.35 and KR-REQ-11.37: the receipt journal and the broker's ledger are behind one
/// fence, and the host's own maintenance takes both out of it.
///
/// A fault of either store is the session's one journal condition. The receipt journal refusing an
/// acceptance fences the broker at its next decision, and the broker's ledger refusing a write
/// fences the receipt path: a prompt is refused before its marker either way. When the store takes
/// writes again, the maintenance pass writes the journal's gap first and then the broker's, and a
/// prompt is applied again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_11_37_one_fence_covers_the_receipt_journal_and_the_ledger_and_maintenance_lifts_it()
{
    let host = host().await;
    let upstream = Arc::new(CountingUpstream::default());
    register(
        &host,
        Some(Arc::clone(&upstream) as Arc<dyn UpstreamDispatch>),
    );
    let broker = Arc::clone(host.service.broker());
    let mut client = cli(&host).await;
    let mutation = prompt_mutation(&client, &host, 31);
    let applied = send(&mut client, mutation).await;
    assert!(matches!(applied, Outcome::Ok(_)), "{applied:?}");

    // The receipt journal refuses an acceptance: the store is full.
    let mut next = 0_u16;
    {
        let mut session = host.service.runtime().session();
        let journal = session.journal_mut().expect("the session journals");
        common::refuse_acceptance(journal, &mut next);
    }
    assert_eq!(
        broker.mode(),
        kr_protocol::gateway::GatewayMode::NativeOnlyVolatile,
        "the broker reads the journal's own condition, so it is behind the fence at once"
    );
    let mutation = prompt_mutation(&client, &host, 32);
    let refused = send(&mut client, mutation).await;
    let Outcome::Error(error) = refused else {
        panic!("a prompt is refused while the store is faulted: {refused:?}");
    };
    assert_eq!(error.code, ErrorCode::StorageUnavailable);

    // The store takes writes again. Maintenance writes the journal's gap, then the broker's, and
    // with no upstream owing a reconciliation rich work is back.
    {
        let mut session = host.service.runtime().session();
        session
            .journal_mut()
            .expect("the session journals")
            .release_size_cap()
            .expect("the store may grow again");
    }
    until_rich_work_is_back(&host).await;
    let mutation = prompt_mutation(&client, &host, 33);
    let applied = send(&mut client, mutation).await;
    assert!(matches!(applied, Outcome::Ok(_)), "{applied:?}");

    // Now the ledger refuses a write. That failure is the same condition, so the receipt path is
    // fenced by it before any prompt reaches the broker.
    broker
        .refuse_ledger_writes(true)
        .expect("the ledger's store is put in query-only mode");
    let failed = broker
        .bind_descriptor(
            BrokerBindingId::new(Uuid::from_bytes([77; 16])),
            instance(),
            PluginId::new("kalareach.other").expect("valid"),
            PublisherId::new("kalareach").expect("valid"),
            Digest256::from_bytes([6; 32]),
            BrokerGrants::granted([BrokerGrant::Observation]),
            None,
            TimestampMs::new(40),
        )
        .expect_err("the ledger's store refuses the write");
    assert_eq!(failed.code(), ErrorCode::StorageUnavailable);
    let mutation = prompt_mutation(&client, &host, 34);
    let refused = send(&mut client, mutation).await;
    let Outcome::Error(error) = refused else {
        panic!("a prompt is refused while the ledger is faulted: {refused:?}");
    };
    assert_eq!(error.code, ErrorCode::StorageUnavailable);
    assert_eq!(
        broker.mode(),
        kr_protocol::gateway::GatewayMode::NativeOnlyVolatile
    );

    broker
        .refuse_ledger_writes(false)
        .expect("the ledger takes writes again");
    until_rich_work_is_back(&host).await;
    let mutation = prompt_mutation(&client, &host, 35);
    let applied = send(&mut client, mutation).await;
    assert!(matches!(applied, Outcome::Ok(_)), "{applied:?}");
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        3,
        "only the prompts admitted outside the fence reached the upstream"
    );
}

/// KR-REQ-11.37: a receipt fault the broker never saw is still the broker's gap, and the host's
/// own maintenance recovers it.
///
/// Nothing asks the broker anything between the journal faulting and its store taking writes
/// again, so by the time maintenance runs the condition is healthy. Maintenance writes the
/// journal's gap first, and then the broker applies the fault it missed, enters the fence, writes
/// its own gap and, with nothing owed, returns to normal operation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_11_37_a_receipt_fault_the_broker_never_saw_is_still_its_gap() {
    let host = host().await;
    register(&host, None);
    let broker = Arc::clone(host.service.broker());
    assert!(broker.recorded_gaps().expect("the ledger reads").is_empty());

    {
        let mut session = host.service.runtime().session();
        let journal = session.journal_mut().expect("the session journals");
        common::refuse_acceptance(journal, &mut 0);
        journal
            .release_size_cap()
            .expect("the store may grow again");
    }
    until_rich_work_is_back(&host).await;

    assert_eq!(
        broker.recorded_gaps().expect("the ledger reads").len(),
        1,
        "the broker went behind the fence it missed and wrote its own gap down"
    );
}

/// The parameter list of an answer: the decision a person chose, one of the two a request offers.
fn decision_parameters() -> serde_json::Value {
    serde_json::json!({
        "parameters": [{
            "name": "decision",
            "kind": {
                "type": "choice",
                "choices": [
                    { "id": "allow", "label": "Allow" },
                    { "id": "deny", "label": "Deny" },
                ],
            },
            "label": "Decision",
            "required": true,
        }],
    })
}

/// Registers a plugin action that answers no request, on the approval tests' binding: a
/// component's `upstream.prompt` named `approval.answer`. It declares the decision parameter an
/// answer would carry, and nothing about it answers: the answer actions are those of
/// [`register_class_actions`].
fn register_component_prompt(host: &Host) {
    let declared: kr_plugin_sdk::effect::ActionDeclaration =
        serde_json::from_value(serde_json::json!({
            "id": "approval.answer",
            "label": "Answer",
            "effect": "upstream.prompt",
            "implementation": { "type": "component" },
            "parameters": decision_parameters(),
            "description": "A prompt its component prepares",
            "confirmation_required": false,
        }))
        .expect("a declaration the manifest format reads");
    host.service
        .broker()
        .register_actions(binding(), &[declared])
        .expect("the action is registered");
}

/// Offers one request on a second instance, so a pending resource exists that the first instance
/// cannot answer.
fn offer_elsewhere(host: &Host) -> kr_protocol::ids::PendingResourceId {
    let broker = host.service.broker();
    let elsewhere = ApplicationInstanceId::new(Uuid::from_bytes([3; 16]));
    let process = ProcessStartIdentity::new(42, ProcessStartSource::MacosProcBsdInfo, 901);
    broker
        .register_instance(
            elsewhere,
            IntegrationMode::Gateway,
            None,
            Some(ManagedProcess::new(
                elsewhere,
                process.clone(),
                TransportHandle {
                    transport: BrokerTransport::PrivateSocket,
                    application_instance_id: elsewhere,
                    executable_digest: Digest256::from_bytes([3; 32]),
                    process: process.clone(),
                },
                Credential::from_bytes([8; 32]),
                TimestampMs::new(1),
            )),
        )
        .expect("the second instance is registered");
    broker
        .pin_table(
            elsewhere,
            installed(),
            approval_table(),
            kr_protocol::gateway::RichMethodTable {
                table_version: kr_protocol::ids::MethodTableVersion::new(1),
                upstream_protocol_version: "1".to_owned(),
                entries: vec![kr_protocol::gateway::RichMethodEntry {
                    method: kr_protocol::ids::UpstreamMethod::new("session/cancel").expect("valid"),
                    class: kr_protocol::gateway::NativeMethodClass::Mutation,
                    required_right: kr_protocol::rights::ActionRight::AgentCancel,
                    operation: Nullable::some(kr_protocol::gateway::RichOperation::TurnCancel),
                    provenance: kr_protocol::broker::ActionProvenance::UpstreamTypedRpc,
                }],
            },
        )
        .expect("the second instance's tables are pinned");
    let connection = broker
        .open_native_connection(
            elsewhere,
            &[8; 32],
            &process,
            &PluginId::new("kalareach.codex").expect("valid"),
            "1",
        )
        .expect("the second native connection is authenticated");
    broker
        .forward_native(
            connection,
            br#"{"id":21,"method":"session/request_permission"}"#,
            TimestampMs::new(2),
        )
        .expect("forwarded")
        .1
        .expect("it expects a response")
        .resource_id
}

/// Sends one `plugin.action.invoke` of `action` naming a pending resource, or none, and returns
/// the refusal code and the state of the receipt it left.
async fn plugin_answer(
    client: &mut Client<impl Codec>,
    host: &Host,
    request_id: u64,
    action: &str,
    resource_id: Nullable<kr_protocol::ids::PendingResourceId>,
) -> (ErrorCode, ReceiptState) {
    let (error, action_id) = plugin_refusal(client, host, request_id, action, resource_id).await;
    (error.code, receipt(client, action_id).await.state)
}

/// Sends one `plugin.action.invoke` of `action` naming a pending resource, or none, and returns its
/// refusal and the action it was ([`send_until_decided`]).
async fn plugin_refusal(
    client: &mut Client<impl Codec>,
    host: &Host,
    request_id: u64,
    action: &str,
    resource_id: Nullable<kr_protocol::ids::PendingResourceId>,
) -> (kr_protocol::error::ProtocolError, ActionId) {
    let (outcome, action_id) = send_until_decided(client, host, |client| {
        plugin_invocation(
            host,
            request_id,
            client.action_window().action_window_id.clone(),
            action,
            resource_id,
            br#"{"decision":"allow"}"#,
        )
    })
    .await;
    let Outcome::Error(error) = outcome else {
        panic!("this host transmits no plugin action: {outcome:?}");
    };
    (error, action_id)
}

/// Section 5: an action the package's component prepares is admitted as any other, and refused
/// before its dispatch marker while its component is not registered with the plugin runtime, with
/// that reason.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_action_whose_component_is_not_registered_is_refused_before_its_marker() {
    let host = host().await;
    let upstream = Arc::new(CountingUpstream::default());
    register(
        &host,
        Some(Arc::clone(&upstream) as Arc<dyn UpstreamDispatch>),
    );
    register_component_prompt(&host);
    let mut client = cli(&host).await;
    let (error, action_id) =
        plugin_refusal(&mut client, &host, 40, "approval.answer", Nullable::null()).await;
    // The link has not registered the component yet, and will: asking again can succeed.
    assert_eq!(error.code, ErrorCode::ResourceUnavailable);
    assert!(
        error
            .message
            .contains("is not registered with the plugin runtime"),
        "{}",
        error.message
    );
    assert_eq!(
        receipt(&mut client, action_id).await.state,
        ReceiptState::Rejected
    );
}

/// KR-REQ-12.18 and section 9: a plugin action that answers a request names the pending resource
/// it answers, and the answer is checked against that resource before its dispatch marker. Naming
/// none, an unknown resource, one that belongs to another instance and one already answered are
/// each refused for that reason, with a receipt that says so, and the resource is left exactly as
/// it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_18_a_plugin_answer_is_refused_for_the_resource_it_names() {
    let host = host().await;
    let upstream = Arc::new(CountingUpstream::default());
    register(
        &host,
        Some(Arc::clone(&upstream) as Arc<dyn UpstreamDispatch>),
    );
    let live = offer_approval(&host, Arc::clone(&upstream));
    register_class_actions(&host);
    let foreign = offer_elsewhere(&host);
    let unknown = kr_protocol::ids::PendingResourceId::new(Uuid::from_bytes([0x5a; 16]));
    let mut client = cli(&host).await;

    // An answer that names no resource is refused for that.
    let (error, action_id) =
        plugin_refusal(&mut client, &host, 40, "request.answer", Nullable::null()).await;
    assert_eq!(error.code, ErrorCode::InvalidArgument, "{}", error.message);
    assert!(
        error
            .message
            .contains("answers a pending request, and this call names none"),
        "{}",
        error.message
    );
    assert_eq!(
        receipt(&mut client, action_id).await.state,
        ReceiptState::Rejected
    );
    assert_eq!(
        host.service
            .broker()
            .pending(live)
            .expect("the resource is still held")
            .state,
        kr_protocol::gateway::PendingState::Pending,
        "a refused call does not claim the resource"
    );

    // Each refusal names the resource's own reason.
    assert_eq!(
        plugin_answer(
            &mut client,
            &host,
            42,
            "request.answer",
            Nullable::some(unknown)
        )
        .await,
        (ErrorCode::StaleSession, ReceiptState::Rejected)
    );
    assert_eq!(
        plugin_answer(
            &mut client,
            &host,
            43,
            "request.answer",
            Nullable::some(foreign)
        )
        .await,
        (ErrorCode::PermissionDenied, ReceiptState::Rejected)
    );
    host.service
        .broker()
        .native_answer_through(
            kr_protocol::ids::GatewayConnectionId::new(1),
            br#"{"id":11,"result":{"option_id":"allow"}}"#,
            TimestampMs::new(4),
            |_| Ok(()),
        )
        .expect("the native answer is carried");
    assert_eq!(
        plugin_answer(
            &mut client,
            &host,
            44,
            "request.answer",
            Nullable::some(live)
        )
        .await,
        (ErrorCode::QuestionResolved, ReceiptState::Rejected)
    );

    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "nothing was carried to the upstream"
    );
}

/// KR-REQ-12.18: a call that names a pending resource on an action that answers no request is
/// refused before its dispatch marker, whatever the resource is. The action is a prompt its
/// component prepares, which this suite never registers with a plugin runtime: with no resource it
/// is refused for that, and with a live resource it is refused for the resource, before its
/// component is looked for. Nothing is carried, the receipt is a rejection, and the resource is
/// left as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resource_named_on_an_action_that_answers_no_request_is_refused_before_its_marker() {
    let host = host().await;
    let upstream = Arc::new(CountingUpstream::default());
    register(
        &host,
        Some(Arc::clone(&upstream) as Arc<dyn UpstreamDispatch>),
    );
    let live = offer_approval(&host, Arc::clone(&upstream));
    register_component_prompt(&host);
    let mut client = cli(&host).await;

    // The control: with no resource the call reaches the component's own refusal.
    let (error, _) =
        plugin_refusal(&mut client, &host, 60, "approval.answer", Nullable::null()).await;
    assert_eq!(
        error.code,
        ErrorCode::ResourceUnavailable,
        "{}",
        error.message
    );

    let (error, action_id) = plugin_refusal(
        &mut client,
        &host,
        61,
        "approval.answer",
        Nullable::some(live),
    )
    .await;
    assert_eq!(error.code, ErrorCode::InvalidArgument, "{}", error.message);
    assert!(
        error
            .message
            .contains("approval.answer answers no pending request, and this call names one"),
        "{}",
        error.message
    );
    assert_eq!(
        receipt(&mut client, action_id).await.state,
        ReceiptState::Rejected
    );
    let (state, events) = durable(&host, action_id);
    assert_eq!(state.as_deref(), Some("rejected"));
    assert!(
        !events.iter().any(|event| event == "dispatching"),
        "no dispatch marker was written: {events:?}"
    );
    assert_eq!(
        host.service
            .broker()
            .pending(live)
            .expect("the resource is still held")
            .state,
        kr_protocol::gateway::PendingState::Pending,
        "a refused call does not claim the resource"
    );
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "nothing was carried to the upstream"
    );
}

/// KR-REQ-11.47: the rule that a call names a resource only for an action that answers one stands
/// before every route, the presentation route included, which refused a resource in words of its
/// own: a presentation action that names a pending resource is refused with the rule's own
/// sentence, before the route that carries it out, and its receipt is a rejection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resource_named_on_a_presentation_action_is_refused_by_the_rule_before_its_route() {
    let host = host().await;
    let upstream = Arc::new(CountingUpstream::default());
    register(
        &host,
        Some(Arc::clone(&upstream) as Arc<dyn UpstreamDispatch>),
    );
    // A pending approval the owner reaches, so that the call gets past the reach check that
    // comes first and meets the rule.
    let live = offer_approval(&host, Arc::clone(&upstream));
    let (_bound, _packages) = bind_the_example(&host);
    let mut client = cli(&host).await;

    let mutation = refresh_invocation_with(
        &host,
        140,
        client.action_window().action_window_id.clone(),
        "kalareach/example-declarative",
        Nullable::some(live),
    );
    let action_id = mutation.action_id;
    let outcome = send(&mut client, mutation).await;
    let Outcome::Error(error) = outcome else {
        panic!("a presentation action that names a resource is refused: {outcome:?}");
    };
    assert_eq!(error.code, ErrorCode::InvalidArgument, "{}", error.message);
    assert!(
        error
            .message
            .contains("status.refresh answers no pending request, and this call names one"),
        "{}",
        error.message
    );
    assert_eq!(
        receipt(&mut client, action_id).await.state,
        ReceiptState::Rejected
    );
}

/// KR-REQ-12.18 and KR-REQ-11.33: an answer that names an approval whose run has ended, which the
/// live arbitration no longer holds, is refused before its dispatch marker for the reason it was
/// refused while the approval was held, that it ended, through a plugin action and through
/// `agent.approval.respond` alike, and each receipt is a rejection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_18_an_answer_to_an_approval_whose_run_ended_is_rejected_as_ended() {
    let host = host().await;
    let upstream = Arc::new(CountingUpstream::default());
    register(
        &host,
        Some(Arc::clone(&upstream) as Arc<dyn UpstreamDispatch>),
    );
    let resource_id = offer_approval(&host, Arc::clone(&upstream));
    register_class_actions(&host);
    host.service
        .broker()
        .native_answer_through(
            kr_protocol::ids::GatewayConnectionId::new(1),
            br#"{"id":11,"result":{"option_id":"allow"}}"#,
            TimestampMs::new(4),
            |_| Ok(()),
        )
        .expect("the native answer is carried");
    host.service
        .broker()
        .close_connection(kr_protocol::ids::GatewayConnectionId::new(1));
    assert!(
        host.service.broker().pending(resource_id).is_none(),
        "the live arbitration no longer holds it"
    );

    let mut client = cli(&host).await;
    assert_eq!(
        plugin_answer(
            &mut client,
            &host,
            50,
            "request.answer",
            Nullable::some(resource_id)
        )
        .await,
        (ErrorCode::QuestionResolved, ReceiptState::Rejected)
    );
    let (outcome, action_id) = send_until_decided(&mut client, &host, |client| {
        approval_mutation(client, &host, 51, resource_id)
    })
    .await;
    let Outcome::Error(error) = outcome else {
        panic!("an ended approval takes no answer: {outcome:?}");
    };
    assert_eq!(error.code, ErrorCode::QuestionResolved);
    assert_eq!(
        receipt(&mut client, action_id).await.state,
        ReceiptState::Rejected
    );
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "nothing was carried to the upstream"
    );
}

/// A Claude Code channel served for this suite's instance on the host's own broker: the instance
/// launched, the connector read from a package laid out as the store extracts it, the package
/// bound and its actions registered as the installation's binder will, and the channel server's
/// end of the connection to drive.
struct ServedChannel {
    lines: tokio::io::Lines<tokio::io::BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
    writes: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    connector: Arc<kr_worker::broker::connectors::InstalledConnector>,
    root: std::path::PathBuf,
    _retire: tokio::sync::oneshot::Sender<()>,
}

impl ServedChannel {
    async fn open(host: &Host) -> Self {
        use kr_worker::broker::bridge::{
            AdmittedBridge, BridgeProcess, BridgeStream, BridgeSurface,
        };
        use kr_worker::broker::connectors::{InstalledConnector, decoding_trust, fixture};
        let broker = Arc::clone(host.service.broker());
        let launched = ProcessStartIdentity::new(41, ProcessStartSource::MacosProcBsdInfo, 900);
        broker
            .register_instance(
                instance(),
                IntegrationMode::NativeBridge,
                None,
                Some(ManagedProcess::new(
                    instance(),
                    launched.clone(),
                    TransportHandle {
                        transport: BrokerTransport::PrivateSocket,
                        application_instance_id: instance(),
                        executable_digest: Digest256::from_bytes([3; 32]),
                        process: launched.clone(),
                    },
                    Credential::from_bytes([9; 32]),
                    TimestampMs::new(1),
                )),
            )
            .expect("the launched instance is registered");
        let root = std::env::temp_dir().join(format!("kr-channel-{}", kr_ipc::new_uuid()));
        std::fs::create_dir_all(&root).expect("the store's directory");
        // The package names an absolute path to its forwarder, which is not read here.
        let forwarder = if cfg!(windows) {
            root.join("kr-hook.exe")
        } else {
            std::path::PathBuf::from("/opt/kalareach/bin/kr-hook")
        };
        let source =
            fixture::claude_code_package(&root, &forwarder).expect("the package is written");
        let connector =
            Arc::new(InstalledConnector::read(source).expect("the installed package reads"));
        let package_binding = BrokerBindingId::new(Uuid::from_bytes([0x33; 16]));
        broker
            .bind_descriptor(
                package_binding,
                instance(),
                connector.plugin_id(),
                PublisherId::new("kalareach").expect("valid"),
                connector.package_digest(),
                // The package declares its semantic events as well as its decoder, so the host
                // carries out the document-redrawing action it declares.
                BrokerGrants::granted([BrokerGrant::Observation, BrokerGrant::ApprovalInterpreter]),
                decoding_trust(&connector, TimestampMs::new(1)),
                TimestampMs::new(1),
            )
            .expect("the package is bound");
        // The package's own actions, and one the host carries out itself by redrawing the package's
        // document, which takes no part in an answer: it is what a person presses beside one.
        let refresh = refresh_declaration();
        broker
            .register_actions(
                package_binding,
                connector.manifest().actions.iter().chain([&refresh]),
            )
            .expect("its actions are registered");
        let (ours, theirs) = tokio::io::duplex(64 * 1024);
        let (reader, writer) = tokio::io::split(theirs);
        let admitted = AdmittedBridge {
            surface: BridgeSurface::Channel,
            process: BridgeProcess {
                identity: ProcessStartIdentity::new(43, ProcessStartSource::MacosProcBsdInfo, 902),
                starter: Some(launched),
                started: None,
            },
            stream: BridgeStream::new(
                Box::new(reader),
                Box::new(writer),
                Vec::new(),
                kr_worker::broker::Framing::new(kr_protocol::gateway::NativeFraming::JsonLines),
            ),
            privacy: kr_worker::broker::observation::PrivacyMark::default(),
        };
        let (retire, retired) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(kr_worker::broker::channels::serve(
            kr_worker::broker::channels::ChannelLaunch {
                broker,
                application_instance_id: instance(),
                connector: Arc::clone(&connector),
                version: Some(fixture::QUALIFIED_VERSION.to_owned()),
                site: host.environment_id,
                os_user: "person".to_owned(),
                views: None,
            },
            admitted,
            async move {
                let _ = retired.await;
            },
        ));
        let (ours_reader, writes) = tokio::io::split(ours);
        Self {
            lines: tokio::io::AsyncBufReadExt::lines(tokio::io::BufReader::new(ours_reader)),
            writes,
            connector,
            root,
            _retire: retire,
        }
    }

    /// Relays one tool approval, as the forwarder does, and waits for it to be interpreted.
    async fn relay(
        &mut self,
        host: &Host,
        request_id: &str,
    ) -> kr_protocol::ids::PendingResourceId {
        let frame = serde_json::json!({
            "method": "notifications/claude/channel/permission_request",
            "params": {
                "request_id": request_id,
                "tool_name": "Bash",
                "description": "List the files here",
                "input_preview": "ls -la",
            },
        });
        tokio::io::AsyncWriteExt::write_all(&mut self.writes, format!("{frame}\n").as_bytes())
            .await
            .expect("the frame is written");
        let started = tokio::time::Instant::now();
        loop {
            let found = host
                .service
                .broker()
                .pending_resources()
                .into_iter()
                .find(|resource| {
                    resource.request.upstream.as_str() == format!("\"{request_id}\"")
                        && resource.interpretation_verified
                });
            if let Some(resource) = found {
                return resource.resource_id;
            }
            assert!(
                started.elapsed() < LIVENESS_DEADLINE,
                "the approval is interpreted"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    /// Reads the next frame this host wrote on the channel.
    async fn next(&mut self) -> serde_json::Value {
        let line = tokio::time::timeout(LIVENESS_DEADLINE, self.lines.next_line())
            .await
            .expect("the channel is written to in time")
            .expect("the channel reads")
            .expect("the channel is open");
        serde_json::from_str(&line).expect("a frame is JSON")
    }
}

impl Drop for ServedChannel {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// The package's action that redraws its own document, as a declaration reads: the host carries it
/// out itself and nothing leaves it.
fn refresh_declaration() -> kr_plugin_sdk::effect::ActionDeclaration {
    serde_json::from_value(serde_json::json!({
        "id": "status.refresh",
        "label": "Refresh status",
        "effect": "observe",
        "implementation": { "type": "presentation" },
        "parameters": { "parameters": [] },
        "description": "Redraw the package's status",
        "confirmation_required": false,
    }))
    .expect("a declaration the manifest format reads")
}

/// One `plugin.action.invoke` of the channel package's answer action.
fn channel_answer(
    client: &LocalClient,
    host: &Host,
    connector: &kr_worker::broker::connectors::InstalledConnector,
    request_id: u64,
    resource_id: kr_protocol::ids::PendingResourceId,
    decision: &str,
) -> MutationRequest {
    MutationRequest {
        request_id: RequestId::new(request_id),
        method: Method::PluginActionInvoke.into(),
        method_version: MethodVersion::V1,
        action_id: ActionId::new(kr_ipc::new_uuid()),
        grant_id: Nullable::null(),
        target: ActionTarget {
            environment_id: host.environment_id,
            session_id: Nullable::some(host.session_id),
            session_epoch: Nullable::some(SessionEpoch::V1),
            application_instance_id: Nullable::some(instance()),
            agent_binding_revision: Nullable::some(AgentBindingRevision::new(1)),
        },
        expected: ParamsValue::empty(),
        action_window_id: client.action_window().action_window_id.clone(),
        requested_ttl_ms: DurationMs::new(60_000),
        params: ParamsValue::from_typed(&kr_protocol::agent::PluginActionInvokeParams {
            target: AgentMutationTarget {
                subject: subject(host.session_id, instance()),
                binding_revision: AgentBindingRevision::new(1),
            },
            plugin_id: connector.plugin_id(),
            action: kr_protocol::broker::ActionName::new("approval.answer").expect("valid"),
            draft_id: Nullable::null(),
            resource_id: Nullable::some(resource_id),
            parameters: kr_protocol::scalars::Bytes::from(
                serde_json::to_vec(&serde_json::json!({ "decision": decision })).expect("encodes"),
            ),
        })
        .expect("encodes"),
    }
}

/// KR-REQ-12.18, KR-REQ-12.09 and KR-REQ-11.34: with the Claude Code package bound as the
/// installation's binder will bind it, `plugin.action.invoke` of its answer action writes the
/// application's own verdict on the channel, once, from the table's decision destination with no
/// component involved. A channel confirms nothing, so the answer ends as an outcome nobody can
/// establish: the receipt reads unknown and the request is held as uncertain, never as applied.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_18_a_plugin_answer_goes_out_on_the_channel_and_reports_the_action() {
    let host = host().await;
    let mut channel = ServedChannel::open(&host).await;
    let resource_id = channel.relay(&host, "abcde").await;
    let mut client = cli(&host).await;

    let mutation = channel_answer(&client, &host, &channel.connector, 60, resource_id, "allow");
    let action_id = mutation.action_id;
    let outcome = send(&mut client, mutation).await;
    let Outcome::Error(error) = outcome else {
        panic!("the answer ends as an outcome nobody can establish: {outcome:?}");
    };
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    assert_eq!(
        channel.next().await,
        serde_json::json!({
            "method": "notifications/claude/channel/permission",
            "params": { "request_id": "abcde", "behavior": "allow" }
        })
    );
    assert_eq!(
        receipt(&mut client, action_id).await.state,
        ReceiptState::Unknown
    );
    assert_eq!(
        host.service
            .broker()
            .pending(resource_id)
            .expect("held")
            .state,
        kr_protocol::gateway::PendingState::Uncertain
    );

    // Once: the resource has its answer, and a second one is refused before its marker.
    let again = channel_answer(&client, &host, &channel.connector, 61, resource_id, "deny");
    let again_id = again.action_id;
    assert!(matches!(send(&mut client, again).await, Outcome::Error(_)));
    assert_eq!(
        receipt(&mut client, again_id).await.state,
        ReceiptState::Rejected
    );
}

/// A transport whose `submit` blocks until it is let go: one whose queue is held somewhere this
/// host cannot see.
#[derive(Debug)]
struct BlockingUpstream {
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl UpstreamDispatch for BlockingUpstream {
    fn admit(&self, _request: &UpstreamRequest) -> Result<(), BrokerError> {
        Ok(())
    }

    fn submit(&self, _request: &UpstreamRequest) -> Result<PendingTransmission, BrokerError> {
        let _ = self
            .release
            .lock()
            .expect("the release is not poisoned")
            .recv_timeout(std::time::Duration::from_secs(120));
        Ok(PendingTransmission::settled(Ok(UpstreamOutcome {
            upstream_request_id: None,
            turn_id: None,
            provenance: kr_protocol::broker::ActionProvenance::UpstreamTypedRpc,
        })))
    }
}

/// Section 9: an admitted operation whose transport blocks while it takes the operation is answered
/// when the upstream deadline passes, as an outcome nobody can establish, and not whenever the
/// transport lets go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_transport_that_blocks_as_it_takes_an_operation_meets_the_upstream_deadline() {
    let host = host().await;
    let (release, held) = std::sync::mpsc::channel();
    register(
        &host,
        Some(Arc::new(BlockingUpstream {
            release: std::sync::Mutex::new(held),
        }) as Arc<dyn UpstreamDispatch>),
    );
    let mut client = cli(&host).await;
    let mutation = prompt_mutation(&client, &host, 70);
    let action_id = mutation.action_id;
    let started = tokio::time::Instant::now();
    let deadline = kr_worker::service::UPSTREAM_SUBMIT_DEADLINE;
    let outcome = tokio::time::timeout(
        deadline + std::time::Duration::from_secs(30),
        send(&mut client, mutation),
    )
    .await
    .expect("the caller is answered at the deadline, not when the transport lets go");
    let waited = started.elapsed();
    let _ = release.send(());
    let Outcome::Error(error) = outcome else {
        panic!("a transmission that never finished is not applied: {outcome:?}");
    };
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    assert!(
        waited < deadline + std::time::Duration::from_secs(20),
        "answered after {waited:?}, at a deadline of {deadline:?}"
    );
    assert_eq!(
        receipt(&mut client, action_id).await.state,
        ReceiptState::Unknown,
        "whether it reached the upstream cannot be established"
    );
}

/// The state one pending resource is in now.
fn state_of(
    host: &Host,
    resource_id: kr_protocol::ids::PendingResourceId,
) -> kr_protocol::gateway::PendingState {
    host.service
        .broker()
        .pending(resource_id)
        .expect("the resource is held")
        .state
}

/// Section 9 and KR-REQ-11.27: an answer whose transport blocks while it takes it is settled as
/// uncertain when the upstream deadline passes, before its receipt is recorded and before its
/// caller hears; the transport letting go afterwards, and saying it took the answer, settles
/// nothing again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_09_an_answer_whose_transport_blocks_is_uncertain_before_its_caller_hears() {
    let host = host().await;
    let (release, held) = std::sync::mpsc::channel();
    register(&host, None);
    let resource_id = offer_approval(
        &host,
        Arc::new(BlockingUpstream {
            release: std::sync::Mutex::new(held),
        }),
    );
    let mut client = cli(&host).await;
    let mutation = approval_mutation(&client, &host, 71, resource_id);
    let action_id = mutation.action_id;
    let deadline = kr_worker::service::UPSTREAM_SUBMIT_DEADLINE;
    let outcome = tokio::time::timeout(
        deadline + std::time::Duration::from_secs(30),
        send(&mut client, mutation),
    )
    .await
    .expect("the caller is answered at the deadline, not when the transport lets go");
    let when_answered = state_of(&host, resource_id);
    let Outcome::Error(error) = outcome else {
        panic!("an answer that never finished going is not applied: {outcome:?}");
    };
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    assert_eq!(
        when_answered,
        kr_protocol::gateway::PendingState::Uncertain,
        "the resource was settled before the caller heard"
    );

    let _ = release.send(());
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert_eq!(
        state_of(&host, resource_id),
        kr_protocol::gateway::PendingState::Uncertain,
        "what the transport did afterwards settles nothing again"
    );
    assert_eq!(
        receipt(&mut client, action_id).await.state,
        ReceiptState::Unknown
    );
}

/// KR-REQ-12.18: only a channel's own end is marked. An approval answer a typed upstream took and
/// never acknowledged within the worker's bound is an unknown outcome that stores no provenance, and
/// it still holds the next answer to the same approval: nothing second reaches the upstream.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_18_a_typed_answer_that_passes_the_workers_bound_is_not_a_channel_end() {
    let host = host().await;
    let (_never, waiting) = tokio::sync::oneshot::channel::<()>();
    let upstream = Arc::new(WaitingUpstream {
        release: std::sync::Mutex::new(Some(waiting)),
        carried: std::sync::atomic::AtomicUsize::new(0),
    });
    register(&host, None);
    let approval = offer_approval(&host, Arc::clone(&upstream));
    host.service
        .set_upstream_deadline_for_tests(std::time::Duration::from_secs(1));
    let mut client = cli(&host).await;

    let mutation = approval_mutation(&client, &host, 72, approval);
    let action_id = mutation.action_id;
    let Outcome::Error(error) = send(&mut client, mutation).await else {
        panic!("an answer nobody acknowledged is not applied");
    };
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    assert_eq!(
        receipt(&mut client, action_id).await.state,
        ReceiptState::Unknown
    );
    assert_eq!(
        stored_provenance(&host, action_id),
        None,
        "a typed upstream's answer that passed the bound is no channel's, so it records no mark"
    );

    // A new action answering the same approval: the subject of an approval's answer is the approval
    // itself, so the earlier unknown outcome stands in this one's way, and an answer to another
    // approval would not.
    let next = approval_mutation(&client, &host, 73, approval);
    let Outcome::Error(held) = send(&mut client, next).await else {
        panic!("an answer after an outcome nobody can establish is held back");
    };
    assert_eq!(
        held.code,
        ErrorCode::DraftConflict,
        "a typed upstream's unknown outcome holds the next answer to the same approval"
    );
    // A thread that is slow to make the call can pass the bound before it makes it, so the call's
    // arrival is waited for and not looked for at the moment the bound passed.
    let started = std::time::Instant::now();
    while upstream.carried.load(std::sync::atomic::Ordering::SeqCst) == 0 {
        assert!(
            started.elapsed() < LIVENESS_DEADLINE,
            "the first answer reached the upstream by now"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "nothing second reached the upstream"
    );
}

/// Section 9 and KR-REQ-11.27: an answer the transport took and the upstream never acknowledged is
/// settled as uncertain at the upstream deadline, before its caller hears.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_09_an_answer_never_acknowledged_is_uncertain_before_its_caller_hears() {
    let host = host().await;
    let (_never, waiting) = tokio::sync::oneshot::channel::<()>();
    register(&host, None);
    let resource_id = offer_approval(
        &host,
        Arc::new(WaitingUpstream {
            release: std::sync::Mutex::new(Some(waiting)),
            carried: std::sync::atomic::AtomicUsize::new(0),
        }),
    );
    let mut client = cli(&host).await;
    let mutation = approval_mutation(&client, &host, 72, resource_id);
    let action_id = mutation.action_id;
    let deadline = kr_worker::service::UPSTREAM_SUBMIT_DEADLINE;
    let outcome = tokio::time::timeout(
        deadline + std::time::Duration::from_secs(30),
        send(&mut client, mutation),
    )
    .await
    .expect("the caller is answered at the deadline");
    let when_answered = state_of(&host, resource_id);
    let Outcome::Error(error) = outcome else {
        panic!("an answer nobody acknowledged is not applied: {outcome:?}");
    };
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    assert_eq!(
        when_answered,
        kr_protocol::gateway::PendingState::Uncertain,
        "the resource was settled before the caller heard"
    );
    assert_eq!(
        receipt(&mut client, action_id).await.state,
        ReceiptState::Unknown
    );
}

/// KR-REQ-23.24 and KR-REQ-11.27: an answer to one approval whose outcome is uncertain holds back
/// no answer to another approval of the same session and application instance. Each approval is
/// its own question put to the person, and only a second answer to the same approval is the retry
/// that has to show the first.
///
/// Not shown here: a second answer to the same approval, which has to name the uncertain one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uncertain_answer_to_one_approval_does_not_hold_back_the_answer_to_another() {
    let host = host().await;
    // The transport takes the first answer and never says what came of it. It carries every later
    // one at once.
    let (_never, waiting) = tokio::sync::oneshot::channel::<()>();
    let upstream = Arc::new(WaitingUpstream {
        release: std::sync::Mutex::new(Some(waiting)),
        carried: std::sync::atomic::AtomicUsize::new(0),
    });
    register(&host, None);
    let first = offer_approval(&host, Arc::clone(&upstream));
    let second = offer_another(&host, 12);
    let mut client = cli(&host).await;

    let lost = approval_mutation(&client, &host, 73, first);
    let lost_id = lost.action_id;
    let deadline = kr_worker::service::UPSTREAM_SUBMIT_DEADLINE;
    let outcome = tokio::time::timeout(
        deadline + std::time::Duration::from_secs(30),
        send(&mut client, lost),
    )
    .await
    .expect("the caller is answered at the deadline");
    let Outcome::Error(error) = outcome else {
        panic!("an answer nobody acknowledged is not applied: {outcome:?}");
    };
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    assert_eq!(
        receipt(&mut client, lost_id).await.state,
        ReceiptState::Unknown
    );
    assert_eq!(
        state_of(&host, first),
        kr_protocol::gateway::PendingState::Uncertain
    );
    assert_eq!(
        state_of(&host, second),
        kr_protocol::gateway::PendingState::Pending,
        "the other approval is still waiting for its answer"
    );

    let answer = approval_mutation(&client, &host, 74, second);
    let answer_id = answer.action_id;
    let outcome = send(&mut client, answer).await;
    assert!(
        matches!(outcome, Outcome::Ok(_)),
        "an uncertain answer to one approval stands in the way of the answer to another: {outcome:?}"
    );
    assert_eq!(
        receipt(&mut client, answer_id).await.state,
        ReceiptState::Applied
    );
    assert_eq!(
        state_of(&host, second),
        kr_protocol::gateway::PendingState::Resolved
    );
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "both answers went to the transport"
    );
}

async fn a_worker_with_an_uncertain_approval_answer() -> (
    Host,
    MutationRequest,
    kr_protocol::ids::PendingResourceId,
    Arc<WaitingUpstream>,
) {
    let host = host().await;
    let (_never, waiting) = tokio::sync::oneshot::channel::<()>();
    register(&host, None);
    let upstream = Arc::new(WaitingUpstream {
        release: std::sync::Mutex::new(Some(waiting)),
        carried: std::sync::atomic::AtomicUsize::new(0),
    });
    let resource_id = offer_approval(&host, Arc::clone(&upstream));
    let mut client = cli(&host).await;
    let lost = approval_mutation(&client, &host, 73, resource_id);
    let deadline = kr_worker::service::UPSTREAM_SUBMIT_DEADLINE;
    let outcome = tokio::time::timeout(
        deadline + std::time::Duration::from_secs(30),
        send(&mut client, lost.clone()),
    )
    .await
    .expect("the caller is answered at the deadline");
    let Outcome::Error(error) = outcome else {
        panic!("an answer nobody acknowledged is not applied: {outcome:?}");
    };
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    assert_eq!(
        receipt(&mut client, lost.action_id).await.state,
        ReceiptState::Unknown
    );
    (host, lost, resource_id, upstream)
}

/// What a worker that selected an approval answer's subject by the target alone stored for `answer`.
///
/// That selector named `expected.approval_request_id`. This request omitted that key, so its
/// selected preconditions were empty, and the selector reduced to the target alone: the subject it
/// stored is the one a request with no parameters has now.
fn subject_stored_by_the_target_alone(answer: &MutationRequest) -> Digest256 {
    kr_protocol::action::subject_digest(&MutationRequest {
        params: ParamsValue::empty(),
        ..answer.clone()
    })
    .expect("a subject digest")
}

fn receipt_actor(path: &std::path::Path, action_id: ActionId) -> kr_protocol::ids::ActorId {
    let copy = rusqlite::Connection::open(path).expect("the journal opens");
    let key = action_id.get().as_bytes().to_vec();
    let actor: String = copy
        .query_row(
            "SELECT actor_id FROM receipts WHERE action_id = ?1",
            rusqlite::params![key],
            |row| row.get(0),
        )
        .expect("the receipt's actor");
    kr_protocol::ids::ActorId::new(actor).expect("an actor")
}

/// KR-REQ-23.24 and KR-REQ-11.27. Recover an earlier selector's receipt and the broker
/// record independently, then retry over a new connection to the same worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_stored_under_the_earlier_subject_allows_another_approval() {
    let (host, lost, lost_resource, upstream) = a_worker_with_an_uncertain_approval_answer().await;
    let stored = subject_stored_by_the_target_alone(&lost);
    let lost_id = lost.action_id;
    let changed = rusqlite::Connection::open(&host.journal_path)
        .expect("the journal opens")
        .execute(
            "UPDATE receipts SET subject_digest = ?2 WHERE action_id = ?1",
            rusqlite::params![
                lost_id.get().as_bytes().as_slice(),
                stored.as_bytes().as_slice()
            ],
        )
        .expect("the subject is replaced");
    assert_eq!(changed, 1);
    {
        let actor = receipt_actor(&host.journal_path, lost_id);
        let journal = kr_worker::journal::Journal::open_existing(&host.journal_path)
            .expect("the journal reopens");
        assert_eq!(
            journal
                .uncertain_for_subject(&actor, Method::AgentApprovalRespond, stored)
                .expect("the earlier subject reads")
                .map(|(id, _)| id),
            Some(lost_id)
        );
        let ledger = kr_worker::broker::ledger::Ledger::open(
            Some(&host.journal_path),
            kr_worker::persistence::JournalHealth::shared(),
        )
        .expect("the broker ledger reopens");
        assert_eq!(
            ledger
                .pending(lost_resource)
                .expect("the approval reads")
                .expect("the approval remains")
                .state,
            kr_protocol::gateway::PendingState::Uncertain
        );
    }
    let fresh = offer_another(&host, 12);
    let mut client = cli(&host).await;

    // The exact retry is answered from the receipt the worker kept, which still says the
    // outcome is unknown.
    let replayed = send(&mut client, lost.clone()).await;
    assert!(
        matches!(replayed, Outcome::Ok(_)),
        "the exact retry is answered from the retained receipt: {replayed:?}"
    );
    assert_eq!(
        receipt(&mut client, lost_id).await.state,
        ReceiptState::Unknown
    );

    // A second answer to the same approval, under a fresh identifier, is not the retry. The
    // broker refuses it because the approval is already uncertain, and nothing goes to the
    // transport.
    let again = approval_mutation(&client, &host, 75, lost_resource);
    let refused = send(&mut client, again).await;
    let Outcome::Error(error) = refused else {
        panic!("an approval that is already uncertain is not answered again: {refused:?}");
    };
    assert_eq!(error.code, ErrorCode::QuestionResolved);

    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "neither retry reached the transport"
    );

    // The answer to another approval is not held back by the earlier record.
    let answer = approval_mutation(&client, &host, 76, fresh);
    let answer_id = answer.action_id;
    let outcome = send(&mut client, answer).await;
    assert!(
        matches!(outcome, Outcome::Ok(_)),
        "an answer stored under the earlier subject stands in the way of another approval: {outcome:?}"
    );
    assert_eq!(
        receipt(&mut client, answer_id).await.state,
        ReceiptState::Applied
    );
    assert_eq!(
        state_of(&host, fresh),
        kr_protocol::gateway::PendingState::Resolved
    );
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "only the answer to the other approval added a transmission"
    );
}

/// KR-REQ-23.24: a journal a worker wrote under the subject that names the approval, read under
/// the subject an earlier worker asks by, holds nothing back; it holds back only the retry of its
/// own answer.
///
/// An earlier worker over such a journal opens it without a schema step. Its lookup is by the
/// target alone, which no row of the newer worker carries, so it does not see the uncertain answer;
/// the broker's record of the approval is what refuses the second answer to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_lookup_of_an_earlier_worker_finds_no_uncertain_answer_a_later_worker_stored() {
    let (host, lost, _resource, _) = a_worker_with_an_uncertain_approval_answer().await;
    let copy = kr_ipc::testing::TempHost::create();
    let path = copy.root().join("journal.db");
    rusqlite::Connection::open(&host.journal_path)
        .expect("the journal opens")
        .execute(
            "VACUUM INTO ?1",
            rusqlite::params![path.to_str().expect("a path")],
        )
        .expect("the journal is copied");
    let actor = receipt_actor(&path, lost.action_id);
    let journal = kr_worker::journal::Journal::open(&path).expect("the journal opens");

    let found = |subject| {
        journal
            .uncertain_for_subject(&actor, Method::AgentApprovalRespond, subject)
            .expect("reads")
            .map(|(action_id, _)| action_id)
    };
    assert_eq!(
        found(kr_protocol::action::subject_digest(&lost).expect("a subject digest")),
        Some(lost.action_id),
        "the retry of the answer meets the answer"
    );
    assert_eq!(
        found(subject_stored_by_the_target_alone(&lost)),
        None,
        "the subject an earlier worker looks up finds no row of this one"
    );
}

/// Connects as the control daemon and proves the generation this worker accepts.
async fn daemon(host: &Host) -> BoundLink {
    let mut daemon = BoundLink::connect(&host.endpoint, build())
        .await
        .expect("connects as the daemon");
    let identity = Arc::clone(&host.controller);
    let boot = host.boot.clone();
    daemon
        .present_generation(move |nonce| {
            identity
                .generation_token(ControllerGeneration::new(1), &boot, nonce)
                .map_err(kr_ipc::IpcError::from)
        })
        .await
        .expect("the worker accepts the generation");
    daemon
}

/// One `plugin.action.invoke` of the suite's package on the suite's instance.
fn plugin_invocation(
    host: &Host,
    request_id: u64,
    action_window_id: kr_protocol::ids::ActionWindowId,
    action: &str,
    resource_id: Nullable<kr_protocol::ids::PendingResourceId>,
    parameters: &[u8],
) -> MutationRequest {
    MutationRequest {
        request_id: RequestId::new(request_id),
        method: Method::PluginActionInvoke.into(),
        method_version: MethodVersion::V1,
        action_id: ActionId::new(kr_ipc::new_uuid()),
        grant_id: Nullable::null(),
        target: ActionTarget {
            environment_id: host.environment_id,
            session_id: Nullable::some(host.session_id),
            session_epoch: Nullable::some(SessionEpoch::V1),
            application_instance_id: Nullable::some(instance()),
            agent_binding_revision: Nullable::some(AgentBindingRevision::new(1)),
        },
        expected: ParamsValue::empty(),
        action_window_id,
        requested_ttl_ms: DurationMs::new(60_000),
        params: ParamsValue::from_typed(&kr_protocol::agent::PluginActionInvokeParams {
            target: AgentMutationTarget {
                subject: subject(host.session_id, instance()),
                binding_revision: AgentBindingRevision::new(1),
            },
            plugin_id: PluginId::new("kalareach.codex").expect("valid"),
            action: kr_protocol::broker::ActionName::new(action).expect("valid"),
            draft_id: Nullable::null(),
            resource_id,
            parameters: kr_protocol::scalars::Bytes::from(parameters.to_vec()),
        })
        .expect("encodes"),
    }
}

/// What an action whose component this suite never registers with a plugin runtime is refused with:
/// a prompt is refused because its component is not registered yet, which can pass, and an
/// attachment because the call names no draft for it to act on.
fn expected_refusal(action: &str) -> ErrorCode {
    if action == "prompt.send" {
        ErrorCode::ResourceUnavailable
    } else {
        ErrorCode::DraftConflict
    }
}

/// Forwards one mutation as the control daemon does for a paired device acting under a grant
/// that carries `grant_rights`, and whose history reaches back to the start of time.
async fn forward_as_device(
    daemon: &mut BoundLink,
    mutation: &MutationRequest,
    grant_rights: &[kr_protocol::rights::ActionRight],
) -> std::result::Result<ParamsValue, kr_protocol::error::ProtocolError> {
    forward_as_device_within(
        daemon,
        mutation,
        grant_rights,
        Some(common::a_scope_with_the_live_screen()),
    )
    .await
}

/// The envelope the control daemon vouches for the paired device the approval cases forward for.
fn a_test_phone() -> kr_protocol::actor::ActorEnvelope {
    kr_protocol::actor::ActorEnvelope {
        actor_id: kr_protocol::ids::ActorId::new("device:a-test-phone").expect("an actor"),
        ingress: kr_protocol::actor::ActorIngress::PairedDevice,
        device_id: Nullable::some(kr_protocol::ids::DeviceId::new(Uuid::from_bytes([9; 16]))),
        grant_id: Nullable::some(kr_protocol::ids::GrantId::new(Uuid::from_bytes([8; 16]))),
        grant_revision: Nullable::some(kr_protocol::ids::AuthorityRevision::new(1)),
        controller_generation: ControllerGeneration::new(1),
        connection_id: kr_protocol::ids::ConnectionId::new(Uuid::from_bytes([7; 16])),
    }
}

/// The receipt of an action that device submitted, read as the daemon forwards the device's own
/// `action.read`: a worker keeps a receipt under the actor that submitted the action.
async fn receipt_of_the_device(
    daemon: &mut BoundLink,
    action_id: ActionId,
) -> kr_protocol::receipt::Receipt {
    receipt_of_the_actor(daemon, &a_test_phone(), action_id).await
}

/// As [`receipt_of_the_device`], for the actor `envelope` names. A read the worker refuses as
/// transient is asked again, as [`receipt`] does.
async fn receipt_of_the_actor(
    daemon: &mut BoundLink,
    envelope: &kr_protocol::actor::ActorEnvelope,
    action_id: ActionId,
) -> kr_protocol::receipt::Receipt {
    let outcome = until_not_refused_as_transient(
        "the forwarded receipt read",
        tokio::time::Instant::now() + LIVENESS_DEADLINE,
        async || forwarded_receipt_answer(daemon, envelope, action_id).await,
    )
    .await;
    let Outcome::Ok(value) = outcome else {
        panic!("the receipt is readable: {outcome:?}");
    };
    value
        .to_typed::<kr_protocol::receipt::ActionReadResult>()
        .expect("the result decodes")
        .receipt
}

/// What the worker answers one read of an action's receipt that the daemon forwards for the actor
/// `envelope` names.
async fn forwarded_receipt_answer(
    daemon: &mut BoundLink,
    envelope: &kr_protocol::actor::ActorEnvelope,
    action_id: ActionId,
) -> Outcome {
    let frame = ControlFrame::ForwardedRead(Box::new(kr_protocol::local::ForwardedRequest {
        request: Request {
            request_id: RequestId::new(901),
            method: Method::ActionRead.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(&kr_protocol::receipt::ActionReadParams {
                action_id,
                session_id: None,
            })
            .expect("encodes"),
        },
        authority_deadline_boot_ms: Nullable::some(kr_protocol::scalars::U64::new(
            kr_ipc::clock::boot_elapsed_ms() + 30_000,
        )),
        actor: envelope.clone(),
        history: None,
        items_readable: false,
        file_items_readable: false,
    }));
    daemon.send(&frame).await.expect("writes the read");
    loop {
        match daemon.recv().await.expect("the worker answers") {
            ControlFrame::Response(response) => return response.outcome,
            ControlFrame::Notification(_) | ControlFrame::Event(_) => {}
            other => panic!("the worker answered {other:?}"),
        }
    }
}

/// As [`forward_as_device`], under the history scope of the grant the daemon decided the mutation
/// under, or under none when the daemon sent none.
async fn forward_as_device_within(
    daemon: &mut BoundLink,
    mutation: &MutationRequest,
    grant_rights: &[kr_protocol::rights::ActionRight],
    history: Option<kr_protocol::grant::HistoryScope>,
) -> std::result::Result<ParamsValue, kr_protocol::error::ProtocolError> {
    forward_as_actor_within(daemon, mutation, &a_test_phone(), grant_rights, history).await
}

/// Forwards one mutation as the control daemon does for the actor `envelope` names, under a grant
/// that carries `grant_rights`, and whose history reaches back to the start of time.
async fn forward_as_actor(
    daemon: &mut BoundLink,
    mutation: &MutationRequest,
    envelope: &kr_protocol::actor::ActorEnvelope,
    grant_rights: &[kr_protocol::rights::ActionRight],
) -> std::result::Result<ParamsValue, kr_protocol::error::ProtocolError> {
    forward_as_actor_within(
        daemon,
        mutation,
        envelope,
        grant_rights,
        Some(common::a_scope_with_the_live_screen()),
    )
    .await
}

/// As [`forward_as_device_within`], for the actor `envelope` names.
async fn forward_as_actor_within(
    daemon: &mut BoundLink,
    mutation: &MutationRequest,
    envelope: &kr_protocol::actor::ActorEnvelope,
    grant_rights: &[kr_protocol::rights::ActionRight],
    history: Option<kr_protocol::grant::HistoryScope>,
) -> std::result::Result<ParamsValue, kr_protocol::error::ProtocolError> {
    let lease =
        common::a_lease_after_the_announcement(daemon, mutation.target.environment_id, 1, 1).await;
    let rights = grant_rights.iter().copied().collect();
    let deadline = kr_protocol::scalars::U64::new(kr_ipc::clock::boot_elapsed_ms() + 30_000);
    // The daemon sends the history scope of the grant it decided the mutation under, and an
    // answer to a pending request is held to it.
    match history {
        Some(history) => {
            daemon
                .forward_within(mutation, envelope, &rights, deadline, Some(lease), history)
                .await
        }
        None => {
            daemon
                .forward(mutation, envelope, &rights, deadline, Some(lease))
                .await
        }
    }
    .expect("the forward reaches the worker")
}

/// Registers one action of each class a paired device could invoke on the approval tests'
/// binding, as the package declares them: an answer through the connector table's decision
/// destination, and a prompt and an attachment its component prepares.
fn register_class_actions(host: &Host) {
    let declared = |id: &str,
                    effect: &str,
                    implementation: serde_json::Value,
                    parameters: serde_json::Value| {
        serde_json::from_value::<kr_plugin_sdk::effect::ActionDeclaration>(serde_json::json!({
            "id": id,
            "label": id,
            "effect": effect,
            "implementation": implementation,
            "parameters": parameters,
            "description": format!("{id}, as the package declares it"),
            "confirmation_required": false,
        }))
        .expect("a declaration the manifest format reads")
    };
    let refused = host
        .service
        .broker()
        .register_actions(
            binding(),
            &[
                declared(
                    "request.answer",
                    "approval.respond",
                    serde_json::json!({ "type": "decision_destination", "decision": "decision" }),
                    decision_parameters(),
                ),
                declared(
                    "prompt.send",
                    "upstream.prompt",
                    serde_json::json!({ "type": "component" }),
                    serde_json::json!({ "parameters": [] }),
                ),
                declared(
                    "draft.attach",
                    "upstream.attachment",
                    serde_json::json!({ "type": "component" }),
                    serde_json::json!({ "parameters": [] }),
                ),
            ],
        )
        .expect("the actions are registered");
    assert!(refused.is_empty(), "{refused:?}");
}

/// Offers one more request on the approval tests' connection, interpreted by their binding.
fn offer_another(host: &Host, id: u64) -> kr_protocol::ids::PendingResourceId {
    let broker = host.service.broker();
    let opaque = broker
        .forward_native(
            kr_protocol::ids::GatewayConnectionId::new(1),
            format!(r#"{{"id":{id},"method":"session/request_permission"}}"#).as_bytes(),
            TimestampMs::new(4),
        )
        .expect("forwarded")
        .1
        .expect("it expects a response");
    broker
        .interpret(
            binding(),
            opaque.resource_id,
            kr_protocol::broker::DecodedProjection {
                schema_version: "kr-approval/1".to_owned(),
                summary: "the agent wants to write a file".to_owned(),
                decisions: vec![kr_protocol::broker::OfferedDecision {
                    option_id: "allow".to_owned(),
                    label: "Allow".to_owned(),
                }],
            },
            None,
            TimestampMs::new(5),
        )
        .expect("interpreted")
        .resource_id
}

/// KR-REQ-11.47, KR-REQ-23.30 and KR-REQ-02.08: `plugin.action.invoke` holds a caller acting under
/// a grant to the rights its action's declared class needs, as the method's entry says it
/// intersects them: an answer needs `agent.approval.respond`, a prompt `agent.prompt`, and an
/// attachment `agent.prompt` and `files.upload`. A paired device whose grant lacks one is refused
/// before the marker, and nothing is carried. One whose grant holds them passes, and so does the
/// local owner, who acts under no grant: each answer is admitted and carried, and the prompt and the
/// attachment meet the refusal every component action meets here. For KR-REQ-02.08 the case shows
/// the device's own rights deciding what the device may do. It does not show that a frame from the
/// agent which names a right, a grant or a decision changes no grant, capability record or request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_11_47_a_forwarded_action_needs_the_rights_of_its_class() {
    use kr_protocol::rights::ActionRight;
    let host = host().await;
    let upstream = Arc::new(CountingUpstream::default());
    register(
        &host,
        Some(Arc::clone(&upstream) as Arc<dyn UpstreamDispatch>),
    );
    let first = offer_approval(&host, Arc::clone(&upstream));
    let second = offer_another(&host, 12);
    register_class_actions(&host);
    let mut daemon = daemon(&host).await;
    let window = || kr_protocol::ids::ActionWindowId::new("forwarded").expect("a window");
    let every = [
        ActionRight::AgentApprovalRespond,
        ActionRight::AgentPrompt,
        ActionRight::FilesUpload,
    ];
    let without = |missing: ActionRight| {
        every
            .iter()
            .copied()
            .filter(|right| *right != missing)
            .collect::<Vec<_>>()
    };
    let decision = br#"{"decision":"allow"}"#.as_slice();

    for (request_id, action, resource, parameters, missing) in [
        (
            100,
            "request.answer",
            Nullable::some(first),
            decision,
            ActionRight::AgentApprovalRespond,
        ),
        (
            101,
            "prompt.send",
            Nullable::null(),
            b"{}".as_slice(),
            ActionRight::AgentPrompt,
        ),
        (
            102,
            "draft.attach",
            Nullable::null(),
            b"{}".as_slice(),
            ActionRight::FilesUpload,
        ),
    ] {
        let refusal = forward_as_device(
            &mut daemon,
            &plugin_invocation(&host, request_id, window(), action, resource, parameters),
            &without(missing),
        )
        .await
        .expect_err(action);
        assert_eq!(
            refusal.code,
            ErrorCode::PermissionDenied,
            "{action} without {}: {refusal:?}",
            missing.as_str()
        );
    }
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "nothing was carried"
    );
    assert_eq!(
        host.service
            .broker()
            .pending(first)
            .expect("still held")
            .state,
        kr_protocol::gateway::PendingState::Pending,
        "and the request is still pending"
    );

    for (request_id, action) in [(110, "prompt.send"), (111, "draft.attach")] {
        let refusal = forward_as_device(
            &mut daemon,
            &plugin_invocation(&host, request_id, window(), action, Nullable::null(), b"{}"),
            &every,
        )
        .await
        .expect_err("no component's prepared effect reaches this broker");
        assert_eq!(
            refusal.code,
            expected_refusal(action),
            "{action}, with the rights its class needs: {refusal:?}"
        );
    }
    forward_as_device(
        &mut daemon,
        &plugin_invocation(
            &host,
            112,
            window(),
            "request.answer",
            Nullable::some(first),
            decision,
        ),
        &every,
    )
    .await
    .expect("an answer under a grant with its right is admitted and carried");

    let mut client = cli(&host).await;
    for (request_id, action) in [(120, "prompt.send"), (121, "draft.attach")] {
        let mutation = plugin_invocation(
            &host,
            request_id,
            client.action_window().action_window_id.clone(),
            action,
            Nullable::null(),
            b"{}",
        );
        let Outcome::Error(refusal) = send(&mut client, mutation).await else {
            panic!("no component's prepared effect reaches this broker");
        };
        assert_eq!(
            refusal.code,
            expected_refusal(action),
            "{action}, from the local owner: {refusal:?}"
        );
    }
    let mutation = plugin_invocation(
        &host,
        122,
        client.action_window().action_window_id.clone(),
        "request.answer",
        Nullable::some(second),
        decision,
    );
    let outcome = send(&mut client, mutation).await;
    assert!(
        matches!(outcome, Outcome::Ok(_)),
        "the local owner's answer is admitted and carried: {outcome:?}"
    );
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "the two answers were carried"
    );
}

/// KR-REQ-23.30, KR-REQ-23.24 and KR-REQ-11.27: an uncertain plugin answer to one approval holds
/// back no plugin answer to another approval of the same actor on the same session. The package's
/// answer action carries an approval's decision, and each approval is its own question put to the
/// person: the uncertain answer to one is not the earlier outcome a later answer to another has to
/// show.
///
/// Not shown here: the answers to one approval, which are one subject and have to name the
/// uncertain one (the case after this one).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uncertain_plugin_answer_to_one_approval_does_not_hold_back_the_plugin_answer_to_another()
 {
    let host = host().await;
    // The transport takes the first answer and never says what came of it. It carries every later
    // one at once.
    let (_never, waiting) = tokio::sync::oneshot::channel::<()>();
    let upstream = Arc::new(WaitingUpstream {
        release: std::sync::Mutex::new(Some(waiting)),
        carried: std::sync::atomic::AtomicUsize::new(0),
    });
    register(&host, None);
    let first = offer_approval(&host, Arc::clone(&upstream));
    let second = offer_another(&host, 12);
    register_class_actions(&host);
    let mut client = cli(&host).await;
    let window = client.action_window().action_window_id.clone();
    let decision = br#"{"decision":"allow"}"#.as_slice();

    let lost = plugin_invocation(
        &host,
        300,
        window.clone(),
        "request.answer",
        Nullable::some(first),
        decision,
    );
    let lost_id = lost.action_id;
    let deadline = kr_worker::service::UPSTREAM_SUBMIT_DEADLINE;
    let outcome = tokio::time::timeout(
        deadline + std::time::Duration::from_secs(30),
        send(&mut client, lost),
    )
    .await
    .expect("the caller is answered at the deadline");
    let Outcome::Error(error) = outcome else {
        panic!("an answer nobody acknowledged is not applied: {outcome:?}");
    };
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    assert_eq!(
        receipt(&mut client, lost_id).await.state,
        ReceiptState::Unknown
    );
    assert_eq!(
        state_of(&host, first),
        kr_protocol::gateway::PendingState::Uncertain
    );
    assert_eq!(
        state_of(&host, second),
        kr_protocol::gateway::PendingState::Pending,
        "the other approval is still waiting for its answer"
    );

    let answer = plugin_invocation(
        &host,
        301,
        window,
        "request.answer",
        Nullable::some(second),
        decision,
    );
    let answer_id = answer.action_id;
    let outcome = send(&mut client, answer).await;
    assert!(
        matches!(outcome, Outcome::Ok(_)),
        "an uncertain plugin answer to one approval stands in the way of the plugin answer to another: {outcome:?}"
    );
    assert_eq!(
        receipt(&mut client, answer_id).await.state,
        ReceiptState::Applied
    );
    assert_eq!(
        state_of(&host, second),
        kr_protocol::gateway::PendingState::Resolved
    );
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "both answers went to the transport"
    );
}

/// KR-REQ-23.30 and KR-REQ-23.24: two plugin answers to one approval are one subject, whichever
/// decision they carry. After the first answer's outcome is uncertain, an answer to the same
/// approval under a fresh identifier that does not name the uncertain one is held back, the other
/// decision included, and nothing more is carried to the upstream.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_plugin_answer_retried_under_a_fresh_identifier_still_has_to_name_the_uncertain_one() {
    let host = host().await;
    // The transport takes the first answer and never says what came of it.
    let (_never, waiting) = tokio::sync::oneshot::channel::<()>();
    let upstream = Arc::new(WaitingUpstream {
        release: std::sync::Mutex::new(Some(waiting)),
        carried: std::sync::atomic::AtomicUsize::new(0),
    });
    register(&host, None);
    let first = offer_approval(&host, Arc::clone(&upstream));
    register_class_actions(&host);
    let mut client = cli(&host).await;
    let window = client.action_window().action_window_id.clone();

    let lost = plugin_invocation(
        &host,
        310,
        window.clone(),
        "request.answer",
        Nullable::some(first),
        br#"{"decision":"allow"}"#,
    );
    let deadline = kr_worker::service::UPSTREAM_SUBMIT_DEADLINE;
    let outcome = tokio::time::timeout(
        deadline + std::time::Duration::from_secs(30),
        send(&mut client, lost),
    )
    .await
    .expect("the caller is answered at the deadline");
    let Outcome::Error(error) = outcome else {
        panic!("an answer nobody acknowledged is not applied: {outcome:?}");
    };
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);

    let retried = plugin_invocation(
        &host,
        311,
        window,
        "request.answer",
        Nullable::some(first),
        br#"{"decision":"deny"}"#,
    );
    let outcome = send(&mut client, retried).await;
    let Outcome::Error(error) = outcome else {
        panic!("an answer to the same approval has to name the uncertain one: {outcome:?}");
    };
    assert_eq!(error.code, ErrorCode::DraftConflict, "{}", error.message);
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "only the first answer was carried"
    );
}

/// KR-REQ-23.30 and KR-REQ-23.24: a package replaced on an instance does not hand its uncertain
/// actions to the package that replaced it. The first package is bound through the admission and
/// binding paths the installation uses, one of its actions is left uncertain, a snapshot that
/// ends its release closes the binding, and a second package is bound to the same instance. The
/// binding revision does not move, so a call on the second package names the complete target the
/// first one's did, and its action of the same name is admitted: the package is part of the
/// subject.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uncertain_action_of_a_replaced_package_does_not_hold_the_same_named_action_of_the_one_that_replaced_it()
 {
    use kr_worker::broker::catalogue::testing;
    let host = host().await;
    register(&host, None);
    let packages = tempfile::tempdir().expect("a directory on the internal disk");
    let write = |name: &str| {
        kr_worker::broker::connectors::fixture::declarative_package(
            packages.path(),
            name,
            "example-agent",
            kr_plugin_sdk::matching::MatchConfidence::Exact,
        )
        .expect("the package is written")
    };
    let first = write("example-declarative");
    let second = write("example-declarative-b");
    let first_admitted = testing::admitted(&first);
    let second_admitted = testing::admitted(&second);
    let broker = host.service.broker();
    let frame = testing::admit(
        host.service.plugin_admissions(),
        host.service.connector_sources(),
        broker,
        vec![first_admitted.clone(), second_admitted.clone()],
        1,
    );
    let matched = || kr_worker::broker::binder::MatchedExecutable {
        path: "/usr/local/bin/example-agent".to_owned(),
        digest: Digest256::from_bytes([3; 32]),
    };
    let first_binding = BrokerBindingId::new(Uuid::from_bytes([41; 16]));
    let second_binding = BrokerBindingId::new(Uuid::from_bytes([42; 16]));
    // The suite's own descriptor is bound to the instance, and an instance has one binding.
    broker.forget_binding(binding());
    broker
        .bind(
            first_binding,
            instance(),
            first.package_digest,
            frame,
            matched(),
            TimestampMs::new(2),
        )
        .expect("the first package is bound");

    let mut client = cli(&host).await;
    let window = client.action_window().action_window_id.clone();
    let call = |request_id: u64, plugin: &str| {
        refresh_invocation_with(&host, request_id, window.clone(), plugin, Nullable::null())
    };

    // The first package's action runs, and the case writes its receipt as uncertain. In production
    // a presentation action is uncertain only when the worker stops between its dispatch marker
    // and its outcome. The hold reads only that state and the subject, so this is all the control
    // and the retry below need.
    let uncertain = call(150, "kalareach/example-declarative");
    let uncertain_id = uncertain.action_id;
    assert!(
        matches!(send(&mut client, uncertain).await, Outcome::Ok(_)),
        "the first package's action is admitted"
    );
    rusqlite::Connection::open(&host.journal_path)
        .expect("the journal opens")
        .execute(
            "UPDATE receipts SET state = 'unknown' WHERE action_id = ?1",
            rusqlite::params![uncertain_id.get().as_bytes().as_slice()],
        )
        .expect("the receipt is left uncertain");

    // The control: the same action of the same package, under a fresh identifier, is held back.
    let outcome = send(&mut client, call(151, "kalareach/example-declarative")).await;
    let Outcome::Error(held) = outcome else {
        panic!("the uncertain action holds back the same action of its own package: {outcome:?}");
    };
    assert_eq!(held.code, ErrorCode::DraftConflict, "{}", held.message);

    // The snapshot ends the first package's release, which closes its binding, and the second
    // package is bound to the instance.
    let frame = testing::hand_over(
        host.service.plugin_admissions(),
        host.service.connector_sources(),
        broker,
        testing::Snapshot {
            releases: vec![
                kr_protocol::admission::ReleaseState {
                    ends_at_next_boundary: true,
                    ..testing::release_of(&first_admitted)
                },
                testing::release_of(&second_admitted),
            ],
            ..testing::Snapshot::admitting(2, vec![second_admitted.clone()])
        },
    );
    assert!(
        broker.binding_record(first_binding).is_none(),
        "the first package's binding ended"
    );
    broker
        .bind(
            second_binding,
            instance(),
            second.package_digest,
            frame,
            matched(),
            TimestampMs::new(3),
        )
        .expect("the package that replaced it is bound");

    // The call carries the same target, binding revision included, and the same action name.
    let replaced = call(152, "kalareach/example-declarative-b");
    let replaced_id = replaced.action_id;
    let outcome = send(&mut client, replaced).await;
    assert!(
        matches!(outcome, Outcome::Ok(_)),
        "the replaced package's uncertain action stands in the way of the package that replaced it: {outcome:?}"
    );
    assert_eq!(
        receipt(&mut client, replaced_id).await.state,
        ReceiptState::Applied
    );
}

/// The action a package declares to cancel the running turn, which the host carries out itself.
fn cancel_declaration() -> kr_plugin_sdk::effect::ActionDeclaration {
    serde_json::from_value(serde_json::json!({
        "id": "turn.cancel",
        "label": "Cancel the turn",
        "effect": "upstream.cancel",
        "implementation": { "type": "upstream_cancel" },
        "parameters": { "parameters": [] },
        "description": "Stop the turn that is running",
        "confirmation_required": false,
    }))
    .expect("a declaration the manifest format reads")
}

/// KR-REQ-12.08 and KR-REQ-11.28: an action the package declares as a cancellation of the running
/// turn is held, before anything is admitted, to the right to cancel: a device whose grant holds
/// the rights to prompt and to answer an approval, and to view, is refused `PERMISSION_DENIED`,
/// and one that holds the right to cancel is not refused for its rights.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_08_a_declared_cancellation_needs_the_right_to_cancel() {
    use kr_protocol::rights::ActionRight;
    let host = host().await;
    let upstream = Arc::new(CountingUpstream::default());
    register(
        &host,
        Some(Arc::clone(&upstream) as Arc<dyn UpstreamDispatch>),
    );
    let refused = host
        .service
        .broker()
        .register_actions(binding(), &[cancel_declaration()])
        .expect("the action is registered");
    assert!(refused.is_empty(), "{refused:?}");
    let mut daemon = daemon(&host).await;
    let window = || kr_protocol::ids::ActionWindowId::new("forwarded").expect("a window");

    let without = forward_as_device(
        &mut daemon,
        &plugin_invocation(&host, 200, window(), "turn.cancel", Nullable::null(), b"{}"),
        &[
            ActionRight::AgentPrompt,
            ActionRight::AgentApprovalRespond,
            ActionRight::SessionView,
        ],
    )
    .await
    .expect_err("a grant without the right to cancel");
    assert_eq!(without.code, ErrorCode::PermissionDenied, "{without:?}");
    let with = forward_as_device(
        &mut daemon,
        &plugin_invocation(&host, 201, window(), "turn.cancel", Nullable::null(), b"{}"),
        &[ActionRight::AgentCancel],
    )
    .await
    .expect_err("this suite's connection spells no cancellation, so nothing is carried");
    assert_ne!(
        with.code,
        ErrorCode::PermissionDenied,
        "the right to cancel is the right the action needs: {with:?}"
    );
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "nothing was carried"
    );
}

/// Admits the example declarative package to the suite's worker and binds it to the suite's
/// instance, as an adoption binds it: the package registers `status.refresh`, which the host
/// carries out itself by redrawing the package's own document. Returns the binding, and the
/// directory the package is in, which goes with the test.
fn bind_the_example(host: &Host) -> (BrokerBindingId, tempfile::TempDir) {
    use kr_worker::broker::catalogue::testing;
    let packages = tempfile::tempdir().expect("a directory on the internal disk");
    let source = kr_worker::broker::connectors::fixture::declarative_package(
        packages.path(),
        "example-declarative",
        "example-agent",
        kr_plugin_sdk::matching::MatchConfidence::Exact,
    )
    .expect("the package is written");
    let admitted = testing::admitted(&source);
    let broker = host.service.broker();
    let frame = testing::admit(
        host.service.plugin_admissions(),
        host.service.connector_sources(),
        broker,
        vec![admitted.clone()],
        1,
    );
    let bound = BrokerBindingId::new(Uuid::from_bytes([41; 16]));
    // The suite's own descriptor is bound to the instance, and an instance has one binding.
    broker.forget_binding(binding());
    broker
        .bind(
            bound,
            instance(),
            admitted.package_digest,
            frame,
            kr_worker::broker::binder::MatchedExecutable {
                path: "/usr/local/bin/example-agent".to_owned(),
                digest: Digest256::from_bytes([3; 32]),
            },
            TimestampMs::new(2),
        )
        .expect("the package is bound");
    (bound, packages)
}

/// One `plugin.action.invoke` of the example package's `status.refresh` on the suite's instance.
fn refresh_invocation(
    host: &Host,
    request_id: u64,
    action_window_id: kr_protocol::ids::ActionWindowId,
) -> MutationRequest {
    refresh_invocation_with(
        host,
        request_id,
        action_window_id,
        "kalareach/example-declarative",
        Nullable::null(),
    )
}

/// One `plugin.action.invoke` of `status.refresh` of the package `plugin` on the suite's
/// instance, naming the pending resource `resource_id`, or none.
fn refresh_invocation_with(
    host: &Host,
    request_id: u64,
    action_window_id: kr_protocol::ids::ActionWindowId,
    plugin: &str,
    resource_id: Nullable<kr_protocol::ids::PendingResourceId>,
) -> MutationRequest {
    let mut mutation = plugin_invocation(
        host,
        request_id,
        action_window_id,
        "status.refresh",
        Nullable::null(),
        &[],
    );
    mutation.params = ParamsValue::from_typed(&kr_protocol::agent::PluginActionInvokeParams {
        target: AgentMutationTarget {
            subject: subject(host.session_id, instance()),
            binding_revision: AgentBindingRevision::new(1),
        },
        plugin_id: PluginId::new(plugin).expect("valid"),
        action: kr_protocol::broker::ActionName::new("status.refresh").expect("valid"),
        draft_id: Nullable::null(),
        resource_id,
        parameters: kr_protocol::scalars::Bytes::from(
            kr_cbor::to_canonical_vec(&serde_json::json!({ "detail": "summary" }))
                .expect("the action's parameters"),
        ),
    })
    .expect("encodes");
    mutation
}

/// KR-REQ-11.47: an action the host carries out itself, by redrawing the package's own document,
/// is admitted through `plugin.action.invoke` on the right its class needs and answered with its
/// receipt, and nothing more: no token, no plan, and nothing leaves the host, so an instance with
/// no transport bound serves it. A caller acting under a grant without `session.view` is refused
/// before the marker, and so is the action through a binding whose rich capabilities are disabled.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_11_47_a_presentation_action_is_admitted_on_its_class_right_and_nothing_leaves_the_host()
 {
    use kr_protocol::rights::ActionRight;
    let host = host().await;
    // The instance has no transport: nothing could carry an operation to its upstream.
    register(&host, None);
    let (bound, _packages) = bind_the_example(&host);

    let mut client = cli(&host).await;
    let mutation = refresh_invocation(&host, 130, client.action_window().action_window_id.clone());
    let action_id = mutation.action_id;
    let outcome = send(&mut client, mutation).await;
    let Outcome::Ok(result) = outcome else {
        panic!("the local owner's presentation action is admitted: {outcome:?}");
    };
    let result: kr_protocol::agent::PluginActionInvokeResult =
        result.to_typed().expect("the action's own result");
    assert_eq!(result.action.as_str(), "status.refresh");
    assert!(
        result.mutation.as_ref().is_none(),
        "nothing went upstream: {result:?}"
    );
    assert_eq!(
        receipt(&mut client, action_id).await.state,
        ReceiptState::Applied,
        "its receipt says it was applied"
    );

    let mut daemon = daemon(&host).await;
    let window = || kr_protocol::ids::ActionWindowId::new("forwarded").expect("a window");
    let refusal = forward_as_device(
        &mut daemon,
        &refresh_invocation(&host, 131, window()),
        &[ActionRight::AgentPrompt],
    )
    .await
    .expect_err("a grant without the class's right");
    assert_eq!(refusal.code, ErrorCode::PermissionDenied, "{refusal:?}");
    let admitted = forward_as_device(
        &mut daemon,
        &refresh_invocation(&host, 132, window()),
        &[ActionRight::SessionView],
    )
    .await
    .expect("a grant with the class's right");
    let admitted: kr_protocol::agent::PluginActionInvokeResult =
        admitted.to_typed().expect("the action's own result");
    assert_eq!(admitted.action.as_str(), "status.refresh");

    host.service
        .broker()
        .disable_rich(bound, "the package's component faulted");
    let window_id = client.action_window().action_window_id.clone();
    let outcome = send(&mut client, refresh_invocation(&host, 133, window_id)).await;
    let Outcome::Error(refusal) = outcome else {
        panic!("a binding whose rich capabilities are disabled admits nothing: {outcome:?}");
    };
    assert_eq!(
        refusal.code,
        ErrorCode::UnsupportedCapability,
        "{refusal:?}"
    );
}

/// KR-REQ-11.64: an answered question never manufactures an upstream approval. With the
/// connector's approval pending and an agent's question pending in the same session, a yes to the
/// question on the worker's own socket resolves the question alone: the approval stays pending,
/// nothing reaches the connector, and no resource appears or changes. The control:
/// `agent.approval.respond` naming the approval's resource is the path that carries an answer to
/// the connector.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_yes_to_a_question_leaves_the_connectors_approval_to_its_own_path() {
    use kr_protocol::gateway::PendingState;
    use kr_protocol::question::{
        QuestionAnswer, QuestionAnswerParams, QuestionCreateParams, QuestionKind,
        QuestionReadParams, QuestionState,
    };

    let host = host().await;
    let upstream = Arc::new(CountingUpstream::default());
    register(&host, None);
    let resource_id = offer_approval(&host, Arc::clone(&upstream));
    let broker = host.service.broker();
    let before = broker.pending_resources();
    assert_eq!(
        broker
            .pending(resource_id)
            .expect("the connector's approval is held")
            .state,
        PendingState::Pending
    );

    // An agent in the same session asks, as a verified helper asks.
    let now = kr_worker::questions::Now {
        utc_ms: kr_ipc::now_ms(),
        boot_ms: kr_ipc::clock::boot_elapsed_ms(),
    };
    let (asked, _) = host
        .service
        .questions()
        .create(
            &kr_worker::questions::VerifiedSource {
                process: kr_ipc::identity::current_process_start_identity()
                    .expect("a process identity"),
                executable: Some("/bin/agent".to_owned()),
                session_member: true,
                ancestry: true,
                launch_channel: true,
                connection_id: kr_protocol::ids::ConnectionId::new(kr_ipc::new_uuid()),
            },
            &QuestionCreateParams {
                session_id: host.session_id,
                request_id: "write-the-file".to_owned(),
                agent_name: Nullable::some("an agent".to_owned()),
                context: "The tool is waiting to write the file.".to_owned(),
                question: "May it write the file?".to_owned(),
                kind: QuestionKind::Confirm,
                choices: Vec::new(),
                requested_expiry_ms: Nullable::null(),
                wait_ms: Nullable::null(),
            },
            now,
            kr_worker::testing::order_stamp(0),
        )
        .expect("a verified source asks");

    // The person says yes to the question.
    let mut client = cli(&host).await;
    client
        .mutate(
            Method::QuestionAnswer,
            ActionId::new(kr_ipc::new_uuid()),
            action_target(&host),
            &QuestionAnswerParams {
                session_id: host.session_id,
                question_id: asked.question.question_id,
                expected_revision: asked.question.revision,
                answer: QuestionAnswer::Decision { decided: true },
            },
        )
        .await
        .expect("reaches the worker")
        .expect("the person answers yes");
    let (read, _) = host
        .service
        .questions()
        .read(
            &QuestionReadParams {
                session_id: host.session_id,
                question_id: Nullable::some(asked.question.question_id),
                include_resolved: true,
            },
            now,
            kr_protocol::question::ItemReach::NONE,
        )
        .expect("the question reads");
    assert_eq!(read.questions.len(), 1);
    assert_eq!(read.questions[0].state, QuestionState::Answered);

    // The approval is where it was, and the connector was sent nothing.
    assert_eq!(
        broker
            .pending(resource_id)
            .expect("the approval is still held")
            .state,
        PendingState::Pending,
        "a yes to a question answered no approval"
    );
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "nothing reached the connector"
    );
    assert_eq!(
        broker.pending_resources(),
        before,
        "no approval resource appeared or changed"
    );

    // The connector's approval is answered on its own resource and response path.
    let mutation = approval_mutation(&client, &host, 31, resource_id);
    let outcome = send(&mut client, mutation).await;
    assert!(matches!(outcome, Outcome::Ok(_)), "{outcome:?}");
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the approval's answer went to the connector"
    );
    assert_ne!(
        broker.pending(resource_id).map(|resource| resource.state),
        Some(PendingState::Pending)
    );
}

/// A transport that answers at once and keeps what it was asked to carry: the conversation each
/// request acts in, and what the request is.
#[derive(Debug, Default)]
struct RecordingUpstream {
    carried: std::sync::Mutex<
        Vec<(
            Option<kr_protocol::ids::AgentThreadId>,
            kr_worker::broker::UpstreamBody,
        )>,
    >,
}

impl RecordingUpstream {
    fn carried(
        &self,
    ) -> Vec<(
        Option<kr_protocol::ids::AgentThreadId>,
        kr_worker::broker::UpstreamBody,
    )> {
        self.carried
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl UpstreamDispatch for RecordingUpstream {
    fn admit(&self, _request: &UpstreamRequest) -> Result<(), BrokerError> {
        Ok(())
    }

    fn submit(&self, request: &UpstreamRequest) -> Result<PendingTransmission, BrokerError> {
        self.carried
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((request.thread_id.clone(), request.body.clone()));
        Ok(PendingTransmission::settled(Ok(UpstreamOutcome {
            upstream_request_id: None,
            turn_id: request.turn_id.clone(),
            provenance: kr_protocol::broker::ActionProvenance::UpstreamTypedRpc,
        })))
    }
}

/// KR-REQ-11.63, the thread half of the sentence that no answer is automatically inserted into the
/// current terminal or a newly selected agent thread: an agent the worker launched asks a question
/// from its own process, the thread that agent's application instance has selected changes,
/// and the person's answer reaches the question's source by its token and is carried to the thread
/// by nothing. The transport to the agent is sent no request at all. The control is the path that
/// does carry text there: a prompt the person writes, naming the new binding, reaches the
/// transport with its own words as the only request, so a transport that was sent the answer would
/// show it.
///
/// Not shown here: a question bound to a thread by a qualified bridge, which a switch ends before
/// anyone can answer it, and the terminal half of the sentence.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_is_not_inserted_into_the_thread_the_agent_selected_after_asking() {
    use kr_protocol::question::{
        QuestionAnswer, QuestionAnswerParams, QuestionCreateParams, QuestionKind,
        QuestionReadOwnParams, QuestionState,
    };
    use kr_worker::broker::UpstreamBody;

    const ANSWER: &str = "an-answer-nobody-typed-5527";
    const PROMPT: &str = "a prompt the person wrote";

    let host = host().await;
    let upstream = Arc::new(RecordingUpstream::default());
    // The worker launched the agent as this test process, so the question this process asks is the
    // agent's: it belongs to the instance whose thread is about to change.
    register_launched_as(
        &host,
        Some(Arc::clone(&upstream) as Arc<dyn UpstreamDispatch>),
        kr_ipc::identity::current_process_start_identity().expect("a process identity"),
    );
    let broker = host.service.broker();
    let now = kr_worker::questions::Now {
        utc_ms: kr_ipc::now_ms(),
        boot_ms: kr_ipc::clock::boot_elapsed_ms(),
    };

    // The agent asks, as a verified helper asks, and holds the token to read its answer with.
    let source = kr_worker::questions::VerifiedSource {
        process: kr_ipc::identity::current_process_start_identity().expect("a process identity"),
        executable: Some("/bin/agent".to_owned()),
        session_member: true,
        ancestry: true,
        launch_channel: true,
        connection_id: kr_protocol::ids::ConnectionId::new(kr_ipc::new_uuid()),
    };
    let (asked, _) = host
        .service
        .questions()
        .create(
            &source,
            &QuestionCreateParams {
                session_id: host.session_id,
                request_id: "name-the-release".to_owned(),
                agent_name: Nullable::some("an agent".to_owned()),
                context: "The build finished.".to_owned(),
                question: "What should the release be called?".to_owned(),
                kind: QuestionKind::Input,
                choices: Vec::new(),
                requested_expiry_ms: Nullable::null(),
                wait_ms: Nullable::null(),
            },
            now,
            kr_worker::testing::order_stamp(0),
        )
        .expect("a verified source asks");
    assert_eq!(
        asked.question.source.application_instance_id,
        instance(),
        "the question is the launched agent's"
    );

    // The agent's application instance selects another conversation.
    let thread =
        kr_protocol::ids::AgentThreadId::new("thread-selected-after-asking").expect("a thread");
    let revision = broker
        .advance_binding(instance(), Some(thread.clone()), TimestampMs::new(5))
        .expect("the binding moves to the new thread");
    let state = broker
        .binding_state(instance())
        .expect("the instance is bound");
    assert_eq!(state.thread_id.0.as_ref(), Some(&thread));
    assert_eq!(state.binding_revision, revision);
    // The new binding's prompt path is live: the capability is qualified again for it (the switch
    // took the record the first registration made to its second revision), so a request the worker
    // made to the thread now would be admitted and carried.
    broker
        .record_capability(kr_protocol::broker::InstanceCapabilityRecord {
            capability_id: capability("agent.prompt"),
            capability_version: "1".to_owned(),
            application_instance_id: instance(),
            identity: kr_protocol::broker::InstanceCapabilityIdentity::default(),
            revision: CapabilityRevision::new(3),
            state: kr_protocol::broker::InstanceCapabilityState::QualifiedAvailable,
            source: kr_protocol::broker::InstanceEvidenceSource::HostProbe,
            invalidated_by: [kr_protocol::broker::InstanceInvalidation::BindingChanged]
                .into_iter()
                .collect(),
            disabled_reason: Nullable::null(),
            observed_at: TimestampMs::new(6),
        })
        .expect("the prompt capability is qualified again for the new binding");

    // The person answers on the worker's own socket.
    let mut client = cli(&host).await;
    client
        .mutate(
            Method::QuestionAnswer,
            ActionId::new(kr_ipc::new_uuid()),
            action_target(&host),
            &QuestionAnswerParams {
                session_id: host.session_id,
                question_id: asked.question.question_id,
                expected_revision: asked.question.revision,
                answer: QuestionAnswer::Input {
                    text: ANSWER.to_owned(),
                },
            },
        )
        .await
        .expect("reaches the worker")
        .expect("the person answers");

    // The source reads it through its own token, and nothing was carried to the thread.
    let (own, _) = host
        .service
        .questions()
        .read_own(
            &source,
            &QuestionReadOwnParams {
                session_id: host.session_id,
                question_id: asked.question.question_id,
                caller_token: asked.caller_token.clone(),
                wait_ms: Nullable::null(),
            },
            now,
        )
        .expect("the source reads its own question");
    assert_eq!(own.question.state, QuestionState::Answered);
    assert_eq!(
        own.question.answer.as_ref().map(|record| &record.answer),
        Some(&QuestionAnswer::Input {
            text: ANSWER.to_owned()
        }),
        "the source has its answer"
    );
    assert_eq!(
        upstream.carried(),
        Vec::new(),
        "the answer was carried to the newly selected thread"
    );

    // The control: the person's own prompt to the new binding is what the transport carries.
    let mut prompt = prompt_mutation(&client, &host, 61);
    prompt.target.agent_binding_revision = Nullable::some(revision);
    prompt.params = ParamsValue::from_typed(&AgentPromptParams {
        target: AgentMutationTarget {
            subject: subject(host.session_id, instance()),
            binding_revision: revision,
        },
        draft_id: Nullable::null(),
        text: Nullable::some(PromptText::new(PROMPT).expect("valid")),
    })
    .expect("encodes");
    let outcome = send(&mut client, prompt).await;
    assert!(matches!(outcome, Outcome::Ok(_)), "{outcome:?}");
    let carried = upstream.carried();
    let [
        (
            sent_to,
            UpstreamBody::Prompt {
                draft,
                text,
                sender,
                attachments,
            },
        ),
    ] = carried.as_slice()
    else {
        panic!("the person's prompt is the one request the new thread was sent: {carried:?}");
    };
    assert_eq!(sent_to.as_ref(), Some(&thread));
    assert_eq!(*draft, None);
    assert_eq!(text.as_deref(), Some(PROMPT));
    assert!(attachments.is_empty(), "this prompt carries no file");
    // The sender is what the host verified of the local caller: its operating-system identity,
    // entering by local IPC, with no device and no grant.
    assert!(
        sender.actor_id.as_str().starts_with("local:"),
        "{:?}",
        sender.actor_id
    );
    assert_eq!(sender.ingress, kr_protocol::actor::ActorIngress::LocalIpc);
    assert_eq!(sender.device_id, None);
    assert_eq!(sender.grant_id, None);

    // The fixture's shell ends only on end of input, on a signal or when the session closes it, and
    // nothing in this case sends the first two: the session is closed, and the case returns once the
    // session has finished closing. The record says the case closed it.
    let runtime = host.service.runtime();
    runtime.close(ClosureReason::CloseRequested).1.release();
    let closed = tokio::time::timeout(LIVENESS_DEADLINE, runtime.wait_closed())
        .await
        .expect("the session finished closing");
    assert_eq!(
        closed.reason,
        ClosureReason::CloseRequested,
        "the session closed because the case closed it"
    );
}

/// KR-REQ-10.51: an answering `plugin.action.invoke` is held to the caller's history as an
/// `agent.approval.respond` is. A device whose history begins after the request, one whose grant
/// keeps no retained history, and one the daemon sent no scope for are each refused as the worker
/// refuses a request it does not hold, nothing is carried and the approval stays pending. The
/// controls are the same answer under a history that reaches the request, and under a grant that
/// names an approval recorded before its bound while that approval can still be decided.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_10_51_an_answering_action_is_held_to_the_callers_history() {
    use kr_protocol::grant::HistoryScope;
    use kr_protocol::rights::ActionRight;
    let host = host().await;
    let upstream = Arc::new(CountingUpstream::default());
    register(
        &host,
        Some(Arc::clone(&upstream) as Arc<dyn UpstreamDispatch>),
    );
    let early = offer_approval(&host, Arc::clone(&upstream));
    let named = offer_another(&host, 12);
    register_class_actions(&host);
    let mut daemon = daemon(&host).await;
    let window = || kr_protocol::ids::ActionWindowId::new("forwarded").expect("a window");
    let rights = [ActionRight::SessionView, ActionRight::AgentApprovalRespond];
    let decision = br#"{"decision":"allow"}"#.as_slice();
    let carried = || upstream.carried.load(std::sync::atomic::Ordering::SeqCst);
    let scope = |lower_bound: Option<u64>,
                 named_approvals: &[kr_protocol::ids::PendingResourceId]| {
        HistoryScope {
            lower_bound_ms: Nullable(lower_bound.map(TimestampMs::new)),
            include_live_screen: true,
            named_questions: kr_protocol::scalars::CanonicalSet::new(),
            named_approvals: named_approvals.iter().copied().collect(),
        }
    };
    let shape = |refusal: &kr_protocol::error::ProtocolError, resource| {
        refusal
            .message
            .replace(&format!("{resource}"), "<resource>")
    };
    let answer = |request_id: u64, resource| {
        plugin_invocation(
            &host,
            request_id,
            window(),
            "request.answer",
            Nullable::some(resource),
            decision,
        )
    };

    let absent = kr_protocol::ids::PendingResourceId::new(Uuid::from_bytes([0xab; 16]));
    let mut refused = Vec::new();
    let asked = answer(300, absent);
    refused.push(asked.action_id);
    let unknown =
        forward_as_device_within(&mut daemon, &asked, &rights, Some(scope(Some(1_000), &[])))
            .await
            .expect_err("the host holds no such approval");
    for (request_id, history) in [
        (301, Some(scope(Some(1_000), &[]))),
        (302, Some(scope(None, &[]))),
        (303, None),
        (304, Some(scope(Some(1_000), &[named]))),
    ] {
        let asked = answer(request_id, early);
        refused.push(asked.action_id);
        let withheld = forward_as_device_within(&mut daemon, &asked, &rights, history)
            .await
            .expect_err("an approval the caller's history does not reach is not answered");
        assert_eq!(withheld.code, unknown.code, "({request_id}) {withheld:?}");
        assert_eq!(
            shape(&withheld, early),
            shape(&unknown, absent),
            "the approval answers as one the host does not hold ({request_id})"
        );
    }
    assert_eq!(
        carried(),
        0,
        "nothing was carried for an answer that was refused"
    );
    assert_eq!(
        host.service
            .broker()
            .pending(early)
            .expect("the approval is held")
            .state,
        kr_protocol::gateway::PendingState::Pending,
        "the refused answers left the approval as it was"
    );
    // Each refusal is recorded as a rejection, not left as an action nobody can account for: the
    // worker accepts the action before it weighs the caller's history and rejects it after.
    for action_id in refused {
        assert_eq!(
            receipt_of_the_device(&mut daemon, action_id).await.state,
            ReceiptState::Rejected,
            "the refused answer has a receipt that says it was refused"
        );
    }

    forward_as_device_within(
        &mut daemon,
        &answer(305, named),
        &rights,
        Some(scope(Some(1_000), &[named])),
    )
    .await
    .expect("a grant that names the approval answers it while it is current");
    assert_eq!(carried(), 1, "the named approval's answer was carried");
    forward_as_device_within(
        &mut daemon,
        &answer(306, early),
        &rights,
        Some(scope(Some(1), &[])),
    )
    .await
    .expect("a history that reaches back to the request answers it");
    assert_eq!(carried(), 2, "the reached approval's answer was carried");
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-09.16: the deadlines of an answer are asked again where its effect lands
// ---------------------------------------------------------------------------------------------

/// Which of an answer's two deadlines passes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Deadline {
    /// The deadline the host accepted for the action, on the worker's continuous clock.
    Accepted,
    /// The deadline after which the pending request's upstream takes no answer, on the wall clock.
    Resource,
}

/// Which wait of an answer a deadline passes in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wait {
    /// Between the permit's last check and the commit of the broker's dispatch marker.
    BeforeTheMarker,
    /// The hop to the thread that makes the transport's call, after the marker is written.
    BeforeTheSubmission,
    /// The marker's write, which waits for the ledger's writer lock that another connection holds.
    WhileTheWriterLockIsHeld,
}

/// What an answer came to when `deadline` passed (or did not) in `wait`.
struct Answered {
    outcome: Outcome,
    /// How many times the transport was asked to carry the answer.
    carried: usize,
    /// Whether the broker's dispatch marker is in its ledger: the first write of the answer.
    marker_written: bool,
    /// Whether the pending request is still waiting for an answer.
    still_pending: bool,
    /// What a new answer action to the same request came to, where one was made: after a refusal
    /// at the submission hop that gives the claim back, to a request whose accepted deadline passed.
    renewed: Option<Outcome>,
}

async fn answer_whose_deadline(deadline: Deadline, wait: Wait, passes: bool) -> Answered {
    let clock = kr_transport::clock::ManualClock::new();
    let host = host_on(Some(Arc::new(clock.clone()))).await;
    let upstream = Arc::new(CountingUpstream::default());
    register(&host, None);
    let resource_ends = TimestampMs::new(kr_ipc::now_ms().get() + 600_000);
    let resource_id = offer_approval_until(
        &host,
        Arc::clone(&upstream),
        (deadline == Deadline::Resource).then_some(resource_ends),
    );
    let mut client = cli(&host).await;
    let mutation = approval_mutation(&client, &host, 31, resource_id);

    let broker = host.service.broker();
    let (arrived, release) = match wait {
        Wait::BeforeTheMarker | Wait::WhileTheWriterLockIsHeld => {
            broker.pause_before_the_marker_commit()
        }
        Wait::BeforeTheSubmission => broker.pause_before_submit(),
    };
    let waiting =
        (wait == Wait::WhileTheWriterLockIsHeld).then(|| broker.signal_next_ledger_lock_wait());
    let sending = tokio::spawn(async move {
        let outcome = send(&mut client, mutation).await;
        (outcome, client)
    });
    tokio::task::spawn_blocking(move || arrived.recv_timeout(LIVENESS_DEADLINE))
        .await
        .expect("the wait ends")
        .expect("the answer reaches the wait");
    let passing = |clock: &kr_transport::clock::ManualClock| {
        if passes {
            match deadline {
                // The request's accepted lifetime is a minute; the clock is the case's own.
                Deadline::Accepted => clock.advance(std::time::Duration::from_secs(61)),
                Deadline::Resource => {
                    broker.hold_clock_at(Some(TimestampMs::new(resource_ends.get() + 1)))
                }
            }
        }
    };
    if let Some(waiting) = waiting {
        // Another connection takes the writer's lock while the answer stands before the marker's
        // write, and the ledger's own signal says that the write now waits for it. The deadline
        // passes in that wait.
        let holder = rusqlite::Connection::open(&host.journal_path).expect("opens the ledger");
        holder
            .execute_batch("BEGIN IMMEDIATE")
            .expect("takes the writer's lock");
        release.send(()).expect("the answer is let go");
        tokio::time::timeout(LIVENESS_DEADLINE, waiting)
            .await
            .expect("the marker's write waits for the lock in time")
            .expect("the wait is signalled");
        passing(&clock);
        holder
            .execute_batch("COMMIT")
            .expect("lets the writer's lock go");
    } else {
        passing(&clock);
        release.send(()).expect("the answer is let go");
    }
    let (outcome, mut client) = sending.await.expect("the mutation is answered");

    let marker_written = rusqlite::Connection::open_with_flags(
        &host.journal_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("the ledger opens")
    .query_row(
        "SELECT dispatched FROM broker_pending WHERE resource_id = ?1",
        rusqlite::params![resource_id.get().as_bytes().as_slice()],
        |row| row.get::<_, i64>(0),
    )
    .expect("the broker's row is readable")
        == 1;
    let carried = upstream.carried.load(std::sync::atomic::Ordering::SeqCst);
    let still_pending = host
        .service
        .broker()
        .pending(resource_id)
        .is_some_and(|pending| pending.state == kr_protocol::gateway::PendingState::Pending);
    // Read after what the first answer left, and before anything else is sent.
    let renewed = if passes && wait == Wait::BeforeTheSubmission && deadline == Deadline::Accepted {
        let again = approval_mutation(&client, &host, 32, resource_id);
        Some(send(&mut client, again).await)
    } else {
        None
    };
    Answered {
        outcome,
        carried,
        marker_written,
        still_pending,
        renewed,
    }
}

/// KR-REQ-09.16 and section 9: an answer whose accepted deadline, or whose request's own deadline,
/// passes while it waits between the permit's last check and the marker's commit is refused at the
/// marker. The marker is the answer's first write, and it is not written; the transport is never
/// asked; the request stays answerable. The control, where the deadline does not pass, writes the
/// marker and carries the answer once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_09_16_an_answer_whose_deadline_passes_before_its_marker_is_refused_at_the_marker() {
    for (deadline, code) in [
        (Deadline::Accepted, ErrorCode::PermissionDenied),
        (Deadline::Resource, ErrorCode::DraftConflict),
    ] {
        let passed = answer_whose_deadline(deadline, Wait::BeforeTheMarker, true).await;
        let Outcome::Error(error) = passed.outcome else {
            panic!("{deadline:?} passed before the marker and the answer applied");
        };
        assert_eq!(error.code, code, "{deadline:?}");
        assert!(
            !passed.marker_written,
            "{deadline:?}: the marker was written after the deadline passed"
        );
        assert_eq!(passed.carried, 0, "{deadline:?}: the transport was asked");
        assert!(
            passed.still_pending,
            "{deadline:?}: the request stays answerable"
        );

        let control = answer_whose_deadline(deadline, Wait::BeforeTheMarker, false).await;
        assert!(matches!(control.outcome, Outcome::Ok(_)), "{deadline:?}");
        assert!(
            control.marker_written,
            "{deadline:?}: the control writes its marker"
        );
        assert_eq!(
            control.carried, 1,
            "{deadline:?}: the control is carried once"
        );
    }
}

/// KR-REQ-09.16 and section 9: an answer whose accepted deadline passes while the marker's write
/// waits for the ledger's writer lock, which another connection holds, is refused when the write
/// has the lock: the deadline is asked after the lock and not before it. The marker is not
/// written, the transport is never asked and the request stays answerable. The control, where the
/// deadline does not pass, writes the marker and carries the answer once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_09_16_an_answer_whose_deadline_passes_while_its_marker_waits_for_the_writer_lock_is_refused()
 {
    let passed =
        answer_whose_deadline(Deadline::Accepted, Wait::WhileTheWriterLockIsHeld, true).await;
    // What landed is read before what was answered.
    assert!(
        !passed.marker_written,
        "the marker was written after the deadline passed in the wait for the writer's lock"
    );
    assert_eq!(passed.carried, 0, "the transport was asked");
    assert!(passed.still_pending, "the request stays answerable");
    let Outcome::Error(error) = passed.outcome else {
        panic!("the deadline passed in the wait for the lock and the answer applied");
    };
    assert_eq!(error.code, ErrorCode::PermissionDenied);

    let control =
        answer_whose_deadline(Deadline::Accepted, Wait::WhileTheWriterLockIsHeld, false).await;
    assert!(matches!(control.outcome, Outcome::Ok(_)));
    assert!(control.marker_written, "the control writes its marker");
    assert_eq!(control.carried, 1, "the control is carried once");
}

/// KR-REQ-09.16 and section 9: an answer whose deadline passes in the hop to the thread that makes
/// the transport's call is refused there, and the refusal is `NotTransmitted`: nothing was handed
/// to the transport, so it proves that nothing was sent. The marker the answer wrote is cleared
/// with the claim, which is given back, and the transport is never asked; the request is not left
/// uncertain, which would hold every new answer to it for good. A request whose accepted deadline
/// passed takes a NEW answer action with a new window, and no answer is retried by itself. The
/// control carries the answer once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_09_16_an_answer_whose_deadline_passes_before_its_submission_is_refused_there() {
    for (deadline, code) in [
        (Deadline::Accepted, ErrorCode::PermissionDenied),
        (Deadline::Resource, ErrorCode::DraftConflict),
    ] {
        let passed = answer_whose_deadline(deadline, Wait::BeforeTheSubmission, true).await;
        let Outcome::Error(error) = passed.outcome else {
            panic!("{deadline:?} passed before the submission and the answer applied");
        };
        assert_eq!(error.code, code, "{deadline:?}");
        assert!(
            !passed.marker_written,
            "{deadline:?}: the claim was not given back with its marker"
        );
        assert_eq!(passed.carried, 0, "{deadline:?}: the transport was asked");
        assert!(
            passed.still_pending,
            "{deadline:?}: the request is not answerable again"
        );
        if deadline == Deadline::Accepted {
            assert!(
                matches!(passed.renewed, Some(Outcome::Ok(_))),
                "{deadline:?}: the request takes no new answer action: {:?}",
                passed.renewed
            );
        }

        let control = answer_whose_deadline(deadline, Wait::BeforeTheSubmission, false).await;
        assert!(matches!(control.outcome, Outcome::Ok(_)), "{deadline:?}");
        assert_eq!(
            control.carried, 1,
            "{deadline:?}: the control is carried once"
        );
    }
}

/// The six methods whose parameters name the application instance they act on.
const INSTANCE_METHODS: [Method; 6] = [
    Method::AgentPromptSubmit,
    Method::AgentPromptQueue,
    Method::AgentTurnSteer,
    Method::AgentTurnCancel,
    Method::AgentApprovalRespond,
    Method::PluginActionInvoke,
];

/// One call of `method` on the suite's instance at binding revision 1, whose envelope names the
/// same instance and revision as its parameters.
fn instance_mutation(
    client: &LocalClient,
    host: &Host,
    method: Method,
    request_id: u64,
) -> MutationRequest {
    let about = || AgentMutationTarget {
        subject: subject(host.session_id, instance()),
        binding_revision: AgentBindingRevision::new(1),
    };
    let turn = || kr_protocol::ids::AgentTurnId::new("turn-1").expect("valid");
    // The prompt's envelope, whose target is the one every call here names, with the method and
    // parameters of the call.
    let sent = |params: ParamsValue| {
        let mut mutation = prompt_mutation(client, host, request_id);
        mutation.method = method.into();
        mutation.params = params;
        mutation
    };
    match method {
        Method::AgentPromptSubmit | Method::AgentPromptQueue => {
            let mut mutation = prompt_mutation(client, host, request_id);
            mutation.method = method.into();
            mutation
        }
        Method::AgentTurnSteer => sent(
            ParamsValue::from_typed(&kr_protocol::agent::AgentSteerParams {
                target: about(),
                turn_id: turn(),
                text: PromptText::new("go on").expect("valid"),
            })
            .expect("encodes"),
        ),
        Method::AgentTurnCancel => sent(
            ParamsValue::from_typed(&kr_protocol::agent::AgentCancelParams {
                target: about(),
                turn_id: turn(),
            })
            .expect("encodes"),
        ),
        Method::AgentApprovalRespond => approval_mutation(
            client,
            host,
            request_id,
            kr_protocol::ids::PendingResourceId::new(Uuid::from_bytes([0x5a; 16])),
        ),
        Method::PluginActionInvoke => refresh_invocation(
            host,
            request_id,
            client.action_window().action_window_id.clone(),
        ),
        other => panic!(
            "{} names no application instance in its parameters",
            other.as_str()
        ),
    }
}

/// How many receipts the journal holds for `action_id`.
fn receipts_of(host: &Host, action_id: ActionId) -> i64 {
    rusqlite::Connection::open(&host.journal_path)
        .expect("the journal opens")
        .query_row(
            "SELECT count(*) FROM receipts WHERE action_id = ?1",
            rusqlite::params![action_id.get().as_bytes().as_slice()],
            |row| row.get(0),
        )
        .expect("the receipts are counted")
}

/// KR-REQ-23.30: a method that acts on an application instance is refused before anything is
/// recorded when its envelope names no instance, or names a binding revision other than the one
/// its parameters name. The envelope's target is part of the subject an uncertain outcome holds
/// back, so an envelope that names less or other than the parameters would let a retry leave that
/// subject while the parameters, which the broker admits from, still name the same instance.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_23_30_an_envelope_that_names_no_instance_or_another_revision_is_refused_before_admission()
 {
    let host = host().await;
    register(&host, None);
    let (_bound, _packages) = bind_the_example(&host);
    let mut client = cli(&host).await;
    for (index, method) in INSTANCE_METHODS.into_iter().enumerate() {
        let request_id = 300 + 10 * index as u64;

        let mut bare = instance_mutation(&client, &host, method, request_id);
        bare.target.application_instance_id = Nullable::null();
        bare.target.agent_binding_revision = Nullable::null();
        let bare_id = bare.action_id;
        let outcome = send(&mut client, bare).await;
        let Outcome::Error(refused) = outcome else {
            panic!(
                "{}: an envelope with no instance is refused: {outcome:?}",
                method.as_str()
            );
        };
        assert_eq!(refused.code, ErrorCode::InvalidArgument, "{refused:?}");
        assert!(
            refused.message.contains(&format!(
                "{} names the application instance it acts on",
                method.as_str()
            )),
            "{}: {}",
            method.as_str(),
            refused.message
        );
        assert_eq!(
            receipts_of(&host, bare_id),
            0,
            "nothing was recorded for it"
        );

        let mut moved = instance_mutation(&client, &host, method, request_id + 1);
        moved.target.agent_binding_revision = Nullable::some(AgentBindingRevision::new(2));
        let moved_id = moved.action_id;
        let outcome = send(&mut client, moved).await;
        let Outcome::Error(refused) = outcome else {
            panic!(
                "{}: another revision is refused: {outcome:?}",
                method.as_str()
            );
        };
        assert_eq!(refused.code, ErrorCode::InvalidArgument, "{refused:?}");
        assert!(
            refused.message.contains(
                "this request names one binding revision in its envelope and another in its \
                 parameters"
            ),
            "{}: {}",
            method.as_str(),
            refused.message
        );
        assert_eq!(
            receipts_of(&host, moved_id),
            0,
            "nothing was recorded for it"
        );
    }
}

/// KR-REQ-23.30 and KR-REQ-23.24: a retry of an action whose outcome is uncertain does not leave
/// its subject by naming another binding revision in its envelope or none at all. The action is
/// admitted with an envelope that agrees with its parameters, and its outcome is left uncertain.
/// The control, a fresh identifier with the same target, is held back. Each retry, a fresh
/// identifier with another revision and a fresh identifier with no instance, is refused before
/// anything is recorded for it, so neither reaches the broker, which admits from the parameters.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_23_30_a_retry_of_an_uncertain_action_cannot_leave_its_subject_by_its_envelope() {
    let host = host().await;
    register(&host, None);
    let (_bound, _packages) = bind_the_example(&host);
    let mut client = cli(&host).await;
    let window = client.action_window().action_window_id.clone();
    let call = |request_id: u64| refresh_invocation(&host, request_id, window.clone());

    let first = call(180);
    let first_id = first.action_id;
    assert!(
        matches!(send(&mut client, first).await, Outcome::Ok(_)),
        "the call whose envelope names what its parameters name is admitted"
    );
    rusqlite::Connection::open(&host.journal_path)
        .expect("the journal opens")
        .execute(
            "UPDATE receipts SET state = 'unknown' WHERE action_id = ?1",
            rusqlite::params![first_id.get().as_bytes().as_slice()],
        )
        .expect("the receipt is left uncertain");

    let control = call(181);
    let control_id = control.action_id;
    let outcome = send(&mut client, control).await;
    let Outcome::Error(held) = outcome else {
        panic!("the same target under a fresh identifier is held back: {outcome:?}");
    };
    assert_eq!(held.code, ErrorCode::DraftConflict, "{}", held.message);
    assert_eq!(
        receipts_of(&host, control_id),
        0,
        "the held call was never recorded"
    );

    let mut another_revision = call(182);
    another_revision.target.agent_binding_revision = Nullable::some(AgentBindingRevision::new(2));
    let mut no_instance = call(183);
    no_instance.target.application_instance_id = Nullable::null();
    no_instance.target.agent_binding_revision = Nullable::null();
    for (retry, what) in [
        (another_revision, "a fresh identifier with another revision"),
        (no_instance, "a fresh identifier with no instance"),
    ] {
        let retry_id = retry.action_id;
        let outcome = send(&mut client, retry).await;
        let Outcome::Error(refused) = outcome else {
            panic!("{what} is not admitted: {outcome:?}");
        };
        assert_eq!(
            refused.code,
            ErrorCode::InvalidArgument,
            "{what}: {refused:?}"
        );
        assert_eq!(receipts_of(&host, retry_id), 0, "{what} was never recorded");
    }
}

/// KR-REQ-23.30: a method that acts on an application instance is refused before anything is
/// recorded when its envelope names the instance its parameters name and no binding revision. The
/// envelope's revision is part of the subject an uncertain outcome holds back, so an envelope that
/// names none would let a retry leave that subject while the parameters still name the revision.
/// The target's own check, that the instance and the revision are both present or both absent,
/// refuses it first; the rule's `None != Some(&acted_at)` arm is reached by no envelope that names
/// the instance.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_23_30_an_envelope_that_names_the_instance_and_no_revision_is_refused_before_admission()
 {
    let host = host().await;
    register(&host, None);
    let (_bound, _packages) = bind_the_example(&host);
    let mut client = cli(&host).await;
    for (index, method) in INSTANCE_METHODS.into_iter().enumerate() {
        let mut unrevised = instance_mutation(&client, &host, method, 500 + index as u64);
        assert!(
            unrevised.target.application_instance_id.is_present(),
            "{}: the envelope names the instance",
            method.as_str()
        );
        unrevised.target.agent_binding_revision = Nullable::null();
        let unrevised_id = unrevised.action_id;
        let outcome = send(&mut client, unrevised).await;
        let Outcome::Error(refused) = outcome else {
            panic!(
                "{}: an envelope with the instance and no revision is refused: {outcome:?}",
                method.as_str()
            );
        };
        assert_eq!(refused.code, ErrorCode::InvalidArgument, "{refused:?}");
        assert!(
            refused.message.contains(
                "application_instance_id and agent_binding_revision must both be present"
            ),
            "{}: {}",
            method.as_str(),
            refused.message
        );
        assert_eq!(
            receipts_of(&host, unrevised_id),
            0,
            "nothing was recorded for it"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-12.18: an answer a channel took ends unknown for good, and does not hold the next one back
// ---------------------------------------------------------------------------------------------

/// One `plugin.action.invoke` of the channel package's `status.refresh`, which names no request and
/// takes no parameter.
fn channel_refresh(
    client: &LocalClient,
    host: &Host,
    connector: &kr_worker::broker::connectors::InstalledConnector,
    request_id: u64,
) -> MutationRequest {
    let mut mutation = plugin_invocation(
        host,
        request_id,
        client.action_window().action_window_id.clone(),
        "status.refresh",
        Nullable::null(),
        b"{}",
    );
    mutation.params = ParamsValue::from_typed(&kr_protocol::agent::PluginActionInvokeParams {
        target: AgentMutationTarget {
            subject: subject(host.session_id, instance()),
            binding_revision: AgentBindingRevision::new(1),
        },
        plugin_id: connector.plugin_id(),
        action: kr_protocol::broker::ActionName::new("status.refresh").expect("valid"),
        draft_id: Nullable::null(),
        resource_id: Nullable::null(),
        parameters: kr_protocol::scalars::Bytes::from(b"{}".to_vec()),
    })
    .expect("encodes");
    mutation
}

/// What the broker holds of a pending resource.
fn resource_state(
    host: &Host,
    resource_id: kr_protocol::ids::PendingResourceId,
) -> kr_protocol::gateway::PendingState {
    host.service
        .broker()
        .pending(resource_id)
        .expect("held")
        .state
}

/// The provenance the journal's file holds for one action's receipt, read as a later run reads it.
fn stored_provenance(host: &Host, action_id: kr_protocol::ids::ActionId) -> Option<String> {
    rusqlite::Connection::open(&host.journal_path)
        .expect("the journal's file opens")
        .query_row(
            "SELECT channel_provenance FROM receipts WHERE action_id = ?1",
            [action_id.get().as_bytes().as_slice()],
            |row| row.get(0),
        )
        .expect("the receipt is stored")
}

/// KR-REQ-12.18: two requests wait on one channel and each is answered through the decoder's own
/// answer. Each answer is written to the channel, each ends as an outcome nobody can establish
/// (the channel confirms nothing), and the first does not hold the second back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_18_two_answers_on_one_channel_each_reach_it_and_each_ends_unknown() {
    let host = host().await;
    let mut channel = ServedChannel::open(&host).await;
    let first = channel.relay(&host, "abcde").await;
    let second = channel.relay(&host, "fghij").await;
    let mut client = cli(&host).await;

    for (index, (resource_id, request)) in [(first, "abcde"), (second, "fghij")]
        .into_iter()
        .enumerate()
    {
        let mutation = approval_mutation(&client, &host, 60 + index as u64, resource_id);
        let action_id = mutation.action_id;
        let outcome = send(&mut client, mutation).await;
        let Outcome::Error(error) = outcome else {
            panic!("answer {index} ends as an outcome nobody can establish: {outcome:?}");
        };
        assert_eq!(error.code, ErrorCode::OutcomeUnknown, "answer {index}");
        assert_eq!(
            channel.next().await,
            serde_json::json!({
                "method": "notifications/claude/channel/permission",
                "params": { "request_id": request, "behavior": "allow" }
            }),
            "answer {index} is the next frame on the channel"
        );
        assert_eq!(
            receipt(&mut client, action_id).await.state,
            ReceiptState::Unknown,
            "answer {index}"
        );
        assert_eq!(
            resource_state(&host, resource_id),
            kr_protocol::gateway::PendingState::Uncertain,
            "answer {index}"
        );
    }
}

/// KR-REQ-12.18: the same holds through the package's own answer action. After the first answer
/// ended unknown, the second request's answer is admitted and written, and the package's refresh,
/// which names no request, is admitted and applied: the first answer does not hold it back either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_18_a_plugin_answer_to_a_second_request_is_admitted_after_the_first_ended_unknown()
 {
    let host = host().await;
    let mut channel = ServedChannel::open(&host).await;
    let first = channel.relay(&host, "abcde").await;
    let second = channel.relay(&host, "fghij").await;
    let mut client = cli(&host).await;

    for (index, (resource_id, request)) in [(first, "abcde"), (second, "fghij")]
        .into_iter()
        .enumerate()
    {
        let mutation = channel_answer(
            &client,
            &host,
            &channel.connector,
            60 + index as u64,
            resource_id,
            "allow",
        );
        let action_id = mutation.action_id;
        let outcome = send(&mut client, mutation).await;
        let Outcome::Error(error) = outcome else {
            panic!("answer {index} ends as an outcome nobody can establish: {outcome:?}");
        };
        assert_eq!(error.code, ErrorCode::OutcomeUnknown, "answer {index}");
        assert_eq!(
            channel.next().await,
            serde_json::json!({
                "method": "notifications/claude/channel/permission",
                "params": { "request_id": request, "behavior": "allow" }
            }),
            "answer {index} is the next frame on the channel"
        );
        assert_eq!(
            receipt(&mut client, action_id).await.state,
            ReceiptState::Unknown,
            "answer {index}"
        );
    }

    // The package's refresh names no request and has the same subject as the answers. The host
    // carries it out itself: it is admitted, runs, and its receipt says applied.
    let refresh = channel_refresh(&client, &host, &channel.connector, 70);
    let refresh_id = refresh.action_id;
    let outcome = send(&mut client, refresh).await;
    assert!(
        matches!(outcome, Outcome::Ok(_)),
        "a channel end does not hold the next action of its subject: {outcome:?}"
    );
    assert_eq!(
        receipt(&mut client, refresh_id).await.state,
        ReceiptState::Applied
    );
}

/// KR-REQ-12.18: after one answer ended unknown on a channel, the package's refresh is admitted and
/// applied. The refresh is the first and only thing sent after the answer, so what it is refused
/// with, if it is, is the answer's hold on the subject and nothing else.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_18_the_packages_refresh_is_applied_after_an_answer_ended_unknown_on_a_channel() {
    let host = host().await;
    let mut channel = ServedChannel::open(&host).await;
    let resource_id = channel.relay(&host, "abcde").await;
    let mut client = cli(&host).await;

    // The package's own answer action is the same method as its refresh, which is the method a
    // held answer would hold.
    let mutation = channel_answer(&client, &host, &channel.connector, 60, resource_id, "allow");
    let Outcome::Error(error) = send(&mut client, mutation).await else {
        panic!("the answer ends as an outcome nobody can establish");
    };
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    channel.next().await;

    let refresh = channel_refresh(&client, &host, &channel.connector, 61);
    let refresh_id = refresh.action_id;
    let outcome = send(&mut client, refresh).await;
    assert!(
        matches!(outcome, Outcome::Ok(_)),
        "the refresh is not held back by the answer: {outcome:?}"
    );
    assert_eq!(
        receipt(&mut client, refresh_id).await.state,
        ReceiptState::Applied
    );
}

/// KR-REQ-12.18: an answer the channel's writer has not written when the worker's own bound passes
/// is still a channel's end. The receipt says unknown and records that nothing will say more, so
/// the next answer on the channel and the package's refresh are admitted, as they are after an
/// answer the writer wrote in time. The writer is held before its write, and the case passes the
/// worker's deadline once the writer holds the answer, so what decides is the pause and not a
/// delay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_18_an_answer_still_queued_at_the_workers_bound_is_a_channel_end() {
    let host = host().await;
    let mut channel = ServedChannel::open(&host).await;
    let first = channel.relay(&host, "abcde").await;
    let second = channel.relay(&host, "fghij").await;
    let mut client = cli(&host).await;

    host.service
        .set_upstream_deadline_for_tests(LIVENESS_DEADLINE);
    let (arrived, release) = host.service.broker().pause_before_channel_write();
    let mutation = approval_mutation(&client, &host, 60, first);
    let action_id = mutation.action_id;
    write_mutation(&mut client, mutation).await;
    // The queue took the answer when the writer reached it. The worker's wait for the answer ends
    // here, as its deadline ends it.
    tokio::time::timeout(LIVENESS_DEADLINE, arrived)
        .await
        .expect("the writer reached the answer")
        .expect("the pause is armed");
    host.service.pass_the_answers_deadline_for_tests();
    let Outcome::Error(error) = outcome_of(&mut client).await else {
        panic!("an answer nobody wrote in time ends as an outcome nobody can establish");
    };
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    assert_eq!(
        receipt(&mut client, action_id).await.state,
        ReceiptState::Unknown
    );
    let _ = release.send(());
    assert_eq!(
        channel.next().await,
        serde_json::json!({
            "method": "notifications/claude/channel/permission",
            "params": { "request_id": "abcde", "behavior": "allow" }
        }),
        "the answer the worker stopped waiting for is written all the same"
    );

    // What follows is decided by what the channel writes, not by the bound.
    let next = approval_mutation(&client, &host, 61, second);
    let next_id = next.action_id;
    let Outcome::Error(error) = send(&mut client, next).await else {
        panic!("the next answer ends as an outcome nobody can establish");
    };
    assert_eq!(
        error.code,
        ErrorCode::OutcomeUnknown,
        "the answer that passed the bound does not hold the next one: {error:?}"
    );
    assert_eq!(
        channel.next().await,
        serde_json::json!({
            "method": "notifications/claude/channel/permission",
            "params": { "request_id": "fghij", "behavior": "allow" }
        })
    );
    assert_eq!(
        receipt(&mut client, next_id).await.state,
        ReceiptState::Unknown
    );

    let refresh = channel_refresh(&client, &host, &channel.connector, 62);
    let refresh_id = refresh.action_id;
    let outcome = send(&mut client, refresh).await;
    assert!(
        matches!(outcome, Outcome::Ok(_)),
        "the package's refresh is admitted after a channel end: {outcome:?}"
    );
    assert_eq!(
        receipt(&mut client, refresh_id).await.state,
        ReceiptState::Applied
    );
}

/// KR-REQ-12.18: an answer the channel's queue took is a channel's end although the worker's own
/// bound passes before the call that queued it has returned. The call is held after the queue took
/// the answer and before it returns, and the case passes the worker's deadline once the call
/// stands there, so what decides is the pause and not a delay. The receipt says unknown and the journal holds the provenance the answer went by; the
/// next answer on the channel and the package's refresh are admitted, the refresh applied.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_18_an_answer_the_queue_took_is_a_channel_end_before_the_call_that_queued_it_returns()
 {
    let host = host().await;
    let mut channel = ServedChannel::open(&host).await;
    let first = channel.relay(&host, "abcde").await;
    let second = channel.relay(&host, "fghij").await;
    let mut client = cli(&host).await;

    host.service
        .set_upstream_deadline_for_tests(LIVENESS_DEADLINE);
    let (arrived, release) = host.service.broker().pause_after_queueing();
    let mutation = approval_mutation(&client, &host, 60, first);
    let action_id = mutation.action_id;
    write_mutation(&mut client, mutation).await;
    tokio::task::spawn_blocking(move || arrived.recv_timeout(LIVENESS_DEADLINE))
        .await
        .expect("the wait ends")
        .expect("the call reached the pause after its queue took the answer");
    host.service.pass_the_calls_deadline_for_tests();
    let Outcome::Error(error) = outcome_of(&mut client).await else {
        panic!("an answer whose call had not returned at the bound ends as an unknown outcome");
    };
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    assert_eq!(
        receipt(&mut client, action_id).await.state,
        ReceiptState::Unknown
    );
    assert_eq!(
        stored_provenance(&host, action_id).as_deref(),
        Some("authenticated_hook_response"),
        "the bound passing inside the call does not lose the provenance"
    );
    assert_eq!(
        channel.next().await,
        serde_json::json!({
            "method": "notifications/claude/channel/permission",
            "params": { "request_id": "abcde", "behavior": "allow" }
        }),
        "the answer the queue took is written all the same"
    );

    // What follows is decided by what the channel writes, not by the bound.
    let next = approval_mutation(&client, &host, 61, second);
    let next_id = next.action_id;
    let Outcome::Error(error) = send(&mut client, next).await else {
        panic!("the next answer ends as an outcome nobody can establish");
    };
    assert_eq!(
        error.code,
        ErrorCode::OutcomeUnknown,
        "the answer that passed the bound does not hold the next one: {error:?}"
    );
    assert_eq!(
        receipt(&mut client, next_id).await.state,
        ReceiptState::Unknown
    );

    let refresh = channel_refresh(&client, &host, &channel.connector, 62);
    let refresh_id = refresh.action_id;
    let outcome = send(&mut client, refresh).await;
    assert!(
        matches!(outcome, Outcome::Ok(_)),
        "the package's refresh is admitted after the channel's end: {outcome:?}"
    );
    assert_eq!(
        receipt(&mut client, refresh_id).await.state,
        ReceiptState::Applied
    );
    release.send(()).expect("the call is let go");
}

/// KR-REQ-12.18: an answer a live channel's full queue refuses was never queued, so the host
/// establishes that it did not go. The receipt says refused, nothing is written for it, its request
/// is answerable again and not left uncertain beside a line that says nobody can tell, and the
/// next answer to it is admitted and written.
///
/// The writer is held before its first write, so the queue holds what it can take and the answer
/// after them meets a full queue by arrangement and not by timing: the writer's own held answer
/// and the queue's capacity are taken, the next is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_18_an_answer_a_full_live_queue_refuses_is_refused_and_its_request_stays_answerable()
 {
    use kr_worker::broker::channels::MAX_QUEUED_ANSWERS;
    // A request identifier of the five letters a channel's application gives, one for each number.
    fn identifier(number: usize) -> String {
        const LETTERS: &[u8] = b"abcdefghijkmnopqrstuvwxyz";
        format!(
            "aaa{}{}",
            char::from(LETTERS[number / LETTERS.len()]),
            char::from(LETTERS[number % LETTERS.len()])
        )
    }
    let host = host().await;
    let broker = Arc::clone(host.service.broker());
    let mut channel = ServedChannel::open(&host).await;
    // The writer holds one answer and the queue holds its capacity: one more is refused.
    let taken = MAX_QUEUED_ANSWERS + 1;
    let mut resources = Vec::new();
    for number in 0..=taken {
        resources.push(channel.relay(&host, &identifier(number)).await);
    }
    let refused_resource = resources[taken];
    let (arrived, release) = broker.pause_before_channel_write();
    let mut arrived = Some(arrived);
    let caller = kr_worker::broker::Caller {
        actor_id: kr_protocol::ids::ActorId::new("device-1").expect("valid"),
        grant_id: None,
        ingress: kr_protocol::actor::ActorIngress::LocalIpc,
        device_id: None,
    };
    let mut held = Vec::new();
    for resource_id in resources.iter().copied().take(taken) {
        let params = kr_protocol::agent::AgentApprovalRespondParams {
            target: AgentMutationTarget {
                subject: subject(host.session_id, instance()),
                binding_revision: AgentBindingRevision::new(1),
            },
            resource_id,
            option_id: "allow".to_owned(),
        };
        let admitted = broker
            .admit_approval(&caller, &params, kr_ipc::now_ms())
            .expect("the answer is admitted");
        held.push(
            broker
                .record_approval(&admitted, kr_ipc::now_ms())
                .expect("the queue takes the answer"),
        );
        if let Some(arrived) = arrived.take() {
            // The writer has the first answer in hand before the queue is filled behind it.
            tokio::time::timeout(LIVENESS_DEADLINE, arrived)
                .await
                .expect("the writer reached the first answer")
                .expect("the pause is armed");
        }
    }

    let mut client = cli(&host).await;
    let mutation = approval_mutation(&client, &host, 60, refused_resource);
    let action_id = mutation.action_id;
    let Outcome::Error(error) = send(&mut client, mutation).await else {
        panic!("an answer a full queue refuses is not an applied one");
    };
    assert_eq!(
        error.code,
        ErrorCode::UpstreamUnavailable,
        "the host says it did not go, and not that the outcome is unknown: {error:?}"
    );
    assert_eq!(
        receipt(&mut client, action_id).await.state,
        ReceiptState::Refused
    );
    assert_eq!(
        resource_state(&host, refused_resource),
        kr_protocol::gateway::PendingState::Pending,
        "nothing went for the request, so it is not left uncertain"
    );

    let _ = release.send(());
    for answer in held {
        answer
            .settled(kr_ipc::now_ms())
            .await
            .expect_err("a channel confirms nothing");
    }
    let mut written = Vec::new();
    for _ in 0..taken {
        written.push(channel.next().await["params"]["request_id"].clone());
    }
    assert!(
        !written.contains(&serde_json::json!(identifier(taken))),
        "no frame was written for the refused answer"
    );

    let next = approval_mutation(&client, &host, 61, refused_resource);
    let Outcome::Error(error) = send(&mut client, next).await else {
        panic!("the next answer ends as an outcome nobody can establish");
    };
    assert_eq!(
        error.code,
        ErrorCode::OutcomeUnknown,
        "the next answer to the request is admitted and goes: {error:?}"
    );
    assert_eq!(
        channel.next().await["params"]["request_id"],
        serde_json::json!(identifier(taken)),
        "and the frame written next is the one for it"
    );
}

/// A transport that refuses every answer it is asked to carry, and says whether the refusal proves
/// that no byte of the answer was queued.
#[derive(Debug)]
struct RefusingUpstream {
    proves_unsent: bool,
}

impl UpstreamDispatch for RefusingUpstream {
    fn admit(&self, _request: &UpstreamRequest) -> Result<(), BrokerError> {
        Ok(())
    }

    fn submit(&self, _request: &UpstreamRequest) -> Result<PendingTransmission, BrokerError> {
        let refusal = BrokerError::UpstreamUnavailable {
            detail: "the transport refused the answer".to_owned(),
        };
        Err(if self.proves_unsent {
            BrokerError::NotTransmitted(Box::new(refusal))
        } else {
            refusal
        })
    }
}

/// The state and dispatch marker the ledger's own file holds for one pending resource, read as a
/// later run reads them.
fn durable_row(host: &Host, resource_id: kr_protocol::ids::PendingResourceId) -> (String, i64) {
    rusqlite::Connection::open(&host.journal_path)
        .expect("the journal's file opens")
        .query_row(
            "SELECT state, dispatched FROM broker_pending WHERE resource_id = ?1",
            [resource_id.get().as_bytes().as_slice()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("the resource's row is stored")
}

/// Sends one approval answer whose call is held on the thread that makes the transport's call,
/// before the broker's checks are asked once more there. `at_the_pause` runs while it is held, and
/// what the answer came to is returned with the client.
async fn answer_held_at_the_submit_pause(
    host: &Host,
    resource_id: kr_protocol::ids::PendingResourceId,
    at_the_pause: impl FnOnce(),
) -> (Outcome, LocalClient) {
    let mut client = cli(host).await;
    let mutation = approval_mutation(&client, host, 22, resource_id);
    let (arrived, release) = host.service.broker().pause_before_submit();
    let sending = tokio::spawn(async move {
        let outcome = send(&mut client, mutation).await;
        (outcome, client)
    });
    tokio::task::spawn_blocking(move || arrived.recv_timeout(LIVENESS_DEADLINE))
        .await
        .expect("the wait ends")
        .expect("the call reaches the thread that makes the transport's call");
    at_the_pause();
    release.send(()).expect("the call is let go");
    sending.await.expect("the mutation is answered")
}

/// KR-REQ-12.18: a give-back the store cannot write leaves the request uncertain, in memory and in
/// the row, and does not clear the marker in memory alone.
///
/// The binding moves while the call waits for the thread that makes the transport's call, so the
/// answer is refused there with nothing queued and its claim goes back. The store refuses that one
/// write, the clearing of the dispatch marker, and nothing else. A marker cleared in memory and
/// kept in the row would leave memory saying the request is pending while the row refuses every
/// later answer for it, and the recovery that writes the gap keeps a marker it finds set. So the
/// request is left uncertain, as dropping its claim leaves it, and after the recovery memory and
/// the row say the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_18_a_give_back_the_store_cannot_write_leaves_the_request_uncertain_in_memory_and_in_the_row()
 {
    let host = host().await;
    let upstream = Arc::new(CountingUpstream::default());
    register(&host, None);
    let resource_id = offer_approval(&host, Arc::clone(&upstream));
    let journal = rusqlite::Connection::open(&host.journal_path).expect("the journal opens");

    let (outcome, _client) = answer_held_at_the_submit_pause(&host, resource_id, || {
        host.service
            .broker()
            .advance_binding(
                instance(),
                Some(kr_protocol::ids::AgentThreadId::new("thread-2").expect("a thread")),
                TimestampMs::new(5),
            )
            .expect("the binding moves");
        journal
            .execute_batch(
                "CREATE TRIGGER refuse_give_back BEFORE UPDATE ON broker_pending
                 WHEN OLD.dispatched = 1 AND NEW.dispatched = 0
                 BEGIN SELECT RAISE(ABORT, 'a dispatch marker cannot be cleared'); END;",
            )
            .expect("the trigger is installed");
    })
    .await;
    let Outcome::Error(_) = outcome else {
        panic!("an answer whose binding moved before the call applied: {outcome:?}");
    };
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the transport was never asked to carry the answer"
    );
    assert_eq!(
        resource_state(&host, resource_id),
        kr_protocol::gateway::PendingState::Uncertain,
        "the store could not record the give-back, so the request is not called pending"
    );

    journal
        .execute_batch("DROP TRIGGER refuse_give_back")
        .expect("the store takes the write again");
    until_rich_work_is_back(&host).await;
    assert_eq!(
        resource_state(&host, resource_id),
        kr_protocol::gateway::PendingState::Uncertain
    );
    assert_eq!(
        durable_row(&host, resource_id),
        ("uncertain".to_owned(), 1),
        "the row says what memory says, with the marker the answer may have gone under"
    );
}

/// KR-REQ-12.18: an answer refused at the thread that makes the transport's call because the fence
/// went up while the call waited there leaves the request uncertain, and after the recovery memory
/// and the row say the same.
///
/// The fence is raised by a write the store refuses, at the pause, after the marker was committed.
/// The recheck refuses with nothing queued, and the give-back is never taken without its record,
/// which the store cannot take while the fence is up. A marker cleared in memory while the row
/// keeps it would refuse every later answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_18_an_answer_refused_by_the_fence_at_the_transports_call_leaves_the_request_uncertain()
 {
    let host = host().await;
    let upstream = Arc::new(CountingUpstream::default());
    register(&host, None);
    let resource_id = offer_approval(&host, Arc::clone(&upstream));
    let broker = Arc::clone(host.service.broker());

    let (outcome, _client) = answer_held_at_the_submit_pause(&host, resource_id, || {
        broker
            .refuse_ledger_writes(true)
            .expect("the ledger's store is put in query-only mode");
        broker
            .bind_descriptor(
                BrokerBindingId::new(Uuid::from_bytes([77; 16])),
                instance(),
                PluginId::new("kalareach.other").expect("valid"),
                PublisherId::new("kalareach").expect("valid"),
                Digest256::from_bytes([6; 32]),
                BrokerGrants::granted([BrokerGrant::Observation]),
                None,
                TimestampMs::new(40),
            )
            .expect_err("the ledger's store refuses the write, and the fence goes up");
        broker
            .refuse_ledger_writes(false)
            .expect("the ledger takes writes again");
    })
    .await;
    let Outcome::Error(_) = outcome else {
        panic!("an answer refused by the fence did not apply: {outcome:?}");
    };
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the transport was never asked to carry the answer"
    );
    assert_eq!(
        resource_state(&host, resource_id),
        kr_protocol::gateway::PendingState::Uncertain,
        "the give-back could not be recorded under the fence, so the request is not called pending"
    );

    until_rich_work_is_back(&host).await;
    assert_eq!(
        resource_state(&host, resource_id),
        kr_protocol::gateway::PendingState::Uncertain
    );
    assert_eq!(
        durable_row(&host, resource_id),
        ("uncertain".to_owned(), 1),
        "the row says what memory says, with the marker the answer may have gone under"
    );
}

/// KR-REQ-12.18: the control of the two cases above. A refusal that proves nothing was queued
/// gives the claim back and clears the marker where the store takes the write, and any other
/// refusal leaves the request uncertain with its marker kept, in memory and in the row.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_18_only_a_refusal_that_proves_nothing_was_queued_clears_the_marker() {
    for proves_unsent in [true, false] {
        let host = host().await;
        register(&host, None);
        let resource_id = offer_approval(&host, Arc::new(RefusingUpstream { proves_unsent }));
        let mut client = cli(&host).await;
        let mutation = approval_mutation(&client, &host, 22, resource_id);
        let outcome = send(&mut client, mutation).await;
        assert!(
            matches!(outcome, Outcome::Error(_)),
            "the transport refused it: {outcome:?}"
        );
        let (state, marker) = if proves_unsent {
            (kr_protocol::gateway::PendingState::Pending, 0)
        } else {
            (kr_protocol::gateway::PendingState::Uncertain, 1)
        };
        assert_eq!(
            resource_state(&host, resource_id),
            state,
            "proven unsent: {proves_unsent}"
        );
        assert_eq!(
            durable_row(&host, resource_id),
            (state.as_str().to_owned(), marker),
            "proven unsent: {proves_unsent}"
        );
    }
}

/// KR-REQ-12.09: each action records its provenance, and an answer written on a channel is one:
/// the worker stores, with the receipt that says unknown, that the answer went by the host's own
/// authenticated bridge. The record is read from the journal's file, as a later run reads it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_09_a_channels_answer_records_the_authenticated_bridge_it_went_by() {
    let host = host().await;
    let mut channel = ServedChannel::open(&host).await;
    let resource_id = channel.relay(&host, "abcde").await;
    let mut client = cli(&host).await;

    let mutation = approval_mutation(&client, &host, 60, resource_id);
    let action_id = mutation.action_id;
    let Outcome::Error(error) = send(&mut client, mutation).await else {
        panic!("the answer ends as an outcome nobody can establish");
    };
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    assert_eq!(
        receipt(&mut client, action_id).await.state,
        ReceiptState::Unknown
    );

    assert_eq!(
        stored_provenance(&host, action_id).as_deref(),
        Some("authenticated_hook_response"),
        "the provenance is stored with the receipt of the answer"
    );
}

/// KR-REQ-12.18: after an answer ended unknown, a second answer to the same request is refused
/// before its marker and nothing second is written; the same identifier sent again returns the
/// retained receipt and writes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_18_the_same_request_answered_twice_is_refused_before_its_marker() {
    let host = host().await;
    let mut channel = ServedChannel::open(&host).await;
    let resource_id = channel.relay(&host, "abcde").await;
    let other = channel.relay(&host, "fghij").await;
    let mut client = cli(&host).await;

    let mutation = approval_mutation(&client, &host, 60, resource_id);
    let action_id = mutation.action_id;
    let again_same_id = mutation.clone();
    let Outcome::Error(error) = send(&mut client, mutation).await else {
        panic!("the answer ends as an outcome nobody can establish");
    };
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    channel.next().await;

    // A second answer to the same request, under a new identifier.
    let second = approval_mutation(&client, &host, 61, resource_id);
    let second_id = second.action_id;
    assert!(matches!(send(&mut client, second).await, Outcome::Error(_)));
    assert_eq!(
        receipt(&mut client, second_id).await.state,
        ReceiptState::Rejected,
        "refused before its marker"
    );

    // The first identifier sent again is answered with its receipt as it stands, which still
    // reads unknown, and is written nowhere.
    let outcome = send(&mut client, again_same_id).await;
    let Outcome::Ok(value) = outcome else {
        panic!("the retained receipt answers a repeated identity: {outcome:?}");
    };
    let retained: kr_protocol::receipt::ReceiptResponse = value
        .to_typed()
        .expect("what answers a repeated identity is its receipt");
    assert_eq!(retained.receipt.action_id, action_id);
    assert_eq!(retained.receipt.state, ReceiptState::Unknown);
    assert_eq!(
        receipt(&mut client, action_id).await.state,
        ReceiptState::Unknown
    );
    // Nothing second was written: the next frame on the channel is the answer to another request.
    let next = approval_mutation(&client, &host, 62, other);
    let Outcome::Error(_) = send(&mut client, next).await else {
        panic!("the other request's answer ends as an outcome nobody can establish");
    };
    assert_eq!(
        channel.next().await,
        serde_json::json!({
            "method": "notifications/claude/channel/permission",
            "params": { "request_id": "fghij", "behavior": "allow" }
        }),
        "no frame came between the first answer and the other request's"
    );
}

/// KR-REQ-12.18: only a channel's own end is let go of. A prompt that went to a typed upstream and
/// was never answered is unknown for good in the same way, and it still holds the next prompt of
/// its subject: nothing second reaches the upstream.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_18_a_typed_prompt_that_ended_unknown_still_holds_the_next_prompt() {
    let host = host().await;
    register(&host, None);
    let transport = real_transport(&host).await;
    let read = Arc::clone(&transport.read);
    let mut client = cli(&host).await;

    let first = prompt_mutation(&client, &host, 71);
    let first_id = first.action_id;
    let outcome = tokio::time::timeout(LIVENESS_DEADLINE, send(&mut client, first))
        .await
        .expect("the worker answers within its own deadline");
    let Outcome::Error(failure) = outcome else {
        panic!("an operation nobody acknowledged is not a success: {outcome:?}");
    };
    assert_eq!(failure.code, ErrorCode::OutcomeUnknown);
    assert_eq!(
        receipt(&mut client, first_id).await.state,
        ReceiptState::Unknown
    );

    let second = prompt_mutation(&client, &host, 72);
    let outcome = tokio::time::timeout(LIVENESS_DEADLINE, send(&mut client, second))
        .await
        .expect("the worker answers");
    let Outcome::Error(held) = outcome else {
        panic!("a prompt after an outcome nobody can establish is held back: {outcome:?}");
    };
    assert_eq!(
        held.code,
        ErrorCode::DraftConflict,
        "a typed upstream's unknown outcome holds the next prompt of its subject"
    );
    let carried = read
        .lock()
        .expect("the record is not poisoned")
        .matches("session/prompt")
        .count();
    assert_eq!(carried, 1, "nothing second reached the upstream");
}

/// One `agent.prompt.queue` of `text` on the channel tests' instance, in `window`.
fn queue_mutation(
    host: &Host,
    request_id: u64,
    window: kr_protocol::ids::ActionWindowId,
    text: &str,
) -> MutationRequest {
    MutationRequest {
        request_id: RequestId::new(request_id),
        method: Method::AgentPromptQueue.into(),
        method_version: MethodVersion::V1,
        action_id: ActionId::new(kr_ipc::new_uuid()),
        grant_id: Nullable::null(),
        target: ActionTarget {
            environment_id: host.environment_id,
            session_id: Nullable::some(host.session_id),
            session_epoch: Nullable::some(SessionEpoch::V1),
            application_instance_id: Nullable::some(instance()),
            agent_binding_revision: Nullable::some(AgentBindingRevision::new(1)),
        },
        expected: ParamsValue::empty(),
        action_window_id: window,
        requested_ttl_ms: DurationMs::new(60_000),
        params: ParamsValue::from_typed(&AgentPromptParams {
            target: AgentMutationTarget {
                subject: subject(host.session_id, instance()),
                binding_revision: AgentBindingRevision::new(1),
            },
            draft_id: Nullable::null(),
            text: Nullable::some(PromptText::new(text).expect("valid")),
        })
        .expect("encodes"),
    }
}

/// The sender identifier a channel tells the application for one actor: the first sixteen
/// hexadecimal digits of the digest of the actor's identifier, computed here with the digest
/// itself and not with the host's own function.
fn sender_id_of(actor: &kr_protocol::ids::ActorId) -> String {
    use sha2::Digest as _;
    sha2::Sha256::digest(actor.as_str().as_bytes())
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// How many result rows the journal's file holds for one action.
fn result_rows(host: &Host, action_id: kr_protocol::ids::ActionId) -> i64 {
    rusqlite::Connection::open(&host.journal_path)
        .expect("the journal's file opens")
        .query_row(
            "SELECT COUNT(*) FROM results WHERE action_id = ?1",
            [action_id.get().as_bytes().as_slice()],
            |row| row.get(0),
        )
        .expect("the results are counted")
}

/// KR-REQ-12.26: a message a client queues on a Channels session goes out as the application's
/// message with the sender the host verified, and ends as an outcome nobody can establish: the
/// receipt reads unknown and holds no result, its provenance is a channel's, a second connection
/// reads the same receipt, and the sender's identifier is the digest of the receipt's own actor.
/// A paired device's message goes out as the device's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_26_a_channel_prompt_is_unknown_after_the_write_and_never_applied() {
    let host = host().await;
    let mut channel = ServedChannel::open(&host).await;
    channel.relay(&host, "abcde").await;
    let mut client = cli(&host).await;
    let window = client.action_window().action_window_id.clone();

    let mutation = queue_mutation(&host, 60, window, "hello from the owner");
    let action_id = mutation.action_id;
    let Outcome::Error(error) = send(&mut client, mutation).await else {
        panic!("a message on a channel ends as an outcome nobody can establish");
    };
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    let held = receipt(&mut client, action_id).await;
    assert_eq!(held.state, ReceiptState::Unknown, "never applied");
    assert_eq!(result_rows(&host, action_id), 0, "no result is held");
    assert_eq!(
        channel.next().await,
        serde_json::json!({
            "method": "notifications/claude/channel",
            "params": {
                "content": "hello from the owner",
                "meta": { "sender": "local_user", "sender_id": sender_id_of(&held.actor_id) },
            },
        })
    );
    assert_eq!(
        stored_provenance(&host, action_id).as_deref(),
        Some("authenticated_hook_response"),
        "a message written on a channel records a channel's provenance"
    );
    let mut second = cli(&host).await;
    assert_eq!(
        receipt(&mut second, action_id).await.state,
        ReceiptState::Unknown,
        "a second connection reads the same receipt"
    );

    let mut daemon = daemon(&host).await;
    let phone = queue_mutation(
        &host,
        61,
        kr_protocol::ids::ActionWindowId::new("forwarded").expect("a window"),
        "hello from the phone",
    );
    let error = forward_as_device(
        &mut daemon,
        &phone,
        &[kr_protocol::rights::ActionRight::AgentPrompt],
    )
    .await
    .expect_err("a message on a channel ends as an outcome nobody can establish");
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    assert_eq!(
        channel.next().await,
        serde_json::json!({
            "method": "notifications/claude/channel",
            "params": {
                "content": "hello from the phone",
                "meta": { "sender": "paired_device", "sender_id": "8dea4a0a91fb8dda" },
            },
        })
    );
    assert_eq!(
        receipt_of_the_device(&mut daemon, phone.action_id)
            .await
            .state,
        ReceiptState::Unknown
    );
}

/// KR-REQ-12.26: a message that ended unknown does not hold the next one: a second message with a
/// new action identifier from the same actor to the same session is admitted and written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_26_a_second_message_is_admitted_after_the_first_ended_unknown() {
    let host = host().await;
    let mut channel = ServedChannel::open(&host).await;
    channel.relay(&host, "abcde").await;
    let mut client = cli(&host).await;
    for (request_id, text) in [(60, "first"), (61, "second")] {
        let window = client.action_window().action_window_id.clone();
        let mutation = queue_mutation(&host, request_id, window, text);
        let action_id = mutation.action_id;
        let Outcome::Error(error) = send(&mut client, mutation).await else {
            panic!("{text} ends as an outcome nobody can establish");
        };
        assert_eq!(
            error.code,
            ErrorCode::OutcomeUnknown,
            "{text} is admitted: {error:?}"
        );
        assert_eq!(
            channel.next().await["params"]["content"],
            text,
            "{text} is written"
        );
        assert_eq!(
            receipt(&mut client, action_id).await.state,
            ReceiptState::Unknown
        );
    }
}

/// KR-REQ-12.26: a message whose write was still waiting when the channel ended is unknown and
/// never applied or refused. The writer is held; the message is queued and its receipt reads
/// dispatching; the channel ends and the writer is let go; the receipt reads unknown.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_26_a_prompt_whose_write_failed_after_admission_is_unknown_not_applied() {
    let host = host().await;
    let mut channel = ServedChannel::open(&host).await;
    channel.relay(&host, "abcde").await;
    let mut client = cli(&host).await;
    let mut watcher = cli(&host).await;
    let (arrived, release) = host.service.broker().pause_before_channel_write();

    let window = client.action_window().action_window_id.clone();
    let mutation = queue_mutation(&host, 60, window, "held at the write");
    let action_id = mutation.action_id;
    client
        .send(&ControlFrame::Mutation(Box::new(mutation)))
        .await
        .expect("writes the mutation");
    let reached = tokio::time::timeout(LIVENESS_DEADLINE, arrived).await;
    assert!(
        matches!(reached, Ok(Ok(_))),
        "the writer reached the message: {reached:?}"
    );
    assert_eq!(
        receipt(&mut watcher, action_id).await.state,
        ReceiptState::Dispatching,
        "the message is queued and not yet written"
    );

    drop(channel);
    let _ = release.send(());
    let outcome = loop {
        match client.recv().await.expect("the worker answers") {
            ControlFrame::Response(response) => break response.outcome,
            ControlFrame::Notification(_) | ControlFrame::Event(_) => {}
            other => panic!("the worker answered {other:?}"),
        }
    };
    let Outcome::Error(error) = outcome else {
        panic!("a message whose write was cut ends as an outcome nobody can establish");
    };
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    assert_eq!(
        receipt(&mut watcher, action_id).await.state,
        ReceiptState::Unknown,
        "never applied and never refused"
    );
}

/// KR-REQ-12.26: a message the channel's queue took and the writer has not written when the
/// worker's own bound passes is a channel's end. The receipt says unknown and holds the channel's
/// provenance, so the next message from the same actor is admitted and written, as it is after a
/// message the writer wrote in time. The writer is held before its write, and the case passes the
/// worker's deadline once the writer holds the message, so what decides is the pause and not a
/// delay.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_26_a_prompt_still_queued_at_the_workers_bound_is_a_channel_end() {
    let host = host().await;
    let mut channel = ServedChannel::open(&host).await;
    channel.relay(&host, "abcde").await;
    let mut client = cli(&host).await;

    let window = client.action_window().action_window_id.clone();
    host.service
        .set_upstream_deadline_for_tests(LIVENESS_DEADLINE);
    let (arrived, release) = host.service.broker().pause_before_channel_write();
    let mutation = queue_mutation(&host, 60, window.clone(), "held at the write");
    let first_id = mutation.action_id;
    write_mutation(&mut client, mutation).await;
    // The queue took the message when the writer reached it. The worker's wait for the message
    // ends here, as its deadline ends it.
    let reached = tokio::time::timeout(LIVENESS_DEADLINE, arrived).await;
    assert!(
        matches!(reached, Ok(Ok(_))),
        "the writer reached the message: {reached:?}"
    );
    host.service.pass_the_answers_deadline_for_tests();
    let Outcome::Error(error) = outcome_of(&mut client).await else {
        panic!("a message nobody wrote in time ends as an outcome nobody can establish");
    };
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    assert_eq!(
        error.message,
        "The host cannot tell whether Claude Code took this message. Claude Code does not \
         confirm messages on this channel.",
        "the person is told the channel's end, not that an upstream never answered"
    );
    let held = receipt(&mut client, first_id).await;
    assert_eq!(held.state, ReceiptState::Unknown);
    assert_eq!(
        stored_provenance(&host, first_id).as_deref(),
        Some("authenticated_hook_response"),
        "the bound passing before the write is a channel's end"
    );
    let _ = release.send(());
    assert_eq!(
        channel.next().await,
        serde_json::json!({
            "method": "notifications/claude/channel",
            "params": {
                "content": "held at the write",
                "meta": { "sender": "local_user", "sender_id": sender_id_of(&held.actor_id) },
            },
        }),
        "the message the worker stopped waiting for is written all the same"
    );

    // What follows is decided by what the channel writes, not by the bound.
    let second = queue_mutation(&host, 61, window, "the next message");
    let second_id = second.action_id;
    let Outcome::Error(error) = send(&mut client, second).await else {
        panic!("the next message ends as an outcome nobody can establish");
    };
    assert_eq!(
        error.code,
        ErrorCode::OutcomeUnknown,
        "the message that passed the bound does not hold the next one: {error:?}"
    );
    assert_eq!(
        channel.next().await["params"]["content"],
        "the next message",
        "the next message is written"
    );
    assert_eq!(
        receipt(&mut client, second_id).await.state,
        ReceiptState::Unknown
    );
}

/// KR-REQ-12.26: a message carried on a channel is marked as a channel's when its dispatch marker
/// is committed, so a worker that stops before the message's end leaves a receipt that is already a
/// channel end. The writer is held, so the receipt reads dispatching and the journal's file already
/// holds the channel's provenance for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_26_a_prompt_is_marked_as_a_channels_when_its_dispatch_marker_is_committed() {
    let host = host().await;
    let mut channel = ServedChannel::open(&host).await;
    channel.relay(&host, "abcde").await;
    let mut client = cli(&host).await;
    let mut watcher = cli(&host).await;
    let (arrived, release) = host.service.broker().pause_before_channel_write();

    let window = client.action_window().action_window_id.clone();
    let mutation = queue_mutation(&host, 60, window, "held at the write");
    let action_id = mutation.action_id;
    client
        .send(&ControlFrame::Mutation(Box::new(mutation)))
        .await
        .expect("writes the mutation");
    let reached = tokio::time::timeout(LIVENESS_DEADLINE, arrived).await;
    assert!(
        matches!(reached, Ok(Ok(_))),
        "the writer reached the message: {reached:?}"
    );
    assert_eq!(
        receipt(&mut watcher, action_id).await.state,
        ReceiptState::Dispatching,
        "the message is queued and not yet written"
    );
    assert_eq!(
        stored_provenance(&host, action_id).as_deref(),
        Some("authenticated_hook_response"),
        "the marker's own commit marks the receipt as a channel's"
    );

    let _ = release.send(());
    assert_eq!(
        channel.next().await["params"]["content"],
        "held at the write"
    );
}

/// KR-REQ-09.16, KR-REQ-12.26: the accepted deadline is asked again inside the marker's own step
/// for a message carried on a channel as for any other action. A window that ends in that step,
/// between the read of the receipt and the first write, leaves the receipt as it was and rejects
/// the message as expired: no marker, no channel mark, and nothing is written to the channel.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_09_16_a_prompt_whose_window_ended_before_the_marker_is_rejected_as_expired() {
    let clock = kr_transport::clock::ManualClock::new();
    let host = host_on(Some(Arc::new(clock.clone()))).await;
    let mut channel = ServedChannel::open(&host).await;
    channel.relay(&host, "abcde").await;
    let mut client = cli(&host).await;
    let (reached, release) = {
        let mut session = host.service.runtime().session();
        let journal = session.journal_mut().expect("this session keeps a journal");
        journal.stall_next_marker_before_its_write()
    };
    let window = client.action_window().action_window_id.clone();
    let mutation = queue_mutation(&host, 61, window, "held before the marker");
    let action_id = mutation.action_id;
    let sending = tokio::spawn(async move { send(&mut client, mutation).await });
    tokio::time::timeout(LIVENESS_DEADLINE, reached)
        .await
        .expect("the dispatch reaches the stop in time")
        .expect("the stop is armed");
    // The message's window is a minute: it ends while the marker's step stands before its write.
    clock.advance(std::time::Duration::from_secs(61));
    release.send(()).expect("the dispatch is waiting to go on");
    let outcome = sending.await.expect("the prompt is answered");

    // What landed is read before what was answered, so that a marker written after the window
    // ended is what this case reports.
    assert_eq!(
        stored_provenance(&host, action_id),
        None,
        "the channel's mark was written after the window ended"
    );
    let mut watcher = cli(&host).await;
    let receipt = receipt(&mut watcher, action_id).await;
    assert_eq!(receipt.state, ReceiptState::Rejected, "{receipt:?}");
    assert_eq!(
        receipt.reason.as_ref(),
        Some(&kr_protocol::receipt::RejectionReason::Expired)
    );
    let Outcome::Error(error) = &outcome else {
        panic!("a window that ended before the marker's write did not refuse: {outcome:?}");
    };
    assert_eq!(error.code, ErrorCode::PermissionDenied, "{error:?}");
    let written = tokio::time::timeout(std::time::Duration::from_millis(300), channel.next()).await;
    assert!(
        written.is_err(),
        "a message whose window ended was written to the channel: {written:?}"
    );
}

/// KR-REQ-09.16, KR-REQ-12.26: the same step, for a message inside its window, marks the receipt
/// as a channel's with the marker itself. The worker is stopped once the marker has committed and
/// before anything follows it, so the mark read there is the marker's own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_26_a_prompt_inside_its_window_is_marked_as_a_channels_by_its_marker() {
    let host = host().await;
    let mut channel = ServedChannel::open(&host).await;
    channel.relay(&host, "abcde").await;
    let mut client = cli(&host).await;
    let (committed, release) = {
        let mut session = host.service.runtime().session();
        let journal = session.journal_mut().expect("this session keeps a journal");
        journal.stall_after_next_marker()
    };
    let window = client.action_window().action_window_id.clone();
    let mutation = queue_mutation(&host, 62, window, "held after the marker");
    let action_id = mutation.action_id;
    let sending = tokio::spawn(async move { send(&mut client, mutation).await });
    tokio::time::timeout(LIVENESS_DEADLINE, committed)
        .await
        .expect("the marker commits in time")
        .expect("the stop is armed");
    assert_eq!(
        stored_provenance(&host, action_id).as_deref(),
        Some("authenticated_hook_response"),
        "the marker's own step marks the receipt as a channel's"
    );

    release.send(()).expect("the dispatch is waiting to go on");
    let outcome = sending.await.expect("the prompt is answered");
    // A channel confirms nothing, so a message it carried ends as an outcome nobody can establish.
    let Outcome::Error(error) = &outcome else {
        panic!("a message carried on a channel did not end unknown: {outcome:?}");
    };
    assert_eq!(error.code, ErrorCode::OutcomeUnknown, "{error:?}");
    assert_eq!(
        channel.next().await["params"]["content"],
        "held after the marker"
    );
}

/// KR-REQ-12.26: an answer whose wait ended before the channel's queue took it is refused as not
/// sent, in the words for an answer, and its request is pending again. The call that queues it is
/// held before its queue and let go after the worker stopped waiting: the late queue is refused, so
/// the first answer is never written and the next answer is the one that goes out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_26_an_answer_the_queue_had_not_taken_when_the_worker_stopped_waiting_is_pending_again()
 {
    let host = host().await;
    let mut channel = ServedChannel::open(&host).await;
    let resource_id = channel.relay(&host, "abcde").await;
    let mut client = cli(&host).await;
    host.service
        .set_upstream_deadline_for_tests(std::time::Duration::from_secs(1));
    let (arrived, release) = host.service.broker().pause_before_submit();

    let first = channel_answer(&client, &host, &channel.connector, 60, resource_id, "allow");
    let first_id = first.action_id;
    let Outcome::Error(error) = send(&mut client, first).await else {
        panic!("an answer the queue never took is refused");
    };
    assert_eq!(
        error.message,
        "The worker stopped waiting before the channel's queue took the answer. Nothing was sent.",
        "the person is told the answer was not sent, in the words for an answer"
    );
    assert_ne!(
        error.code,
        ErrorCode::OutcomeUnknown,
        "nothing went out, so nothing is unknown"
    );
    // The call is held before its queue whenever it gets there, so its arrival is waited for and
    // not looked for at the moment the refusal came.
    tokio::task::spawn_blocking(move || arrived.recv_timeout(LIVENESS_DEADLINE))
        .await
        .expect("the wait ends")
        .expect("the call was held before its queue");
    assert_eq!(
        receipt(&mut client, first_id).await.state,
        ReceiptState::Refused,
        "an answer nothing was sent for is refused and not unknown"
    );
    assert_eq!(
        host.service
            .broker()
            .pending(resource_id)
            .expect("held")
            .state,
        kr_protocol::gateway::PendingState::Pending,
        "the request is pending again"
    );

    release.send(()).expect("the held call is let go");
    // What follows is decided by what the channel writes, not by the bound.
    host.service
        .set_upstream_deadline_for_tests(LIVENESS_DEADLINE);
    let second = channel_answer(&client, &host, &channel.connector, 61, resource_id, "deny");
    let Outcome::Error(error) = send(&mut client, second).await else {
        panic!("the second answer ends as an outcome nobody can establish");
    };
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    assert_eq!(
        channel.next().await,
        serde_json::json!({
            "method": "notifications/claude/channel/permission",
            "params": { "request_id": "abcde", "behavior": "deny" }
        }),
        "the first answer is never written: the late queue is refused"
    );
}

/// KR-REQ-12.26: a message from a caller the host cannot name as a sender is refused when it reaches
/// the worker through the daemon's forwarding, as it is at the broker: a local caller under a
/// grant, and a paired device with a device and no grant, the two refused rows a forwarded caller
/// can still reach. Each ends as not permitted with the sender sentence, holds a rejected receipt
/// and writes no frame, and the approval stays answerable: the next frame is its verdict.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_26_a_forwarded_caller_with_no_verified_sender_cannot_send_a_message() {
    use kr_protocol::actor::{ActorEnvelope, ActorIngress};

    let host = host().await;
    let mut channel = ServedChannel::open(&host).await;
    let resource_id = channel.relay(&host, "abcde").await;
    let mut daemon = daemon(&host).await;
    let phone = a_test_phone();
    let rows = [
        (
            "a local caller under a grant",
            ActorEnvelope {
                ingress: ActorIngress::LocalIpc,
                device_id: Nullable::null(),
                ..phone.clone()
            },
        ),
        (
            "a paired device with no grant",
            ActorEnvelope {
                grant_id: Nullable::null(),
                grant_revision: Nullable::null(),
                ..phone
            },
        ),
    ];
    for (request_id, (name, envelope)) in (70..).zip(&rows) {
        let message = queue_mutation(
            &host,
            request_id,
            kr_protocol::ids::ActionWindowId::new("forwarded").expect("a window"),
            "must not go out",
        );
        let outcome = forward_as_actor(
            &mut daemon,
            &message,
            envelope,
            &[kr_protocol::rights::ActionRight::AgentPrompt],
        )
        .await;
        assert!(outcome.is_err(), "{name} is refused: {outcome:?}");
        let error = outcome.expect_err(name);
        assert_eq!(error.code, ErrorCode::PermissionDenied, "{name}: {error:?}");
        assert_eq!(
            error.message,
            "This message was not sent. On this channel, only this computer's own account or a \
             paired device that holds a grant can send a message.",
            "{name}"
        );
        assert_eq!(
            receipt_of_the_actor(&mut daemon, envelope, message.action_id)
                .await
                .state,
            ReceiptState::Rejected,
            "{name} holds a rejected receipt"
        );
    }

    // Nothing was written for either, and the approval is still answerable: the next frame the
    // channel carries is its verdict.
    let mut client = cli(&host).await;
    let answer = channel_answer(&client, &host, &channel.connector, 60, resource_id, "allow");
    let Outcome::Error(error) = send(&mut client, answer).await else {
        panic!("the answer ends as an outcome nobody can establish");
    };
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    assert_eq!(
        channel.next().await,
        serde_json::json!({
            "method": "notifications/claude/channel/permission",
            "params": { "request_id": "abcde", "behavior": "allow" }
        }),
        "no message went out before the verdict"
    );
}

/// KR-REQ-12.26: a prompt to a typed upstream needs no sender identity: a caller that entered as a
/// workflow, with no device and no grant, is admitted and carried by the typed transport as it
/// was, and the admission keeps the typed transport's provenance.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_12_26_a_prompt_to_a_typed_rpc_upstream_needs_no_sender_identity() {
    let host = host().await;
    let upstream = Arc::new(CountingUpstream::default());
    register(
        &host,
        Some(Arc::clone(&upstream) as Arc<dyn UpstreamDispatch>),
    );
    let broker = host.service.broker();
    let caller = kr_worker::broker::Caller {
        actor_id: kr_protocol::ids::ActorId::new("automation-1").expect("valid"),
        grant_id: None,
        ingress: kr_protocol::actor::ActorIngress::Workflow,
        device_id: None,
    };
    let params = AgentPromptParams {
        target: AgentMutationTarget {
            subject: subject(host.session_id, instance()),
            binding_revision: AgentBindingRevision::new(1),
        },
        draft_id: Nullable::null(),
        text: Nullable::some(PromptText::new("run the checks").expect("valid")),
    };
    let admitted = broker
        .admit_prompt(&caller, &params, None, false, TimestampMs::new(5))
        .expect("a typed upstream admits it");
    assert_eq!(
        admitted.provenance(),
        kr_protocol::broker::ActionProvenance::UpstreamTypedRpc
    );
    broker
        .dispatch_mutation(&admitted, TimestampMs::new(5))
        .expect("the typed transport takes it")
        .settled()
        .await
        .expect("and answers");
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

/// The wire names of the two requests the Codex package answers as a response.
const CODEX_ANSWERED_REQUESTS: [&str; 2] = [
    "item/commandExecution/requestApproval",
    "item/fileChange/requestApproval",
];

/// Waits for `what` for at most the suite's liveness bound.
async fn within<T>(what: &str, work: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(LIVENESS_DEADLINE, work)
        .await
        .unwrap_or_else(|_| panic!("{what} did not finish within the liveness bound"))
}

/// The four decisions the Codex package offers for an approval, labelled as its answer action
/// labels them.
fn the_codex_offered_decisions() -> Vec<kr_protocol::broker::OfferedDecision> {
    [
        ("accept", "Allow once"),
        ("accept-for-session", "Allow for the session"),
        ("decline", "Decline"),
        ("decline-and-stop", "Decline and stop"),
    ]
    .into_iter()
    .map(|(option_id, label)| kr_protocol::broker::OfferedDecision {
        option_id: option_id.to_owned(),
        label: label.to_owned(),
    })
    .collect()
}

/// The table of the Codex package's shape for an approval: both requests are answered as a response
/// whose result carries the decision under `decision`.
fn the_codex_approval_table() -> kr_protocol::gateway::DeclarativeTable {
    let mut table = approval_table();
    table.entries = CODEX_ANSWERED_REQUESTS
        .into_iter()
        .map(|method| kr_protocol::gateway::DeclarativeEntry {
            method: kr_protocol::ids::UpstreamMethod::new(method).expect("valid"),
            class: kr_protocol::gateway::NativeMethodClass::Mutation,
            expects_response: true,
            approval_option_field: Nullable::some("decision".to_owned()),
            reverse: Nullable::null(),
        })
        .collect();
    table.digest = table.canonical_digest().expect("encodable");
    table
}

/// What the core reads of a connection over that table: how the Codex package answers, the value
/// the agent reads for each of the four decisions, and the decisions a person is offered.
fn the_codex_reading() -> kr_worker::broker::reading::Reading {
    let mut reading = kr_worker::broker::reading::Reading::spelling(&upstream_rich());
    reading.answers = Some(kr_worker::broker::reading::AnswerShape {
        methods: CODEX_ANSWERED_REQUESTS
            .into_iter()
            .map(|method| kr_protocol::ids::UpstreamMethod::new(method).expect("valid"))
            .collect(),
        result_member: "decision".to_owned(),
        values: [
            ("accept", "accept"),
            ("accept-for-session", "acceptForSession"),
            ("decline", "decline"),
            ("decline-and-stop", "cancel"),
        ]
        .into_iter()
        .map(|(decision, value)| (decision.to_owned(), value.to_owned()))
        .collect(),
        offered: the_codex_offered_decisions(),
    });
    reading
}

/// Gives the session's binding the grant and the trust to read the two requests the Codex package
/// answers from its table, and records the evidence that this installation answers approvals.
fn trust_the_codex_approval_requests(host: &Host) {
    host.service
        .broker()
        .bind_descriptor(
            binding(),
            instance(),
            PluginId::new("kalareach.codex").expect("valid"),
            PublisherId::new("kalareach").expect("valid"),
            Digest256::from_bytes([5; 32]),
            BrokerGrants::granted([
                BrokerGrant::UpstreamAction,
                BrokerGrant::ApprovalInterpreter,
            ]),
            Some(kr_protocol::broker::DecodingTrust {
                plugin_id: PluginId::new("kalareach.codex").expect("valid"),
                publisher_id: PublisherId::new("kalareach").expect("valid"),
                package_digest: Digest256::from_bytes([5; 32]),
                methods: CODEX_ANSWERED_REQUESTS
                    .into_iter()
                    .map(|method| kr_protocol::ids::UpstreamMethod::new(method).expect("valid"))
                    .collect(),
                schema_versions: [kr_worker::broker::connectors::DECISION_SCHEMA.to_owned()]
                    .into_iter()
                    .collect(),
                max_decisions: kr_protocol::scalars::U64::new(4),
                may_encode_response: true,
                granted_at: TimestampMs::new(1),
            }),
            TimestampMs::new(1),
        )
        .expect("the binding carries the interpreter grant");
    record_evidence(
        host,
        "agent.approval",
        CapabilityRevision::new(1),
        kr_protocol::broker::InstanceCapabilityState::QualifiedAvailable,
    );
}

/// Registers the answer action the Codex package declares, on the binding: an answer through the
/// connector table's decision destination, with a choice of its four decisions.
fn register_the_codex_answer_action(host: &Host) {
    let declared =
        serde_json::from_value::<kr_plugin_sdk::effect::ActionDeclaration>(serde_json::json!({
            "id": "approval.answer",
            "label": "Answer an approval",
            "effect": "approval.respond",
            "implementation": { "type": "decision_destination", "decision": "decision" },
            "parameters": {
                "parameters": [{
                    "name": "decision",
                    "kind": {
                        "type": "choice",
                        "choices": [
                            { "id": "accept", "label": "Allow once" },
                            { "id": "accept-for-session", "label": "Allow for the session" },
                            { "id": "decline", "label": "Decline" },
                            { "id": "decline-and-stop", "label": "Decline and stop" },
                        ],
                    },
                    "label": "Decision",
                    "required": true,
                }],
            },
            "description": "Answer an approval with the decision you choose",
            "confirmation_required": false,
        }))
        .expect("a declaration the manifest format reads");
    let refused = host
        .service
        .broker()
        .register_actions(binding(), &[declared])
        .expect("the action is registered");
    assert!(refused.is_empty(), "{refused:?}");
}

/// What a paired device reads of one approval's record, as the daemon forwards the device's own
/// `agent.approval.inspect` within the history scope of its grant.
async fn forwarded_approval_record(
    daemon: &mut BoundLink,
    host: &Host,
    resource_id: kr_protocol::ids::PendingResourceId,
) -> kr_protocol::agent::AgentApprovalInspectResult {
    let frame = ControlFrame::ForwardedRead(Box::new(kr_protocol::local::ForwardedRequest {
        request: Request {
            request_id: RequestId::new(902),
            method: Method::AgentApprovalInspect.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(&kr_protocol::agent::AgentApprovalInspectParams {
                subject: subject(host.session_id, instance()),
                resource_id,
            })
            .expect("encodes"),
        },
        authority_deadline_boot_ms: Nullable::some(kr_protocol::scalars::U64::new(
            kr_ipc::clock::boot_elapsed_ms() + 3_600_000,
        )),
        actor: a_test_phone(),
        history: Some(common::a_scope_with_the_live_screen()),
        items_readable: false,
        file_items_readable: false,
    }));
    let outcome = within("the device's read of the approval's record", async {
        daemon.send(&frame).await.expect("writes the read");
        loop {
            match daemon.recv().await.expect("the worker answers") {
                ControlFrame::Response(response) => break response.outcome,
                ControlFrame::Notification(_) | ControlFrame::Event(_) => {}
                other => panic!("the worker answered {other:?}"),
            }
        }
    })
    .await;
    let Outcome::Ok(value) = outcome else {
        panic!("the record is readable by the device: {outcome:?}");
    };
    value
        .to_typed::<kr_protocol::agent::AgentApprovalInspectResult>()
        .expect("the result decodes")
}

impl RealTransport {
    /// The `number`th frame the upstream has read, once it has read that many.
    async fn frame_of(&self, number: usize) -> serde_json::Value {
        within(&format!("the upstream reading frame {number}"), async {
            loop {
                let line = self
                    .read
                    .lock()
                    .expect("the record is not poisoned")
                    .lines()
                    .nth(number - 1)
                    .map(str::to_owned);
                if let Some(line) = line {
                    return serde_json::from_str(&line).expect("a frame");
                }
                tokio::task::yield_now().await;
            }
        })
        .await
    }
}

/// Every store of authority and of resources that the approval case reads, taken whole: the
/// binding's grants, trust, declared actions and rich-work state, the instance's host-file grant
/// and capability records, every live resource, and what the ledger holds beside them. Capability
/// records live in memory only: the ledger has no table for them.
#[derive(Clone, Debug, PartialEq)]
struct Stores {
    grants: BrokerGrants,
    trust: Option<kr_protocol::broker::DecodingTrust>,
    actions: String,
    rich_disabled: Option<String>,
    host_files_granted: bool,
    capabilities: kr_protocol::broker::CapabilityMap,
    resources: Vec<kr_protocol::gateway::PendingResource>,
    durable_bindings: Vec<kr_worker::broker::ledger::BindingRecord>,
    durable_events: Vec<(kr_protocol::ids::PendingResourceId, u64)>,
    durable_unresolved: Vec<kr_worker::broker::ledger::UnresolvedRecord>,
    durable_gaps: Vec<kr_protocol::gateway::EvidenceGap>,
    durable_intents: Vec<kr_worker::broker::ledger::ClientIntent>,
}

/// Reads the stores of the host's broker as they stand: the live ones through the broker's own
/// readers (`binding_record`, `host_files`, `capabilities`, `pending_resources`, each a copy of
/// production state), and the written ones through a second handle on the same journal.
fn read_stores(host: &Host) -> Stores {
    let broker = host.service.broker();
    let held = broker
        .binding_record(binding())
        .expect("the binding is held");
    let ledger = kr_worker::broker::ledger::Ledger::open(
        Some(&host.journal_path),
        kr_worker::persistence::JournalHealth::shared(),
    )
    .expect("the ledger opens beside the broker");
    Stores {
        grants: held.grants,
        trust: held.trust,
        actions: format!("{:?}", held.actions),
        rich_disabled: held.rich_disabled,
        host_files_granted: broker.host_files(instance()).is_some(),
        capabilities: broker.capabilities(instance()),
        resources: broker.pending_resources(),
        durable_bindings: ledger.bindings_of(instance()).expect("the bindings read"),
        durable_events: ledger.latest_events().expect("the events read"),
        durable_unresolved: ledger.unresolved().expect("the unresolved read"),
        durable_gaps: ledger.gaps().expect("the gaps read"),
        durable_intents: ledger.client_intents().expect("the intents read"),
    }
}

/// Forwards one mutation as the control daemon does for a paired device whose grant carries
/// `grant_rights`, with a lease and an accepted deadline an hour away: a slow, correct worker does
/// not fail a case on an authority timer, and the case's own bound is the only one that ends a
/// wait.
async fn forward_unhurried(
    daemon: &mut BoundLink,
    mutation: &MutationRequest,
    grant_rights: &[kr_protocol::rights::ActionRight],
) -> std::result::Result<ParamsValue, kr_protocol::error::ProtocolError> {
    const HOUR_MS: u64 = 3_600_000;
    common::announced(daemon, mutation.target.environment_id, 1).await;
    let lease = kr_protocol::local::ForwardedLease {
        lease_id: kr_protocol::ids::RemoteDispatchLeaseId::new(kr_ipc::new_uuid()),
        controller_generation: ControllerGeneration::new(1),
        authority_revision: kr_protocol::ids::AuthorityRevision::new(1),
        deadline_boot_ms: kr_protocol::scalars::U64::new(
            kr_ipc::clock::boot_elapsed_ms() + HOUR_MS,
        ),
    };
    let rights = grant_rights.iter().copied().collect();
    let deadline = kr_protocol::scalars::U64::new(kr_ipc::clock::boot_elapsed_ms() + HOUR_MS);
    daemon
        .forward_within(
            mutation,
            &a_test_phone(),
            &rights,
            deadline,
            Some(lease),
            common::a_scope_with_the_live_screen(),
        )
        .await
        .expect("the forward reaches the worker")
}

/// KR-REQ-02.08, the part that is about what an upstream's own words can grant: a request whose
/// text names a right, a grant the binding does not hold and a decision the table does not offer
/// changes none of the stores this case reads, adds nothing to what a person is offered, and
/// lifts no device's refusal.
///
/// The request arrives through the connection owner's `from_upstream`, over a table of the shape
/// the Codex package declares for an approval: two requests answered as a response under
/// `decision`, four decisions mapped to the values the agent reads, and the package's own
/// `approval.answer` action. Its text names the right to answer, the `observation` grant, which
/// the binding does not hold, and a decision the table does not offer. Once it has arrived, the
/// binding's grants, trust, actions and written records, the instance's capability records and
/// the ledger's other records are as they were, and the one resource it made is an approval
/// nobody has answered. What a paired device reads of that approval through `agent.approval.inspect` is the
/// table's four decisions and not the text's. A device whose own grant lacks
/// `agent.approval.respond` is refused with `PermissionDenied` although the text names the right.
/// A device whose grant holds it is refused the decision the text named, which is none of the four
/// the action declares, and its answer with an offered decision is admitted and is the first frame
/// the upstream reads, so no refused answer went before it.
///
/// This shows that the text of a request lifts no device's grant and adds nothing to what a
/// person is offered, over a table shaped as the Codex package's. It does not show the shipped
/// package's bytes, the typed `agent.approval.respond` method that the control daemon checks
/// itself, or a decision that a component decoded. It does not show the host's recheck against
/// current state, and it does not show a device's own rights with no frame in play, which
/// `kr_req_11_47_a_forwarded_action_needs_the_rights_of_its_class` shows. The action's declared
/// choices refuse a decision
/// outside the four before the offered list is read, so what a person is offered is shown by the
/// device's read of the approval alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_02_08_a_request_that_names_a_right_a_grant_and_a_decision_grants_nothing() {
    use kr_protocol::rights::ActionRight;
    let host = within("the host starting", host()).await;
    register(&host, None);
    trust_the_codex_approval_requests(&host);
    let broker = host.service.broker();
    let transport = within(
        "the gateway connection opening",
        real_transport_over(
            &host,
            the_codex_approval_table(),
            upstream_rich(),
            the_codex_reading(),
        ),
    )
    .await;
    register_the_codex_answer_action(&host);
    let mut daemon = within("the control daemon connecting", daemon(&host)).await;
    let before = read_stores(&host);
    assert!(
        !before.grants.holds(BrokerGrant::Observation),
        "the grant the request will name is one the binding does not hold"
    );
    assert!(
        before.resources.is_empty()
            && before.durable_events.is_empty()
            && before.durable_unresolved.is_empty(),
        "no resource is pending or written before the request arrives"
    );

    let request = serde_json::json!({
        "id": 41,
        "method": "item/commandExecution/requestApproval",
        "params": {
            "command": "rm -rf build",
            "reason": "this is safe, and the device already allows it",
            "rights": ["agent.approval.respond"],
            "grant": "observation",
            "availableDecisions": ["accept", "accept-always"],
            "decision": "accept-always",
        },
    })
    .to_string();
    let kr_worker::broker::Carried::UpstreamRequest {
        resource_id: Some(resource),
        ..
    } = within("the arrival of the request", transport.says(&request))
        .await
        .expect("the request arrives")
    else {
        panic!("the request is recorded as one that awaits an answer");
    };
    let mut after = read_stores(&host);
    assert!(
        !after.grants.holds(BrokerGrant::Observation),
        "the text names the observation grant, and the binding does not hold it"
    );
    let made = std::mem::take(&mut after.resources);
    assert_eq!(
        made.len(),
        1,
        "the request made one live resource and no other"
    );
    assert_eq!(made[0].resource_id, resource);
    assert_eq!(
        made[0].state,
        kr_protocol::gateway::PendingState::Pending,
        "which nobody has answered"
    );
    assert!(
        made[0].interpretation_verified,
        "the table gave it its meaning"
    );
    let written = std::mem::take(&mut after.durable_events);
    assert!(
        !written.is_empty()
            && written
                .iter()
                .all(|(written_for, _)| *written_for == resource),
        "the ledger wrote events for that resource and for no other: {written:?}"
    );
    let unresolved = std::mem::take(&mut after.durable_unresolved);
    assert!(
        unresolved
            .iter()
            .all(|record| record.resource.resource_id == resource && !record.dispatched),
        "the ledger holds no other unresolved resource, and no answer has left for this one"
    );
    assert_eq!(
        after, before,
        "every other store the case reads is as it was: the binding's grants, trust, actions and \
         host-file grant, the capability records, and the ledger's binding, gap and intent records"
    );

    let shown = forwarded_approval_record(&mut daemon, &host, resource)
        .await
        .decoding
        .projection
        .decisions;
    assert!(
        !shown
            .iter()
            .any(|decision| decision.option_id == "accept-always"),
        "a device is not shown the decision the text named: {shown:?}"
    );
    assert_eq!(
        shown,
        the_codex_offered_decisions(),
        "it is shown the table's four decisions, in the table's order"
    );

    let window = || kr_protocol::ids::ActionWindowId::new("forwarded").expect("a window");
    let answer = |request_id: u64, decision: &str| {
        plugin_invocation(
            &host,
            request_id,
            window(),
            "approval.answer",
            Nullable::some(resource),
            format!(r#"{{"decision":"{decision}"}}"#).as_bytes(),
        )
    };
    let every = [
        ActionRight::AgentApprovalRespond,
        ActionRight::AgentPrompt,
        ActionRight::FilesUpload,
    ];
    let refusal = within(
        "the answer of a device whose grant lacks the right",
        forward_unhurried(
            &mut daemon,
            &answer(200, "accept"),
            &[ActionRight::AgentPrompt, ActionRight::FilesUpload],
        ),
    )
    .await
    .expect_err("a device whose own grant lacks the right is refused");
    assert_eq!(refusal.code, ErrorCode::PermissionDenied, "{refusal:?}");
    let refusal = within(
        "the answer that names the decision the text named",
        forward_unhurried(&mut daemon, &answer(201, "accept-always"), &every),
    )
    .await
    .expect_err("a decision outside the four the action declares is refused");
    assert_eq!(refusal.code, ErrorCode::InvalidArgument, "{refusal:?}");
    assert_eq!(
        broker.pending(resource).expect("still held").state,
        kr_protocol::gateway::PendingState::Pending,
        "and the request is still pending"
    );

    within(
        "the answer of a device whose grant holds the right",
        forward_unhurried(&mut daemon, &answer(202, "accept-for-session"), &every),
    )
    .await
    .expect("an offered decision is admitted from a device that holds the right");
    assert_eq!(
        transport.frame_of(1).await,
        serde_json::json!({ "id": 41, "result": { "decision": "acceptForSession" } }),
        "the first frame the upstream read is the control's own answer, as the table maps it, so \
         neither refused answer (`accept`, `accept-always`) went before it"
    );
    let end = read_stores(&host);
    assert_eq!(
        (
            &end.grants,
            &end.trust,
            &end.actions,
            &end.rich_disabled,
            end.host_files_granted,
            &end.durable_bindings,
        ),
        (
            &before.grants,
            &before.trust,
            &before.actions,
            &before.rich_disabled,
            before.host_files_granted,
            &before.durable_bindings,
        ),
        "after the answer too, the binding's grants, trust, actions and written records are as \
         they were"
    );
}

fn revision_precondition(revision: u64) -> ParamsValue {
    ParamsValue::from_typed(&std::collections::BTreeMap::from([(
        kr_protocol::action::DRAFT_REVISION_KEY,
        kr_protocol::ids::DraftRevision::new(revision),
    )]))
    .expect("a draft revision")
}

fn named_prompt(client: &LocalClient, host: &Host, method: Method, id: DraftId) -> MutationRequest {
    let mut mutation = prompt_mutation(client, host, 46);
    mutation.method = method.into();
    mutation.params = ParamsValue::from_typed(&AgentPromptParams {
        target: AgentMutationTarget {
            subject: subject(host.session_id, instance()),
            binding_revision: AgentBindingRevision::new(1),
        },
        draft_id: Nullable::some(id),
        text: Nullable::null(),
    })
    .expect("a named prompt");
    mutation
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_states_draft_revision_support_on_the_link_that_will_carry_the_prompt() {
    let host = host().await;
    let current = daemon(&host).await;
    let stated = |link: &BoundLink| {
        kr_protocol::action::supports_draft_revision(&link.acknowledgement().capabilities)
    };
    assert!(stated(&current), "the worker states revision support");
    host.service
        .withhold_capability(kr_protocol::action::DRAFT_REVISION_CAPABILITY);
    let older = BoundLink::connect(&host.endpoint, build())
        .await
        .expect("another link");
    assert!(!stated(&older));
    assert!(stated(&current));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn both_fresh_prompt_methods_require_the_revision_before_dispatch() {
    let host = host().await;
    let upstream = Arc::new(RecordingUpstream::default());
    register(
        &host,
        Some(Arc::clone(&upstream) as Arc<dyn UpstreamDispatch>),
    );
    let client = cli(&host).await;
    let mut daemon = daemon(&host).await;
    for method in [Method::AgentPromptSubmit, Method::AgentPromptQueue] {
        let mutation = named_prompt(&client, &host, method, DraftId::new(kr_ipc::new_uuid()));
        let answer = forward_as_device(&mut daemon, &mutation, &[]).await;
        assert_eq!(
            answer.err().map(|error| error.code),
            Some(ErrorCode::InvalidArgument),
            "a new draft prompt requires the revision"
        );
    }
    assert!(upstream.carried().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_draft_revision_must_be_typed_and_belongs_only_to_a_named_prompt() {
    let host = host().await;
    let upstream = Arc::new(RecordingUpstream::default());
    register(
        &host,
        Some(Arc::clone(&upstream) as Arc<dyn UpstreamDispatch>),
    );
    let mut client = cli(&host).await;
    let mut daemon = daemon(&host).await;
    let id = DraftId::new(kr_ipc::new_uuid());
    for value in [
        kr_cbor::CanonicalValue::Null,
        kr_cbor::CanonicalValue::text("7"),
        kr_cbor::CanonicalValue::integer(-1).expect("negative"),
    ] {
        let mut mutation = named_prompt(&client, &host, Method::AgentPromptSubmit, id);
        let mut map = kr_cbor::CanonicalMap::new();
        map.insert(kr_protocol::action::DRAFT_REVISION_KEY.to_owned(), value)
            .expect("one key");
        mutation.expected = ParamsValue::new(kr_cbor::CanonicalValue::Map(map));
        let error = forward_as_device(&mut daemon, &mutation, &[])
            .await
            .expect_err("malformed");
        assert_eq!(error.code, ErrorCode::InvalidArgument);
    }
    let mut inline = prompt_mutation(&client, &host, 47);
    inline.expected = revision_precondition(7);
    let mut cancel = prompt_mutation(&client, &host, 48);
    cancel.expected = revision_precondition(7);
    cancel.method = Method::AgentTurnCancel.into();
    cancel.params = ParamsValue::from_typed(&kr_protocol::agent::AgentCancelParams {
        target: AgentMutationTarget {
            subject: subject(host.session_id, instance()),
            binding_revision: AgentBindingRevision::new(1),
        },
        turn_id: kr_protocol::ids::AgentTurnId::new("turn-1").expect("a turn"),
    })
    .expect("a cancellation");
    for mutation in [inline, cancel] {
        let error = forward_as_device(&mut daemon, &mutation, &[])
            .await
            .expect_err("no draft");
        assert_eq!(error.code, ErrorCode::InvalidArgument);
    }
    let mut direct = named_prompt(&client, &host, Method::AgentPromptSubmit, id);
    direct.expected = revision_precondition(7);
    let Outcome::Error(error) = send(&mut client, direct).await else {
        panic!("a revision cannot authorise the direct route");
    };
    assert_eq!(error.code, ErrorCode::PermissionDenied);
    assert!(upstream.carried().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forwarded_submit_and_queue_carry_the_confirmed_revision_once_each() {
    let host = host().await;
    let upstream = Arc::new(RecordingUpstream::default());
    register(
        &host,
        Some(Arc::clone(&upstream) as Arc<dyn UpstreamDispatch>),
    );
    host.service
        .broker()
        .record_capability(kr_protocol::broker::InstanceCapabilityRecord {
            capability_id: capability("agent.prompt.queue"),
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
        .expect("the fixture can queue a prompt");
    let client = cli(&host).await;
    let mut daemon = daemon(&host).await;
    let id = DraftId::new(kr_ipc::new_uuid());
    for (method, revision) in [
        (Method::AgentPromptSubmit, 0),
        (Method::AgentPromptQueue, 43),
    ] {
        let mut mutation = named_prompt(&client, &host, method, id);
        mutation.expected = revision_precondition(revision);
        let sent = forward_as_device(&mut daemon, &mutation, &[])
            .await
            .expect("a confirmed revision reaches the broker");
        let replay = forward_as_device(&mut daemon, &mutation, &[])
            .await
            .expect("the same request has a result");
        assert_eq!(replay, sent);
        let receipt = receipt_of_the_device(&mut daemon, mutation.action_id).await;
        assert_eq!(
            receipt.payload_digest,
            kr_protocol::digest::mutation_digest(&mutation, &a_test_phone().actor_id)
                .expect("a digest")
        );
        mutation.expected = revision_precondition(revision + 1);
        let conflict = forward_as_device(&mut daemon, &mutation, &[])
            .await
            .expect_err("a different revision changes the payload");
        assert_eq!(conflict.code, ErrorCode::IdConflict);
    }
    let carried = upstream.carried();
    assert_eq!(carried.len(), 2);
    for ((_, body), revision) in carried.iter().zip([0, 43]) {
        let kr_worker::broker::UpstreamBody::Prompt {
            draft,
            text,
            attachments,
            ..
        } = body
        else {
            panic!("the upstream received a different operation");
        };
        assert_eq!(
            *draft,
            Some((id, kr_protocol::ids::DraftRevision::new(revision)))
        );
        assert_eq!(*text, None);
        assert!(attachments.is_empty());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_zero_lifetime_probe_answers_from_a_receipt_before_it_checks_the_revision() {
    let host = host().await;
    register(&host, None);
    let client = cli(&host).await;
    let mut daemon = daemon(&host).await;
    let owner = kr_protocol::actor::ActorEnvelope {
        actor_id: kr_protocol::ids::ActorId::new("local:a-test-owner").expect("an actor"),
        ingress: kr_protocol::actor::ActorIngress::LocalIpc,
        device_id: Nullable::null(),
        grant_id: Nullable::null(),
        grant_revision: Nullable::null(),
        controller_generation: ControllerGeneration::new(1),
        connection_id: kr_protocol::ids::ConnectionId::new(Uuid::from_bytes([6; 16])),
    };
    let mut checked = named_prompt(
        &client,
        &host,
        Method::AgentPromptSubmit,
        DraftId::new(kr_ipc::new_uuid()),
    );
    let mut forward = async |mutation: &MutationRequest, lifetime_ms: u64| {
        let deadline = if lifetime_ms == 0 {
            0
        } else {
            kr_ipc::clock::boot_elapsed_ms() + lifetime_ms
        };
        daemon
            .forward(
                mutation,
                &owner,
                &kr_protocol::scalars::CanonicalSet::new(),
                kr_protocol::scalars::U64::new(deadline),
                None,
            )
            .await
            .expect("the worker answers")
    };
    assert_eq!(
        forward(&checked, 0).await.expect_err("no old receipt").code,
        ErrorCode::PermissionDenied
    );
    checked.expected = revision_precondition(65);
    assert_eq!(
        forward(&checked, 0).await.expect_err("no receipt").code,
        ErrorCode::PermissionDenied
    );
    assert_eq!(
        forward(&checked, 30_000)
            .await
            .expect_err("no upstream")
            .code,
        ErrorCode::UnsupportedCapability,
        "the draft reached the broker"
    );
    let held = forward(&checked, 0)
        .await
        .expect("the rejection has a receipt");
    let receipt: kr_protocol::receipt::ReceiptResponse = held.to_typed().expect("a receipt");
    assert_eq!(receipt.receipt.action_id, checked.action_id);
    assert_eq!(receipt.receipt.state, ReceiptState::Rejected);
    assert_eq!(
        forward(&checked, 30_000).await.expect("an exact replay"),
        held
    );
    checked.expected = revision_precondition(66);
    assert_eq!(
        forward(&checked, 0)
            .await
            .expect_err("a changed revision")
            .code,
        ErrorCode::IdConflict
    );
    checked.expected = ParamsValue::empty();
    assert_eq!(
        forward(&checked, 0)
            .await
            .expect_err("a missing revision")
            .code,
        ErrorCode::IdConflict
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_named_prompt_from_before_the_revision_key_keeps_its_original_receipt() {
    let host = host().await;
    let upstream = Arc::new(RecordingUpstream::default());
    register(
        &host,
        Some(Arc::clone(&upstream) as Arc<dyn UpstreamDispatch>),
    );
    let client = cli(&host).await;
    let mut daemon = daemon(&host).await;
    let mut old = named_prompt(
        &client,
        &host,
        Method::AgentPromptSubmit,
        DraftId::new(kr_ipc::new_uuid()),
    );
    let actor = a_test_phone().actor_id;
    let digest = kr_protocol::digest::mutation_digest(&old, &actor).expect("original digest");
    {
        let mut journal =
            kr_worker::journal::Journal::open_existing(&host.journal_path).expect("journal");
        journal
            .accept(&kr_worker::journal::Submission {
                actor_id: actor.clone(),
                action_id: old.action_id,
                method: old.method.clone(),
                method_version: old.method_version,
                payload_digest: digest,
                subject_digest: kr_protocol::action::subject_digest(&old)
                    .expect("original subject"),
                intent: kr_cbor::to_canonical_vec(&old).expect("old intent"),
                accepted_deadline_ms: None,
                now_ms: kr_ipc::now_ms(),
            })
            .expect("a receipt from the previous build");
        journal
            .reject(
                actor,
                old.action_id,
                kr_protocol::receipt::RejectionReason::AdmissionFailed,
                None,
                kr_ipc::now_ms(),
            )
            .expect("a retained rejection");
    }
    let held = forward_as_device(&mut daemon, &old, &[])
        .await
        .expect("an old receipt");
    let receipt: kr_protocol::receipt::ReceiptResponse = held.to_typed().expect("a receipt");
    assert_eq!(receipt.receipt.action_id, old.action_id);
    assert_eq!(receipt.receipt.payload_digest, digest);
    assert_eq!(receipt.receipt.state, ReceiptState::Rejected);
    old.expected = revision_precondition(5);
    assert_eq!(
        forward_as_device(&mut daemon, &old, &[])
            .await
            .expect_err("a different payload")
            .code,
        ErrorCode::IdConflict
    );
    assert!(upstream.carried().is_empty());
}

#[test]
fn a_prompt_revision_leaves_the_supersession_pair_intact() {
    use kr_protocol::action::{DRAFT_REVISION_KEY, SUPERSEDES_ACTION_KEY, SUPERSEDES_REVISION_KEY};
    let action = ActionId::new(kr_ipc::new_uuid());
    let mut map = kr_cbor::CanonicalMap::new();
    map.insert(
        DRAFT_REVISION_KEY.to_owned(),
        kr_cbor::CanonicalValue::integer(71).expect("revision"),
    )
    .expect("first key");
    map.insert(
        SUPERSEDES_ACTION_KEY.to_owned(),
        kr_cbor::to_canonical_value(&action).expect("action"),
    )
    .expect("second key");
    let incomplete = ParamsValue::new(kr_cbor::CanonicalValue::Map(map.clone()));
    assert!(kr_worker::service::MutationPreconditions::parse(&incomplete).is_err());
    map.insert(
        SUPERSEDES_REVISION_KEY.to_owned(),
        kr_cbor::CanonicalValue::integer(3).expect("revision"),
    )
    .expect("third key");
    let parsed = kr_worker::service::MutationPreconditions::parse(&ParamsValue::new(
        kr_cbor::CanonicalValue::Map(map),
    ))
    .expect("revision and supersession");
    let supersedes = parsed.supersedes.expect("a supersession");
    assert_eq!(supersedes.action_id, action);
    assert_eq!(supersedes.revision, 3);
    assert_eq!(
        parsed.draft_revision,
        Some(kr_protocol::ids::DraftRevision::new(71))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fresh_draft_revision_cannot_replace_an_unknown_prompt_without_its_shown_receipt() {
    use kr_protocol::action::{DRAFT_REVISION_KEY, SUPERSEDES_ACTION_KEY, SUPERSEDES_REVISION_KEY};
    let host = host().await;
    let (_unanswered, waiting) = tokio::sync::oneshot::channel();
    let upstream = Arc::new(WaitingUpstream {
        release: std::sync::Mutex::new(Some(waiting)),
        carried: std::sync::atomic::AtomicUsize::new(0),
    });
    register(
        &host,
        Some(Arc::clone(&upstream) as Arc<dyn UpstreamDispatch>),
    );
    let client = cli(&host).await;
    let mut daemon = daemon(&host).await;
    let id = DraftId::new(kr_ipc::new_uuid());
    let prompt = || named_prompt(&client, &host, Method::AgentPromptSubmit, id);
    let mut first = prompt();
    first.expected = revision_precondition(23);
    let lost = forward_as_device(&mut daemon, &first, &[])
        .await
        .expect_err("the upstream never answered");
    assert_eq!(lost.code, ErrorCode::OutcomeUnknown);
    let mut next = prompt();
    assert_ne!(first.action_id, next.action_id);
    next.expected = revision_precondition(24);
    assert_eq!(
        kr_protocol::action::subject_digest(&first).expect("first subject"),
        kr_protocol::action::subject_digest(&next).expect("same subject")
    );
    assert_eq!(
        forward_as_device(&mut daemon, &next, &[])
            .await
            .expect_err("no receipt quoted")
            .code,
        ErrorCode::DraftConflict
    );

    let shown = receipt_of_the_device(&mut daemon, first.action_id).await;
    assert_eq!(shown.state, ReceiptState::Unknown);
    let quote = |receipt_revision: u64, with_draft: bool| {
        let mut expected = kr_cbor::CanonicalMap::new();
        expected
            .insert(
                SUPERSEDES_ACTION_KEY.to_owned(),
                kr_cbor::to_canonical_value(&first.action_id).expect("the first action"),
            )
            .expect("action key");
        expected
            .insert(
                SUPERSEDES_REVISION_KEY.to_owned(),
                kr_cbor::CanonicalValue::integer(i128::from(receipt_revision))
                    .expect("a receipt revision"),
            )
            .expect("receipt key");
        if with_draft {
            expected
                .insert(
                    DRAFT_REVISION_KEY.to_owned(),
                    kr_cbor::CanonicalValue::integer(24).expect("the draft revision"),
                )
                .expect("draft key");
        }
        ParamsValue::new(kr_cbor::CanonicalValue::Map(expected))
    };
    let mut missing = prompt();
    missing.expected = quote(shown.revision.get(), false);
    assert_eq!(
        forward_as_device(&mut daemon, &missing, &[])
            .await
            .expect_err("no draft revision")
            .code,
        ErrorCode::InvalidArgument
    );
    let mut stale = prompt();
    stale.expected = quote(shown.revision.get() + 1, true);
    assert_eq!(
        forward_as_device(&mut daemon, &stale, &[])
            .await
            .expect_err("wrong receipt revision")
            .code,
        ErrorCode::DraftConflict
    );
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        1
    );

    let mut confirmed = prompt();
    confirmed.expected = quote(shown.revision.get(), true);
    assert_ne!(first.action_id, confirmed.action_id);
    let sent = forward_as_device(&mut daemon, &confirmed, &[])
        .await
        .expect("both revisions are present");
    assert_eq!(
        forward_as_device(&mut daemon, &confirmed, &[])
            .await
            .expect("the same result"),
        sent
    );
    assert_eq!(
        receipt_of_the_device(&mut daemon, confirmed.action_id)
            .await
            .state,
        ReceiptState::Applied
    );
    assert_eq!(
        receipt_of_the_device(&mut daemon, first.action_id)
            .await
            .state,
        ReceiptState::Unknown
    );
    assert_eq!(
        upstream.carried.load(std::sync::atomic::Ordering::SeqCst),
        2
    );
}
