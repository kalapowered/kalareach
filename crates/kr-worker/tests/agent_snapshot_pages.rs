//! An agent's shared state, read in parts the reader's connection can carry: `agent.snapshot`.
//!
//! Section 8 bounds a semantic snapshot at 16 MiB across its parts, and exceeding a limit yields a
//! paged or truncated representation with an explicit continuation. A part still travels in one
//! control frame, and a peer says in its hello how large a frame it receives, so a part is cut to
//! what that frame carries once the rest of the answer is in it. These tests read the snapshot on a
//! connection that declared the smallest frame a peer may declare, and hold every answer to that
//! frame as the wire frames it: a history larger than one frame comes back in parts that each fit,
//! and a reader that follows the continuations reads it whole, once and in order; an entry larger
//! than a frame on its own comes back with its text cut; and a history that fits, and one the
//! reader's grant narrows, answer as they did.

use std::sync::Arc;

use kr_ipc::client::{BoundLink, Client, Codec, LocalClient};
use kr_ipc::endpoint::Listener;
use kr_ipc::verify::{ControllerIdentity, WorkerIdentity};
use kr_protocol::actor::{ActorEnvelope, ActorIngress};
use kr_protocol::agent::{AgentSnapshotEntry, AgentSnapshotParams, AgentSnapshotResult};
use kr_protocol::broker::IntegrationMode;
use kr_protocol::envelope::{ControlFrame, Outcome, ParamsValue, Request, Response};
use kr_protocol::frame::{FrameCodec, StreamKind};
use kr_protocol::grant::HistoryScope;
use kr_protocol::hello::{PROTOCOL_VERSION, ReceiveLimits};
use kr_protocol::identity::{DesktopBinding, WorkerProfile};
use kr_protocol::ids::{
    ActorId, ApplicationInstanceId, AuthorityRevision, BuildId, ConnectionId, ControllerGeneration,
    DeviceId, GrantId, RequestId, SessionEpoch, SessionId,
};
use kr_protocol::local::{ForwardedRequest, LocalClientKind};
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::scalars::{Nullable, TimestampMs, U64, Uuid};
use kr_protocol::session::{Dimensions, DisplayNumber, ShellMode};
use kr_worker::broker::{HistoryKind, subject};
use kr_worker::runtime::SessionRuntime;
use kr_worker::service::{ServiceBinding, WorkerService};
use kr_worker::session::{Session as TerminalSession, SessionConfig};

mod common;
#[path = "common/shutdown.rs"]
mod shutdown;

use common::LIVENESS_DEADLINE;

/// The smallest control frame a peer may declare, which every read here declares.
const FRAME: usize = kr_transport::scheduler::MIN_CONTROL_FRAME_LEN;

fn build() -> BuildId {
    BuildId::new("kr-worker-test/0").expect("valid")
}

fn instance() -> ApplicationInstanceId {
    ApplicationInstanceId::new(Uuid::from_bytes([2; 16]))
}

/// One worker serving a real session, with one agent instance whose history a test writes.
struct Host {
    service: Arc<WorkerService>,
    serving: tokio::task::JoinHandle<kr_worker::Result<()>>,
    session_id: SessionId,
    endpoint: kr_ipc::paths::Endpoint,
    /// The control daemon's identity, to forward a paired device's read as the daemon does.
    controller: Arc<ControllerIdentity>,
    /// The boot the daemon proves its generation against.
    boot: kr_protocol::identity::BootIdentity,
    _shutdown: shutdown::Shutdown,
    // Declared last: the directory is removed after every field above has let go of its files.
    _temp: kr_ipc::testing::TempHost,
}

async fn host() -> Host {
    serving(None).await
}

async fn serving(buffer: Option<usize>) -> Host {
    serving_shell(buffer, "exec cat", false).await
}

