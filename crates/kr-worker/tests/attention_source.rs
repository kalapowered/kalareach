//! One session's attention sources, read by the control daemon over its attention connection.
//!
//! The environment's attention store is the daemon's; a session's question ledger and host events
//! stay in the session's journal. What is proved here is the session's side: the pages and their
//! heads, the request a worker holds until something is committed, the connection nothing else
//! may use, which text is served under privacy mode, and the fingerprints that keep an item's
//! identity whether or not its text is.

#[path = "attention_source/pin.rs"]
mod pin;
#[path = "common/shutdown.rs"]
mod shutdown;

use std::sync::Arc;
use std::time::Duration;

use kr_ipc::client::{BoundLink, Client, Codec, LocalClient};
use kr_ipc::endpoint::Listener;
use kr_ipc::verify::{ControllerIdentity, WorkerIdentity};
use kr_protocol::attention::{
    AttentionBarrier, AttentionRecordRef, AttentionSource, AttentionSourcePage,
    AttentionSourcesRequest, AttentionTextAnswer, AttentionTextRequest,
};
use kr_protocol::envelope::{ControlFrame, Outcome, ParamsValue, Request};
use kr_protocol::error::ErrorCode;
use kr_protocol::hello::PROTOCOL_VERSION;
use kr_protocol::identity::{DesktopBinding, WorkerProfile};
use kr_protocol::ids::{
    ActorId, BuildId, ConnectionId, ControllerGeneration, RequestId, SessionEpoch, SessionId,
};
use kr_protocol::local::{ControllerConnectionRole, LocalClientKind};
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::receipt::ReceiptState;
use kr_protocol::scalars::{Digest256, Nullable, SecretBytes32, TimestampMs, U64};
use kr_protocol::session::{Dimensions, DisplayNumber, ShellMode};
use kr_worker::journal::{Journal, Submission};
use kr_worker::runtime::SessionRuntime;
use kr_worker::service::{ServiceBinding, WorkerService};
use kr_worker::session::{Session, SessionConfig};

// ---------------------------------------------------------------------------------------------
// The harness
// ---------------------------------------------------------------------------------------------

/// A case that uses this runs on the multi-thread runtime: the drop of the fixture waits, in the
/// removal of its directory, for the tasks it cancelled to go, and a runtime with one thread
/// would never run them. One case stays on a runtime of one thread, because it needs the
/// runtime to run nothing else while it waits, and its removal of the directory is refused.
struct Host {
    service: Arc<WorkerService>,
    session_id: SessionId,
    journal_path: std::path::PathBuf,
    endpoint: kr_ipc::paths::Endpoint,
    controller: Arc<ControllerIdentity>,
    boot: kr_protocol::identity::BootIdentity,
    // Ends the serving task when the fixture is dropped, whether or not a case closed it.
    serving: Option<kr_ipc::testing::Serving>,
    // Declared last: the directory is removed after every field above has let go of its files.
    _temp: kr_ipc::testing::TempHost,
}

impl Host {
    fn close_after_pin(&mut self) -> Option<shutdown::Shutdown> {
        // Keep the Windows job's existing ownership of the shell.
        cfg!(unix).then(|| {
            shutdown::Shutdown::new(&self._temp, self.service.runtime(), self.serving.take())
        })
    }
}

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

async fn host() -> Host {
    host_with(true).await
}

/// A session and its worker, with a journal or, when `journal` is false, with none.
async fn host_with(journal: bool) -> Host {
    host_with_reader(journal, journal).await
}

async fn host_with_reader(journal: bool, reader: bool) -> Host {
    host_in(journal, reader, ShellMode::NativeCompat).await
}

#[allow(clippy::too_many_lines)]
async fn host_in(journal: bool, reader: bool, mode: ShellMode) -> Host {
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
    let journal_path = environment.journal_database(session_id);
    if let Some(parent) = journal_path.parent() {
        std::fs::create_dir_all(parent).expect("the journal directory");
    }
    let config = SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id,
        display_number: DisplayNumber::new(1),
        shell: kr_worker::testing::posix_script("sleep 30"),
        shell_mode: mode,
        worker_profile: WorkerProfile::HeadlessUser,
        desktop: DesktopBinding::none(),
        dimensions: Dimensions::new(80, 24),
        journal_path: journal.then(|| journal_path.clone()),
        spool_directory: Some(environment.session_spool(session_id)),
        worker_endpoint: None,
        send_queue_bytes: 1024 * 1024,
        resident_bytes: 64 * 1024,
        time: kr_worker::action::time::TimeSources::system(),
        launch_profile: kr_protocol::session::LaunchProfile::default(),
    };
    let mut session = Session::open(config).expect("opens the session");
    session.launch().expect("launches the shell");
    if mode == ShellMode::Managed {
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
                journal_path: reader.then(|| journal_path.clone()),
                build_id: build(),
            },
        )
        .expect("a worker service"),
    );
    let serving = kr_ipc::testing::Serving::spawn(Arc::clone(&service).serve(listener));
    Host {
        serving: Some(serving),
        _temp: temp,
        service,
        session_id,
        journal_path,
        endpoint,
        controller,
        boot,
    }
}

/// The daemon's end of a connection to the worker, as these tests play it.
///
/// Like the daemon, it records the greatest privacy generation the worker states, pages and
/// answers with, and [`page`] and [`text`] name it on the requests they send.
struct Link<C: Codec = kr_ipc::client::Bound> {
    client: Client<C>,
    recorded: Option<u64>,
    /// The worker's statements of its privacy fence, in the order they arrived.
    statements: Vec<AttentionBarrier>,
}

impl<C: Codec> Link<C> {
    const fn of(client: Client<C>) -> Self {
        Self {
            client,
            recorded: None,
            statements: Vec::new(),
        }
    }

    fn note(&mut self, generation: Nullable<U64>) {
        self.recorded = self.recorded.max(generation.0.map(U64::get));
    }

    /// The recorded generation, as a request names it.
    fn named(&self) -> Nullable<U64> {
        Nullable(self.recorded.map(U64::new))
    }

    /// Reads frames until the next statement of the worker's fence, failing past `bound`.
    async fn statement(&mut self, bound: Duration) -> AttentionBarrier {
        tokio::time::timeout(bound, async {
            loop {
                match self.client.recv().await.expect("the worker answers") {
                    ControlFrame::AttentionBarrier(statement) => {
                        self.note(statement.generation);
                        self.statements.push(statement.clone());
                        return statement;
                    }
                    ControlFrame::Notification(_) | ControlFrame::Event(_) => {}
                    other => panic!("expected a statement, got {other:?}"),
                }
            }
        })
        .await
        .expect("the worker states its fence in time")
    }

    /// Acknowledges a statement, as the daemon does once it has applied one.
    async fn acknowledge(&mut self, statement: &AttentionBarrier) {
        self.client
            .send(&ControlFrame::AttentionBarrierAcknowledged(
                kr_protocol::attention::AttentionBarrierAcknowledged {
                    request_id: statement.request_id,
                    sequence: statement.sequence,
                },
            ))
            .await
            .expect("acknowledges");
    }
}

impl<C: Codec> std::ops::Deref for Link<C> {
    type Target = Client<C>;

    fn deref(&self) -> &Client<C> {
        &self.client
    }
}

impl<C: Codec> std::ops::DerefMut for Link<C> {
    fn deref_mut(&mut self) -> &mut Client<C> {
        &mut self.client
    }
}

/// A connection of the daemon's, declared for `role` and speaking for generation one.
async fn daemon(host: &Host, role: ControllerConnectionRole) -> Link {
    daemon_receiving(host, role, kr_protocol::hello::ReceiveLimits::default()).await
}

/// The same, saying it can receive `limits`.
///
/// An attention connection's first frame after the acceptance is the worker's statement of its
/// fence, which is read here as the daemon reads it before anything the connection carries.
async fn daemon_receiving(
    host: &Host,
    role: ControllerConnectionRole,
    limits: kr_protocol::hello::ReceiveLimits,
) -> Link {
    let mut client = BoundLink::connect_receiving(&host.endpoint, build(), limits)
        .await
        .expect("connects");
    client
        .send(&ControlFrame::ControllerRole(role))
        .await
        .expect("declares the role");
    match client.recv().await.expect("the worker answers") {
        ControlFrame::ControllerRole(declared) => assert_eq!(declared, role),
        other => panic!("the worker answered {other:?}"),
    }
    let identity = Arc::clone(&host.controller);
    let boot = host.boot.clone();
    client
        .present_generation(move |nonce| {
            identity
                .generation_token(ControllerGeneration::new(1), &boot, nonce)
                .map_err(kr_ipc::IpcError::from)
        })
        .await
        .expect("the worker accepts the generation");
    let mut link = Link::of(client);
    if role == ControllerConnectionRole::Attention {
        let _ = link.statement(Duration::from_secs(5)).await;
    }
    link
}

fn sources(questions_after: u64, host_events_after: u64, wait_ms: u64) -> AttentionSourcesRequest {
    AttentionSourcesRequest {
        request_id: RequestId::new(21),
        questions_after: U64::new(questions_after),
        approvals_after: U64::ZERO,
        host_events_after: U64::new(host_events_after),
        receipts_after: U64::new(0),
        max_records: U64::new(64),
        wait_ms: U64::new(wait_ms),
        fingerprint_key: SecretBytes32::from_bytes([9; 32]),
        // The generation a session starts at; [`page`] names what the link has recorded instead.
        recorded_generation: Nullable::some(U64::ZERO),
        item_forms: false,
    }
}

fn texts(records: &[(AttentionSource, u64)]) -> AttentionTextRequest {
    AttentionTextRequest {
        request_id: RequestId::new(22),
        records: records
            .iter()
            .map(|(source, sequence)| AttentionRecordRef {
                source: *source,
                sequence: U64::new(*sequence),
            })
            .collect(),
        // The generation a session starts at; [`text`] names what the link has recorded instead.
        recorded_generation: Nullable::some(U64::ZERO),
    }
}

/// What came back for one attention request.
#[derive(Debug)]
enum Answer {
    Page(Box<AttentionSourcePage>),
    Texts(Box<AttentionTextAnswer>),
    Refused(RequestId, ErrorCode),
}

async fn next_answer(link: &mut Link<impl Codec>) -> Answer {
    loop {
        match link.client.recv().await.expect("the worker answers") {
            ControlFrame::AttentionBarrier(statement) => {
                link.note(statement.generation);
                link.statements.push(statement);
            }
            ControlFrame::AttentionSourcePage(page) => {
                link.note(page.privacy_generation);
                return Answer::Page(page);
            }
            ControlFrame::AttentionTextAnswer(answer) => {
                link.note(answer.privacy_generation);
                return Answer::Texts(answer);
            }
            ControlFrame::Response(response) => match response.outcome {
                Outcome::Error(error) => {
                    return Answer::Refused(response.request_id, error.code);
                }
                other => panic!("the worker answered {other:?}"),
            },
            ControlFrame::Notification(_) | ControlFrame::Event(_) => {}
            other => panic!("the worker answered {other:?}"),
        }
    }
}

async fn page(
    link: &mut Link<impl Codec>,
    request: AttentionSourcesRequest,
) -> AttentionSourcePage {
    let request = AttentionSourcesRequest {
        recorded_generation: link.named(),
        ..request
    };
    link.send(&ControlFrame::AttentionSources(request))
        .await
        .expect("writes the request");
    match next_answer(link).await {
        Answer::Page(page) => *page,
        other => panic!("expected a page, got {other:?}"),
    }
}

async fn text(link: &mut Link<impl Codec>, request: AttentionTextRequest) -> AttentionTextAnswer {
    let request = AttentionTextRequest {
        recorded_generation: link.named(),
        ..request
    };
    link.send(&ControlFrame::AttentionText(request))
        .await
        .expect("writes the request");
    match next_answer(link).await {
        Answer::Texts(answer) => *answer,
        other => panic!("expected text, got {other:?}"),
    }
}

fn verified_source() -> kr_worker::questions::VerifiedSource {
    kr_worker::questions::VerifiedSource {
        process: kr_ipc::identity::current_process_start_identity().expect("a process identity"),
        executable: Some("/bin/agent".to_owned()),
        session_member: true,
        ancestry: true,
        launch_channel: true,
        connection_id: ConnectionId::new(kr_ipc::new_uuid()),
    }
}

fn now() -> kr_worker::questions::Now {
    kr_worker::questions::Now {
        utc_ms: kr_ipc::now_ms(),
        boot_ms: kr_ipc::clock::boot_elapsed_ms(),
    }
}

fn ask(host: &Host, request: &str, question: &str) -> kr_protocol::question::Question {
    host.service
        .questions()
        .create(
            &verified_source(),
            &kr_protocol::question::QuestionCreateParams {
                session_id: host.session_id,
                request_id: request.to_owned(),
                agent_name: Nullable::some("an agent".to_owned()),
                context: "two ways to do it".to_owned(),
                question: question.to_owned(),
                kind: kr_protocol::question::QuestionKind::Confirm,
                choices: Vec::new(),
                requested_expiry_ms: Nullable::null(),
                wait_ms: Nullable::null(),
            },
            now(),
            kr_worker::testing::order_stamp(0),
        )
        .expect("a verified source creates a question")
        .0
        .question
}

/// Withdraws a question from the answering surface, which records a transition carrying it.
fn cancel(host: &Host, question: &kr_protocol::question::Question) {
    host.service
        .questions()
        .cancel(
            &kr_protocol::question::QuestionCancelParams {
                session_id: host.session_id,
                question_id: question.question_id,
                expected_revision: question.revision,
            },
            now(),
        )
        .expect("the question is withdrawn");
}

/// Records a notification the session printed with no attachment to send it to.
fn notify(host: &Host, body: &str) {
    let mut session = host.service.runtime().session();
    session
        .journal_mut()
        .expect("the harness journals its session")
        .record_host_events(
            [&kr_term::sideeffect::SideEffect {
                kind: kr_term::sideeffect::SideEffectKind::Notification {
                    title: None,
                    body: body.to_owned(),
                    id: None,
                    urgency: kr_term::sideeffect::NotificationUrgency::Normal,
                    display: kr_term::sideeffect::NotificationDisplay::Always,
                },
                destination: kr_term::sideeffect::SideEffectDestination::HostEvent,
                at: 0,
            }],
            kr_ipc::now_ms(),
        )
        .expect("the journal records it");
}

/// What the journal records a notification as: its urgency, then what it said.
fn said(body: &str) -> String {
    format!("Normal: {body}")
}

/// Enables privacy mode at the generation after the one in force, as the environment's record
/// would name it.
fn enable_privacy(host: &Host) {
    let mut session = host.service.runtime().session();
    let next = session.privacy().generation().next();
    session
        .enable_privacy(next, &mut [])
        .expect("privacy mode is enabled");
}

/// Disables privacy mode at the generation after the one in force, as the environment's record
/// would name it.
fn disable_privacy(host: &Host) {
    let mut session = host.service.runtime().session();
    let next = session.privacy().generation().next();
    session
        .disable_privacy(next)
        .expect("privacy mode is disabled");
}

fn question_texts(page: &AttentionSourcePage) -> Vec<Option<String>> {
    page.questions
        .records
        .iter()
        .map(|record| record.text.0.clone())
        .collect()
}

fn host_texts(page: &AttentionSourcePage) -> Vec<Option<String>> {
    page.host_events
        .records
        .iter()
        .map(|record| record.text.0.clone())
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Pages and heads
// ---------------------------------------------------------------------------------------------

/// KR-REQ-18.01 and KR-REQ-25.03: a page carries each source's records after the cursor it names,
/// up to that source's head, with the text the session serves and a fingerprint for each
/// notification; a page that stops short says so by its head.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_carries_each_source_after_its_cursor_up_to_its_head() {
    let host = host().await;
    ask(&host, "r-1", "which branch?");
    ask(&host, "r-2", "deploy now?");
    notify(&host, "the build finished");
    notify(&host, "the tests passed");
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;

    let before = kr_ipc::clock::boot_elapsed_ms();
    let first = page(&mut link, sources(0, 0, 0)).await;
    assert_eq!(first.request_id, RequestId::new(21));
    assert!(first.built_at_boot_ms.get() >= before);
    assert_eq!(first.questions.head, U64::new(2));
    assert_eq!(
        question_texts(&first),
        vec![
            Some("which branch?".to_owned()),
            Some("deploy now?".to_owned())
        ]
    );
    assert!(first.questions.records.iter().all(|record| record.verified));
    assert_eq!(first.host_events.head, U64::new(2));
    assert_eq!(
        host_texts(&first),
        vec![
            Some(said("the build finished")),
            Some(said("the tests passed"))
        ]
    );
    assert!(
        first
            .host_events
            .records
            .iter()
            .all(|record| record.notification && record.fingerprint.is_present())
    );
    assert_eq!(first.privacy_generation, Nullable::some(U64::new(0)));

    // From the heads, nothing more, and the heads are where they were.
    let rest = page(&mut link, sources(2, 2, 0)).await;
    assert!(rest.questions.records.is_empty() && rest.host_events.records.is_empty());
    assert_eq!(
        (rest.questions.head, rest.host_events.head),
        (U64::new(2), U64::new(2))
    );

    // A page that stops short of a head is one the daemon reads again at once.
    let short = page(
        &mut link,
        AttentionSourcesRequest {
            max_records: U64::new(1),
            ..sources(0, 0, 0)
        },
    )
    .await;
    assert_eq!(short.questions.records.len(), 1);
    assert_eq!(short.questions.records[0].sequence, U64::new(1));
    assert!(short.questions.records[0].sequence < short.questions.head);
}

/// KR-REQ-24.20: a store that refuses the acknowledgement does not fail the request. The page
/// answers with the other sources as read and no receipts slice, the journal is neither faulted
/// nor given a gap, and the next request tries the write again and gets the slice.
#[tokio::test]
async fn a_failed_acknowledgement_gives_a_page_without_receipts_and_the_next_request_tries_again() {
    let host = host().await;
    ask(&host, "r-1", "which branch?");
    notify(&host, "the build finished");
    let health = Arc::clone(
        host.service
            .runtime()
            .session()
            .journal_mut()
            .expect("the session has a journal")
            .health(),
    );
    let opened = health.faults_opened();
    // One row in the receipt outbox for the request to name, and a store that refuses to record
    // the position the consumer has reached.
    let store = rusqlite::Connection::open(&host.journal_path).expect("opens the journal");
    store
        .execute_batch(
            "INSERT INTO outbox (event_id, stream, source, actor_id, action_id, subject_revision,
                                 content, detail, recorded_at_ms)
             VALUES (randomblob(16), 'receipts', 'receipts', 'local:0', randomblob(16), 1,
                     'metadata', 'accepted', 1000);
             CREATE TRIGGER refuse_the_cursor BEFORE INSERT ON outbox_cursors
             BEGIN SELECT RAISE(ABORT, 'this store refused the cursor'); END;
             CREATE TRIGGER refuse_the_cursor_again BEFORE UPDATE ON outbox_cursors
             BEGIN SELECT RAISE(ABORT, 'this store refused the cursor'); END;",
        )
        .expect("the store will refuse the cursor");
    let head: i64 = store
        .query_row(
            "SELECT seq FROM sqlite_sequence WHERE name = 'outbox'",
            [],
            |row| row.get(0),
        )
        .expect("the outbox has a head");
    let head = u64::try_from(head).expect("a head is not negative");
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let request = || AttentionSourcesRequest {
        receipts_after: U64::new(head),
        ..sources(0, 0, 0)
    };

    let refused = page(&mut link, request()).await;
    assert!(
        refused.receipts.0.is_none(),
        "no slice is answered for a cursor the journal could not record"
    );
    assert_eq!(
        question_texts(&refused).len(),
        1,
        "the question is delivered"
    );
    assert_eq!(host_texts(&refused).len(), 1, "the host event is delivered");
    assert_eq!(health.faults_opened(), opened, "no fault is noted");
    assert!(health.is_healthy());
    let gaps: i64 = store
        .query_row("SELECT COUNT(*) FROM journal_gaps", [], |row| row.get(0))
        .expect("counts");
    assert_eq!(gaps, 0, "and no gap is written");

    store
        .execute_batch("DROP TRIGGER refuse_the_cursor; DROP TRIGGER refuse_the_cursor_again;")
        .expect("the store takes the cursor now");
    let again = page(&mut link, request()).await;
    let slice = again.receipts.0.expect("the slice returns");
    assert_eq!((slice.head.get(), slice.recorded.get()), (head, head));
    assert_eq!(health.faults_opened(), opened);
}