async fn serving_shell(buffer: Option<usize>, script: &str, floor: bool) -> Host {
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
        // A shell that lasts as long as the session does: it ends when the session closes its
        // terminal, not at a time of its own.
        shell: kr_worker::testing::posix_script(script),
        shell_mode: ShellMode::NativeCompat,
        worker_profile: WorkerProfile::HeadlessUser,
        desktop: DesktopBinding::none(),
        dimensions: Dimensions::new(80, 24),
        journal_path: Some(environment.journal_database(session_id)),
        spool_directory: Some(environment.session_spool(session_id)),
        worker_endpoint: None,
        send_queue_bytes: 1024 * 1024,
        resident_bytes: 64 * 1024,
        time: if floor {
            kr_worker::action::time::TimeSources::system()
                .with_floor(Arc::new(kr_ipc::floor::SharedFloor::in_process(0)))
        } else {
            kr_worker::action::time::TimeSources::system()
        },
        launch_profile: kr_protocol::session::LaunchProfile::default(),
    };
    let journal_path = config.journal_path.clone().expect("the harness journals");
    if let Some(parent) = journal_path.parent() {
        std::fs::create_dir_all(parent).expect("the journal directory");
    }
    let mut session = TerminalSession::open(config).expect("opens the session");
    session.launch().expect("launches the shell");
    let runtime = Arc::new(
        SessionRuntime::start(session, Arc::new(kr_ipc::clock::SystemSharedClock))
            .expect("starts the runtime"),
    );
    let endpoint = environment
        .worker_endpoint(DisplayNumber::new(1))
        .expect("an endpoint");
    let listener = match buffer {
        #[cfg(unix)]
        Some(bytes) => Listener::bind_with_send_buffer(&endpoint, bytes),
        _ => Listener::bind(&endpoint),
    }
    .expect("binds the endpoint");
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
    let serving = tokio::spawn(Arc::clone(&service).serve(listener));
    let shutdown = shutdown::Shutdown::new(
        &temp,
        &runtime,
        Some(kr_ipc::testing::Serving::guarding(&serving)),
    );
    service
        .broker()
        .register_instance(instance(), IntegrationMode::Gateway, None, None)
        .expect("the instance is registered");
    Host {
        serving,
        _shutdown: shutdown,
        _temp: temp,
        service,
        session_id,
        endpoint,
        controller,
        boot,
    }
}

/// Records what the agent said, in this order, each at the moment it names.
fn converse(host: &Host, said: &[(&str, u64)]) {
    let broker = host.service.broker();
    for (text, at) in said {
        broker
            .observe(
                instance(),
                HistoryKind::Notification,
                text,
                TimestampMs::new(*at),
            )
            .expect("observed");
    }
}

/// Waits for one exchange with the worker, and fails the test naming what it waited for rather
/// than hanging when a handler stops answering.
async fn within<T>(what: &str, work: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(LIVENESS_DEADLINE, work)
        .await
        .unwrap_or_else(|_| panic!("{what} within {LIVENESS_DEADLINE:?}"))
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

/// Connects as the control daemon declaring what it receives, and proves the generation.
async fn daemon(host: &Host, limits: ReceiveLimits) -> BoundLink {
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

fn params(host: &Host, from_node: Option<u64>) -> AgentSnapshotParams {
    AgentSnapshotParams {
        subject: subject(host.session_id, instance()),
        from_node: Nullable(from_node.map(U64::new)),
    }
}

/// Asserts that an answer, framed as the worker frames it, is inside the frame the peer declared.
///
/// It is framed with the widest request identifier there is, so what it measures does not depend
/// on the identifier this read happened to carry.
fn fits_the_frame(answer: &ParamsValue) {
    fits(answer, FRAME);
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
        "the answer is {} bytes framed, and the peer said it receives {frame}",
        framed.len()
    );
}

/// Reads one part on the owner's own connection, and holds it to the frame.
async fn part(
    client: &mut Client<impl Codec>,
    host: &Host,
    from_node: Option<u64>,
) -> AgentSnapshotResult {
    let answer = within(
        "the worker's answer",
        client.request(Method::AgentSnapshot, &params(host, from_node)),
    )
    .await
    .expect("the worker answers")
    .expect("the snapshot is served");
    fits_the_frame(&answer);
    answer.to_typed().expect("the snapshot decodes")
}

/// Reads every part from the first, following each continuation, and returns them in order.
///
/// A continuation that does not move past where its own part started would have the reader ask
/// for the same part for ever, so that fails here rather than looping.
async fn every_part(client: &mut Client<impl Codec>, host: &Host) -> Vec<AgentSnapshotResult> {
    let mut parts = Vec::new();
    let mut from = None;
    loop {
        let read = part(client, host, from).await;
        let next = read
            .continuation
            .as_ref()
            .map(|continuation| continuation.from_node.get());
        parts.push(read);
        let Some(next) = next else {
            return parts;
        };
        assert!(
            from.is_none_or(|started| next > started),
            "the part that started at {from:?} continues at {next}, which is no further on"
        );
        from = Some(next);
    }
}

/// The entries of every part, in the order the parts carried them.
fn entries(parts: &[AgentSnapshotResult]) -> Vec<&AgentSnapshotEntry> {
    parts.iter().flat_map(|part| part.entries.iter()).collect()
}

/// KR-REQ-08.72: a history whose entries together are larger than the frame the reader declared
/// comes back in parts, each of which fits that frame as the wire frames it, and a reader that
/// follows the continuations reads every entry once, in the order it was said.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_history_larger_than_the_frame_is_read_in_parts_that_each_fit() {
    let host = host().await;
    // Twelve entries of about three KiB each: together a little over twice the frame.
    let said: Vec<String> = (1..=12)
        .map(|index| format!("entry {index}: {}", "x".repeat(3 * 1024)))
        .collect();
    let timed: Vec<(&str, u64)> = said
        .iter()
        .zip(1_000_u64..)
        .map(|(text, at)| (text.as_str(), at))
        .collect();
    converse(&host, &timed);

    let mut reader = owner(&host, smallest()).await;
    let parts = every_part(&mut reader, &host).await;
    assert!(
        parts.len() > 1,
        "a history larger than the frame takes more than one part"
    );
    let read: Vec<&str> = entries(&parts)
        .iter()
        .map(|entry| entry.text.as_str())
        .collect();
    assert_eq!(read, said, "every entry once, in the order it was said");
    for part in &parts {
        assert!(!part.entries.is_empty(), "every part carries an entry");
        assert!(!part.history_gap);
        assert_eq!(part.withheld_entries, U64::new(0));
    }
    assert!(
        entries(&parts)
            .iter()
            .all(|entry| entry.omitted_text_bytes == U64::new(0)),
        "an entry that fits a part is carried whole"
    );
}

/// KR-REQ-08.72: an entry larger than the reader's frame on its own is carried in a part of its
/// own with its text cut, at a character boundary, and says how many bytes of it were left out,
/// rather than ending every part at itself; the entries on either side of it are read whole, once
/// and in order.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_entry_larger_than_the_frame_is_carried_cut() {
    let host = host().await;
    // Three-byte characters, so a cut that ignored their boundaries would split one.
    let large = "€".repeat(12 * 1024);
    converse(
        &host,
        &[
            ("said before", 1_000),
            (large.as_str(), 1_001),
            ("said after", 1_002),
        ],
    );

    let mut reader = owner(&host, smallest()).await;
    let parts = every_part(&mut reader, &host).await;
    let read = entries(&parts);
    assert_eq!(read.len(), 3, "each entry once: {}", read.len());
    assert_eq!(read[0].text, "said before");
    assert_eq!(read[2].text, "said after");
    let cut = &read[1].text;
    assert!(
        cut.len() < large.len() && large.starts_with(cut.as_str()),
        "the large entry is carried as the start of its text, {} of its {} bytes",
        cut.len(),
        large.len()
    );
    assert_eq!(
        read[1].omitted_text_bytes.get(),
        (large.len() - cut.len()) as u64,
        "it says how many bytes of its text it left out"
    );
    assert_eq!(read[0].omitted_text_bytes, U64::new(0), "a whole text");
    assert_eq!(read[2].omitted_text_bytes, U64::new(0), "a whole text");
}

/// KR-REQ-23.39, the control: a history that fits one frame is answered whole, in one part with no
/// continuation, on a connection that declared the smallest frame and on one that declared the
/// usual limits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_history_that_fits_one_frame_answers_whole_with_no_continuation() {
    let host = host().await;
    converse(&host, &[("said early", 1_000), ("said later", 3_000)]);
    for limits in [smallest(), ReceiveLimits::default()] {
        let mut reader = owner(&host, limits).await;
        let whole = part(&mut reader, &host, None).await;
        let read: Vec<&str> = whole
            .entries
            .iter()
            .map(|entry| entry.text.as_str())
            .collect();
        assert_eq!(read, ["said early", "said later"]);
        assert!(!whole.continuation.is_present(), "nothing was left out");
        assert_eq!(whole.withheld_entries, U64::new(0));
    }
}