/// KR-REQ-24.20, regression cover: the acknowledgement is made by the page's own task, off the
/// connection's dispatch path, so a wait for the session's lock does not stop a text request on
/// the same connection. Maintenance holds that lock while it prunes, and here its prune is stopped
/// at the commit.
#[tokio::test(flavor = "multi_thread")]
async fn a_text_request_is_answered_while_the_acknowledgement_waits_for_the_session() {
    let host = host().await;
    ask(&host, "r-1", "which branch?");
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let first = page(&mut link, sources(0, 0, 0)).await;
    let record = first.questions.records[0].sequence.get();

    let (reached, release) = {
        let mut session = host.service.runtime().session();
        session
            .journal_mut()
            .expect("the session has a journal")
            .stall_next_prune()
    };
    let service = Arc::clone(&host.service);
    let pass = tokio::task::spawn_blocking(move || service.maintain_now());
    tokio::time::timeout(Duration::from_secs(30), reached)
        .await
        .expect("the prune reaches its commit")
        .expect("the stop fires");

    let request = AttentionSourcesRequest {
        recorded_generation: link.named(),
        ..sources(0, 0, 0)
    };
    link.send(&ControlFrame::AttentionSources(request))
        .await
        .expect("writes the page request");
    let answered = tokio::time::timeout(
        Duration::from_secs(20),
        text(&mut link, texts(&[(AttentionSource::Questions, record)])),
    )
    .await
    .expect("the text request is answered while the page waits for the session");
    assert_eq!(answered.texts.len(), 1);

    release.send(()).expect("lets the prune go");
    pass.await.expect("maintenance ends");
    match within(&mut link, Duration::from_secs(20)).await {
        Answer::Page(page) => assert!(page.receipts.0.is_some(), "the page follows"),
        other => panic!("expected the page, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------------------------
// The held request
// ---------------------------------------------------------------------------------------------

/// Waits for the next answer on the link, failing if it takes longer than `within`.
async fn within(link: &mut Link, bound: Duration) -> Answer {
    tokio::time::timeout(bound, next_answer(link))
        .await
        .expect("the worker answered in time")
}

/// KR-REQ-25.03: a request with nothing to answer with is held, and a question committed while it
/// is held answers it at once; a text request is served beside it meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_held_page_answers_when_a_question_is_committed() {
    let host = host().await;
    notify(&host, "the build finished");
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let held_before = host.service.held_attention_requests();
    link.send(&ControlFrame::AttentionSources(sources(0, 1, 20_000)))
        .await
        .expect("writes the request");
    // Nothing is past the cursors, so the worker holds the request.
    until_held_again(&host, held_before).await;

    // The connection goes on serving text while the page is held.
    let served = text(&mut link, texts(&[(AttentionSource::HostEvents, 1)])).await;
    assert_eq!(
        served.texts[0].text,
        Nullable::some(said("the build finished"))
    );

    ask(&host, "r-1", "which branch?");
    let Answer::Page(page) = within(&mut link, Duration::from_secs(5)).await else {
        panic!("expected the held page");
    };
    assert_eq!(page.questions.records.len(), 1);
    assert_eq!(
        page.questions.records[0].text,
        Nullable::some("which branch?".to_owned())
    );
}

/// KR-REQ-25.03: a host event committed while a request is held answers it at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_held_page_answers_when_a_host_event_is_committed() {
    let host = host().await;
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let held_before = host.service.held_attention_requests();
    link.send(&ControlFrame::AttentionSources(sources(0, 0, 20_000)))
        .await
        .expect("writes the request");
    until_held_again(&host, held_before).await;
    notify(&host, "the build finished");
    let Answer::Page(page) = within(&mut link, Duration::from_secs(5)).await else {
        panic!("expected the held page");
    };
    assert_eq!(page.host_events.records.len(), 1);
}

/// Waits until the worker has read the broker's records through `record` and held the request on
/// them, so that it has looked at what was committed and found it no reason to answer. The wait
/// fails the moment the worker answers instead, and when it neither holds nor answers.
async fn until_held_through(host: &Host, link: &mut Link, record: u64) {
    let service = Arc::clone(&host.service);
    let held = async move {
        while service.held_attention_approvals_head() < record {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        () = held => {}
        answer = next_answer(link) => {
            panic!("the worker answered with broker record {record} past the cursor: {answer:?}")
        }
        () = tokio::time::sleep(Duration::from_secs(30)) => {
            panic!("the worker never held the request after reading broker record {record}")
        }
    }
}

/// Waits until the worker holds the request once more than it has, so that the test commits what
/// should wake it after the request found nothing and began to wait.
async fn until_held_again(host: &Host, held_before: u64) {
    let service = Arc::clone(&host.service);
    tokio::time::timeout(Duration::from_secs(30), async move {
        while service.held_attention_requests() == held_before {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the worker holds the request");
}

/// KR-REQ-25.01: a relayed approval committed to the broker's ledger while a request is held
/// answers it at once, with the transitions the broker recorded, and a transition that is no
/// approval's does not. The test waits until the worker counts the request as held, so the commits
/// come after the request found nothing and began to wait. A request nothing interprets is relayed
/// first, and the test waits until the worker has read its record and held the request on it: it
/// goes with the next page. The approval relayed then answers the request, with the unbound
/// request's record before it, within five seconds of a request held for twenty: a commit that did
/// not wake it fails here, and so does an answer to every transition.
#[tokio::test(flavor = "multi_thread")]
async fn a_held_page_answers_when_an_approval_is_committed() {
    use kr_worker::broker::channel_fixture::{Channel, Package, launched, register};
    use kr_worker::broker::connectors::fixture;

    let host = host().await;
    let broker = host.service.broker();
    register(broker, 2);
    register(broker, 3);
    let package = Package::laid_out();
    package.bind(broker, 2);
    let launch = |number: u8| package.launch(broker, number, Some(fixture::QUALIFIED_VERSION));
    let mut unbound = Channel::open(launch(3), 3, launched(3));
    let mut bound = Channel::open(launch(2), 2, launched(2));
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let held_before = host.service.held_attention_requests();
    link.send(&ControlFrame::AttentionSources(sources(0, 0, 20_000)))
        .await
        .expect("writes the request");
    until_held_again(&host, held_before).await;

    // A request no binding gives a meaning is recorded, and wakes nothing that is waiting for an
    // approval.
    unbound.relay("fghij").await;
    until_held_through(&host, &mut link, 1).await;

    bound.relay("abcde").await;
    let Answer::Page(woken) = within(&mut link, Duration::from_secs(5)).await else {
        panic!("expected the held page");
    };
    let interpreted: Vec<_> = woken
        .approvals
        .records
        .iter()
        .filter(|record| record.interpreted)
        .collect();
    assert_eq!(interpreted.len(), 1, "the interpretation is in the page");
    assert_eq!(
        woken.approvals.records[0].sequence,
        U64::new(1),
        "and the record of the request nothing interpreted comes before it"
    );
    assert!(!woken.approvals.records[0].approval);
    unbound.close().await;
    bound.close().await;
}

/// KR-REQ-25.01: an approval's transition behind a full page of the broker's other records is
/// read at once and not when the request's bound runs out. The request takes one record a page, and
/// the test waits until the worker has read the record of a request nothing interprets and held the
/// request on it. The approval relayed then is behind that record, so the page the worker reads
/// holds the unbound request's record and no approval's, and ends before the broker's newest
/// record: that answers the request, which a worker that answered only for a page that carries an
/// approval's transition would not do until the bound.
#[tokio::test(flavor = "multi_thread")]
async fn a_held_page_answers_when_an_approval_waits_behind_a_full_page() {
    use kr_worker::broker::channel_fixture::{Channel, Package, launched, register};
    use kr_worker::broker::connectors::fixture;

    let host = host().await;
    let broker = host.service.broker();
    register(broker, 2);
    register(broker, 3);
    let package = Package::laid_out();
    package.bind(broker, 2);
    let launch = |number: u8| package.launch(broker, number, Some(fixture::QUALIFIED_VERSION));
    let mut unbound = Channel::open(launch(3), 3, launched(3));
    let mut bound = Channel::open(launch(2), 2, launched(2));
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let held_before = host.service.held_attention_requests();
    link.send(&ControlFrame::AttentionSources(AttentionSourcesRequest {
        max_records: U64::new(1),
        ..sources(0, 0, 20_000)
    }))
    .await
    .expect("writes the request");
    until_held_again(&host, held_before).await;

    unbound.relay("fghij").await;
    until_held_through(&host, &mut link, 1).await;

    bound.relay("abcde").await;
    // A page that holds one record and ends before the broker's newest answers the request. The
    // request held again on a page past the first record is the page that did not.
    let service = Arc::clone(&host.service);
    let held_again = async move {
        while service.held_attention_approvals_head() < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let answer = tokio::select! {
        answer = next_answer(&mut link) => answer,
        () = held_again => {
            panic!("the request was held again with an approval's transition behind a full page")
        }
        () = tokio::time::sleep(Duration::from_secs(30)) => {
            panic!("the worker neither answered nor held the request")
        }
    };
    let Answer::Page(page) = answer else {
        panic!("expected the held page");
    };
    assert_eq!(page.approvals.records.len(), 1, "the page takes one record");
    assert_eq!(page.approvals.records[0].sequence, U64::new(1));
    assert!(
        page.approvals.head.get() > 1,
        "and the broker has recorded more than it carries"
    );
    unbound.close().await;
    bound.close().await;
}

/// KR-REQ-25.01: a broker transition serves no text, from a live worker and from a read of the
/// journal the same way a closed session's is read, with privacy mode off and then on: what an
/// approval asks is the application's to show. The control is a host event committed beside it,
/// whose words are served in the same request while privacy mode is off.
#[tokio::test(flavor = "multi_thread")]
async fn a_broker_transition_serves_no_text_whatever_privacy_mode_says() {
    use kr_worker::broker::channel_fixture::{Channel, Package, launched, register};
    use kr_worker::broker::connectors::fixture;

    let host = host().await;
    notify(&host, "the build finished");
    let broker = host.service.broker();
    register(broker, 2);
    let package = Package::laid_out();
    package.bind(broker, 2);
    let mut channel = Channel::open(
        package.launch(broker, 2, Some(fixture::QUALIFIED_VERSION)),
        2,
        launched(2),
    );
    channel.relay("abcde").await;
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    // The relay is read and interpreted on the channel's own task, so the page is read until it
    // carries the interpretation.
    let started = std::time::Instant::now();
    let carried = loop {
        let carried = page(&mut link, sources(0, 0, 0)).await;
        if carried
            .approvals
            .records
            .iter()
            .any(|record| record.interpreted)
        {
            break carried;
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the approval is interpreted"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let wanted: Vec<(AttentionSource, u64)> = carried
        .approvals
        .records
        .iter()
        .map(|record| (AttentionSource::Approvals, record.sequence.get()))
        .chain([(AttentionSource::HostEvents, 1)])
        .collect();
    let host_event = wanted.len() - 1;

    let served = text(&mut link, texts(&wanted)).await;
    assert_eq!(
        served.texts[host_event].text,
        Nullable::some(said("the build finished")),
        "the control: a host event's words are served"
    );
    assert!(
        served.texts[..host_event]
            .iter()
            .all(|answer| answer.text.0.is_none()),
        "and a broker transition's are not"
    );

    // From the closed session's journal, the same reads.
    let journal = Journal::open_read_only(&host.journal_path).expect("the journal reads");
    let from_the_journal =
        kr_worker::attention_source::texts(&journal, &texts(&wanted)).expect("the journal answers");
    assert_eq!(
        from_the_journal.texts[host_event].text,
        Nullable::some(said("the build finished"))
    );
    assert!(
        from_the_journal.texts[..host_event]
            .iter()
            .all(|answer| answer.text.0.is_none())
    );

    // With privacy mode on, nothing is served, and nothing of an approval was before it.
    enable_privacy(&host);
    let private = text(&mut link, texts(&wanted)).await;
    assert!(private.texts.iter().all(|answer| answer.text.0.is_none()));
    channel.close().await;
}

/// KR-REQ-24.11: a privacy transition committed while a request is held answers it at once,
/// under the new generation, though no record was added.
#[tokio::test(flavor = "multi_thread")]
async fn a_held_page_answers_when_privacy_mode_changes() {
    let host = host().await;
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    link.send(&ControlFrame::AttentionSources(sources(0, 0, 20_000)))
        .await
        .expect("writes the request");
    assert!(
        tokio::time::timeout(Duration::from_millis(300), next_answer(&mut link))
            .await
            .is_err()
    );
    enable_privacy(&host);
    let Answer::Page(page) = within(&mut link, Duration::from_secs(5)).await else {
        panic!("expected the held page");
    };
    assert_eq!(page.privacy_generation, Nullable::some(U64::new(1)));
}

/// A held request is answered when its bound runs out, with nothing in it.
#[tokio::test(flavor = "multi_thread")]
async fn a_held_page_answers_at_its_bound() {
    let host = host().await;
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let started = std::time::Instant::now();
    let answered = page(&mut link, sources(0, 0, 400)).await;
    let waited = started.elapsed();
    assert!(waited >= Duration::from_millis(400));
    assert!(
        waited < Duration::from_secs(5),
        "answered at its bound: {waited:?}"
    );
    assert!(answered.questions.records.is_empty() && answered.host_events.records.is_empty());
}

/// KR-PERF-003: the same request for a session whose journal nothing has been committed to since is
/// answered with the page it was answered with, without the journal being read again; a commit
/// makes the next page a read, and the page then carries what was committed.
#[tokio::test(flavor = "multi_thread")]
async fn kr_perf_003_an_empty_page_is_not_read_again_while_nothing_is_committed() {
    let host = host().await;
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;

    let first = page(&mut link, sources(0, 0, 0)).await;
    let read_once = host.service.attention_pages_read();
    assert_eq!(read_once, 1, "the first page is read from the journal");
    for _ in 0..3 {
        let again = page(&mut link, sources(0, 0, 0)).await;
        assert_eq!(again.questions.head, first.questions.head);
        assert_eq!(again.privacy_generation, first.privacy_generation);
        assert!(again.questions.records.is_empty() && again.host_events.records.is_empty());
    }
    assert_eq!(
        host.service.attention_pages_read(),
        read_once,
        "the same request, with nothing committed since, is not read again"
    );

    // A commit makes the next page a read, and the page carries what was committed.
    let question = ask(&host, "a request", "which of the two?");
    let after = page(&mut link, sources(0, 0, 0)).await;
    assert_eq!(
        after.questions.records.len(),
        1,
        "the question committed since the last page is on this one"
    );
    assert_eq!(after.questions.records[0].question_id, question.question_id);
    assert_eq!(host.service.attention_pages_read(), read_once + 1);

    // A page that carries a question record is read each time it is asked for: it holds text that
    // privacy mode may take away.
    let carried = page(&mut link, sources(0, 0, 0)).await;
    assert_eq!(carried.questions.records.len(), 1);
    assert_eq!(host.service.attention_pages_read(), read_once + 2);

    // Past that record the page is empty again, and a different request is a different page.
    let past = page(&mut link, sources(after.questions.head.get(), 0, 0)).await;
    assert!(past.questions.records.is_empty());
    assert_eq!(host.service.attention_pages_read(), read_once + 3);
    let again = page(&mut link, sources(after.questions.head.get(), 0, 0)).await;
    assert!(again.questions.records.is_empty());
    assert_eq!(
        host.service.attention_pages_read(),
        read_once + 3,
        "and is kept as the last one was"
    );
    let other = page(&mut link, sources(after.questions.head.get(), 7, 0)).await;
    assert!(other.questions.records.is_empty());
    assert_eq!(host.service.attention_pages_read(), read_once + 4);
}

/// KR-PERF-003: the same request for a session whose journal holds receipt records and no question,
/// approval or host event is answered with the page it was answered with, without the journal being
/// read again, since a receipt record holds no text. A commit by another connection, another cursor
/// and a page that carries a question each make the next page a read.
#[tokio::test(flavor = "multi_thread")]
async fn kr_perf_003_a_page_with_only_receipt_records_is_not_read_again_while_nothing_is_committed()
{
    let host = host().await;
    leave_unknown(&host, 1, 2, b"");
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;

    let first = page(&mut link, sources(0, 0, 0)).await;
    let read_once = host.service.attention_pages_read();
    assert_eq!(read_once, 1, "the first page is read from the journal");
    let carried = slice_of(&first).clone();
    assert_eq!(
        carried.records.len(),
        2,
        "the two unknown results are on it"
    );
    assert!(
        first.questions.records.is_empty()
            && first.approvals.records.is_empty()
            && first.host_events.records.is_empty(),
        "and no other record is"
    );
    for _ in 0..3 {
        let again = page(&mut link, sources(0, 0, 0)).await;
        assert_eq!(slice_of(&again), &carried, "the same slice is answered");
    }
    assert_eq!(
        host.service.attention_pages_read(),
        read_once,
        "the same request, with nothing committed since, is not read again"
    );

    // Step a: another connection takes one record's outbox row away. The next page is a read, and
    // it does not carry that record.
    let gone = carried.records[1].cursor;
    let store = rusqlite::Connection::open(&host.journal_path).expect("opens the journal");
    let removed = store
        .execute(
            "DELETE FROM outbox WHERE cursor = ?1",
            rusqlite::params![i64::try_from(gone.get()).expect("a cursor fits")],
        )
        .expect("removes the row");
    assert_eq!(removed, 1);
    let without = page(&mut link, sources(0, 0, 0)).await;
    assert_eq!(
        host.service.attention_pages_read(),
        read_once + 1,
        "a commit by another connection makes the next page a read"
    );
    assert_eq!(slice_of(&without).records[..], carried.records[..1]);

    // Step b: a request that names the cursor at the head is another page.
    let beyond = page(
        &mut link,
        AttentionSourcesRequest {
            receipts_after: U64::new(carried.head.get()),
            ..sources(0, 0, 0)
        },
    )
    .await;
    assert!(slice_of(&beyond).records.is_empty());
    assert_eq!(
        host.service.attention_pages_read(),
        read_once + 2,
        "another cursor is another read"
    );

    // Step b again: the first cursor once more, with nothing committed since. A cursor below the
    // one the journal has recorded commits nothing, so only the cursor in what a page is kept for
    // makes this a read, and the page carries the record that the cursor at the head had passed.
    let lower = page(&mut link, sources(0, 0, 0)).await;
    assert_eq!(slice_of(&lower).records[..], carried.records[..1]);
    assert_eq!(
        host.service.attention_pages_read(),
        read_once + 3,
        "the receipts cursor is part of what a page is kept for"
    );

    // Step c: a question committed since is on the page, and a page that carries it is read each
    // time it is asked for.
    let question = ask(&host, "a request", "which of the two?");
    for round in 0..2 {
        let with_question = page(&mut link, sources(0, 0, 0)).await;
        assert_eq!(with_question.questions.records.len(), 1);
        assert_eq!(
            with_question.questions.records[0].question_id,
            question.question_id
        );
        assert_eq!(
            host.service.attention_pages_read(),
            read_once + 4 + round,
            "a page that carries a question is read each time"
        );
    }
}

/// A newer request replaces a held one, which then answers nothing, even when something it
/// would have answered with is committed afterwards.
#[tokio::test(flavor = "multi_thread")]
async fn a_newer_request_replaces_a_held_one() {
    let host = host().await;
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    link.send(&ControlFrame::AttentionSources(AttentionSourcesRequest {
        request_id: RequestId::new(31),
        ..sources(0, 0, 20_000)
    }))
    .await
    .expect("writes the first request");
    link.send(&ControlFrame::AttentionSources(AttentionSourcesRequest {
        request_id: RequestId::new(32),
        ..sources(0, 0, 0)
    }))
    .await
    .expect("writes the second request");
    let Answer::Page(page) = within(&mut link, Duration::from_secs(5)).await else {
        panic!("expected the second request's page");
    };
    assert_eq!(page.request_id, RequestId::new(32));
    notify(&host, "the build finished");
    assert!(
        tokio::time::timeout(Duration::from_millis(500), next_answer(&mut link))
            .await
            .is_err(),
        "the replaced request answers nothing"
    );

    // Nor does one replaced as its bound runs out.
    for round in 0..5_u64 {
        link.send(&ControlFrame::AttentionSources(AttentionSourcesRequest {
            request_id: RequestId::new(100 + round),
            ..sources(0, 1, 50)
        }))
        .await
        .expect("writes the held request");
        tokio::time::sleep(Duration::from_millis(50)).await;
        link.send(&ControlFrame::AttentionSources(AttentionSourcesRequest {
            request_id: RequestId::new(200 + round),
            ..sources(0, 1, 0)
        }))
        .await
        .expect("writes the replacement");
        let Answer::Page(page) = within(&mut link, Duration::from_secs(5)).await else {
            panic!("expected a page");
        };
        if page.request_id == RequestId::new(100 + round) {
            // The held request's bound ran out before the replacement arrived: it was answered
            // then, and the replacement is answered after it.
            let Answer::Page(replacement) = within(&mut link, Duration::from_secs(5)).await else {
                panic!("expected the replacement's page");
            };
            assert_eq!(replacement.request_id, RequestId::new(200 + round));
        } else {
            assert_eq!(page.request_id, RequestId::new(200 + round));
        }
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(300), next_answer(&mut link))
            .await
            .is_err(),
        "nothing else arrives"
    );
}

// ---------------------------------------------------------------------------------------------
// The connection
// ---------------------------------------------------------------------------------------------

/// The attention requests are served only on the daemon's attention connection, and that
/// connection serves nothing else.
#[tokio::test(flavor = "multi_thread")]
async fn the_attention_requests_travel_on_the_attention_connection_alone() {
    let host = host().await;
    for role in [
        ControllerConnectionRole::Authority,
        ControllerConnectionRole::Proxy,
    ] {
        let mut other = daemon(&host, role).await;
        other
            .send(&ControlFrame::AttentionSources(sources(0, 0, 0)))
            .await
            .expect("writes");
        assert!(matches!(
            next_answer(&mut other).await,
            Answer::Refused(_, ErrorCode::PermissionDenied)
        ));
        other
            .send(&ControlFrame::AttentionText(texts(&[])))
            .await
            .expect("writes");
        assert!(matches!(
            next_answer(&mut other).await,
            Answer::Refused(_, ErrorCode::PermissionDenied)
        ));
    }
    let mut cli = Link::of(
        LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
            .await
            .expect("connects"),
    );
    cli.send(&ControlFrame::AttentionSources(sources(0, 0, 0)))
        .await
        .expect("writes");
    assert!(matches!(next_answer(&mut cli).await, Answer::Refused(..)));
    cli.send(&ControlFrame::AttentionText(texts(&[])))
        .await
        .expect("writes");
    assert!(matches!(next_answer(&mut cli).await, Answer::Refused(..)));

    // And the attention connection is not a way to read anything else.
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    link.send(&ControlFrame::Request(Request {
        request_id: RequestId::new(5),
        method: Method::SessionRead.into(),
        method_version: MethodVersion::V1,
        params: ParamsValue::empty(),
    }))
    .await
    .expect("writes");
    assert!(
        matches!(
            next_answer(&mut link).await,
            Answer::Refused(id, ErrorCode::PermissionDenied) if id == RequestId::new(5)
        ),
        "refused under the request's own identifier"
    );
}

/// A newer attention connection replaces the one before it.
#[tokio::test(flavor = "multi_thread")]
async fn a_newer_attention_connection_replaces_the_older() {
    let host = host().await;
    let mut older = daemon(&host, ControllerConnectionRole::Attention).await;
    let _ = page(&mut older, sources(0, 0, 0)).await;
    let mut newer = daemon(&host, ControllerConnectionRole::Attention).await;
    let _ = page(&mut newer, sources(0, 0, 0)).await;
    older
        .send(&ControlFrame::AttentionSources(sources(0, 0, 0)))
        .await
        .ok();
    let answer = tokio::time::timeout(Duration::from_secs(5), older.recv()).await;
    let refused = match answer {
        Err(_) | Ok(Err(_)) => true,
        Ok(Ok(ControlFrame::Response(response))) => {
            matches!(response.outcome, Outcome::Error(_))
        }
        Ok(Ok(_)) => false,
    };
    assert!(refused, "the older connection is fenced");
}

// ---------------------------------------------------------------------------------------------
// Privacy mode
// ---------------------------------------------------------------------------------------------

/// KR-REQ-24.11: text from before privacy mode was enabled, and text written while it was on, is
/// never served again, live or from the session's journal, and text written after it was turned
/// off is.
#[tokio::test(flavor = "multi_thread")]
async fn text_from_before_a_privacy_transition_is_never_served_again() {
    let host = host().await;
    ask(&host, "r-1", "before");
    notify(&host, "before");
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let open = page(&mut link, sources(0, 0, 0)).await;
    assert_eq!(question_texts(&open), vec![Some("before".to_owned())]);

    enable_privacy(&host);
    ask(&host, "r-2", "while private");
    notify(&host, "while private");
    let private = page(&mut link, sources(0, 0, 0)).await;
    assert!(question_texts(&private).iter().all(Option::is_none));
    assert!(host_texts(&private).iter().all(Option::is_none));

    disable_privacy(&host);
    ask(&host, "r-3", "after");
    notify(&host, "after");
    let reopened = page(&mut link, sources(0, 0, 0)).await;
    assert_eq!(
        question_texts(&reopened),
        vec![None, None, Some("after".to_owned())]
    );
    assert_eq!(host_texts(&reopened), vec![None, None, Some(said("after"))]);
    assert_eq!(reopened.privacy_generation, Nullable::some(U64::new(2)));

    let named = text(
        &mut link,
        texts(&[
            (AttentionSource::Questions, 1),
            (AttentionSource::Questions, 2),
            (AttentionSource::Questions, 3),
            (AttentionSource::HostEvents, 1),
            (AttentionSource::HostEvents, 3),
        ]),
    )
    .await;
    let served: Vec<Option<String>> = named.texts.iter().map(|one| one.text.0.clone()).collect();
    assert_eq!(
        served,
        vec![
            None,
            None,
            Some("after".to_owned()),
            None,
            Some(said("after"))
        ]
    );
    assert_eq!(named.privacy_generation, Nullable::some(U64::new(2)));

    // The session's journal, read on its own, says the same.
    let journal = Journal::open_read_only(&host.journal_path).expect("reads the journal");
    let closed = kr_worker::attention_source::page(&journal, &sources(0, 0, 0), 0, 1 << 20, true)
        .expect("reads the page");
    assert_eq!(question_texts(&closed), question_texts(&reopened));
    assert_eq!(host_texts(&closed), host_texts(&reopened));
}

/// KR-REQ-24.11: a question's later transitions never serve the wording it was asked with, so a
/// question asked before privacy mode was enabled, or while it was on, and withdrawn after it was
/// turned off serves no text from either record.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_resolved_after_a_privacy_transition_serves_no_earlier_text() {
    let host = host().await;
    let before = ask(&host, "r-1", "asked before");
    enable_privacy(&host);
    let during = ask(&host, "r-2", "asked while private");
    disable_privacy(&host);
    cancel(&host, &before);
    cancel(&host, &during);
    let after = ask(&host, "r-3", "asked after");
    cancel(&host, &after);
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let answered = page(&mut link, sources(0, 0, 0)).await;
    let kinds: Vec<_> = answered
        .questions
        .records
        .iter()
        .map(|record| (record.sequence.get(), record.kind, record.text.0.clone()))
        .collect();
    use kr_protocol::question::QuestionEventKind::{Cancelled, Created};
    assert_eq!(
        kinds,
        vec![
            (1, Created, None),
            (2, Created, None),
            (3, Cancelled, None),
            (4, Cancelled, None),
            (5, Created, Some("asked after".to_owned())),
            (6, Cancelled, None),
        ]
    );
    let named = text(
        &mut link,
        texts(&[
            (AttentionSource::Questions, 3),
            (AttentionSource::Questions, 4),
            (AttentionSource::Questions, 5),
            (AttentionSource::Questions, 6),
        ]),
    )
    .await;
    let served: Vec<Option<String>> = named.texts.iter().map(|one| one.text.0.clone()).collect();
    assert_eq!(
        served,
        vec![None, None, Some("asked after".to_owned()), None]
    );

    // The session's journal, read on its own as a closed session's is, says the same.
    let journal = Journal::open_read_only(&host.journal_path).expect("reads the journal");
    let closed = kr_worker::attention_source::page(&journal, &sources(0, 0, 0), 0, 1 << 20, true)
        .expect("reads the page");
    assert_eq!(question_texts(&closed), question_texts(&answered));
    let from_journal = kr_worker::attention_source::texts(
        &journal,
        &texts(&[
            (AttentionSource::Questions, 1),
            (AttentionSource::Questions, 2),
            (AttentionSource::Questions, 3),
            (AttentionSource::Questions, 4),
            (AttentionSource::Questions, 5),
            (AttentionSource::Questions, 6),
        ]),
    )
    .expect("reads the text");
    let served: Vec<Option<String>> = from_journal
        .texts
        .iter()
        .map(|one| one.text.0.clone())
        .collect();
    assert_eq!(
        served,
        vec![None, None, None, None, Some("asked after".to_owned()), None]
    );
}

/// A page fits the frame the daemon's connection said it can receive, and a text request whose
/// answer would not fit is refused under its own identifier; a frame too small for even one record
/// refuses the page the same way.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_fits_the_frame_the_connection_can_receive() {
    let host = host().await;
    for index in 0..40 {
        notify(&host, &format!("{index:03} {}", "x".repeat(400)));
    }
    let small = kr_protocol::hello::ReceiveLimits {
        max_control_frame_len: U64::new(8 * 1024),
        ..kr_protocol::hello::ReceiveLimits::default()
    };
    let mut link = daemon_receiving(&host, ControllerConnectionRole::Attention, small).await;
    let answered = page(&mut link, sources(0, 0, 0)).await;
    let carried = answered.host_events.records.len();
    assert!(
        carried > 0 && carried < 40,
        "a page cut to the frame: {carried} records"
    );
    assert!(
        kr_worker::attention_source::measure(&ControlFrame::AttentionSourcePage(Box::new(
            answered.clone()
        ))) <= 8 * 1024
    );
    // A page read without a budget is cut, not refused: records come off its end until its frame
    // fits, the records nearest the cursor stay, and only a frame too small for one record refuses.
    let journal = Journal::open_read_only(&host.journal_path).expect("reads the journal");
    let mut whole =
        kr_worker::attention_source::page(&journal, &sources(0, 0, 0), 0, usize::MAX, true)
            .expect("reads the page");
    assert_eq!(whole.host_events.records.len(), 40);
    assert!(kr_worker::attention_source::fit(&mut whole, 8 * 1024, 0));
    assert!(!whole.host_events.records.is_empty() && whole.host_events.records.len() < 40);
    assert_eq!(whole.host_events.records[0].sequence.get(), 1);
    assert!(
        kr_worker::attention_source::measure(&ControlFrame::AttentionSourcePage(Box::new(
            whole.clone()
        ))) <= 8 * 1024
    );
    let mut cramped_page =
        kr_worker::attention_source::page(&journal, &sources(0, 0, 0), 0, usize::MAX, true)
            .expect("reads the page");
    assert!(!kr_worker::attention_source::fit(&mut cramped_page, 300, 0));

    // The next page goes on from where this one stopped.
    let next = page(
        &mut link,
        sources(
            0,
            answered.host_events.records[carried - 1].sequence.get(),
            0,
        ),
    )
    .await;
    assert_eq!(
        next.host_events.records[0].sequence.get(),
        answered.host_events.records[carried - 1].sequence.get() + 1
    );

    let every: Vec<(AttentionSource, u64)> = (1..=40)
        .map(|sequence| (AttentionSource::HostEvents, sequence))
        .collect();
    link.send(&ControlFrame::AttentionText(AttentionTextRequest {
        request_id: RequestId::new(41),
        ..texts(&every)
    }))
    .await
    .expect("writes");
    assert!(
        matches!(
            next_answer(&mut link).await,
            Answer::Refused(id, ErrorCode::InvalidArgument) if id == RequestId::new(41)
        ),
        "an answer too big for the frame is refused under the request's identifier"
    );

    let tiny = kr_protocol::hello::ReceiveLimits {
        max_control_frame_len: U64::new(
            u64::try_from(kr_protocol::limits::MAX_STREAM_HEADER_LEN).expect("small") + 300,
        ),
        ..kr_protocol::hello::ReceiveLimits::default()
    };
    let mut cramped = daemon_receiving(&host, ControllerConnectionRole::Attention, tiny).await;
    cramped
        .send(&ControlFrame::AttentionSources(AttentionSourcesRequest {
            request_id: RequestId::new(42),
            ..sources(0, 0, 0)
        }))
        .await
        .expect("writes");
    assert!(matches!(
        next_answer(&mut cramped).await,
        Answer::Refused(id, ErrorCode::InvalidArgument) if id == RequestId::new(42)
    ));
}

// ---------------------------------------------------------------------------------------------
// The receipts slice
// ---------------------------------------------------------------------------------------------

fn receipts_actor() -> ActorId {
    ActorId::new("test:attention").expect("an actor")
}

fn action_of(number: u16) -> kr_protocol::ids::ActionId {
    let mut identity = [0_u8; 16];
    identity[..2].copy_from_slice(&number.to_be_bytes());
    kr_worker::journal::action_id_from(identity)
}

/// The `number`th action of a case, with a digest of its own so that no receipt holds another back.
fn receipt_of(number: u16, intent: &[u8]) -> Submission {
    let mut digest = [0_u8; 32];
    digest[..2].copy_from_slice(&number.to_be_bytes());
    Submission {
        actor_id: receipts_actor(),
        action_id: action_of(number),
        method: Method::AgentApprovalRespond.into(),
        method_version: MethodVersion::V1,
        payload_digest: Digest256::from_bytes(digest),
        subject_digest: Digest256::from_bytes(digest),
        intent: intent.to_vec(),
        accepted_deadline_ms: Some(TimestampMs::new(kr_ipc::now_ms().get() + 120_000)),
        now_ms: kr_ipc::now_ms(),
    }
}

/// Takes the actions `first` to `last` to `unknown` in the host's journal: each is accepted and
/// marked as dispatching, and the restart that finds the markers without an outcome resolves them.
fn leave_unknown(host: &Host, first: u16, last: u16, intent: &[u8]) {
    let mut session = host.service.runtime().session();
    let journal = session.journal_mut().expect("the session has a journal");
    for number in first..=last {
        journal
            .accept(&receipt_of(number, intent))
            .expect("accepts");
        journal
            .mark_dispatching(receipts_actor(), action_of(number), kr_ipc::now_ms())
            .expect("marks");
    }
    journal
        .resolve_unfinished_dispatches(kr_ipc::now_ms())
        .expect("resolves");
}

/// A page read from the host's journal as a closed session's is, within `max_bytes`, with the
/// receipts cursor and the record limit a request names and no other source's cursor.
fn receipts_page(
    host: &Host,
    after: u64,
    max_records: u64,
    max_bytes: usize,
) -> AttentionSourcePage {
    let journal = Journal::open_read_only(&host.journal_path).expect("reads the journal");
    kr_worker::attention_source::page(
        &journal,
        &AttentionSourcesRequest {
            receipts_after: U64::new(after),
            max_records: U64::new(max_records),
            ..sources(0, 0, 0)
        },
        0,
        max_bytes,
        true,
    )
    .expect("reads the page")
}

fn slice_of(page: &AttentionSourcePage) -> &kr_protocol::attention::AttentionReceiptSlice {
    page.receipts
        .0
        .as_ref()
        .expect("the page has a receipts slice")
}

fn frame_of(page: &AttentionSourcePage) -> usize {
    kr_worker::attention_source::measure(&ControlFrame::AttentionSourcePage(Box::new(page.clone())))
}

/// The size of the frame that carries `page` with no record in it, which is the least a bound can
/// be and still leave a page room for the first record it always takes.
fn bare_frame_of(page: &AttentionSourcePage) -> usize {
    let mut bare = page.clone();
    bare.questions.records.clear();
    bare.approvals.records.clear();
    bare.host_events.records.clear();
    bare.receipts.0.as_mut().expect("a slice").records.clear();
    frame_of(&bare)
}

/// KR-REQ-24.20: a receipts slice cut to the frame certifies only what it carries. Records come
/// off its end, the ones nearest the cursor stay, `through` stops at the last record kept and the
/// first one left out arrives on the page that goes on from there. The cut is the same whether
/// `fit` makes it on a page that was read whole or the page's own read does within a bound.
#[tokio::test(flavor = "multi_thread")]
async fn a_receipts_slice_cut_to_the_frame_certifies_only_what_it_carries() {
    let host = host().await;
    leave_unknown(&host, 1, 60, b"");
    let whole = receipts_page(&host, 0, 256, usize::MAX);
    let all = slice_of(&whole).records.clone();
    assert_eq!(all.len(), 60);
    assert_eq!(slice_of(&whole).through, slice_of(&whole).head);
    let bound = 4 * 1024;

    let mut fitted = whole.clone();
    assert!(kr_worker::attention_source::fit(&mut fitted, bound, 0));
    for cut in [fitted, receipts_page(&host, 0, 256, bound)] {
        let slice = slice_of(&cut);
        let carried = slice.records.len();
        assert!(
            carried > 0 && carried < all.len(),
            "a slice cut to the frame: {carried} records"
        );
        assert_eq!(
            slice.records[..],
            all[..carried],
            "the records nearest the cursor stay"
        );
        assert_eq!(
            slice.through,
            all[carried - 1].cursor,
            "certified only up to the last record it carries"
        );
        assert!(slice.through < slice.head);
        assert!(frame_of(&cut) <= bound);

        let next = receipts_page(&host, slice.through.get(), 256, usize::MAX);
        assert_eq!(
            slice_of(&next).records[0],
            all[carried],
            "the first record left out is the first of the next page"
        );
    }
}

/// KR-REQ-24.20: a page that has records to carry always carries one, with the slice present as
/// without it. A page with receipts only carries the first of them; one that carries a host event
/// takes that first, and no receipt follows it, so the slice certifies nothing past the cursor the
/// request began at. A frame too small for even that one record refuses the page.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_with_receipts_still_carries_one_record_when_the_bound_has_room_for_none() {
    let host = host().await;
    leave_unknown(&host, 1, 3, b"");
    let whole = receipts_page(&host, 0, 256, usize::MAX);
    let all = slice_of(&whole).records.clone();
    assert_eq!(all.len(), 3);
    let bound = bare_frame_of(&whole);

    let only = receipts_page(&host, 0, 256, bound);
    assert_eq!(slice_of(&only).records[..], all[..1]);
    assert_eq!(slice_of(&only).through, all[0].cursor);
    assert!(slice_of(&only).through < slice_of(&only).head);
    let mut fitted = whole.clone();
    assert!(
        !kr_worker::attention_source::fit(&mut fitted, bound, 0),
        "the one record it keeps does not fit"
    );
    assert_eq!(slice_of(&fitted).records[..], all[..1]);
    assert_eq!(slice_of(&fitted).through, all[0].cursor);

    notify(&host, "the build finished");
    let with_event = receipts_page(&host, 0, 256, bound);
    assert_eq!(with_event.host_events.records.len(), 1);
    let slice = slice_of(&with_event);
    assert!(slice.records.is_empty(), "the host event came first");
    assert_eq!(
        slice.through.get(),
        0,
        "nothing past where the request began"
    );
    assert!(slice.head.get() > 0);

    // A page read whole and cut by `fit` loses the host event first, as it always does, and keeps
    // the one receipt the rule leaves it.
    let mut fitted = receipts_page(&host, 0, 256, usize::MAX);
    assert!(!kr_worker::attention_source::fit(&mut fitted, bound, 0));
    assert!(fitted.host_events.records.is_empty());
    assert_eq!(slice_of(&fitted).records[..], all[..1]);
    assert_eq!(slice_of(&fitted).through, all[0].cursor);
}

/// KR-REQ-24.20: the largest page the request can name, 256 receipt records, fits the frame a
/// connection receives at most, and nothing of it is cut.
#[tokio::test(flavor = "multi_thread")]
async fn two_hundred_and_fifty_six_receipt_records_fit_the_frame() {
    let host = host().await;
    leave_unknown(&host, 1, 256, b"");
    let mut whole = receipts_page(&host, 0, 256, usize::MAX);
    assert_eq!(slice_of(&whole).records.len(), 256);
    assert!(kr_worker::attention_source::fit(
        &mut whole,
        kr_protocol::limits::MAX_CONTROL_FRAME_LEN,
        0
    ));
    assert_eq!(slice_of(&whole).records.len(), 256);
    assert_eq!(slice_of(&whole).through, slice_of(&whole).head);
    let bounded = receipts_page(&host, 0, 256, kr_protocol::limits::MAX_CONTROL_FRAME_LEN);
    assert_eq!(slice_of(&bounded).records.len(), 256);
    assert_eq!(slice_of(&bounded).through, slice_of(&bounded).head);
}

/// KR-REQ-24.20: a receipt record names the action and what became of it, and carries no text of
/// it, whether privacy mode is off or on: not the intent, not an error message, not a result. The
/// record has the fields the protocol names and no other.
#[tokio::test(flavor = "multi_thread")]
async fn a_receipt_record_carries_no_text_of_its_action_with_privacy_mode_off_or_on() {
    const INTENT: &[u8] = b"INTENT-MARKER-7f3a";
    const RESULT: &[u8] = b"RESULT-MARKER-5c1d";
    const ERROR: &str = "ERROR-MARKER-91b2";
    let host = host().await;
    {
        let mut session = host.service.runtime().session();
        let journal = session.journal_mut().expect("the session has a journal");
        for number in 1..=4 {
            journal
                .accept(&receipt_of(number, INTENT))
                .expect("accepts");
            journal
                .mark_dispatching(receipts_actor(), action_of(number), kr_ipc::now_ms())
                .expect("marks");
        }
        journal
            .settle_channel_end(
                receipts_actor(),
                action_of(2),
                kr_protocol::error::ProtocolError::new(ErrorCode::OutcomeUnknown, ERROR),
                kr_protocol::broker::ActionProvenance::TerminalInput,
                kr_ipc::now_ms(),
            )
            .expect("ends at the channel");
        journal
            .resolve_unfinished_dispatches(kr_ipc::now_ms())
            .expect("resolves");
        journal
            .settle(
                receipts_actor(),
                action_of(3),
                ReceiptState::Applied,
                Some(RESULT),
                None,
                kr_ipc::now_ms(),
            )
            .expect("applies");
        journal
            .settle(
                receipts_actor(),
                action_of(4),
                ReceiptState::Refused,
                None,
                Some(kr_protocol::error::ProtocolError::new(
                    ErrorCode::InvalidArgument,
                    ERROR,
                )),
                kr_ipc::now_ms(),
            )
            .expect("refuses");
    }
    let fields = [
        "action_id",
        "actor_id",
        "channel_end",
        "cursor",
        "event_id",
        "method",
        "method_version",
        "occurrence",
        "recorded_at_ms",
        "state",
    ];
    let check = |page: &AttentionSourcePage| {
        let slice = slice_of(page);
        let states: Vec<ReceiptState> = slice.records.iter().map(|record| record.state).collect();
        assert_eq!(
            states
                .iter()
                .filter(|state| **state == ReceiptState::Unknown)
                .count(),
            4,
            "four actions ended at `unknown`: {states:?}"
        );
        assert!(states.contains(&ReceiptState::Applied) && states.contains(&ReceiptState::Refused));
        for record in &slice.records {
            let record = serde_json::to_value(record).expect("a record encodes");
            let mut named: Vec<&str> = record
                .as_object()
                .expect("an object")
                .keys()
                .map(String::as_str)
                .collect();
            named.sort_unstable();
            assert_eq!(named, fields, "the record names these fields and no other");
            let text = record.to_string();
            for marker in ["INTENT-MARKER", "RESULT-MARKER", "ERROR-MARKER"] {
                assert!(!text.contains(marker), "{marker} reached a record: {text}");
            }
        }
    };
    let off = receipts_page(&host, 0, 256, usize::MAX);
    check(&off);

    let mut attention = host.service.attention_privacy();
    enable_with(&host, &mut attention);
    let on = receipts_page(&host, 0, 256, usize::MAX);
    check(&on);
    assert_eq!(
        slice_of(&on).records,
        slice_of(&off).records,
        "privacy mode changes what a record says of its action in no way"
    );
}

/// KR-REQ-24.20, regression cover (green before the receipts slice too): a text request that
/// names a receipt is answered with no text, for a position that holds a record and for one that
/// holds none.
#[tokio::test(flavor = "multi_thread")]
async fn a_text_request_naming_a_receipt_is_answered_with_no_text() {
    let host = host().await;
    leave_unknown(&host, 1, 1, b"INTENT-MARKER-0e44");
    let cursor = slice_of(&receipts_page(&host, 0, 256, usize::MAX)).records[0]
        .cursor
        .get();
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let answered = text(
        &mut link,
        texts(&[
            (AttentionSource::Receipts, cursor),
            (AttentionSource::Receipts, cursor + 100),
        ]),
    )
    .await;
    assert_eq!(answered.texts.len(), 2);
    for answer in &answered.texts {
        assert_eq!(answer.source, AttentionSource::Receipts);
        assert_eq!(answer.text, Nullable::null());
    }
}

/// KR-REQ-24.11: a session that never changed privacy mode serves its text, live and from its
/// journal, and a journal whose privacy record is gone serves none.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_never_changed_privacy_mode_serves_its_text_and_a_lost_record_serves_none() {
    let host = host().await;
    ask(&host, "r-1", "which branch?");
    notify(&host, "the build finished");
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let live = page(&mut link, sources(0, 0, 0)).await;
    assert_eq!(
        question_texts(&live),
        vec![Some("which branch?".to_owned())]
    );
    assert_eq!(host_texts(&live), vec![Some(said("the build finished"))]);

    let journal = Journal::open_read_only(&host.journal_path).expect("reads the journal");
    let closed = kr_worker::attention_source::page(&journal, &sources(0, 0, 0), 0, 1 << 20, true)
        .expect("reads the page");
    assert_eq!(question_texts(&closed), question_texts(&live));
    assert_eq!(host_texts(&closed), host_texts(&live));
    drop(journal);

    let connection = rusqlite::Connection::open(&host.journal_path).expect("opens the file");
    connection
        .execute_batch("DELETE FROM privacy;")
        .expect("loses the record");
    drop(connection);
    let lost = page(&mut link, sources(0, 0, 0)).await;
    assert!(question_texts(&lost).iter().all(Option::is_none));
    assert!(host_texts(&lost).iter().all(Option::is_none));
    assert_eq!(lost.privacy_generation, Nullable::null());
    let named = text(&mut link, texts(&[(AttentionSource::Questions, 1)])).await;
    assert_eq!(named.texts[0].text, Nullable::null());
}

/// KR-REQ-25.03: a notification's fingerprint is the same whether or not its text is served, so
/// identical notifications are one condition across privacy transitions; the same key makes the
/// same fingerprint from the session's journal once the session is read there, and another key
/// makes another.
#[tokio::test(flavor = "multi_thread")]
async fn a_fingerprint_is_the_same_across_privacy_transitions() {
    let host = host().await;
    notify(&host, "the build finished");
    enable_privacy(&host);
    notify(&host, "the build finished");
    disable_privacy(&host);
    notify(&host, "the build finished");
    notify(&host, "something else");
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let answered = page(&mut link, sources(0, 0, 0)).await;
    let fingerprints: Vec<_> = answered
        .host_events
        .records
        .iter()
        .map(|record| {
            record
                .fingerprint
                .0
                .expect("a notification has a fingerprint")
        })
        .collect();
    assert_eq!(fingerprints[0], fingerprints[1]);
    assert_eq!(fingerprints[1], fingerprints[2]);
    assert_ne!(fingerprints[2], fingerprints[3]);
    assert_eq!(host_texts(&answered)[..2], [None, None]);

    let journal = Journal::open_read_only(&host.journal_path).expect("reads the journal");
    let closed = kr_worker::attention_source::page(&journal, &sources(0, 0, 0), 0, 1 << 20, true)
        .expect("reads the page");
    assert_eq!(
        closed.host_events.records[0].fingerprint.0,
        Some(fingerprints[0])
    );
    let other = kr_worker::attention_source::page(
        &journal,
        &AttentionSourcesRequest {
            fingerprint_key: SecretBytes32::from_bytes([7; 32]),
            ..sources(0, 0, 0)
        },
        0,
        1 << 20,
        true,
    )
    .expect("reads the page");
    assert_ne!(
        other.host_events.records[0].fingerprint.0,
        Some(fingerprints[0])
    );
}

// ---------------------------------------------------------------------------------------------
// Adapter transitions
// ---------------------------------------------------------------------------------------------

/// Asks for pages from the start until one carries `wanted` host events, within the suite's bound.
async fn page_of(link: &mut Link<impl Codec>, wanted: usize) -> AttentionSourcePage {
    let started = tokio::time::Instant::now();
    loop {
        let answered = page(link, sources(0, 0, 0)).await;
        if answered.host_events.records.len() >= wanted {
            return answered;
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the page carries {} host events, not {wanted}",
            answered.host_events.records.len()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// One instance of the session bound to the Claude Code package, admitted in the worker's first
/// frame.
struct Bound {
    _packages: tempfile::TempDir,
    package: kr_protocol::admission::AdmittedPackage,
    instance: kr_protocol::ids::ApplicationInstanceId,
}

fn bound(host: &Host) -> Bound {
    use kr_worker::broker::catalogue::testing;

    let packages = tempfile::tempdir().expect("a directory on the internal disk");
    let source = kr_worker::broker::connectors::fixture::claude_code_package(
        packages.path(),
        std::path::Path::new(kr_worker::broker::connectors::fixture::FORWARDER),
    )
    .expect("the package is written");
    let package = testing::admitted(&source);
    let broker = host.service.broker();
    let frame = testing::admit(
        host.service.plugin_admissions(),
        host.service.connector_sources(),
        broker,
        vec![package.clone()],
        1,
    );
    let instance = kr_protocol::ids::ApplicationInstanceId::new(kr_ipc::new_uuid());
    broker
        .register_instance(
            instance,
            kr_protocol::broker::IntegrationMode::NativeBridge,
            None,
            None,
        )
        .expect("the instance is registered");
    broker
        .bind(
            kr_protocol::ids::BrokerBindingId::new(kr_ipc::new_uuid()),
            instance,
            package.package_digest,
            frame,
            kr_worker::broker::binder::MatchedExecutable {
                path: "/usr/local/bin/claude".to_owned(),
                digest: kr_protocol::scalars::Digest256::from_bytes([3; 32]),
            },
            kr_ipc::now_ms(),
        )
        .expect("the package is bound");
    Bound {
        _packages: packages,
        package,
        instance,
    }
}

/// Hands the worker a second frame in which its repository has revoked the bound release, and
/// returns the warning a person reads about it.
fn revoke(host: &Host, bound: &Bound) -> String {
    use kr_worker::broker::catalogue::testing::{self, Snapshot};

    testing::hand_over(
        host.service.plugin_admissions(),
        host.service.connector_sources(),
        host.service.broker(),
        Snapshot {
            releases: vec![kr_protocol::admission::ReleaseState {
                revocation: Nullable::some(kr_protocol::admission::AdmissionRevocation {
                    reason: "compromised".to_owned(),
                    revoked_at: kr_protocol::scalars::TimestampMs::new(5),
                    statement: "Do not run this release.".to_owned(),
                }),
                ..testing::release_of(&bound.package)
            }],
            ..Snapshot::admitting(2, Vec::new())
        },
    );
    format!(
        "{} {} was revoked by its repository (compromised): Do not run this release.",
        bound.package.plugin_id, bound.package.version
    )
}

/// KR-REQ-25.22: a binding on a release its repository revoked is recorded in the session's
/// journal as a host event of its own kind, which a page carries with its package and its
/// transition and the warning a person reads. With privacy mode on the words are withheld and the
/// transition still travels, so the item is raised and resolved all the same; once the session
/// holds no binding on the package's revoked releases, that is recorded too. An application's
/// notification with the very same words carries no transition.
#[tokio::test(flavor = "multi_thread")]
async fn an_adapter_transition_travels_with_its_package_whether_or_not_its_words_do() {
    let host = host().await;
    let bound = bound(&host);
    let package = &bound.package;
    let broker = host.service.broker();
    let warning = revoke(&host, &bound);
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let revoked = page_of(&mut link, 1).await;
    // Written after the transition, so it pages after it.
    notify(&host, &warning);
    let both = page_of(&mut link, 2).await;
    let adapter = kr_protocol::attention::AdapterNotice {
        plugin_id: package.plugin_id.clone(),
        transition: kr_protocol::attention::AdapterTransition::Revoked,
    };
    assert_eq!(
        revoked.host_events.records[0].adapter.0,
        Some(adapter.clone())
    );
    assert!(!revoked.host_events.records[0].notification);
    assert_eq!(host_texts(&revoked), vec![Some(warning.clone())]);
    let notice = &both.host_events.records[1];
    assert!(
        notice.adapter.0.is_none(),
        "an application's notification carries no transition, whatever it says"
    );
    assert!(notice.notification);
    assert_eq!(notice.text.0.as_deref(), Some(said(&warning).as_str()));

    enable_privacy(&host);
    let withheld = page_of(&mut link, 2).await;
    assert_eq!(
        host_texts(&withheld),
        vec![None, None],
        "the words are withheld"
    );
    assert_eq!(
        withheld.host_events.records[0].adapter.0,
        Some(adapter),
        "and the transition still travels"
    );

    assert!(broker.end(bound.instance));
    let cleared = page_of(&mut link, 3).await;
    assert_eq!(
        cleared.host_events.records[2].adapter.0,
        Some(kr_protocol::attention::AdapterNotice {
            plugin_id: package.plugin_id.clone(),
            transition: kr_protocol::attention::AdapterTransition::Cleared,
        }),
        "the session holds no binding on the revoked release any more"
    );
    assert_eq!(cleared.host_events.records[2].text.0, None);
}

// ---------------------------------------------------------------------------------------------
// A session's own work: turns that ended and commands that failed
// ---------------------------------------------------------------------------------------------

/// Reports a command block to the session as the shell integration's hook does, for the line
/// accepted at prompt generation `generation`.
fn report(host: &Host, generation: u64, command: &str, status: Option<u64>) {
    use kr_protocol::root::{CwdRevision, PromptGeneration, RootCommandBlockParams};
    use kr_worker::fence::{CommandHook, Effects, Step};

    let block = RootCommandBlockParams {
        session_id: host.session_id,
        prompt_generation: PromptGeneration::new(generation),
        command: command.to_owned(),
        started_at_ms: kr_protocol::scalars::TimestampMs::new(1),
        duration_ms: Nullable(status.map(|_| kr_protocol::scalars::DurationMs::new(1))),
        exit_status: Nullable(status.map(U64::new)),
        cwd: "/tmp".to_owned(),
        cwd_revision: CwdRevision::new(0),
    };
    let _ = host
        .service
        .runtime()
        .session()
        .apply_fence_effects(Effects {
            steps: vec![Step::CommandHook(
                RequestId::new(1),
                Box::new(CommandHook::Block(Box::new(block))),
            )],
            ..Effects::default()
        });
}

/// What the session's journal holds as host events, as (kind, detail).
fn journalled(host: &Host) -> Vec<(String, String)> {
    host.service
        .runtime()
        .session()
        .journal()
        .expect("the harness journals its session")
        .host_events()
        .expect("the host events read")
        .into_iter()
        .map(|event| (event.kind, event.detail))
        .collect()
}

/// KR-REQ-18.01 and KR-REQ-14.35: a command that finishes with a status other than nought is one
/// host event, however often the hook says so, and a page carries it with its status whether or
/// not its words are served. The command line is not kept anywhere in the journal, and the words
/// that are served name no identifier.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_command_is_one_record_with_its_status_and_never_its_line() {
    let host = host().await;
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let line = "make deploy-the-secret-thing";

    // It starts, and nothing is recorded; it ends with a status and is recorded once.
    report(&host, 1, line, None);
    assert_eq!(journalled(&host), []);
    report(&host, 1, line, Some(3));
    report(&host, 1, line, Some(3));
    // Two that end well record nothing, and a line that is reported only as ended is recorded.
    report(&host, 2, "true", None);
    report(&host, 2, "true", Some(0));
    report(&host, 3, line, Some(1));
    let kept = journalled(&host);
    assert_eq!(
        kept.iter()
            .map(|(kind, _)| kind.as_str())
            .collect::<Vec<_>>(),
        ["command.completed", "command.completed"],
        "a repeat of an ending is one record, a success is none"
    );
    assert!(
        kept.iter().all(|(_, detail)| !detail.contains("secret")),
        "the journal holds no command line: {kept:?}"
    );

    let served = page_of(&mut link, 2).await;
    let statuses: Vec<_> = served
        .host_events
        .records
        .iter()
        .map(|record| record.session_event.clone())
        .collect();
    assert_eq!(
        statuses,
        [
            Some(
                kr_protocol::attention::SessionEventNotice::CommandCompleted {
                    exit_status: U64::new(3)
                }
            ),
            Some(
                kr_protocol::attention::SessionEventNotice::CommandCompleted {
                    exit_status: U64::new(1)
                }
            ),
        ]
    );
    assert!(
        served
            .host_events
            .records
            .iter()
            .all(|record| !record.notification)
    );
    let words = host_texts(&served);
    assert!(
        words.iter().all(Option::is_some),
        "the words are served: {words:?}"
    );
    assert!(
        words.iter().flatten().all(|words| !words.contains('\n')),
        "the words hold no line of identifiers: {words:?}"
    );

    enable_privacy(&host);
    let withheld = page_of(&mut link, 2).await;
    assert_eq!(
        host_texts(&withheld),
        [None, None],
        "the words are withheld"
    );
    assert!(
        withheld
            .host_events
            .records
            .iter()
            .all(|record| record.session_event.is_some()),
        "and the work still travels"
    );
}

/// KR-REQ-18.01: the words of a host event that carries a line of identifiers are what a text
/// request answers, and not the line: an adapter's warning and a command's ending read as words.
#[tokio::test(flavor = "multi_thread")]
async fn a_text_request_answers_the_words_of_a_record_and_not_its_line_of_identifiers() {
    let host = host().await;
    let bound = bound(&host);
    let warning = revoke(&host, &bound);
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    // The warning is written by the task that records the broker's notices, so it is read before
    // the command is reported: the command's record then comes second.
    let adapter = page_of(&mut link, 1).await.host_events.records[0]
        .sequence
        .get();
    let answered = text(&mut link, texts(&[(AttentionSource::HostEvents, adapter)])).await;
    assert_eq!(
        answered.texts[0].text.0.as_deref(),
        Some(warning.as_str()),
        "the adapter's warning, and not the package's line before it"
    );

    report(&host, 1, "false", Some(2));
    let served = page_of(&mut link, 2).await;
    let command = served.host_events.records[1].sequence.get();
    let answered = text(&mut link, texts(&[(AttentionSource::HostEvents, command)])).await;
    assert_eq!(
        answered.texts[0].text.0, served.host_events.records[1].text.0,
        "the command's words are the ones the page carried"
    );
}

/// The journal's write lock, held by a connection of the test's own as another writer holds it,
/// until this is dropped, which rolls its transaction back. A write the session makes meanwhile
/// waits out the store's busy timeout and is refused.
struct WriteLock {
    _holding: rusqlite::Connection,
}

impl WriteLock {
    fn take(host: &Host) -> Self {
        let connection = rusqlite::Connection::open(&host.journal_path).expect("opens the journal");
        connection
            .execute_batch("BEGIN IMMEDIATE")
            .expect("takes the write lock");
        Self {
            _holding: connection,
        }
    }
}

/// Waits until the journal has opened `count` faults since the session started.
async fn faults_opened(health: &kr_worker::persistence::JournalHealth, count: u64) {
    let started = tokio::time::Instant::now();
    while health.faults_opened() < count {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the journal refuses the write"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// KR-REQ-25.22: a transition the journal refuses is kept, in order, and written once the journal
/// has recovered, though nothing queues it again: the revocation's warning after one refusal, and
/// the clearing after another, with no change of the release's state in between.
///
/// Each transition is queued before the lock is taken, so the only write the lock refuses is the
/// notice's own, and this test's runtime runs nothing else until it waits. Only the journal
/// recovers before each notice is looked for, so what brings the write is the journal's recovery,
/// not the broker's or another notice.
#[tokio::test]
async fn an_adapter_transition_the_journal_refuses_is_written_once_the_journal_recovers() {
    let host = host().await;
    let bound = bound(&host);
    let health = Arc::clone(
        host.service
            .runtime()
            .session()
            .journal_mut()
            .expect("the session has a journal")
            .health(),
    );
    let opened = health.faults_opened();
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;

    let warning = revoke(&host, &bound);
    let lock = WriteLock::take(&host);
    faults_opened(&health, opened + 1).await;
    drop(lock);
    assert!(
        page(&mut link, sources(0, 0, 0))
            .await
            .host_events
            .records
            .is_empty(),
        "nothing is written while the journal refuses"
    );
    assert!(
        host.service.runtime().session().recover_journal().is_some(),
        "the journal writes its gap and recovers"
    );
    let revoked = page_of(&mut link, 1).await;
    assert_eq!(
        revoked.host_events.records[0].adapter.0,
        Some(kr_protocol::attention::AdapterNotice {
            plugin_id: bound.package.plugin_id.clone(),
            transition: kr_protocol::attention::AdapterTransition::Revoked,
        })
    );
    assert_eq!(host_texts(&revoked), vec![Some(warning)]);
    // The broker's half of the recovery, as the host's maintenance takes it.
    host.service.recover_storage_now();

    assert!(host.service.broker().end(bound.instance));
    let lock = WriteLock::take(&host);
    faults_opened(&health, opened + 2).await;
    drop(lock);
    assert!(
        host.service.runtime().session().recover_journal().is_some(),
        "the journal writes its gap and recovers"
    );
    let cleared = page_of(&mut link, 2).await;
    assert_eq!(
        cleared.host_events.records[1].adapter.0,
        Some(kr_protocol::attention::AdapterNotice {
            plugin_id: bound.package.plugin_id.clone(),
            transition: kr_protocol::attention::AdapterTransition::Cleared,
        }),
        "the clearing the journal refused is written once it recovers"
    );
}

// ---------------------------------------------------------------------------------------------
// The journal's privacy record
// ---------------------------------------------------------------------------------------------

/// Turns a current journal back into what the previous version wrote.
fn as_previous_version(path: &std::path::Path) {
    let connection = rusqlite::Connection::open(path).expect("opens the file");
    connection
        .execute_batch(
            "ALTER TABLE privacy DROP COLUMN questions_head;
             ALTER TABLE privacy DROP COLUMN host_events_head;
             UPDATE schema_version SET version = 5;",
        )
        .expect("writes the previous version's shape");
}

/// KR-REQ-24.11: a journal starts with privacy mode off and nothing before it; one the previous
/// version wrote is brought forward with the record it lacks when it never changed privacy mode,
/// and with its sources' present heads when it did, so nothing from before is served for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_journal_is_brought_forward_to_the_privacy_record_it_needs() {
    let temp = tempfile::tempdir().expect("a temporary directory");
    let directory = temp.path();

    let fresh = directory.join("fresh.db");
    let journal = Journal::open(&fresh).expect("creates a journal");
    let record = journal.read_privacy().expect("reads").expect("a record");
    assert_eq!(
        (
            record.generation,
            record.enabled,
            record.questions_head,
            record.host_events_head
        ),
        (0, false, 0, 0)
    );
    drop(journal);

    // Never changed: the record is written for it, and everything it holds is served.
    let never = directory.join("never.db");
    {
        let mut journal = Journal::open(&never).expect("creates a journal");
        record_notice(&mut journal, "held from before");
    }
    as_previous_version(&never);
    rusqlite::Connection::open(&never)
        .expect("opens")
        .execute_batch("DELETE FROM privacy;")
        .expect("the previous version kept no record for it");
    let journal = Journal::open(&never).expect("migrates");
    let record = journal.read_privacy().expect("reads").expect("a record");
    assert_eq!((record.enabled, record.host_events_head), (false, 0));
    let served = kr_worker::attention_source::page(&journal, &sources(0, 0, 0), 0, 1 << 20, true)
        .expect("reads the page");
    assert_eq!(host_texts(&served), vec![Some(said("held from before"))]);
    drop(journal);

    // Changed before: the heads are where the sources stand, so what it held is not served.
    let changed = directory.join("changed.db");
    {
        let mut journal = Journal::open(&changed).expect("creates a journal");
        record_notice(&mut journal, "held from before");
        journal
            .record_privacy(2, false, kr_ipc::now_ms())
            .expect("records a transition");
    }
    as_previous_version(&changed);
    let journal = Journal::open(&changed).expect("migrates");
    let record = journal.read_privacy().expect("reads").expect("a record");
    assert_eq!((record.generation, record.host_events_head), (2, 1));
    let withheld = kr_worker::attention_source::page(&journal, &sources(0, 0, 0), 0, 1 << 20, true)
        .expect("reads the page");
    assert_eq!(host_texts(&withheld), vec![None]);
}

fn record_notice(journal: &mut Journal, body: &str) {
    journal
        .record_host_events(
            [&kr_term::sideeffect::SideEffect {
                kind: kr_term::sideeffect::SideEffectKind::Notification {
                    title: None,
                    body: body.to_owned(),
                    id: None,
                    urgency: kr_term::sideeffect::NotificationUrgency::Normal,
                    display: kr_term::sideeffect::NotificationDisplay::Always,
                },
                destination: kr_term::sideeffect::SideEffectDestination::HostEvent,
                at: 0,
            }],
            kr_ipc::now_ms(),
        )
        .expect("the journal records it");
}

// ---------------------------------------------------------------------------------------------
// The privacy fence
// ---------------------------------------------------------------------------------------------

/// Raises a privacy transition on a task of its own, as the caller that enables privacy mode does.
fn raise(host: &Host) -> tokio::task::JoinHandle<kr_worker::service::PrivacyTransition> {
    let service = Arc::clone(&host.service);
    tokio::spawn(async move { service.raise_privacy_transition().await })
}

/// Enables privacy mode with the worker's attention subsystem among those it drives.
fn enable_with(host: &Host, attention: &mut kr_worker::attention_fence::AttentionPrivacy) {
    let mut session = host.service.runtime().session();
    let next = session.privacy().generation().next();
    session
        .enable_privacy(next, &mut [attention])
        .expect("privacy mode is enabled");
}

fn reconciled(host: &Host, attention: &kr_worker::attention_fence::AttentionPrivacy) -> bool {
    host.service
        .runtime()
        .session()
        .reconcile_privacy(&[attention])
        .is_complete()
}

/// KR-REQ-24.11: each attention connection starts with the worker's statement of its fence, and
/// statements share one order across connections.
#[tokio::test(flavor = "multi_thread")]
async fn each_attention_connection_starts_with_a_statement_of_the_fence() {
    let host = host().await;
    let older = daemon(&host, ControllerConnectionRole::Attention).await;
    let newer = daemon(&host, ControllerConnectionRole::Attention).await;
    let (first, second) = (&older.statements[0], &newer.statements[0]);
    assert!(!first.raised && !second.raised);
    assert_eq!(first.generation, Nullable::some(U64::ZERO));
    assert!(
        first.sequence < second.sequence,
        "one order across connections"
    );
}

/// KR-REQ-24.11: text in flight when privacy mode is enabled, with a daemon that acknowledges the
/// raise. The raise returns at the acknowledgement without waiting out the text already answered
/// with, since that daemon has stopped releasing it; no answer carries text while the transition
/// is raised; and the settling statement carries the generation committed.
#[tokio::test(flavor = "multi_thread")]
async fn an_acknowledged_raise_lets_the_commit_proceed_at_once() {
    let host = host().await;
    notify(&host, "before");
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let before = text(&mut link, texts(&[(AttentionSource::HostEvents, 1)])).await;
    assert_eq!(before.texts[0].text, Nullable::some(said("before")));
    let leased_until = before.release_until_boot_ms.get();
    assert!(leased_until > kr_ipc::clock::boot_elapsed_ms());

    let raising = raise(&host);
    let raised = link.statement(Duration::from_secs(5)).await;
    assert!(raised.raised);
    link.acknowledge(&raised).await;
    let transition = tokio::time::timeout(Duration::from_secs(2), raising)
        .await
        .expect("the raise returns at the acknowledgement")
        .expect("the raise finishes");
    assert!(
        kr_ipc::clock::boot_elapsed_ms() < leased_until,
        "it did not wait out the lease the acknowledging daemon covers"
    );

    let during = text(&mut link, texts(&[(AttentionSource::HostEvents, 1)])).await;
    assert_eq!(during.texts[0].text, Nullable::null());
    assert_eq!(during.release_until_boot_ms, U64::ZERO);

    let mut attention = host.service.attention_privacy();
    enable_with(&host, &mut attention);
    transition.settle().await;
    let settled = link.statement(Duration::from_secs(5)).await;
    assert!(!settled.raised);
    assert_eq!(settled.generation, Nullable::some(U64::new(1)));
    assert!(settled.sequence > raised.sequence);
}

/// KR-REQ-24.11: text in flight when privacy mode is enabled, with a daemon that does not answer
/// the raise. The commit waits until every lease the worker issued has ended, so text answered
/// before the raise cannot be released after the commit whatever that daemon holds, and a text
/// request while the transition is raised is answered with none.
#[tokio::test(flavor = "multi_thread")]
async fn without_an_acknowledgement_the_commit_waits_out_the_last_lease() {
    let host = host().await;
    notify(&host, "before");
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let before = text(&mut link, texts(&[(AttentionSource::HostEvents, 1)])).await;
    let leased_until = before.release_until_boot_ms.get();
    assert!(leased_until > 0);

    let raising = raise(&host);
    let raised = link.statement(Duration::from_secs(5)).await;
    assert!(raised.raised, "the raise is stated, and never acknowledged");
    let during = text(&mut link, texts(&[(AttentionSource::HostEvents, 1)])).await;
    assert_eq!(during.texts[0].text, Nullable::null());

    let transition = tokio::time::timeout(Duration::from_secs(15), raising)
        .await
        .expect("the raise returns once the lease has ended")
        .expect("the raise finishes");
    let returned = kr_ipc::clock::boot_elapsed_ms();
    assert!(
        returned >= leased_until,
        "returned at {returned}, before the lease ended at {leased_until}"
    );
    assert!(
        returned < leased_until + 2_000,
        "and not long after it: {returned} against {leased_until}"
    );
    transition.settle().await;
    let settled = link.statement(Duration::from_secs(5)).await;
    assert!(!settled.raised);
    assert_eq!(
        settled.generation,
        Nullable::some(U64::ZERO),
        "nothing was committed"
    );
}

/// KR-REQ-24.11: the answer to a wait for a command's end, with a daemon that acknowledges the
/// raise. The lease of that answer is made for a program on this computer and under a key that no
/// generation of the daemon is, so the daemon's acknowledgement does not cover it: the raise does
/// not return at the acknowledgement, and returns once the lease has ended.
#[tokio::test(flavor = "multi_thread")]
async fn an_acknowledged_raise_still_waits_out_the_lease_of_an_answer_to_a_wait() {
    use kr_protocol::session_command_result::{
        CommandResultState, SessionCommandResultParams, SessionCommandResultResult,
    };
    let host = host_in(true, true, ShellMode::Managed).await;
    host.service.runtime().session().feed_command_block(
        kr_protocol::root::RootCommandBlockParams {
            session_id: host.session_id,
            prompt_generation: kr_protocol::root::PromptGeneration::new(1),
            command: "make test".to_owned(),
            started_at_ms: TimestampMs::new(1_700_000_000_000),
            duration_ms: Nullable::null(),
            exit_status: Nullable::null(),
            cwd: "/work".to_owned(),
            cwd_revision: kr_protocol::root::CwdRevision::new(1),
        },
    );
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let mut owner = LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let answer: SessionCommandResultResult = tokio::time::timeout(
        Duration::from_secs(10),
        owner.request(
            Method::SessionCommandResult,
            &SessionCommandResultParams {
                session_id: host.session_id,
                wait_id: kr_protocol::ids::CommandWaitId::new(kr_ipc::new_uuid()),
                serial: Nullable::null(),
            },
        ),
    )
    .await
    .expect("the worker answers in time")
    .expect("the call reaches the worker")
    .expect("the worker answers")
    .to_typed()
    .expect("decodes");
    assert_eq!(
        answer,
        SessionCommandResultResult::of(CommandResultState::Running, 1)
    );

    let mut raising = raise(&host);
    let raised = link.statement(Duration::from_secs(5)).await;
    assert!(raised.raised, "the raise is stated");
    link.acknowledge(&raised).await;
    // The lease of the answer lasts five seconds, and a raise that the acknowledgement let go of
    // would have returned long before this second is over.
    let early = tokio::time::timeout(Duration::from_secs(1), &mut raising).await;
    assert!(
        early.is_err(),
        "the raise did not return at the acknowledgement, which does not cover the lease of the \
         answer to a wait"
    );
    let transition = tokio::time::timeout(Duration::from_secs(15), raising)
        .await
        .expect("the raise returns once the lease has ended")
        .expect("the raise finishes");
    transition.settle().await;
    let settled = link.statement(Duration::from_secs(5)).await;
    assert!(!settled.raised);
}

/// KR-REQ-24.11: a request that names a generation behind the worker's is answered with no text,
/// compared with the generation that decided the answer, and a held page that does is answered at
/// once, so the daemon learns a transition without waiting for the request's bound.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_behind_the_worker_s_generation_gets_no_text_and_its_page_at_once() {
    let host = host().await;
    enable_privacy(&host);
    disable_privacy(&host);
    notify(&host, "after");
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    assert_eq!(
        link.recorded,
        Some(2),
        "the first statement names the generation"
    );

    link.send(&ControlFrame::AttentionText(AttentionTextRequest {
        recorded_generation: Nullable::some(U64::ZERO),
        ..texts(&[(AttentionSource::HostEvents, 1)])
    }))
    .await
    .expect("writes the request");
    let Answer::Texts(behind) = within(&mut link, Duration::from_secs(5)).await else {
        panic!("expected text");
    };
    assert_eq!(behind.texts[0].text, Nullable::null());
    assert_eq!(behind.privacy_generation, Nullable::some(U64::new(2)));
    let current = text(&mut link, texts(&[(AttentionSource::HostEvents, 1)])).await;
    assert_eq!(current.texts[0].text, Nullable::some(said("after")));

    link.send(&ControlFrame::AttentionSources(AttentionSourcesRequest {
        recorded_generation: Nullable::some(U64::new(1)),
        ..sources(0, 1, 20_000)
    }))
    .await
    .expect("writes the request");
    let Answer::Page(page) = within(&mut link, Duration::from_secs(2)).await else {
        panic!("expected the page at once");
    };
    assert_eq!(page.privacy_generation, Nullable::some(U64::new(2)));
}

/// KR-REQ-24.11: privacy mode reports complete only once a request on the current attention
/// connection names the generation it committed; a connection that replaces it starts from none.
#[tokio::test(flavor = "multi_thread")]
async fn privacy_mode_completes_once_the_current_connection_names_the_generation() {
    let host = host().await;
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let mut attention = host.service.attention_privacy();
    enable_with(&host, &mut attention);
    assert!(
        !reconciled(&host, &attention),
        "the daemon has recorded nothing yet"
    );

    // A request naming the generation before it completes nothing.
    link.send(&ControlFrame::AttentionText(texts(&[])))
        .await
        .expect("writes the request");
    let _ = within(&mut link, Duration::from_secs(5)).await;
    assert!(!reconciled(&host, &attention));

    // One naming it does.
    let _ = page(&mut link, sources(0, 0, 0)).await;
    assert_eq!(link.recorded, Some(1));
    let _ = text(&mut link, texts(&[])).await;
    assert!(reconciled(&host, &attention));

    // A newer connection starts from none, and completes it once it names the generation too.
    let mut newer = daemon(&host, ControllerConnectionRole::Attention).await;
    assert!(!reconciled(&host, &attention));
    let _ = text(&mut newer, texts(&[])).await;
    assert!(reconciled(&host, &attention));
}

/// KR-REQ-24.11: one transition is raised at a time. A second raise waits until the first is
/// settled, and a transition dropped without being settled is settled then.
#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_transition_is_settled_and_a_second_raise_waits_for_it() {
    let host = host().await;
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let raising = raise(&host);
    let first = link.statement(Duration::from_secs(5)).await;
    link.acknowledge(&first).await;
    let transition = raising.await.expect("the first raise finishes");

    let second = raise(&host);
    assert!(
        tokio::time::timeout(Duration::from_millis(500), link.client.recv())
            .await
            .is_err(),
        "the second raise states nothing while the first is raised"
    );
    drop(transition);
    let mut stated = [
        link.statement(Duration::from_secs(5)).await,
        link.statement(Duration::from_secs(5)).await,
    ];
    stated.sort_by_key(|statement| statement.sequence);
    assert!(!stated[0].raised, "the dropped transition is settled first");
    assert!(stated[1].raised, "then the second is raised");
    link.acknowledge(&stated[1]).await;
    tokio::time::timeout(Duration::from_secs(2), second)
        .await
        .expect("the second raise returns")
        .expect("the second raise finishes")
        .settle()
        .await;
    assert!(!link.statement(Duration::from_secs(5)).await.raised);
}

/// KR-REQ-24.11: a statement the worker cannot write within its bound ends the attention
/// connection, and the next connection's first statement carries the fence as it is by then: the
/// transition still raised, and then its settlement.
///
/// The connection's writer is held busy, so the raise's statement waits for its turn until its
/// bound passes; a statement the peer has part of when the bound passes is the bounded write's own
/// test, in the service.
#[tokio::test(flavor = "multi_thread")]
async fn a_statement_that_cannot_be_written_ends_the_connection() {
    let host = host().await;
    let mut older = daemon(&host, ControllerConnectionRole::Attention).await;
    let held = host
        .service
        .hold_attention_turn()
        .await
        .expect("an attention connection");

    let transition = tokio::time::timeout(Duration::from_secs(20), raise(&host))
        .await
        .expect("the raise returns")
        .expect("the raise finishes");
    // The older connection has ended, and the raise never went out on it.
    tokio::time::timeout(Duration::from_secs(20), async {
        while let Ok(frame) = older.client.recv().await {
            assert!(
                !matches!(frame, ControlFrame::AttentionBarrier(_)),
                "no statement went out while the writer was busy: {frame:?}"
            );
        }
    })
    .await
    .expect("the older connection ends");
    drop(held);

    let mut newer = daemon(&host, ControllerConnectionRole::Attention).await;
    assert!(
        newer.statements[0].raised,
        "the next connection's first statement says the transition is still raised"
    );
    transition.settle().await;
    let settled = newer.statement(Duration::from_secs(5)).await;
    assert!(!settled.raised);
}

/// KR-REQ-24.11: a worker that cannot read its journal's privacy generation cannot say where the
/// session stands, so its statement keeps the daemon's barrier raised, and the connection is ended
/// so the next one states the fence again.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_that_cannot_read_its_generation_keeps_the_barrier() {
    let host = host_with(false).await;
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let first = &link.statements[0];
    assert!(first.raised, "the barrier stays raised");
    assert_eq!(first.generation, Nullable::null());
    tokio::time::timeout(Duration::from_secs(10), async {
        while link.client.recv().await.is_ok() {}
    })
    .await
    .expect("the connection ends");
}

/// KR-REQ-24.11: a settlement whose caller stops waiting for it while the connection's writer is
/// busy is still stated: the statement is its own task's, not the caller's.
///
/// The writer is held busy, the settlement is seen to have begun (the fence is settled and its
/// statement is waiting for the writer), and only then does its caller stop waiting.
#[tokio::test(flavor = "multi_thread")]
async fn a_settlement_whose_caller_stops_waiting_is_still_stated() {
    let host = host().await;
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let raising = raise(&host);
    let raised = link.statement(Duration::from_secs(5)).await;
    link.acknowledge(&raised).await;
    let transition = raising.await.expect("the raise finishes");

    let held = host
        .service
        .hold_attention_turn()
        .await
        .expect("an attention connection");
    let settling = tokio::spawn(transition.settle());
    tokio::time::timeout(Duration::from_secs(5), async {
        while host.service.attention_transition_raised() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the settlement begins");
    assert!(
        !settling.is_finished(),
        "the settlement waits for the writer"
    );
    settling.abort();
    assert!(
        settling.await.is_err_and(|error| error.is_cancelled()),
        "its caller stopped waiting before it was stated"
    );

    // Freeing the writer lets the statement go, though nobody waits for it any more.
    drop(held);
    let settled = link.statement(Duration::from_secs(5)).await;
    assert!(!settled.raised);
    assert_eq!(settled.generation, Nullable::some(U64::ZERO));
}

/// KR-REQ-24.11: a settlement that cannot be written ends the connection, and the next
/// connection's first statement settles the transition at the generation committed.
///
/// The connection's writer is held busy past the settlement's bound.
#[tokio::test(flavor = "multi_thread")]
async fn a_settlement_that_cannot_be_written_is_stated_by_the_next_connection() {
    let host = host().await;
    let mut older = daemon(&host, ControllerConnectionRole::Attention).await;
    let raising = raise(&host);
    let raised = older.statement(Duration::from_secs(5)).await;
    older.acknowledge(&raised).await;
    let transition = raising.await.expect("the raise finishes");
    let mut attention = host.service.attention_privacy();
    enable_with(&host, &mut attention);

    let held = host
        .service
        .hold_attention_turn()
        .await
        .expect("an attention connection");
    tokio::time::timeout(Duration::from_secs(10), transition.settle())
        .await
        .expect("the settlement gives up at its bound");
    tokio::time::timeout(Duration::from_secs(20), async {
        while let Ok(frame) = older.client.recv().await {
            assert!(
                !matches!(frame, ControlFrame::AttentionBarrier(_)),
                "the settlement never went out on the older connection: {frame:?}"
            );
        }
    })
    .await
    .expect("the older connection ends");
    drop(held);

    let newer = daemon(&host, ControllerConnectionRole::Attention).await;
    let first = &newer.statements[0];
    assert!(!first.raised, "the next connection settles the transition");
    assert_eq!(first.generation, Nullable::some(U64::new(1)));
}

/// KR-REQ-24.11: enable, disable and enable in quick succession, each enable raised and
/// acknowledged, are stated in order, each settlement with the generation it committed.
#[tokio::test(flavor = "multi_thread")]
async fn enable_disable_and_enable_are_stated_in_order() {
    let host = host().await;
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let mut attention = host.service.attention_privacy();

    let raising = raise(&host);
    let first = link.statement(Duration::from_secs(5)).await;
    link.acknowledge(&first).await;
    let transition = raising.await.expect("the first raise finishes");
    enable_with(&host, &mut attention);
    transition.settle().await;
    let first_settled = link.statement(Duration::from_secs(5)).await;

    disable_privacy(&host);

    let raising = raise(&host);
    let second = link.statement(Duration::from_secs(5)).await;
    link.acknowledge(&second).await;
    let transition = raising.await.expect("the second raise finishes");
    enable_with(&host, &mut attention);
    transition.settle().await;
    let second_settled = link.statement(Duration::from_secs(5)).await;

    let stated: Vec<(bool, Option<u64>)> = [&first, &first_settled, &second, &second_settled]
        .iter()
        .map(|statement| (statement.raised, statement.generation.0.map(U64::get)))
        .collect();
    assert_eq!(
        stated,
        vec![
            (true, Some(0)),
            (false, Some(1)),
            (true, Some(2)),
            (false, Some(3))
        ]
    );
    let sequences: Vec<U64> = [&first, &first_settled, &second, &second_settled]
        .iter()
        .map(|statement| statement.sequence)
        .collect();
    assert!(sequences.windows(2).all(|pair| pair[0] < pair[1]));
}

/// KR-REQ-24.11: a disable committed between a raise and its enable leaves the transition raised:
/// no answer carries text until the enable is settled, and the settlement names the generation
/// the enable committed.
#[tokio::test(flavor = "multi_thread")]
async fn a_disable_between_a_raise_and_its_enable_keeps_the_transition_raised() {
    let host = host().await;
    enable_privacy(&host);
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let raising = raise(&host);
    let raised = link.statement(Duration::from_secs(5)).await;
    link.acknowledge(&raised).await;
    let transition = raising.await.expect("the raise finishes");

    disable_privacy(&host);
    notify(&host, "after the disable");
    // Named at the generation the disable committed, so nothing but the raise can withhold it.
    link.send(&ControlFrame::AttentionText(AttentionTextRequest {
        recorded_generation: Nullable::some(U64::new(2)),
        ..texts(&[(AttentionSource::HostEvents, 1)])
    }))
    .await
    .expect("writes the request");
    let Answer::Texts(during) = within(&mut link, Duration::from_secs(5)).await else {
        panic!("expected text");
    };
    assert_eq!(during.privacy_generation, Nullable::some(U64::new(2)));
    assert_eq!(
        during.texts[0].text,
        Nullable::null(),
        "no text while the transition is raised"
    );

    let mut attention = host.service.attention_privacy();
    enable_with(&host, &mut attention);
    transition.settle().await;
    let settled = link.statement(Duration::from_secs(5)).await;
    assert!(!settled.raised);
    assert_eq!(settled.generation, Nullable::some(U64::new(3)));
}

/// The same request once the transition is settled and privacy mode turned off again carries its
/// text, so what withheld it above was the raise.
#[tokio::test(flavor = "multi_thread")]
async fn text_withheld_only_by_a_raise_is_served_once_it_is_settled() {
    let host = host().await;
    enable_privacy(&host);
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let raising = raise(&host);
    let raised = link.statement(Duration::from_secs(5)).await;
    link.acknowledge(&raised).await;
    let transition = raising.await.expect("the raise finishes");
    disable_privacy(&host);
    notify(&host, "after the disable");
    transition.settle().await;
    let _ = link.statement(Duration::from_secs(5)).await;
    link.send(&ControlFrame::AttentionText(AttentionTextRequest {
        recorded_generation: Nullable::some(U64::new(2)),
        ..texts(&[(AttentionSource::HostEvents, 1)])
    }))
    .await
    .expect("writes the request");
    let Answer::Texts(after) = within(&mut link, Duration::from_secs(5)).await else {
        panic!("expected text");
    };
    assert_eq!(
        after.texts[0].text,
        Nullable::some(said("after the disable"))
    );
}

/// KR-REQ-24.11: a journal that holds no privacy record serves no text, and its statement names no
/// generation; but the journal was read, so the connection stays and its pages go on being read.
#[tokio::test(flavor = "multi_thread")]
async fn a_journal_with_no_privacy_record_keeps_its_connection() {
    let host = host().await;
    ask(&host, "r-1", "which branch?");
    let connection = rusqlite::Connection::open(&host.journal_path).expect("opens the file");
    connection
        .execute_batch("DELETE FROM privacy;")
        .expect("loses the record");
    drop(connection);
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let first = &link.statements[0];
    assert!(first.raised, "no generation named, so no barrier lowered");
    assert_eq!(first.generation, Nullable::null());
    let answered = page(&mut link, sources(0, 0, 0)).await;
    assert_eq!(
        answered.questions.records.len(),
        1,
        "the records are still read"
    );
    assert!(question_texts(&answered).iter().all(Option::is_none));
    assert_eq!(answered.privacy_generation, Nullable::null());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unexplained_release_withholds_both_attention_reads() {
    let host = host().await;
    ask(&host, "r-1", "earlier question");
    notify(&host, "earlier event");
    let mut link = daemon(&host, ControllerConnectionRole::Attention).await;
    let open = page(&mut link, sources(0, 0, 0)).await;
    assert!(question_texts(&open)[0].is_some());
    assert!(host_texts(&open)[0].is_some());
    let _ = host
        .service
        .runtime()
        .session()
        .disable_privacy(kr_worker::privacy::PrivacyGeneration::new(2));
    let held = page(&mut link, sources(0, 0, 0)).await;
    assert_eq!(
        question_texts(&held),
        vec![None],
        "unresolved question visible"
    );
    assert_eq!(host_texts(&held), vec![None], "unresolved event visible");
    let named = text(
        &mut link,
        texts(&[
            (AttentionSource::Questions, 1),
            (AttentionSource::HostEvents, 1),
        ]),
    )
    .await;
    assert_eq!(named.texts.len(), 2);
    assert!(
        named.texts.iter().all(|one| one.text.0.is_none()),
        "unresolved text visible"
    );
}