/// KR-REQ-23.39, the control: a paired device's read, narrowed to its grant's scope, withholds
/// before anything is spent on the part: what was said before the moment the grant reaches back
/// to, larger together than the frame, is withheld and spends nothing, and what was said since is
/// answered in one part with no continuation. What the bound withheld is not counted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_narrowed_part_spends_nothing_on_what_it_withheld_and_counts_none_of_it() {
    let host = host().await;
    let before = |label: &str| format!("before the grant, {label}: {}", "x".repeat(6 * 1024));
    let (first, between, last) = (before("first"), before("between"), before("last"));
    converse(
        &host,
        &[
            (first.as_str(), 1_000),
            ("under the grant, first", 2_500),
            (between.as_str(), 1_500),
            ("under the grant, second", 3_000),
            (last.as_str(), 1_200),
        ],
    );

    let mut daemon = daemon(&host, smallest()).await;
    let read = ControlFrame::ForwardedRead(Box::new(ForwardedRequest {
        request: Request {
            request_id: RequestId::new(71),
            method: Method::AgentSnapshot.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(&params(&host, None)).expect("encodes"),
        },
        authority_deadline_boot_ms: Nullable::some(U64::new(
            kr_ipc::clock::boot_elapsed_ms() + 30_000,
        )),
        actor: device(),
        history: Some(reaching_back_to(2_000)),
        items_readable: false,
        file_items_readable: false,
    }));
    let outcome = within("the worker's answer", async {
        daemon.send(&read).await.expect("writes the read");
        loop {
            match daemon.recv().await.expect("the worker answers") {
                ControlFrame::Response(response) => return response.outcome,
                ControlFrame::Notification(_) | ControlFrame::Event(_) => {}
                other => panic!("the worker answered {other:?}"),
            }
        }
    })
    .await;
    let Outcome::Ok(answer) = outcome else {
        panic!("the device reads the snapshot: {outcome:?}");
    };
    fits_the_frame(&answer);
    let narrowed: AgentSnapshotResult = answer.to_typed().expect("the snapshot decodes");
    let said: Vec<&str> = narrowed
        .entries
        .iter()
        .map(|entry| entry.text.as_str())
        .collect();
    assert_eq!(said, ["under the grant, first", "under the grant, second"]);
    assert_eq!(
        narrowed.withheld_entries,
        U64::new(0),
        "what the bound withheld is not counted: see \
         `a_bounded_device_is_told_only_what_the_policy_withheld_inside_its_history`"
    );
    assert!(
        !narrowed.continuation.is_present(),
        "nothing withheld was spent on the part"
    );
}

/// What a connection that declared the usual limits receives in one control frame.
const USUAL_FRAME: usize = kr_protocol::limits::MAX_CONTROL_FRAME_LEN;

/// A text of exactly the longest an entry keeps, numbered: a usual frame carries about fifteen of
/// these, and section 8's 16 MiB holds a little over two hundred and fifty.
fn big(number: usize) -> String {
    let label = format!("entry {number:>3}: ");
    format!(
        "{label}{}",
        "x".repeat(kr_worker::broker::semantic::MAX_ENTRY_TEXT_BYTES - label.len())
    )
}

/// How many of the entries of `big` the first snapshot of a history longer than section 8's total
/// carries: the total over what one entry costs, give or take the few bytes of its own members.
const FIRST_SNAPSHOT_HOLDS: std::ops::RangeInclusive<usize> = 250..=256;

/// Reads one part on the owner's own connection, and holds it to the usual frame.
async fn usual_part(
    client: &mut Client<impl Codec>,
    host: &Host,
    from_node: Option<u64>,
) -> AgentSnapshotResult {
    let answer = within(
        "the worker's answer",
        client.request(Method::AgentSnapshot, &params(host, from_node)),
    )
    .await
    .expect("the worker answers")
    .expect("the snapshot is served");
    fits(&answer, USUAL_FRAME);
    answer.to_typed().expect("the snapshot decodes")
}

/// Records `count` entries of `big`.
fn converse_big(host: &Host, count: usize) -> Vec<String> {
    let said: Vec<String> = (1..=count).map(big).collect();
    let timed: Vec<(&str, u64)> = said
        .iter()
        .zip(1_000_u64..)
        .map(|(text, at)| (text.as_str(), at))
        .collect();
    converse(host, &timed);
    said
}

/// KR-REQ-08.72: one snapshot's parts together carry at most section 8's 16 MiB, not 16 MiB each.
///
/// Three hundred entries of the longest text an entry keeps are read on a connection whose frame
/// carries about fifteen of them at a time. The parts of the first snapshot carry as many as the
/// total holds, and the part that would have passed the total ends with a continuation that names
/// it, which is what section 8 asks of a limit that is passed. Asked from there, the rest is a
/// snapshot of its own, and a reader that follows both reads every entry once, in the order it
/// was said.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_snapshot_whose_parts_pass_the_total_is_cut_at_it() {
    let host = host().await;
    let said = converse_big(&host, 300);
    let total = kr_protocol::semantic::MAX_SEMANTIC_SNAPSHOT_BYTES;

    let mut reader = owner(&host, ReceiveLimits::default()).await;
    let mut first = Vec::new();
    let mut from = None;
    let resume_at = loop {
        let part = usual_part(&mut reader, &host, from).await;
        first.extend(part.entries.iter().map(|entry| entry.text.clone()));
        let carried: usize = first.iter().map(String::len).sum();
        assert!(
            u64::try_from(carried).expect("a length") <= total,
            "the parts of one snapshot carried {carried} bytes of text, and section 8's total is \
             {total}"
        );
        let continuation = part
            .continuation
            .0
            .expect("a history larger than the total continues past the first snapshot");
        if continuation.limit_value.get() == total {
            break continuation.from_node.get();
        }
        from = Some(continuation.from_node.get());
    };
    assert!(
        FIRST_SNAPSHOT_HOLDS.contains(&first.len()),
        "the first snapshot carries {} entries",
        first.len()
    );
    assert_eq!(
        first,
        said[..first.len()],
        "the first snapshot carries the first of them, whole"
    );
    let carried = first.len();

    let mut rest = Vec::new();
    let mut from = Some(resume_at);
    while let Some(node) = from {
        let part = usual_part(&mut reader, &host, Some(node)).await;
        rest.extend(part.entries.iter().map(|entry| entry.text.clone()));
        from = part
            .continuation
            .as_ref()
            .map(|continuation| continuation.from_node.get());
        assert!(
            from.is_none_or(|next| next > node),
            "the part that started at {node} continues at {from:?}, which is no further on"
        );
    }
    assert_eq!(
        rest,
        said[carried..],
        "and asked from there, the rest, whole"
    );
}

/// KR-REQ-23.39, the control: a snapshot whose parts together stay under the total is read as it
/// always was, every part cut to the frame and none naming the total.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_snapshot_under_the_total_is_read_in_parts_that_never_name_it() {
    let host = host().await;
    let said = converse_big(&host, 200);
    let total = kr_protocol::semantic::MAX_SEMANTIC_SNAPSHOT_BYTES;

    let mut reader = owner(&host, ReceiveLimits::default()).await;
    let mut read = Vec::new();
    let mut from = None;
    loop {
        let part = usual_part(&mut reader, &host, from).await;
        read.extend(part.entries.iter().map(|entry| entry.text.clone()));
        let Some(continuation) = part.continuation.as_ref() else {
            break;
        };
        assert!(
            continuation.limit_value.get() < total,
            "a part of a snapshot under the total is cut by the frame, not by the total"
        );
        from = Some(continuation.from_node.get());
    }
    assert_eq!(read, said, "every entry once, in the order it was said");
}

/// Another paired device, under a grant of its own.
fn second_device() -> ActorEnvelope {
    ActorEnvelope {
        actor_id: ActorId::new("device:another-test-phone").expect("an actor"),
        device_id: Nullable::some(DeviceId::new(Uuid::from_bytes([19; 16]))),
        grant_id: Nullable::some(GrantId::new(Uuid::from_bytes([18; 16]))),
        ..device()
    }
}

/// Forwards one device's read of a part as the daemon does, and holds the answer to the usual
/// frame.
async fn forwarded_part(
    daemon: &mut Client<impl Codec>,
    host: &Host,
    actor: &ActorEnvelope,
    from_node: Option<u64>,
    request_id: u64,
) -> AgentSnapshotResult {
    let read = ControlFrame::ForwardedRead(Box::new(ForwardedRequest {
        request: Request {
            request_id: RequestId::new(request_id),
            method: Method::AgentSnapshot.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(&params(host, from_node)).expect("encodes"),
        },
        authority_deadline_boot_ms: Nullable::some(U64::new(
            kr_ipc::clock::boot_elapsed_ms() + 30_000,
        )),
        actor: actor.clone(),
        history: Some(reaching_back_to(0)),
        items_readable: false,
        file_items_readable: false,
    }));
    let outcome = within("the worker's answer", async {
        daemon.send(&read).await.expect("writes the read");
        loop {
            match daemon.recv().await.expect("the worker answers") {
                ControlFrame::Response(response) => return response.outcome,
                ControlFrame::Notification(_) | ControlFrame::Event(_) => {}
                other => panic!("the worker answered {other:?}"),
            }
        }
    })
    .await;
    let Outcome::Ok(answer) = outcome else {
        panic!("the device reads the snapshot: {outcome:?}");
    };
    fits(&answer, USUAL_FRAME);
    answer.to_typed().expect("the snapshot decodes")
}

/// KR-REQ-08.72: the daemon's one connection carries many readers' reads, and each reader's
/// snapshot spends a total of its own. Two devices read the same history part by part, in turns,
/// on that connection, and each one's first snapshot carries as many entries as the total holds
/// and ends at it, as one reader's alone does: neither reader's parts are paid for out of the other's
/// total, and neither begins its snapshot again because the other read in between.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_readers_on_one_connection_each_spend_a_total_of_their_own() {
    let host = host().await;
    let said = converse_big(&host, 300);
    let total = kr_protocol::semantic::MAX_SEMANTIC_SNAPSHOT_BYTES;
    let readers = [device(), second_device()];

    let mut daemon = daemon(&host, ReceiveLimits::default()).await;
    let mut read: [Vec<String>; 2] = [Vec::new(), Vec::new()];
    let mut from: [Option<u64>; 2] = [None, None];
    let mut ended: [bool; 2] = [false, false];
    let mut request_id = 100;
    while ended.iter().any(|done| !done) {
        for (index, reader) in readers.iter().enumerate() {
            if ended[index] {
                continue;
            }
            request_id += 1;
            let part = forwarded_part(&mut daemon, &host, reader, from[index], request_id).await;
            read[index].extend(part.entries.iter().map(|entry| entry.text.clone()));
            let continuation = part
                .continuation
                .0
                .expect("a history larger than the total continues past the first snapshot");
            if continuation.limit_value.get() == total {
                ended[index] = true;
            } else {
                from[index] = Some(continuation.from_node.get());
            }
            assert!(
                read[index].len() <= *FIRST_SNAPSHOT_HOLDS.end(),
                "reader {index} read {} entries in one snapshot",
                read[index].len()
            );
        }
    }
    for (index, entries) in read.iter().enumerate() {
        assert!(
            FIRST_SNAPSHOT_HOLDS.contains(&entries.len()),
            "reader {index}'s first snapshot carries {} entries",
            entries.len()
        );
        assert_eq!(
            entries,
            &said[..entries.len()],
            "reader {index}'s first snapshot carries the first of them"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unexplained_release_withholds_retained_agent_text() {
    let host = host().await;
    converse(&host, &[("earlier text", 1000)]);
    let mut reader = owner(&host, smallest()).await;
    let first = part(&mut reader, &host, None).await;
    assert_eq!(first.entries[0].text, "earlier text");
    host.service
        .runtime()
        .session()
        .disable_privacy(kr_worker::privacy::PrivacyGeneration::new(2))
        .expect_err("unexplained release");
    let error = within(
        "the refusal",
        reader.request(Method::AgentSnapshot, &params(&host, None)),
    )
    .await
    .expect("the worker answers")
    .expect_err("unresolved agent text visible");
    assert_eq!(
        error.code,
        kr_protocol::error::ErrorCode::StorageUnavailable
    );
}

fn name_and_command(host: &Host, command: &str) {
    let mut session = host.service.runtime().session();
    session.set_application(Some("private-script.py".to_owned()));
    session.feed_command_block(kr_protocol::root::RootCommandBlockParams {
        session_id: host.session_id,
        prompt_generation: kr_protocol::root::PromptGeneration::new(1),
        command: command.to_owned(),
        started_at_ms: kr_ipc::now_ms(),
        duration_ms: Nullable::null(),
        exit_status: Nullable::null(),
        cwd: "/work".to_owned(),
        cwd_revision: kr_protocol::root::CwdRevision::new(1),
    });
}

fn change_privacy(host: &Host, resume: bool) {
    use kr_worker::privacy::PrivacyGeneration;
    let mut semantic =
        kr_worker::broker::semantic::SemanticPrivacy::over(Arc::clone(host.service.broker()));
    let mut session = host.service.runtime().session();
    session
        .enable_privacy(PrivacyGeneration::new(1), &mut [&mut semantic])
        .expect("enable");
    if resume {
        session
            .disable_privacy(PrivacyGeneration::new(2))
            .expect("disable");
    }
    assert_eq!(session.privacy().is_enabled(), !resume);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delayed_session_read_withholds_the_old_name_and_command() {
    use kr_protocol::session::{SessionReadParams, SessionReadResult};
    for resume in [false, true] {
        let host = host().await;
        let mut client = owner(&host, ReceiveLimits::default()).await;
        name_and_command(&host, "private command");
        let params = SessionReadParams {
            session_id: host.session_id,
        };
        let original: SessionReadResult =
            within("control", client.request(Method::SessionRead, &params))
                .await
                .expect("connected")
                .expect("read")
                .to_typed()
                .expect("typed");
        assert_eq!(
            original.session.application.as_deref(),
            Some("private-script.py")
        );
        assert_eq!(
            original
                .last_command_block
                .as_ref()
                .expect("command")
                .command,
            "private command"
        );
        let (arrived, go) = host.service.stall_read_reply();
        let (answer, ()) = tokio::join!(
            within("read", client.request(Method::SessionRead, &params)),
            async {
                within("ready", arrived).await.expect("armed");
                change_privacy(&host, resume);
                go.send(()).expect("resume");
            }
        );
        let held: SessionReadResult = answer
            .expect("connected")
            .expect("metadata")
            .to_typed()
            .expect("typed");
        assert_eq!(held.session.session_id, host.session_id);
        assert_eq!(held.endpoint, original.endpoint);
        assert!(
            held.session.application.is_none(),
            "stale application reached the local caller"
        );
        assert!(
            held.last_command_block.0.is_none(),
            "stale command reached the local caller"
        );
        host.service
            .runtime()
            .session()
            .set_application(Some("editor".to_owned()));
        let fresh: SessionReadResult =
            within("fresh read", client.request(Method::SessionRead, &params))
                .await
                .expect("connected")
                .expect("metadata")
                .to_typed()
                .expect("typed");
        assert_eq!(fresh.session.application.as_deref(), Some("editor"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delayed_snapshot_withholds_the_entries_and_continuation() {
    for resume in [false, true] {
        let host = host().await;
        let _entries = converse_big(&host, 3);
        let mut client = owner(&host, smallest()).await;
        let first = part(&mut client, &host, None).await;
        assert!(!first.entries.is_empty() && first.continuation.is_present());
        let request = params(&host, None);
        let (arrived, go) = host.service.stall_read_reply();
        let (answer, ()) = tokio::join!(
            within("snapshot", client.request(Method::AgentSnapshot, &request)),
            async {
                within("ready", arrived).await.expect("armed");
                change_privacy(&host, resume);
                go.send(()).expect("resume");
            }
        );
        let answer = answer.expect("connection survives");
        assert!(
            matches!(answer,Err(ref error) if error.code==kr_protocol::error::ErrorCode::StorageUnavailable),
            "stale semantic snapshot reached the local caller"
        );
    }
}

#[cfg(unix)]
async fn interrupted_reply(method: Method, resume: bool) -> kr_ipc::Result<ControlFrame> {
    let host = serving(Some(2048)).await;
    let mut client = owner(&host, ReceiveLimits::default()).await;
    let data = if method == Method::SessionRead {
        name_and_command(&host, &"command ".repeat(8192));
        ParamsValue::from_typed(&kr_protocol::session::SessionReadParams {
            session_id: host.session_id,
        })
        .expect("session params")
    } else {
        let _entries = converse_big(&host, 3);
        ParamsValue::from_typed(&params(&host, None)).expect("snapshot params")
    };
    let request = ControlFrame::Request(Request {
        request_id: RequestId::new(7),
        method: method.into(),
        method_version: MethodVersion::V1,
        params: data,
    });
    within("request", client.send(&request))
        .await
        .expect("send");
    within("partial frame", async {
        while !host.service.partial_local_frame() {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    })
    .await;
    change_privacy(&host, resume);
    within("remainder", client.recv()).await
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_partial_session_read_stops_when_privacy_changes() {
    for resume in [false, true] {
        let reply = interrupted_reply(Method::SessionRead, resume).await;
        assert!(
            matches!(reply, Err(kr_ipc::IpcError::TruncatedFrame { .. })),
            "the stale session frame continued"
        );
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_partial_agent_snapshot_stops_when_privacy_changes() {
    for resume in [false, true] {
        let reply = interrupted_reply(Method::AgentSnapshot, resume).await;
        assert!(
            matches!(reply, Err(kr_ipc::IpcError::TruncatedFrame { .. })),
            "the stale snapshot frame continued"
        );
    }
}

async fn privacy_notice(
    host: &Host,
    authority: &mut BoundLink,
    generation: u64,
    enabled: bool,
) -> bool {
    within("privacy decision", async {
        authority
            .send(&ControlFrame::PrivacyGeneration(
                kr_protocol::privacy::PrivacyGenerationNotice {
                    environment_id: host._temp.environment_id(),
                    generation: U64::new(generation),
                    enabled,
                },
            ))
            .await
            .expect("send");
        for _ in 0..32 {
            match authority.recv().await.expect("response") {
                ControlFrame::PrivacyGenerationAck(ack) => {
                    assert_eq!(ack.generation.get(), generation);
                    return true;
                }
                ControlFrame::Response(response)
                    if matches!(response.outcome, Outcome::Error(_)) =>
                {
                    return false;
                }
                ControlFrame::Notification(_) | ControlFrame::Event(_) => {}
                _ => panic!("unexpected response"),
            }
        }
        panic!("no privacy decision")
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_observation_cannot_erase_or_publish_a_disputed_log() {
    for activate in [false, true] {
        let host = host().await;
        let mut authority = daemon(&host, smallest()).await;
        assert!(privacy_notice(&host, &mut authority, 3, true).await);
        assert!(privacy_notice(&host, &mut authority, 4, false).await);
        converse(&host, &[("public", 1000)]);
        let mut reader = owner(&host, smallest()).await;
        assert_eq!(
            part(&mut reader, &host, None).await.entries[0].text,
            "public"
        );
        assert!(!privacy_notice(&host, &mut authority, 6, false).await);
        converse(&host, &[("late", 1001)]);
        let refusal = within(
            "disputed read",
            reader.request(Method::AgentSnapshot, &params(&host, None)),
        )
        .await
        .expect("answer")
        .expect_err("read disputed history");
        assert_eq!(
            refusal.code,
            kr_protocol::error::ErrorCode::StorageUnavailable
        );
        if activate {
            assert!(privacy_notice(&host, &mut authority, 7, true).await);
            assert!(privacy_notice(&host, &mut authority, 8, false).await);
            converse(&host, &[("fresh", 1002)]);
            let page = part(&mut reader, &host, None).await;
            assert_eq!(page.entries.len(), 1);
            assert_eq!(page.entries[0].text, "fresh");
            assert!(page.history_gap);
        } else {
            assert_eq!(
                host.service.broker().discard_semantic_history().entries,
                1,
                "late observation erased the disputed log"
            );
        }
        let runtime = host.service.runtime();
        let (_, gate) = runtime.close(kr_protocol::session::ClosureReason::CloseRequested);
        gate.release();
        within("close after the privacy decision", runtime.wait_closed()).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_public_session_can_serve_a_genuinely_empty_agent_page() {
    let host = host().await;
    let mut reader = owner(&host, smallest()).await;
    let page = part(&mut reader, &host, None).await;
    assert!(page.entries.is_empty() && page.continuation.0.is_none());
    assert!(!page.history_gap);
    assert_eq!(page.withheld_entries.get(), 0);
    let runtime = host.service.runtime();
    let (_, gate) = runtime.close(kr_protocol::session::ClosureReason::CloseRequested);
    gate.release();
    within("close after empty snapshot", runtime.wait_closed()).await;
}

#[path = "agent_snapshot_pages/retained.rs"]
mod retained;
