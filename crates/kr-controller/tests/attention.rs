//! The environment's attention store, as the control daemon hosts it.
//!
//! Two kinds of test are here. The store's reading of sessions is proved against real workers in
//! this process: each has its own journal and endpoint, and the store reaches it over an attention
//! connection as the daemon does, so the pages, the held request, the text, a closed session's
//! journal and an unaccounted closure are all the real thing. The group's methods are proved
//! against a whole daemon on its own socket and over the network, where a paired device reads under
//! its grant.

#[cfg(unix)]
mod gateway_support;
mod net_support;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use kr_controller::attention::{AttentionModule, Caller, ClosedJournal, Reach};
use kr_controller::authority::AdmittedMutation;
use kr_controller::directory::KnownWorker;
use kr_crypto::keys::DeviceKeys;
use kr_ipc::client::{BoundLink, LocalClient};
use kr_ipc::endpoint::Listener;
use kr_ipc::verify::{ControllerIdentity, WorkerIdentity};
use kr_protocol::attention::{
    AttentionAcknowledgeParams, AttentionAcknowledgeResult, AttentionAutomationSubject,
    AttentionGap, AttentionItem, AttentionItemRevision, AttentionLevel, AttentionQuietHoursParams,
    AttentionQuietHoursResult, AttentionReadParams, AttentionReadResult, AttentionRule,
    AttentionSource, LogViewState, QuietHours, ReviewAcknowledgeParams, ReviewAcknowledgeResult,
    ReviewReadParams, ReviewReadResult, ReviewState, ReviewSubject, VisitAcknowledgeParams,
    VisitAcknowledgeResult, VisitChangedParams, VisitChangedResult,
};
use kr_protocol::automation::WorkflowDefinition;
use kr_protocol::envelope::{ActionTarget, ControlFrame, ParamsValue, Request};
use kr_protocol::error::ErrorCode;
use kr_protocol::grant::SessionSelector;
use kr_protocol::hello::PROTOCOL_VERSION;
use kr_protocol::identity::{DesktopBinding, WorkerProfile};
use kr_protocol::ids::{
    ActionId, ActorId, AgentTurnId, BuildId, CausalRootId, ConnectionId, ControllerGeneration,
    GrantId, RequestId, SessionEpoch, SessionId, WorkflowId, WorkflowRunId,
};
use kr_protocol::local::ControllerConnectionRole;
use kr_protocol::method::{Method, MethodGroup, MethodVersion, REGISTRY};
use kr_protocol::numbering::OFFSET_FLOOR;
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{DurationMs, Nullable, TimestampMs, U64};
use kr_protocol::session::{Dimensions, DisplayNumber, ShellMode};
use kr_worker::runtime::SessionRuntime;
use kr_worker::service::{ServiceBinding, WorkerService};
use kr_worker::session::{Session, SessionConfig};

// ---------------------------------------------------------------------------------------------
// Workers in this process
// ---------------------------------------------------------------------------------------------

struct Worker {
    service: Arc<WorkerService>,
    #[cfg(unix)]
    identity: Arc<WorkerIdentity>,
    #[cfg(unix)]
    binding: ServiceBinding,
    session_id: SessionId,
    journal_path: PathBuf,
    known: KnownWorker,
    controller: Arc<ControllerIdentity>,
    boot: kr_protocol::identity::BootIdentity,
    /// The task that serves the worker's endpoint, which a restart ends.
    #[cfg_attr(not(unix), allow(dead_code))]
    serving: tokio::task::JoinHandle<kr_worker::Result<()>>,
    _ending: kr_ipc::testing::Serving,
    _closing: kr_worker::testing::ClosedOnDrop,
    // Declared last: the directory is removed after every field above has let go of its files.
    _temp: kr_ipc::testing::TempHost,
}

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

async fn worker() -> Worker {
    worker_for(SessionId::new(kr_ipc::new_uuid())).await
}

/// A worker for the session named, on an environment tree of its own.
async fn worker_for(session_id: SessionId) -> Worker {
    worker_running(session_id, "sleep 30").await
}

/// A worker for the session named whose shell runs `script`, which can print what an application
/// prints.
async fn worker_running(session_id: SessionId, script: &str) -> Worker {
    let temp = kr_ipc::testing::TempHost::create();
    let display_number = DisplayNumber::new(1);
    let environment = temp.environment();
    let environment_id = temp.environment_id();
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
        display_number,
        shell: kr_worker::testing::posix_script(script),
        shell_mode: ShellMode::NativeCompat,
        worker_profile: WorkerProfile::HeadlessUser,
        desktop: DesktopBinding::none(),
        dimensions: Dimensions::new(80, 24),
        journal_path: Some(journal_path.clone()),
        spool_directory: Some(environment.session_spool(session_id)),
        worker_endpoint: None,
        send_queue_bytes: 1024 * 1024,
        resident_bytes: 64 * 1024,
        time: kr_worker::action::time::TimeSources::system(),
        launch_profile: kr_protocol::session::LaunchProfile::default(),
    };
    let mut session = Session::open(config).expect("opens the session");
    session.launch().expect("launches the shell");
    let runtime = Arc::new(
        SessionRuntime::start(session, Arc::new(kr_ipc::clock::SystemSharedClock))
            .expect("starts the runtime"),
    );
    let endpoint = environment
        .worker_endpoint(display_number)
        .expect("an endpoint");
    let listener = Listener::bind(&endpoint).expect("binds the endpoint");
    let binding = ServiceBinding {
        environment_id,
        boot_identity: boot.clone(),
        controller_public_key: *controller.public_key(),
        controller_generation: ControllerGeneration::new(1),
        journal_path: Some(journal_path.clone()),
        build_id: build(),
    };
    let service = Arc::new(
        WorkerService::new(
            Arc::clone(&runtime),
            Arc::clone(&identity),
            endpoint.clone(),
            binding.clone(),
        )
        .expect("a worker service"),
    );
    let serving = tokio::spawn(Arc::clone(&service).serve(listener));
    let ending = kr_ipc::testing::Serving::guarding(&serving);
    let known = KnownWorker {
        level: kr_protocol::retained::Level::this(),
        release: None,
        gateway_peer_check: None,
        descriptor: kr_protocol::worker::WorkerDescriptor {
            session_id,
            session_epoch: SessionEpoch::V1,
            environment_id,
            display_number,
            boot_identity: boot.clone(),
            process_start_identity: process,
            protocol_version: PROTOCOL_VERSION,
            endpoint: endpoint.as_text(),
            worker_public_key: *identity.public_key(),
            worker_profile: WorkerProfile::HeadlessUser,
            published_at_ms: kr_ipc::now_ms(),
        },
        endpoint,
    };
    Worker {
        _closing: kr_worker::testing::ClosedOnDrop::of(&runtime),
        _temp: temp,
        #[cfg(unix)]
        identity,
        #[cfg(unix)]
        binding,
        service,
        session_id,
        journal_path,
        known,
        controller,
        boot,
        serving,
        _ending: ending,
    }
}

/// A shell that ends only when its session does: it reads the terminal and nothing is ever typed
/// into it. A session whose shell ends is closed, and what a case waits for must not depend on how
/// long the machine took to place the programs, so no time decides whether the shell is still
/// there.
#[cfg(unix)]
const LASTING: &str = "cat";

#[cfg(unix)]
impl Worker {
    /// Drop the guard once, after the last use of the live session, and
    /// keep Tokio and the journal directory available through the drain.
    async fn close(self) {
        drop(self._closing);
        answers(
            "session cleanup",
            ANSWER_WITHIN,
            self.service.runtime().wait_closed(),
        )
        .await;
    }

    /// Reopen the service and its journal reader on a different socket. The session keeps
    /// its runtime, terminal, worker identity and shutdown guard throughout.
    async fn reopen_service(mut self) -> Self {
        let runtime = Arc::clone(self.service.runtime());
        let root = runtime.session().root_identity().expect("the live shell");
        self.serving.abort();
        let stopped = (&mut self.serving)
            .await
            .expect_err("the listener was still running");
        assert!(stopped.is_cancelled());

        let endpoint = self
            ._temp
            .environment()
            .worker_endpoint(DisplayNumber::new(2))
            .expect("a different endpoint");
        assert_ne!(endpoint.as_text(), self.known.endpoint.as_text());
        let listener = Listener::bind(&endpoint).expect("bind the second endpoint");
        let service = Arc::new(
            WorkerService::new(
                Arc::clone(&runtime),
                Arc::clone(&self.identity),
                endpoint.clone(),
                self.binding.clone(),
            )
            .expect("reopen the service on the live session"),
        );
        assert!(!Arc::ptr_eq(&service, &self.service));
        assert!(Arc::ptr_eq(service.runtime(), self.service.runtime()));
        assert_eq!(service.runtime().session().root_identity(), Some(root));
        assert!(!service.runtime().session().root_has_ended());
        assert_eq!(service.attention_pages_read(), 0);
        self.known.descriptor.endpoint = endpoint.as_text();
        self.known.endpoint = endpoint;
        self.service = service;
        self.serving = tokio::spawn(Arc::clone(&self.service).serve(listener));
        self._ending = kr_ipc::testing::Serving::guarding(&self.serving);
        self
    }
}

fn now() -> kr_worker::questions::Now {
    kr_worker::questions::Now {
        utc_ms: kr_ipc::now_ms(),
        boot_ms: kr_ipc::clock::boot_elapsed_ms(),
    }
}

fn ask(worker: &Worker, request: &str, question: &str) -> kr_protocol::question::Question {
    worker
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
                connection_id: ConnectionId::new(kr_ipc::new_uuid()),
            },
            &kr_protocol::question::QuestionCreateParams {
                session_id: worker.session_id,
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

fn answer(worker: &Worker, question: &kr_protocol::question::Question) {
    worker
        .service
        .questions()
        .answer(
            &owner(),
            None,
            &kr_protocol::question::QuestionAnswerParams {
                session_id: worker.session_id,
                question_id: question.question_id,
                expected_revision: question.revision,
                answer: kr_protocol::question::QuestionAnswer::Decision { decided: true },
            },
            now(),
        )
        .expect("a person answers it");
}

fn notify(worker: &Worker, body: &str) {
    notify_titled(worker, None, body);
}

fn notify_titled(worker: &Worker, title: Option<&str>, body: &str) {
    let mut session = worker.service.runtime().session();
    session
        .journal_mut()
        .expect("the harness journals its session")
        .record_host_events(
            [&kr_term::sideeffect::SideEffect {
                kind: kr_term::sideeffect::SideEffectKind::Notification {
                    title: title.map(str::to_owned),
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

/// How the store reaches the workers of this suite: over the same attention connection the
/// daemon opens, with a closure's answers set by each test.
#[derive(Default)]
struct TestReach {
    workers: std::sync::Mutex<BTreeMap<SessionId, Reached>>,
    unaccounted: AtomicBool,
    unreadable: AtomicBool,
    /// Whether privacy mode's cleanup of a closed session is owed, as this suite sets it.
    cleanup_owed: AtomicBool,
    /// The oldest output position a closed session's spool retains, as this suite sets it.
    floor: std::sync::atomic::AtomicU64,
    /// A worker endpoint whose connection is never made, as if the worker accepted it and then
    /// said nothing.
    stalled: std::sync::Mutex<Option<String>>,
    /// Speaks for a later daemon generation, as a daemon that has restarted does.
    later: AtomicBool,
    /// How often a closed session's journal was asked for.
    journals_opened: std::sync::atomic::AtomicU64,
}

/// What reaching one worker of this suite takes.
#[derive(Clone)]
struct Reached {
    controller: Arc<ControllerIdentity>,
    boot: kr_protocol::identity::BootIdentity,
    journal: PathBuf,
}

impl TestReach {
    fn add(&self, worker: &Worker) {
        self.workers.lock().expect("not poisoned").insert(
            worker.session_id,
            Reached {
                controller: Arc::clone(&worker.controller),
                boot: worker.boot.clone(),
                journal: worker.journal_path.clone(),
            },
        );
    }
}

impl Reach for TestReach {
    fn connect<'a>(
        &'a self,
        worker: &'a KnownWorker,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = kr_controller::error::Result<BoundLink>> + Send + 'a>,
    > {
        Box::pin(async move {
            let stalled = self
                .stalled
                .lock()
                .expect("not poisoned")
                .as_ref()
                .is_some_and(|endpoint| *endpoint == worker.endpoint.as_text());
            if stalled {
                std::future::pending::<()>().await;
            }
            let Reached {
                controller: identity,
                boot,
                ..
            } = self
                .workers
                .lock()
                .expect("not poisoned")
                .get(&worker.descriptor.session_id)
                .cloned()
                .ok_or_else(|| kr_controller::error::ControllerError::supervision("unknown"))?;
            let mut client = BoundLink::connect(&worker.endpoint, build()).await?;
            client
                .send(&ControlFrame::ControllerRole(
                    ControllerConnectionRole::Attention,
                ))
                .await?;
            let _ = client.recv().await?;
            let generation = if self.later.load(Ordering::SeqCst) {
                2
            } else {
                1
            };
            client
                .present_generation(move |nonce| {
                    identity
                        .generation_token(ControllerGeneration::new(generation), &boot, nonce)
                        .map_err(kr_ipc::IpcError::from)
                })
                .await?;
            Ok(client)
        })
    }

    fn unaccounted<'a>(
        &'a self,
        _session_id: SessionId,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
        let unaccounted = self.unaccounted.load(Ordering::SeqCst);
        Box::pin(async move { unaccounted })
    }

    fn cleanup_owed<'a>(
        &'a self,
        _session_id: SessionId,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
        let owed = self.cleanup_owed.load(Ordering::SeqCst);
        Box::pin(async move { owed })
    }

    fn closed_journal(&self, session_id: SessionId) -> ClosedJournal {
        self.journals_opened.fetch_add(1, Ordering::SeqCst);
        if self.unreadable.load(Ordering::SeqCst) {
            return ClosedJournal::Unreadable;
        }
        let Some(path) = self
            .workers
            .lock()
            .expect("not poisoned")
            .get(&session_id)
            .map(|reached| reached.journal.clone())
        else {
            return ClosedJournal::Unreadable;
        };
        kr_worker::journal::Journal::open_read_only(path)
            .map_or(ClosedJournal::Unreadable, |journal| {
                ClosedJournal::Open(Box::new(journal))
            })
    }

    fn output_floor(&self, _session_id: SessionId) -> Option<u64> {
        Some(self.floor.load(Ordering::SeqCst))
    }
}

fn store_at(temp: &kr_ipc::testing::TempHost) -> Arc<AttentionModule> {
    Arc::new(
        AttentionModule::open(
            &temp.environment(),
            kr_ipc::identity::boot_identity().expect("a boot identity"),
        )
        .expect("the attention store opens"),
    )
}

/// Opens the store again, as the next daemon does, once the last one's value has gone.
///
/// The store's claim goes with the value that held it; the tasks that read for it hold it only
/// between their waits, so it goes within moments of the last holder letting go.
async fn reopen(temp: &kr_ipc::testing::TempHost) -> Arc<AttentionModule> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match AttentionModule::open(
            &temp.environment(),
            kr_ipc::identity::boot_identity().expect("a boot identity"),
        ) {
            Ok(module) => return Arc::new(module),
            Err(error) => {
                assert!(Instant::now() < deadline, "the store stayed held: {error}");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}

/// Each item's key, revision and delivery state, in key order.
fn keys(items: &[AttentionItem]) -> Vec<(kr_protocol::attention::AttentionKey, U64, bool)> {
    let mut keys: Vec<_> = items
        .iter()
        .map(|item| (item.key.clone(), item.revision, item.awaiting_delivery))
        .collect();
    keys.sort_by(|left, right| left.0.as_str().cmp(right.0.as_str()));
    keys
}

/// Each item's rule, session and text, in a fixed order.
fn texts(items: &[AttentionItem]) -> Vec<(String, Option<SessionId>, Option<String>)> {
    let mut texts: Vec<_> = items
        .iter()
        .map(|item| {
            (
                format!("{:?}", item.rule),
                item.session_id.0,
                item.summary.0.clone(),
            )
        })
        .collect();
    texts.sort();
    texts
}

fn owner() -> ActorId {
    ActorId::new("local:501").expect("an actor")
}

fn read_request(session_id: Option<SessionId>) -> Request {
    Request {
        request_id: RequestId::new(7),
        method: Method::AttentionRead.into(),
        method_version: MethodVersion::V1,
        params: ParamsValue::from_typed(&AttentionReadParams {
            session_id: Nullable(session_id),
            include_acknowledged: true,
            max_items: U64::new(100),
            after: Nullable::null(),
        })
        .expect("encodes"),
    }
}

async fn inbox(module: &AttentionModule, reach: &TestReach) -> AttentionReadResult {
    module
        .read(reach, &Caller::Owner, &owner(), &read_request(None))
        .await
        .expect("the inbox reads")
        .to_typed()
        .expect("decodes")
}

/// Reads the inbox until `done` holds, or ten seconds pass.
async fn until(
    module: &AttentionModule,
    reach: &TestReach,
    done: impl Fn(&[AttentionItem]) -> bool,
) -> Vec<AttentionItem> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let items = inbox(module, reach).await.items;
        if done(&items) {
            return items;
        }
        assert!(
            Instant::now() < deadline,
            "the inbox did not get there in ten seconds: {items:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn of_rule(items: &[AttentionItem], rule: AttentionRule) -> Vec<AttentionItem> {
    items
        .iter()
        .filter(|item| item.rule == rule)
        .cloned()
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Reading sessions
// ---------------------------------------------------------------------------------------------

/// KR-REQ-18.01 and KR-REQ-25.01: one inbox holds two live sessions' work, each item carries its
/// session, and the owner is served each session's text, read from that session when the inbox is
/// served.
#[tokio::test(flavor = "multi_thread")]
async fn one_inbox_holds_two_live_sessions_with_their_text() {
    let one = worker().await;
    let two = worker().await;
    ask(&one, "r-1", "which branch?");
    ask(&two, "r-2", "deploy now?");
    let temp = kr_ipc::testing::TempHost::create();
    let module = store_at(&temp);
    let reach = Arc::new(TestReach::default());
    reach.add(&one);
    reach.add(&two);
    module.watch(Arc::clone(&reach) as Arc<dyn Reach>, one.known.clone());
    module.watch(Arc::clone(&reach) as Arc<dyn Reach>, two.known.clone());
    let items = until(&module, &reach, |items| {
        of_rule(items, AttentionRule::PendingInput).len() == 2
    })
    .await;
    let mut asked: Vec<(Option<SessionId>, Option<String>)> =
        of_rule(&items, AttentionRule::PendingInput)
            .into_iter()
            .map(|item| (item.session_id.0, item.summary.0))
            .collect();
    asked.sort();
    let mut expected = vec![
        (Some(one.session_id), Some("which branch?".to_owned())),
        (Some(two.session_id), Some("deploy now?".to_owned())),
    ];
    expected.sort();
    assert_eq!(asked, expected);

    // A filter narrows the one inbox to one session.
    let narrowed: AttentionReadResult = module
        .read(
            &*reach,
            &Caller::Owner,
            &owner(),
            &read_request(Some(one.session_id)),
        )
        .await
        .expect("the inbox reads")
        .to_typed()
        .expect("decodes");
    assert!(
        narrowed
            .items
            .iter()
            .all(|item| item.session_id.0 == Some(one.session_id))
    );
    #[cfg(unix)]
    two.close().await;
    #[cfg(unix)]
    one.close().await;
}

/// A question asked in a live session is in the environment's inbox within ten seconds: the
/// worker answers the store's held request as soon as the question is committed, where a store
/// fed by a periodic pass would wait for the pass.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_reaches_the_inbox_within_ten_seconds() {
    let one = worker().await;
    let temp = kr_ipc::testing::TempHost::create();
    let module = store_at(&temp);
    let reach = Arc::new(TestReach::default());
    reach.add(&one);
    module.watch(Arc::clone(&reach) as Arc<dyn Reach>, one.known.clone());
    // Let the link settle into its held request.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let asked_at = Instant::now();
    ask(&one, "r-1", "which branch?");
    let _ = until(&module, &reach, |items| {
        !of_rule(items, AttentionRule::PendingInput).is_empty()
    })
    .await;
    assert!(asked_at.elapsed() < Duration::from_secs(10));
    #[cfg(unix)]
    one.close().await;
}

/// A session the daemon comes to reach at another worker is read from that one: the link to the
/// worker before it stops, and the new worker's records reach the inbox.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_reached_at_a_new_worker_is_read_from_it() {
    let before = worker().await;
    let after = worker_for(before.session_id).await;
    let temp = kr_ipc::testing::TempHost::create();
    let module = store_at(&temp);
    let reach = Arc::new(TestReach::default());
    reach.add(&before);
    module.watch(Arc::clone(&reach) as Arc<dyn Reach>, before.known.clone());
    // Let the link to the first worker settle into its held request.
    tokio::time::sleep(Duration::from_millis(500)).await;
    reach.add(&after);
    module.watch(Arc::clone(&reach) as Arc<dyn Reach>, after.known.clone());
    ask(&after, "r-1", "which branch?");
    let items = until(&module, &reach, |items| {
        !of_rule(items, AttentionRule::PendingInput).is_empty()
    })
    .await;
    assert_eq!(
        of_rule(&items, AttentionRule::PendingInput)[0]
            .summary
            .0
            .as_deref(),
        Some("which branch?")
    );
    #[cfg(unix)]
    after.close().await;
    #[cfg(unix)]
    before.close().await;
}

/// A session whose worker is replaced while the connection to the one before it is still being made
/// is read from the new worker at once: the connection being made is given up rather than waited
/// out.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_replaced_while_its_connection_is_being_made_is_given_up() {
    let before = worker().await;
    let after = worker_for(before.session_id).await;
    let temp = kr_ipc::testing::TempHost::create();
    let module = store_at(&temp);
    let reach = Arc::new(TestReach::default());
    reach.add(&before);
    *reach.stalled.lock().expect("not poisoned") = Some(before.known.endpoint.as_text());
    module.watch(Arc::clone(&reach) as Arc<dyn Reach>, before.known.clone());
    // The connection to the first worker is being made, and would never be.
    tokio::time::sleep(Duration::from_millis(300)).await;
    reach.add(&after);
    module.watch(Arc::clone(&reach) as Arc<dyn Reach>, after.known.clone());
    ask(&after, "r-1", "which branch?");
    let started = Instant::now();
    let _ = until(&module, &reach, |items| {
        !of_rule(items, AttentionRule::PendingInput).is_empty()
    })
    .await;
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the new worker was read at once, not after the old connection's bound"
    );
    #[cfg(unix)]
    after.close().await;
    #[cfg(unix)]
    before.close().await;
}

/// KR-REQ-18.01 and KR-REQ-25.01: the daemon's own store reads two live sessions, and the owner at
/// the daemon's socket is served one inbox holding both, each with its session's text.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_daemon_serves_two_live_sessions_in_one_inbox_with_their_text() {
    let one = worker().await;
    let two = worker().await;
    ask(&one, "r-1", "which branch?");
    ask(&two, "r-2", "deploy now?");
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let reach = Arc::new(TestReach::default());
    reach.add(&one);
    reach.add(&two);
    host.controller()
        .attention()
        .watch(Arc::clone(&reach) as Arc<dyn Reach>, one.known.clone());
    host.controller()
        .attention()
        .watch(Arc::clone(&reach) as Arc<dyn Reach>, two.known.clone());
    let mut control = host.client().await;
    let deadline = Instant::now() + Duration::from_secs(10);
    let asked = loop {
        let mut asked: Vec<(Option<SessionId>, Option<String>)> = of_rule(
            &owner_inbox(&mut control).await,
            AttentionRule::PendingInput,
        )
        .into_iter()
        .map(|item| (item.session_id.0, item.summary.0))
        .collect();
        asked.sort();
        if asked.len() == 2 && asked.iter().all(|(_, text)| text.is_some()) {
            break asked;
        }
        assert!(
            Instant::now() < deadline,
            "the inbox did not get there: {asked:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let mut expected = vec![
        (Some(one.session_id), Some("which branch?".to_owned())),
        (Some(two.session_id), Some("deploy now?".to_owned())),
    ];
    expected.sort();
    assert_eq!(asked, expected);
    host.stop().await;
    #[cfg(unix)]
    two.close().await;
    #[cfg(unix)]
    one.close().await;
}

/// KR-REQ-25.03 and KR-REQ-24.11: a store rebuilt from a session's journal, across a privacy enable
/// and disable, folds the session's notices exactly as the store that read them live did, serves
/// the same text for them, and keeps the key it gave them across its own restart.
#[tokio::test(flavor = "multi_thread")]
async fn a_store_rebuilt_from_the_journal_folds_notices_as_the_live_one_did() {
    let one = worker().await;
    let reach = Arc::new(TestReach::default());
    reach.add(&one);
    let live_temp = kr_ipc::testing::TempHost::create();
    let live = {
        let module = store_at(&live_temp);
        module.watch(Arc::clone(&reach) as Arc<dyn Reach>, one.known.clone());
        notify(&one, "the build finished");
        let _ = until(&module, &reach, |items| {
            !of_rule(items, AttentionRule::ApplicationNotice).is_empty()
        })
        .await;
        enable_privacy(&one);
        notify(&one, "the build finished");
        disable_privacy(&one);
        notify(&one, "the build finished");
        let items = until(&module, &reach, |items| {
            of_rule(items, AttentionRule::ApplicationNotice)
                .first()
                .is_some_and(|item| item.occurrences.get() >= 3)
        })
        .await;
        texts(&of_rule(&items, AttentionRule::ApplicationNotice))
            .into_iter()
            .zip(of_rule(&items, AttentionRule::ApplicationNotice))
            .map(|(text, item)| (text, item.occurrences))
            .collect::<Vec<_>>()
    };
    // Only one store reads a worker at a time; the live one has gone.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let rebuilt_temp = kr_ipc::testing::TempHost::create();
    let rebuilt = store_at(&rebuilt_temp);
    rebuilt.watch(Arc::clone(&reach) as Arc<dyn Reach>, one.known.clone());
    let items = until(&rebuilt, &reach, |items| {
        of_rule(items, AttentionRule::ApplicationNotice)
            .first()
            .is_some_and(|item| item.occurrences.get() >= 3)
    })
    .await;
    let notices = of_rule(&items, AttentionRule::ApplicationNotice);
    let folded: Vec<_> = texts(&notices)
        .into_iter()
        .zip(notices.iter().cloned())
        .map(|(text, item)| (text, item.occurrences))
        .collect();
    assert_eq!(folded, live, "one condition, as often, with the same text");
    let key = notices[0].key.clone();
    drop(rebuilt);
    let reopened = reopen(&rebuilt_temp).await;
    let again = inbox(&reopened, &reach).await.items;
    assert_eq!(
        of_rule(&again, AttentionRule::ApplicationNotice)[0].key,
        key
    );
    #[cfg(unix)]
    one.close().await;
}

/// KR-REQ-25.01: a verified question is trusted pending input under a key that carries nothing the
/// session wrote, and answering it in its session takes it out of the inbox once the store reads
/// the answer.
#[tokio::test(flavor = "multi_thread")]
async fn an_answered_question_leaves_the_inbox() {
    let one = worker().await;
    let temp = kr_ipc::testing::TempHost::create();
    let module = store_at(&temp);
    let reach = Arc::new(TestReach::default());
    reach.add(&one);
    module.watch(Arc::clone(&reach) as Arc<dyn Reach>, one.known.clone());
    let question = ask(&one, "r-1", "which branch?");
    let items = until(&module, &reach, |items| {
        !of_rule(items, AttentionRule::PendingInput).is_empty()
    })
    .await;
    let waiting = of_rule(&items, AttentionRule::PendingInput);
    assert!(waiting[0].trusted);
    assert!(
        !waiting[0]
            .key
            .as_str()
            .contains(&question.question_id.to_string()),
        "nothing the session wrote travels inside the key"
    );
    answer(&one, &question);
    let _ = until(&module, &reach, |items| {
        of_rule(items, AttentionRule::PendingInput).is_empty()
    })
    .await;
    #[cfg(unix)]
    one.close().await;
}

/// KR-REQ-25.01: a question raised and answered before the store read its session owes nothing
/// once the store catches up. The backlog is read as history, and only the question still open is
/// waiting, with no reminder raised by the reading.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_answered_inside_a_backlog_owes_nothing_when_the_store_catches_up() {
    let one = worker().await;
    let answered = ask(&one, "r-1", "which branch?");
    answer(&one, &answered);
    ask(&one, "r-2", "deploy now?");
    let temp = kr_ipc::testing::TempHost::create();
    let module = store_at(&temp);
    let reach = Arc::new(TestReach::default());
    reach.add(&one);
    module.watch(Arc::clone(&reach) as Arc<dyn Reach>, one.known.clone());
    let items = until(&module, &reach, |items| {
        !of_rule(items, AttentionRule::PendingInput).is_empty()
    })
    .await;
    let waiting = of_rule(&items, AttentionRule::PendingInput);
    assert_eq!(waiting.len(), 1, "only the open question is waiting");
    assert_eq!(waiting[0].summary.0.as_deref(), Some("deploy now?"));
    assert!(of_rule(&items, AttentionRule::InputIdleReminder).is_empty());
    #[cfg(unix)]
    one.close().await;
}

/// KR-REQ-25.01: a notification the session printed with nothing attached to take it is an
/// untrusted notice, routed by the owner's notification policy, told to the owner in the
/// session's words, and never an approval.
///
/// KR-REQ-19.05: a notification a terminal printed reaches the host as untrusted data, never as an
/// approval.
#[tokio::test(flavor = "multi_thread")]
async fn a_notification_becomes_an_untrusted_notice_and_never_an_approval() {
    let one = worker().await;
    let temp = kr_ipc::testing::TempHost::create();
    let module = store_at(&temp);
    let reach = Arc::new(TestReach::default());
    reach.add(&one);
    module.watch(Arc::clone(&reach) as Arc<dyn Reach>, one.known.clone());
    notify_titled(&one, Some("build"), "finished");
    let items = until(&module, &reach, |items| {
        !of_rule(items, AttentionRule::ApplicationNotice).is_empty()
    })
    .await;
    let notice = of_rule(&items, AttentionRule::ApplicationNotice)[0].clone();
    assert!(!notice.trusted, "any process can print one");
    assert_eq!(
        notice.summary.0.as_deref(),
        Some("Normal: build - finished")
    );
    assert_eq!(
        notice.routing,
        kr_protocol::attention::AttentionRouting::OwnerPolicy
    );
    assert!(of_rule(&items, AttentionRule::PendingApproval).is_empty());
    #[cfg(unix)]
    one.close().await;
}

/// KR-REQ-25.02: a notification an application prints (an OSC 777 string, with text that asks for
/// an approval) while nobody holds the input lease is read from the terminal's output as a host
/// event, and the owner's store keeps it as an untrusted application notice routed by the owner's
/// notification policy. It is retained in Attention, and the approval it asks for is no approval.
#[tokio::test(flavor = "multi_thread")]
async fn an_osc_notification_with_no_lease_holder_is_an_untrusted_notice_for_the_owner_policy() {
    let one = worker_running(
        SessionId::new(kr_ipc::new_uuid()),
        "printf '\\033]777;notify;deploy;approve the deployment? [y/n]\\033\\\\'; sleep 30",
    )
    .await;
    assert!(
        !one.service.runtime().session().lease().holder.is_present(),
        "no terminal is attached, so nobody holds the input lease"
    );
    let temp = kr_ipc::testing::TempHost::create();
    let module = store_at(&temp);
    let reach = Arc::new(TestReach::default());
    reach.add(&one);
    module.watch(Arc::clone(&reach) as Arc<dyn Reach>, one.known.clone());
    let items = until(&module, &reach, |items| {
        !of_rule(items, AttentionRule::ApplicationNotice).is_empty()
    })
    .await;
    let notices = of_rule(&items, AttentionRule::ApplicationNotice);
    assert_eq!(notices.len(), 1, "{items:?}");
    let notice = &notices[0];
    assert!(!notice.trusted, "any process can print one");
    assert_eq!(
        notice.routing,
        kr_protocol::attention::AttentionRouting::OwnerPolicy
    );
    assert_eq!(notice.level, AttentionLevel::Informational);
    assert!(
        notice
            .summary
            .0
            .as_deref()
            .is_some_and(|summary| summary.contains("approve the deployment? [y/n]")),
        "the owner is told what the application printed: {notice:?}"
    );
    assert!(
        of_rule(&items, AttentionRule::PendingApproval).is_empty(),
        "text that asks for an approval is not one: {items:?}"
    );

    // It is retained: the inbox serves it again, as the same item, on a later read.
    let again = inbox(&module, &reach).await.items;
    let again = of_rule(&again, AttentionRule::ApplicationNotice);
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].key, notice.key);
    #[cfg(unix)]
    one.close().await;
}

// ---------------------------------------------------------------------------------------------
// Sessions that end
// ---------------------------------------------------------------------------------------------

/// KR-REQ-24.11 and KR-REQ-25.03: a session whose closure is recorded is read to the end from its
/// journal; its pending question ends with it, its notice stays, and the notice's text is served
/// from the journal afterwards.
#[tokio::test(flavor = "multi_thread")]
async fn a_closed_session_is_finished_from_its_journal() {
    let one = worker().await;
    let temp = kr_ipc::testing::TempHost::create();
    let module = store_at(&temp);
    let reach = Arc::new(TestReach::default());
    reach.add(&one);
    module.watch(Arc::clone(&reach) as Arc<dyn Reach>, one.known.clone());
    ask(&one, "r-1", "which branch?");
    let _ = until(&module, &reach, |items| {
        !of_rule(items, AttentionRule::PendingInput).is_empty()
    })
    .await;
    // Written after the last page the link read, and read from the journal once the session has
    // ended.
    notify(&one, "the build finished");
    module.session_closed(&*reach, one.session_id).await;
    let items = inbox(&module, &reach).await.items;
    assert!(
        of_rule(&items, AttentionRule::PendingInput).is_empty(),
        "the question ended with its session: {items:?}"
    );
    let notices = of_rule(&items, AttentionRule::ApplicationNotice);
    assert_eq!(notices.len(), 1, "{items:?}");
    assert_eq!(
        notices[0].summary.0.as_deref(),
        Some("Normal: the build finished")
    );
    assert!(!notices[0].uncertain);
    #[cfg(unix)]
    one.close().await;
}

/// KR-REQ-24.11: a closure over a worker this host could not confirm had ended opens nothing: the
/// session's items stay, uncertain and without text, and none of them ends.
#[tokio::test(flavor = "multi_thread")]
async fn an_unaccounted_closure_keeps_its_items_uncertain_and_without_text() {
    let one = worker().await;
    let temp = kr_ipc::testing::TempHost::create();
    let module = store_at(&temp);
    let reach = Arc::new(TestReach::default());
    reach.add(&one);
    module.watch(Arc::clone(&reach) as Arc<dyn Reach>, one.known.clone());
    ask(&one, "r-1", "which branch?");
    let _ = until(&module, &reach, |items| {
        !of_rule(items, AttentionRule::PendingInput).is_empty()
    })
    .await;
    reach.unaccounted.store(true, Ordering::SeqCst);
    module.session_closed(&*reach, one.session_id).await;
    let result = inbox(&module, &reach).await;
    let pending = of_rule(&result.items, AttentionRule::PendingInput);
    assert_eq!(pending.len(), 1, "nothing ended");
    assert!(pending[0].uncertain);
    assert_eq!(pending[0].summary, Nullable::null());
    assert!(
        result
            .gaps
            .iter()
            .any(|gap| gap.session_id.0 == Some(one.session_id) && gap.to_sequence.0.is_none())
    );
    #[cfg(unix)]
    one.close().await;
}

/// KR-REQ-24.11: a closed session whose journal cannot be read is a gap with no known end in each
/// source, and the session still ends.
#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_journal_is_a_gap_and_the_session_ends() {
    let one = worker().await;
    let temp = kr_ipc::testing::TempHost::create();
    let module = store_at(&temp);
    let reach = Arc::new(TestReach::default());
    reach.add(&one);
    module.watch(Arc::clone(&reach) as Arc<dyn Reach>, one.known.clone());
    ask(&one, "r-1", "which branch?");
    let _ = until(&module, &reach, |items| {
        !of_rule(items, AttentionRule::PendingInput).is_empty()
    })
    .await;
    reach.unreadable.store(true, Ordering::SeqCst);
    module.session_closed(&*reach, one.session_id).await;
    let result = inbox(&module, &reach).await;
    assert!(of_rule(&result.items, AttentionRule::PendingInput).is_empty());
    let gaps: Vec<AttentionSource> = result
        .gaps
        .iter()
        .filter(|gap| gap.session_id.0 == Some(one.session_id) && gap.to_sequence.0.is_none())
        .map(|gap| gap.source)
        .collect();
    assert!(gaps.contains(&AttentionSource::Questions));
    assert!(gaps.contains(&AttentionSource::HostEvents));
    #[cfg(unix)]
    one.close().await;
}

/// KR-REQ-24.11: a store reopened after the daemon stops holds the same inbox under the same keys,
/// and reopening announces nothing it had not already decided.
#[tokio::test(flavor = "multi_thread")]
async fn a_restart_rebuilds_the_same_inbox_and_announces_nothing() {
    let one = worker().await;
    let temp = kr_ipc::testing::TempHost::create();
    let reach = Arc::new(TestReach::default());
    reach.add(&one);
    ask(&one, "r-1", "which branch?");
    notify(&one, "the build finished");
    let before = {
        let module = store_at(&temp);
        module.watch(Arc::clone(&reach) as Arc<dyn Reach>, one.known.clone());
        until(&module, &reach, |items| items.len() == 2).await
    };
    let module = reopen(&temp).await;
    let after = inbox(&module, &reach).await.items;
    assert_eq!(keys(&after), keys(&before));
    #[cfg(unix)]
    one.close().await;
}

/// A session the store has finished is not read again when its closure is handled again, even when
/// its journal has become readable and holds more records than one page carries.
#[tokio::test(flavor = "multi_thread")]
async fn a_finished_session_is_not_read_again() {
    let one = worker().await;
    for index in 0..300 {
        notify(&one, &format!("step {index} finished"));
    }
    let temp = kr_ipc::testing::TempHost::create();
    let module = store_at(&temp);
    let reach = Arc::new(TestReach::default());
    reach.add(&one);
    reach.unreadable.store(true, Ordering::SeqCst);
    module.session_closed(&*reach, one.session_id).await;
    let finished = inbox(&module, &reach).await.items;
    reach.unreadable.store(false, Ordering::SeqCst);
    let opened = reach.journals_opened.load(Ordering::SeqCst);
    let again = {
        let module = Arc::clone(&module);
        let reach = Arc::clone(&reach);
        let session_id = one.session_id;
        tokio::spawn(async move { module.session_closed(&*reach, session_id).await })
    };
    tokio::time::timeout(Duration::from_secs(10), again)
        .await
        .expect("handling the closure again ends")
        .expect("the task finishes");
    assert_eq!(
        reach.journals_opened.load(Ordering::SeqCst),
        opened,
        "a finished session's journal is not read again"
    );
    assert_eq!(keys(&inbox(&module, &reach).await.items), keys(&finished));
    #[cfg(unix)]
    one.close().await;
}

/// More records than one text request carries are read from a finished session's journal in
/// batches, each answered where it stood, and text read from the journal after a verified closure
/// needs no release lease.
#[tokio::test(flavor = "multi_thread")]
async fn a_finished_session_s_journal_serves_text_in_batches() {
    let one = worker().await;
    for index in 1..=300 {
        notify(&one, &format!("step {index} finished"));
    }
    let temp = kr_ipc::testing::TempHost::create();
    let module = store_at(&temp);
    let reach = Arc::new(TestReach::default());
    reach.add(&one);
    module.session_closed(&*reach, one.session_id).await;
    let records: Vec<kr_attention::EventCursor> = (1..=300)
        .map(|sequence| {
            kr_attention::EventCursor::in_session(
                one.session_id,
                AttentionSource::HostEvents,
                sequence,
            )
        })
        .collect();
    let (texts, ticket) = module.delivery_texts(&*reach, &records).await;
    assert_eq!(texts.len(), 300);
    for (index, text) in texts.iter().enumerate() {
        assert_eq!(
            text.as_deref(),
            Some(format!("Normal: step {} finished", index + 1).as_str())
        );
    }
    assert!(
        ticket.is_empty(),
        "text from a finished journal carries no lease"
    );
    #[cfg(unix)]
    one.close().await;
}

/// KR-REQ-24.28: a closed session's journal serves no text while privacy mode's cleanup of the
/// session is owed, whether or not privacy mode is on and whether or not the journal has been given
/// the privacy state yet, and serves it again once it is not. The control is the same read of the
/// same records with nothing owed.
#[tokio::test(flavor = "multi_thread")]
async fn a_finished_session_s_journal_serves_no_text_while_its_cleanup_is_owed() {
    let one = worker().await;
    notify(&one, "the build finished");
    let temp = kr_ipc::testing::TempHost::create();
    let module = store_at(&temp);
    let reach = Arc::new(TestReach::default());
    reach.add(&one);
    module.session_closed(&*reach, one.session_id).await;
    let records = [kr_attention::EventCursor::in_session(
        one.session_id,
        AttentionSource::HostEvents,
        1,
    )];

    let (texts, _) = module.delivery_texts(&*reach, &records).await;
    assert_eq!(
        texts,
        vec![Some("Normal: the build finished".to_owned())],
        "the control serves the notice"
    );
    reach.cleanup_owed.store(true, Ordering::SeqCst);
    let (texts, _) = module.delivery_texts(&*reach, &records).await;
    assert_eq!(
        texts,
        vec![None],
        "nothing is served while the cleanup is owed"
    );
    reach.cleanup_owed.store(false, Ordering::SeqCst);
    let (texts, _) = module.delivery_texts(&*reach, &records).await;
    assert_eq!(texts.len(), 1);
    assert!(texts[0].is_some(), "and the text is served once it is not");
    #[cfg(unix)]
    one.close().await;
}

/// KR-REQ-24.11: the environment's store has one owner. While a daemon holds it, another opener is
/// refused rather than handed a state it could not write back, and once the holder is gone the
/// next daemon opens it.
#[tokio::test(flavor = "multi_thread")]
async fn one_daemon_owns_the_store_at_a_time() {
    let temp = kr_ipc::testing::TempHost::create();
    let module = store_at(&temp);
    let refused = AttentionModule::open(
        &temp.environment(),
        kr_ipc::identity::boot_identity().expect("a boot identity"),
    );
    assert!(refused.is_err(), "a second owner is refused");
    drop(module);
    let _ = reopen(&temp).await;
}

/// KR-REQ-24.11, KR-REQ-25.01 and KR-REQ-25.03: a daemon that stops part way through finishing
/// sessions leaves each to the next start, wherever it stopped.
///
/// One session stops before its tail is read and the other after, and the daemon records neither
/// as finished. The next start finds both unfinished, reads the first one's tail from its journal,
/// ends both questions and keeps the completed turn waiting for review. A start after that finds
/// nothing left to finish, still serves the finished sessions' text from their journals, and
/// finishing a session again changes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_restart_finishes_a_closure_wherever_the_last_daemon_stopped() {
    let before_tail = worker().await;
    let after_tail = worker().await;
    let temp = kr_ipc::testing::TempHost::create();
    let reach = Arc::new(TestReach::default());
    reach.add(&before_tail);
    reach.add(&after_tail);
    ask(&before_tail, "r-1", "which branch?");
    ask(&after_tail, "r-2", "deploy now?");
    notify(&after_tail, "the tests passed");
    {
        let module = store_at(&temp);
        module.watch(
            Arc::clone(&reach) as Arc<dyn Reach>,
            before_tail.known.clone(),
        );
        module.watch(
            Arc::clone(&reach) as Arc<dyn Reach>,
            after_tail.known.clone(),
        );
        let _ = until(&module, &reach, |items| items.len() == 3).await;
        module
            .observe(&[completed_turn(before_tail.session_id).0])
            .expect("the store records the turn");
        // The daemon stops here, before it handles either closure.
    }
    let module = reopen(&temp).await;
    // Written once nothing reads the session live: the tail only its journal holds.
    notify(&before_tail, "the build finished");
    let mut unfinished = module.open_sessions();
    unfinished.sort();
    let mut both = vec![before_tail.session_id, after_tail.session_id];
    both.sort();
    assert_eq!(unfinished, both);
    module.session_closed(&*reach, before_tail.session_id).await;
    module.session_closed(&*reach, after_tail.session_id).await;
    let finished = inbox(&module, &reach).await.items;
    assert!(
        of_rule(&finished, AttentionRule::PendingInput).is_empty(),
        "both questions ended with their sessions: {finished:?}"
    );
    let mut notices: Vec<(Option<SessionId>, Option<String>)> =
        of_rule(&finished, AttentionRule::ApplicationNotice)
            .into_iter()
            .map(|item| (item.session_id.0, item.summary.0))
            .collect();
    notices.sort();
    let mut expected = vec![
        (
            Some(before_tail.session_id),
            Some("Normal: the build finished".to_owned()),
        ),
        (
            Some(after_tail.session_id),
            Some("Normal: the tests passed".to_owned()),
        ),
    ];
    expected.sort();
    assert_eq!(notices, expected);
    assert_eq!(
        of_rule(&finished, AttentionRule::ReviewReady).len(),
        1,
        "the completed turn outlives its session: {finished:?}"
    );
    drop(module);

    let module = reopen(&temp).await;
    assert!(
        module.open_sessions().is_empty(),
        "nothing is left to finish"
    );
    let again = inbox(&module, &reach).await.items;
    assert_eq!(keys(&again), keys(&finished));
    assert_eq!(texts(&again), texts(&finished));
    module.session_closed(&*reach, before_tail.session_id).await;
    let repeated = inbox(&module, &reach).await.items;
    assert_eq!(keys(&repeated), keys(&finished));
    assert_eq!(texts(&repeated), texts(&finished));
    #[cfg(unix)]
    after_tail.close().await;
    #[cfg(unix)]
    before_tail.close().await;
}

/// KR-REQ-25.03 and KR-REQ-24.11: the same notice before privacy mode, while it is on and after
/// it is off is one condition, under one key, whose text is served only from records written after
/// the last transition.
#[tokio::test(flavor = "multi_thread")]
async fn a_notice_keeps_its_key_across_privacy_mode() {
    let one = worker().await;
    let temp = kr_ipc::testing::TempHost::create();
    let module = store_at(&temp);
    let reach = Arc::new(TestReach::default());
    reach.add(&one);
    module.watch(Arc::clone(&reach) as Arc<dyn Reach>, one.known.clone());
    notify(&one, "the build finished");
    let first = until(&module, &reach, |items| {
        !of_rule(items, AttentionRule::ApplicationNotice).is_empty()
    })
    .await;
    let key = of_rule(&first, AttentionRule::ApplicationNotice)[0]
        .key
        .clone();
    enable_privacy(&one);
    notify(&one, "the build finished");
    disable_privacy(&one);
    let items = until(&module, &reach, |items| {
        of_rule(items, AttentionRule::ApplicationNotice)
            .first()
            .is_some_and(|item| item.occurrences.get() >= 2)
    })
    .await;
    let notices = of_rule(&items, AttentionRule::ApplicationNotice);
    assert_eq!(notices.len(), 1, "one condition: {items:?}");
    assert_eq!(notices[0].key, key, "under the key it had before");
    assert_eq!(
        notices[0].summary,
        Nullable::null(),
        "the latest record was written while privacy mode was on"
    );
    #[cfg(unix)]
    one.close().await;
}

// ---------------------------------------------------------------------------------------------
// The group's methods at the daemon
// ---------------------------------------------------------------------------------------------

fn approval(session_id: SessionId, request: &str) -> kr_attention::SourceEvent {
    approval_at(session_id, 1, request)
}

fn approval_at(session_id: SessionId, sequence: u64, request: &str) -> kr_attention::SourceEvent {
    kr_attention::SourceEvent::new(
        kr_attention::EventCursor::in_session(session_id, AttentionSource::Receipts, sequence),
        TimestampMs::new(kr_ipc::now_ms().get()),
        kr_attention::EventKind::ApprovalRequested {
            request_id: kr_protocol::ids::ApprovalRequestId::new(request).expect("an identifier"),
            session_id,
            summary: String::new(),
        },
    )
}

/// KR-REQ-18.01 and KR-REQ-23.45: the owner reads the environment's inbox at the daemon's own
/// socket, with no session named, and acknowledges an item at the revision it saw; a revision it
/// did not see is stale and records nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_owner_reads_and_acknowledges_the_inbox_at_the_daemon() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let session_id = SessionId::new(kr_ipc::new_uuid());
    host.controller()
        .attention()
        .observe(&[approval(session_id, "req-1")])
        .expect("the store records the approval");
    let mut control = host.client().await;
    let read: AttentionReadResult = control
        .request(
            Method::AttentionRead,
            &AttentionReadParams {
                session_id: Nullable::null(),
                include_acknowledged: true,
                max_items: U64::new(50),
                after: Nullable::null(),
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the inbox reads")
        .to_typed()
        .expect("decodes");
    assert_eq!(read.items.len(), 1);
    let item = read.items[0].clone();
    assert_eq!(item.rule, AttentionRule::PendingApproval);

    let stale: AttentionAcknowledgeResult = control
        .mutate(
            Method::AttentionAcknowledge,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &AttentionAcknowledgeParams {
                items: vec![AttentionItemRevision {
                    key: item.key.clone(),
                    revision: U64::new(item.revision.get().saturating_sub(1)),
                }],
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the acknowledgement is answered")
        .to_typed()
        .expect("decodes");
    assert!(stale.acknowledged.is_empty());
    assert_eq!(stale.stale, vec![item.key.clone()]);

    let acknowledged: AttentionAcknowledgeResult = control
        .mutate(
            Method::AttentionAcknowledge,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &AttentionAcknowledgeParams {
                items: vec![AttentionItemRevision {
                    key: item.key.clone(),
                    revision: item.revision,
                }],
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the acknowledgement is answered")
        .to_typed()
        .expect("decodes");
    assert_eq!(acknowledged.acknowledged, vec![item.key.clone()]);
    host.stop().await;
}

/// KR-REQ-09.09: a repeat of an attention action whose record cannot be read is told that what
/// became of the action is not known. The store holds the record of every action it performed, so
/// one it cannot read is not one that holds none: the action may have been carried out, and a
/// transient word would say that it was not. Once the record can be read the repeat is answered
/// from it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeat_of_an_attention_action_whose_record_cannot_be_read_is_told_the_outcome_is_unknown()
 {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let mut control = host.client().await;
    let original = control
        .compose(
            Method::AttentionQuietHours,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &AttentionQuietHoursParams {
                quiet_hours: Nullable::some(night()),
            },
        )
        .await
        .expect("the mutation is composed");
    let first: AttentionQuietHoursResult = control
        .repeat(&original)
        .await
        .expect("the call reaches the daemon")
        .expect("the quiet hours are set")
        .to_typed()
        .expect("decodes");

    // The table that holds the record of every action is moved aside, as a store that fails to read
    // it would leave it.
    let store =
        rusqlite::Connection::open(host.attention_database()).expect("opens the attention store");
    store
        .busy_timeout(Duration::from_secs(10))
        .expect("waits for the daemon's own writes");
    store
        .execute_batch("ALTER TABLE attention_actions RENAME TO attention_actions_aside;")
        .expect("the record cannot be read");
    let told = control
        .repeat(&original)
        .await
        .expect("the call reaches the daemon")
        .expect_err("a record that cannot be read does not answer the repeat");
    store
        .execute_batch("ALTER TABLE attention_actions_aside RENAME TO attention_actions;")
        .expect("the record can be read again");
    assert_eq!(told.code, ErrorCode::OutcomeUnknown, "{told:?}");

    // A record the store reads but whose answer cannot be decoded is the same: the action was
    // performed, and what it came to is not known.
    let kept: Vec<u8> = store
        .query_row("SELECT answer FROM attention_actions", [], |row| row.get(0))
        .expect("the action's answer");
    store
        .execute("UPDATE attention_actions SET answer = x'ff'", [])
        .expect("the answer cannot be decoded");
    let undecoded = control
        .repeat(&original)
        .await
        .expect("the call reaches the daemon")
        .expect_err("an answer that cannot be decoded does not answer the repeat");
    store
        .execute("UPDATE attention_actions SET answer = ?1", [&kept])
        .expect("the answer can be decoded again");
    assert_eq!(undecoded.code, ErrorCode::OutcomeUnknown, "{undecoded:?}");

    let again: AttentionQuietHoursResult = control
        .repeat(&original)
        .await
        .expect("the call reaches the daemon")
        .expect("the repeat is answered once the record can be read")
        .to_typed()
        .expect("decodes");
    assert_eq!(again.quiet_hours, first.quiet_hours);
    host.stop().await;
}

/// Every method of the group is served at the daemon's own socket, where nothing forwards it to a
/// worker: review state and its acknowledgement, a visit and the changed view, and the quiet-hours
/// window.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_method_of_the_group_is_served_at_the_daemon_s_socket() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let (turn, subject) = completed_turn(session_id);
    host.controller()
        .attention()
        .observe(&[turn])
        .expect("the store records the turn");
    let mut control = host.client().await;

    let reviews = owner_reviews(&mut control, session_id).await;
    assert!(
        reviews
            .iter()
            .any(|state| state.subject == subject && state.outstanding),
        "{reviews:?}"
    );
    let reviewed: ReviewAcknowledgeResult = owner_mutation(
        &mut control,
        &host,
        Method::ReviewAcknowledge,
        &ReviewAcknowledgeParams {
            session_id,
            subject: subject.clone(),
            version: U64::new(1),
        },
    )
    .await;
    assert!(!reviewed.review.outstanding);

    let visited: VisitAcknowledgeResult = owner_mutation(
        &mut control,
        &host,
        Method::VisitAcknowledge,
        &VisitAcknowledgeParams {
            session_id,
            acknowledged_cursor: U64::new(0),
            views: Vec::new(),
        },
    )
    .await;
    assert_eq!(visited.acknowledged_cursor, U64::new(0));
    let _: VisitChangedResult = control
        .request(
            Method::VisitChanged,
            &VisitChangedParams {
                session_id,
                max_changes: U64::new(50),
                summarise: false,
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the changed view is served")
        .to_typed()
        .expect("decodes");

    let quiet: AttentionQuietHoursResult = owner_mutation(
        &mut control,
        &host,
        Method::AttentionQuietHours,
        &AttentionQuietHoursParams {
            quiet_hours: Nullable::some(night()),
        },
    )
    .await;
    assert_eq!(quiet.quiet_hours, Nullable::some(night()));
    host.stop().await;
}

/// KR-REQ-23.45 and KR-REQ-25.04: a paired device is served the group under its grant, over the
/// network. A grant with `session.view` over every session is shown each session's items and no
/// session text; its review, visit and item acknowledgements are its own and change nothing the
/// owner sees; and without `host.manage` it sets no quiet hours.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_device_is_served_the_group_under_its_grant() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let session_id = SessionId::new(kr_ipc::new_uuid());

    // A grant with no history cursor reaches what is first seen after the pairing.
    let (_viewer, viewing) =
        net_support::paired_device(&host, &owner_keys, &[ActionRight::SessionView]).await;
    let (turn, subject) = completed_turn(session_id);
    host.controller()
        .attention()
        .observe(&[approval(session_id, "req-1"), turn])
        .expect("the store records the approval and the turn");
    let read = device_inbox(&viewing).await;
    assert_eq!(read.items.len(), 2, "its grant admits every session");
    assert!(
        read.items.iter().all(|item| item.summary.0.is_none()),
        "and no session text"
    );
    let reviews: ReviewReadResult = viewing
        .read(
            Method::ReviewRead,
            &ReviewReadParams {
                session_id: Nullable::null(),
                subject: Nullable::null(),
                max_reviews: U64::new(50),
                after: Nullable::null(),
            },
        )
        .await
        .expect("a device's review read is served");
    // The grant has no lower bound, so the device is shown a number for the turn's version and
    // sends that one back.
    let shown_version = reviews
        .reviews
        .iter()
        .find(|state| state.subject == subject)
        .expect("the device is listed the turn")
        .current_version;
    let seen: VisitChangedResult = viewing
        .read(
            Method::VisitChanged,
            &VisitChangedParams {
                session_id,
                max_changes: U64::new(50),
                summarise: false,
            },
        )
        .await
        .expect("a device's changed view is served");

    let approval_item = of_rule(&read.items, AttentionRule::PendingApproval)[0].clone();
    let acknowledged: AttentionAcknowledgeResult = device_mutation(
        &viewing,
        ActionTarget::environment(host.environment_id),
        Method::AttentionAcknowledge,
        &AttentionAcknowledgeParams {
            items: vec![AttentionItemRevision {
                key: approval_item.key.clone(),
                revision: approval_item.revision,
            }],
        },
    )
    .await
    .expect("a device's acknowledgement is served");
    assert_eq!(acknowledged.acknowledged, vec![approval_item.key.clone()]);
    let reviewed: ReviewAcknowledgeResult = device_mutation(
        &viewing,
        session_target(&host, session_id),
        Method::ReviewAcknowledge,
        &ReviewAcknowledgeParams {
            session_id,
            subject: subject.clone(),
            version: shown_version,
        },
    )
    .await
    .expect("a device's review acknowledgement is served");
    assert!(!reviewed.review.outstanding);
    let _: VisitAcknowledgeResult = device_mutation(
        &viewing,
        session_target(&host, session_id),
        Method::VisitAcknowledge,
        &VisitAcknowledgeParams {
            session_id,
            acknowledged_cursor: seen.to_cursor,
            views: Vec::new(),
        },
    )
    .await
    .expect("a device's visit is served");

    // Each acknowledgement was the device's own.
    let mut control = host.client().await;
    let owner_items = owner_inbox(&mut control).await;
    assert!(
        owner_items.iter().all(|item| !item.acknowledged),
        "{owner_items:?}"
    );
    assert!(
        owner_reviews(&mut control, session_id)
            .await
            .iter()
            .any(|state| state.subject == subject && state.outstanding)
    );

    let refused = device_mutation::<AttentionQuietHoursResult>(
        &viewing,
        ActionTarget::environment(host.environment_id),
        Method::AttentionQuietHours,
        &AttentionQuietHoursParams {
            quiet_hours: Nullable::some(night()),
        },
    )
    .await
    .expect_err("quiet hours are the host's to manage");
    assert_eq!(refused.code(), ErrorCode::PermissionDenied);
    host.stop().await;
}

/// KR-REQ-23.45: a batch that names items of two sessions, from a device whose grant admits one of
/// them, acknowledges the item it can see and answers the other as stale, recording nothing about
/// it and saying nothing more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_s_batch_acknowledges_only_what_its_grant_shows_it() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let admitted = SessionId::new(kr_ipc::new_uuid());
    let other = SessionId::new(kr_ipc::new_uuid());
    let mut proposal = net_support::proposal(&[ActionRight::SessionView]);
    proposal.session_selector = SessionSelector::These {
        session_ids: [admitted].into_iter().collect(),
    };
    let device = net_support::Device::create().await;
    let record = net_support::pair_with(&host, &device, &owner_keys, proposal).await;
    let viewing = net_support::connect(&host, &device, &record).await;

    // The grant has no history cursor: it reaches what is first seen after the pairing.
    host.controller()
        .attention()
        .observe(&[approval(admitted, "req-1"), approval(other, "req-2")])
        .expect("the store records both approvals");
    let mut control = host.client().await;
    let everything = owner_inbox(&mut control).await;
    assert_eq!(everything.len(), 2);
    let seen = device_inbox(&viewing).await;
    assert_eq!(seen.items.len(), 1);
    assert_eq!(seen.items[0].session_id, Nullable::some(admitted));

    let batch: AttentionAcknowledgeResult = device_mutation(
        &viewing,
        ActionTarget::environment(host.environment_id),
        Method::AttentionAcknowledge,
        &AttentionAcknowledgeParams {
            // The device names the number it was shown for the item it sees, and the host's own
            // for the one it is not shown.
            items: everything
                .iter()
                .map(|item| AttentionItemRevision {
                    key: item.key.clone(),
                    revision: seen
                        .items
                        .iter()
                        .find(|shown| shown.key == item.key)
                        .map_or(item.revision, |shown| shown.revision),
                })
                .collect(),
        },
    )
    .await
    .expect("the batch is answered");
    let hidden = everything
        .iter()
        .find(|item| item.session_id == Nullable::some(other))
        .expect("the other session's item")
        .key
        .clone();
    assert_eq!(batch.acknowledged, vec![seen.items[0].key.clone()]);
    assert_eq!(batch.stale, vec![hidden]);
    host.stop().await;
}

/// KR-REQ-10.49 and KR-REQ-23.45: a device whose history has a bound is shown a number for an item's
/// revision that it can send back and compare for equality and cannot put in order. The host's own
/// revision, and one past it, are numbers the device was never given: each is answered as stale,
/// records nothing and is not refused, and the number the device was shown acknowledges the item.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_with_a_history_bound_that_names_the_host_s_own_revision_is_answered_stale() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let (_phone, bounded) =
        net_support::paired_device(&host, &owner_keys, &[ActionRight::SessionView]).await;
    host.controller()
        .attention()
        .observe(&[approval(session_id, "req-1")])
        .expect("the store records the approval");
    let mut control = host.client().await;
    let owners = owner_inbox(&mut control).await;
    assert_eq!(owners.len(), 1);
    let seen = device_inbox(&bounded).await;
    assert_eq!(seen.items.len(), 1);
    let (own, shown) = (owners[0].clone(), seen.items[0].clone());
    assert_eq!(shown.key, own.key);
    assert_ne!(
        shown.revision, own.revision,
        "the device is shown a token and not the host's revision"
    );

    for named in [own.revision, U64::new(own.revision.get() + 100)] {
        let answer: AttentionAcknowledgeResult = device_mutation(
            &bounded,
            ActionTarget::environment(host.environment_id),
            Method::AttentionAcknowledge,
            &AttentionAcknowledgeParams {
                items: vec![AttentionItemRevision {
                    key: own.key.clone(),
                    revision: named,
                }],
            },
        )
        .await
        .expect("a number the device was not given is answered and not refused");
        assert!(answer.acknowledged.is_empty(), "{named:?}");
        assert_eq!(answer.stale, vec![own.key.clone()], "{named:?}");
    }
    assert!(
        !device_inbox(&bounded).await.items[0].acknowledged,
        "nothing was recorded"
    );
    let taken: AttentionAcknowledgeResult = device_mutation(
        &bounded,
        ActionTarget::environment(host.environment_id),
        Method::AttentionAcknowledge,
        &AttentionAcknowledgeParams {
            items: vec![AttentionItemRevision {
                key: own.key.clone(),
                revision: shown.revision,
            }],
        },
    )
    .await
    .expect("the number the device was shown is answered");
    assert_eq!(taken.acknowledged, vec![own.key.clone()]);
    host.stop().await;
}

/// KR-REQ-10.49 and KR-REQ-23.45: a number above the largest the store holds is refused as an
/// invalid argument whoever names it, a device whose history has a bound among them, and the whole
/// request is refused with it, so a batch that also names the number the device was shown records
/// nothing. The largest number the store holds is not refused: the device is answered stale for
/// it, as for any number it was not given.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_with_a_history_bound_that_names_a_number_beyond_the_store_is_refused_whole() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let (_phone, bounded) =
        net_support::paired_device(&host, &owner_keys, &[ActionRight::SessionView]).await;
    host.controller()
        .attention()
        .observe(&[approval(session_id, "req-1")])
        .expect("the store records the approval");
    let seen = device_inbox(&bounded).await;
    assert_eq!(seen.items.len(), 1);
    let (key, shown) = (seen.items[0].key.clone(), seen.items[0].revision);
    let naming = |revision: U64| AttentionItemRevision {
        key: key.clone(),
        revision,
    };

    for beyond in [9_223_372_036_854_775_808_u64, u64::MAX] {
        for items in [
            vec![naming(U64::new(beyond))],
            vec![naming(shown), naming(U64::new(beyond))],
        ] {
            let refused = device_mutation::<AttentionAcknowledgeResult>(
                &bounded,
                ActionTarget::environment(host.environment_id),
                Method::AttentionAcknowledge,
                &AttentionAcknowledgeParams { items },
            )
            .await
            .expect_err("a number the store cannot hold is refused");
            assert_eq!(refused.code(), ErrorCode::InvalidArgument, "{beyond}");
        }
    }
    assert!(
        !device_inbox(&bounded).await.items[0].acknowledged,
        "a request that is refused whole records nothing"
    );

    let largest: AttentionAcknowledgeResult = device_mutation(
        &bounded,
        ActionTarget::environment(host.environment_id),
        Method::AttentionAcknowledge,
        &AttentionAcknowledgeParams {
            items: vec![naming(U64::new(9_223_372_036_854_775_807))],
        },
    )
    .await
    .expect("the largest number the store holds is answered and not refused");
    assert!(largest.acknowledged.is_empty());
    assert_eq!(largest.stale, vec![key.clone()]);
    host.stop().await;
}

/// KR-REQ-10.49, KR-REQ-25.01 and KR-REQ-23.45: earlier history is opt-in. A device paired under a
/// grant with no history cursor is shown what was first seen after its pairing and nothing from
/// before it, and an acknowledgement of an item from before is stale. The controls: a device whose
/// grant names a cursor at the start of time is shown both, and so is the owner.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_under_a_grant_with_no_cursor_is_shown_what_is_first_seen_after_its_pairing() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let session_id = SessionId::new(kr_ipc::new_uuid());
    host.controller()
        .attention()
        .observe(&[approval(session_id, "before")])
        .expect("the store records the approval");

    let (_phone, no_cursor) =
        net_support::paired_device(&host, &owner_keys, &[ActionRight::SessionView]).await;
    let mut reaching = net_support::proposal(&[ActionRight::SessionView]);
    reaching.history.lower_bound_ms = Nullable::some(TimestampMs::new(1));
    let tablet = net_support::Device::create().await;
    let record = net_support::pair_with(&host, &tablet, &owner_keys, reaching).await;
    let cursor = net_support::connect(&host, &tablet, &record).await;

    host.controller()
        .attention()
        .observe(&[approval_at(session_id, 2, "after")])
        .expect("the store records the approval");
    let mut control = host.client().await;
    let owners = owner_inbox(&mut control).await;
    assert_eq!(owners.len(), 2, "the owner sees both");
    let (before, after) = (owners[0].clone(), owners[1].clone());

    let keys = |read: &AttentionReadResult| -> Vec<_> {
        read.items.iter().map(|item| item.key.clone()).collect()
    };
    assert_eq!(
        keys(&device_inbox(&no_cursor).await),
        vec![after.key.clone()],
        "the device paired after the first approval is shown only the second"
    );
    assert_eq!(
        keys(&device_inbox(&cursor).await),
        vec![before.key.clone(), after.key.clone()],
        "a grant whose cursor reaches back to the start of time is shown both"
    );
    let stale: AttentionAcknowledgeResult = device_mutation(
        &no_cursor,
        ActionTarget::environment(host.environment_id),
        Method::AttentionAcknowledge,
        &AttentionAcknowledgeParams {
            items: vec![AttentionItemRevision {
                key: before.key.clone(),
                revision: before.revision,
            }],
        },
    )
    .await
    .expect("the acknowledgement is answered");
    assert!(stale.acknowledged.is_empty());
    assert_eq!(stale.stale, vec![before.key]);
    host.stop().await;
}

/// KR-REQ-10.49: a range of the retained events that the host could not read has no date, so a
/// device whose history has a bound is listed none in the inbox it reads, as the changed view lists
/// none. The first approval stays uncertain for a device that reaches it. The controls: the owner
/// is listed the range, and so is a device whose grant starts at the beginning of time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_with_a_history_bound_is_listed_no_gap_in_the_inbox() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let session_id = SessionId::new(kr_ipc::new_uuid());
    host.controller()
        .attention()
        .observe(&[approval(session_id, "before")])
        .expect("the store records the approval");

    let (_phone, bounded) =
        net_support::paired_device(&host, &owner_keys, &[ActionRight::SessionView]).await;
    let mut reaching = net_support::proposal(&[ActionRight::SessionView]);
    reaching.history.lower_bound_ms = Nullable::some(TimestampMs::new(0));
    let tablet = net_support::Device::create().await;
    let record = net_support::pair_with(&host, &tablet, &owner_keys, reaching).await;
    let whole = net_support::connect(&host, &tablet, &record).await;

    // Receipt sequences two to eight were evicted before the host could read them.
    host.controller()
        .attention()
        .observe(&[approval_at(session_id, 9, "after")])
        .expect("the store records the approval");

    let mut control = host.client().await;
    let owner = owner_read(&mut control).await;
    assert_eq!(owner.gaps.len(), 1, "the owner is listed the range");
    assert_eq!(owner.gaps[0].from_sequence, U64::new(2));

    let wide = device_inbox(&whole).await;
    assert_eq!(
        wide.gaps, owner.gaps,
        "a grant whose cursor reaches back to the start of time is listed the range"
    );
    assert!(
        wide.items.iter().any(|item| item.uncertain),
        "and the first approval stays uncertain for it"
    );

    let narrow = device_inbox(&bounded).await;
    assert!(
        narrow.gaps.is_empty(),
        "a device whose history has a bound is listed no range: {:?}",
        narrow.gaps
    );
    host.stop().await;
}

/// A paired device's read of what changed in a session, over the network path.
async fn device_changes(
    device: &kr_client::session::Session,
    session_id: SessionId,
) -> VisitChangedResult {
    device
        .read(
            Method::VisitChanged,
            &VisitChangedParams {
                session_id,
                max_changes: U64::new(50),
                summarise: false,
            },
        )
        .await
        .expect("a device's changed view is served")
}

/// KR-REQ-10.49: a paired device whose history began at its pairing is shown the changes recorded
/// since, in cursors that count nothing before it, and sends back the number it was shown. The log
/// keeps its own cursor, so the owner's view of the same session is the log's. A number this host
/// did not give the device, the log's own cursor among them, is refused, a device that
/// acknowledges a change's number is next shown the changes from there, and one that acknowledges
/// the end of its view is next shown an empty one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_devices_cursors_count_nothing_before_its_pairing_and_are_sent_back_as_shown() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let before: Vec<_> = (1..=3).map(|version| turn(session_id, version)).collect();
    host.controller()
        .attention()
        .observe(&before)
        .expect("the store records the turns");
    let phone = net_support::Device::create().await;
    let record = net_support::pair_with(
        &host,
        &phone,
        &owner_keys,
        net_support::proposal(&[ActionRight::SessionView]),
    )
    .await;
    let device = net_support::connect(&host, &phone, &record).await;
    let after: Vec<_> = (4..=5).map(|version| turn(session_id, version)).collect();
    host.controller()
        .attention()
        .observe(&after)
        .expect("the store records the turns");

    let mut control = host.client().await;
    let owner = owner_changes(&mut control, session_id).await;
    assert_eq!(
        owner
            .changes
            .iter()
            .map(|change| change.cursor.get())
            .collect::<Vec<_>>(),
        vec![0, 1, 2, 3, 4],
        "the owner is shown the log's own cursors"
    );

    let shown = device_changes(&device, session_id).await;
    let cursors: Vec<u64> = shown
        .changes
        .iter()
        .map(|change| change.cursor.get())
        .collect();
    assert_eq!(cursors.len(), 2, "the two turns since its pairing");
    assert!(
        cursors.iter().all(|cursor| *cursor >= 1 << 60),
        "a cursor that is the log's own says how many changes came before the pairing: {cursors:?}"
    );
    assert_eq!(cursors[1], cursors[0] + 1);
    assert_eq!(shown.from_cursor.get(), cursors[0]);
    assert_eq!(shown.to_cursor.get(), cursors[1] + 1);

    // The log's own cursor, the number below the first it was shown, and a number past where the
    // log ends, are not numbers it was given. The second is the one a device would try to find
    // where the numbers begin.
    for foreign in [
        owner.to_cursor.get(),
        shown.from_cursor.get() - 1,
        shown.to_cursor.get() + 1_000,
    ] {
        let refused = device_mutation::<VisitAcknowledgeResult>(
            &device,
            session_target(&host, session_id),
            Method::VisitAcknowledge,
            &VisitAcknowledgeParams {
                session_id,
                acknowledged_cursor: U64::new(foreign),
                views: Vec::new(),
            },
        )
        .await
        .expect_err("a number this host did not give the device");
        assert_eq!(refused.code(), ErrorCode::InvalidArgument, "{foreign}");
    }

    // Acknowledging the number shown for its second change leaves that change unread, which only
    // holds when the host stores the log's own cursor for the number and not the number itself.
    let midway: VisitAcknowledgeResult = device_mutation(
        &device,
        session_target(&host, session_id),
        Method::VisitAcknowledge,
        &VisitAcknowledgeParams {
            session_id,
            acknowledged_cursor: U64::new(cursors[1]),
            views: Vec::new(),
        },
    )
    .await
    .expect("the number it was shown for the second change is acknowledged");
    assert_eq!(midway.acknowledged_cursor.get(), cursors[1]);
    let rest = device_changes(&device, session_id).await;
    assert_eq!(rest.from_cursor.get(), cursors[1]);
    assert_eq!(
        rest.changes
            .iter()
            .map(|change| change.cursor.get())
            .collect::<Vec<_>>(),
        vec![cursors[1]],
        "the second change is still unread"
    );

    let composed = device
        .compose(
            Method::VisitAcknowledge,
            ActionId::new(kr_ipc::new_uuid()),
            session_target(&host, session_id),
            None,
            &ParamsValue::empty(),
            &VisitAcknowledgeParams {
                session_id,
                acknowledged_cursor: shown.to_cursor,
                views: Vec::new(),
            },
            DurationMs::new(120_000),
        )
        .await
        .expect("the acknowledgement is composed");
    let answer_of = |settled: kr_client::session::Settled| -> VisitAcknowledgeResult {
        settled
            .result()
            .cloned()
            .expect("a settled mutation answers with its result")
            .to_typed()
            .expect("decodes")
    };
    let visited = answer_of(
        device
            .send(&composed)
            .await
            .expect("the number it was shown is acknowledged"),
    );
    assert_eq!(visited.acknowledged_cursor, shown.to_cursor);
    // A repeat of the action from another connection of the same device is answered from the
    // host's record, in the numbers this device is shown and not in the log's own.
    let again = net_support::connect(&host, &phone, &record).await;
    let repeated = answer_of(
        again
            .repeat(&composed)
            .await
            .expect("the repeat is answered from the record"),
    );
    assert_eq!(repeated.acknowledged_cursor, shown.to_cursor);
    let next = device_changes(&device, session_id).await;
    assert!(next.changes.is_empty(), "{next:?}");
    assert_eq!(
        next.from_cursor, shown.to_cursor,
        "from where it acknowledged"
    );
    assert_eq!(next.to_cursor, shown.to_cursor);

    assert_eq!(
        owner_changes(&mut control, session_id).await.changes.len(),
        5,
        "the device's acknowledgement is its own and the owner's view is the log's"
    );
    host.stop().await;
}

/// KR-REQ-10.49: a review subject whose current version was recorded before a device's pairing is
/// answered to that device as one the host never held: its review read does not list it, and an
/// acknowledgement of it, whatever version it names, is told no more than that the host holds no
/// such subject. The owner's reads are unchanged.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_review_subject_recorded_before_a_devices_pairing_is_answered_to_it_as_one_never_held() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let (turn, subject) = completed_turn(session_id);
    host.controller()
        .attention()
        .observe(&[turn])
        .expect("the store records the turn");
    let (_phone, device) =
        net_support::paired_device(&host, &owner_keys, &[ActionRight::SessionView]).await;

    let reviews: ReviewReadResult = device
        .read(
            Method::ReviewRead,
            &ReviewReadParams {
                session_id: Nullable::null(),
                subject: Nullable::null(),
                max_reviews: U64::new(50),
                after: Nullable::null(),
            },
        )
        .await
        .expect("a device's review read is served");
    assert!(
        reviews.reviews.iter().all(|state| state.subject != subject),
        "{reviews:?}"
    );
    let refused = device_mutation::<ReviewAcknowledgeResult>(
        &device,
        session_target(&host, session_id),
        Method::ReviewAcknowledge,
        &ReviewAcknowledgeParams {
            session_id,
            subject: subject.clone(),
            version: U64::new(99),
        },
    )
    .await
    .expect_err("a subject from before the device's history is not one it may acknowledge");
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    assert!(
        !refused.to_string().contains("version"),
        "the refusal does not say what version the host holds: {refused}"
    );

    let mut control = host.client().await;
    assert!(
        owner_reviews(&mut control, session_id)
            .await
            .iter()
            .any(|state| state.subject == subject),
        "the owner is shown it"
    );
    host.stop().await;
}

/// KR-REQ-10.49: a device whose history starts at a moment is shown a number for a completed turn's
/// version that carries no order, and the host takes it back by equality. A turn that ends again
/// shows a new number that may be higher or lower than the one the device last acknowledged, and
/// the number it acknowledged still takes, because the host does not compare the two by size;
/// the number shown for a version takes too, whether it is below the last one acknowledged or above
/// it, and the host's own number for the version is refused in the device's numbers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_completed_turn_is_acknowledged_by_a_number_that_carries_no_order() {
    // How many times the turn ends in each of the four searches below. Every number is drawn
    // evenly from its range, so each version is shown one in the middle half of the range with a
    // chance of one half. Once the device has acknowledged such a number, each later one is above
    // it with a chance of at least a quarter and below it with a chance of at least a quarter, and
    // so is each one above the lower number acknowledged last. The first search that finds none in
    // this many versions has a chance of one half to the power of it, 2^-100; each of the other
    // three has a chance of at most three quarters to the power of it, under 3.3e-13, so the four
    // together fall under 1e-12.
    const MOST_ENDINGS: u64 = 100;

    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = answers(
        "the host's start",
        SETUP_WITHIN,
        net_support::Host::start(&owner_keys),
    )
    .await;
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let subject = turn_subject(session_id);
    let (_phone, device) = answers(
        "the device's pairing",
        SETUP_WITHIN,
        net_support::paired_device(&host, &owner_keys, &[ActionRight::SessionView]),
    )
    .await;
    let shown = || async {
        let reviews: ReviewReadResult = answers(
            "the device's review read",
            ANSWER_WITHIN,
            device.read(
                Method::ReviewRead,
                &ReviewReadParams {
                    session_id: Nullable::null(),
                    subject: Nullable::null(),
                    max_reviews: U64::new(50),
                    after: Nullable::null(),
                },
            ),
        )
        .await
        .expect("a device's review read is served");
        reviews
            .reviews
            .into_iter()
            .find(|state| state.subject == subject)
            .expect("the subject was recorded after the device's history began")
    };
    let (device_ref, host_ref) = (&device, &host);
    let acknowledge = |version: u64| async move {
        let params = ReviewAcknowledgeParams {
            session_id,
            subject: turn_subject(session_id),
            version: U64::new(version),
        };
        answers(
            "the device's acknowledgement",
            ANSWER_WITHIN,
            device_mutation::<ReviewAcknowledgeResult>(
                device_ref,
                session_target(host_ref, session_id),
                Method::ReviewAcknowledge,
                &params,
            ),
        )
        .await
    };

    let end_turn = |version: u64| {
        host_ref
            .controller()
            .attention()
            .observe(&[turn(session_id, version)])
            .expect("the store records the turn");
        shown()
    };

    // The numbers a device is shown for a version are drawn from the host's own secret, which
    // every host draws for itself, so which version is shown a high number or a low one is not
    // known ahead. The turn ends until the number shown for it stands in the middle half of the
    // range the numbers are drawn from, and the device acknowledges that one.
    let middle = (OFFSET_FLOOR + OFFSET_FLOOR / 4)..(OFFSET_FLOOR + OFFSET_FLOOR / 4 * 3);
    let mut middling = None;
    for version in 1..=MOST_ENDINGS {
        let current = end_turn(version).await.current_version.get();
        assert_ne!(
            current, version,
            "the device is not shown the record's own number"
        );
        if middle.contains(&current) {
            middling = Some((version, current));
            break;
        }
    }
    let Some((ended, acknowledged)) = middling else {
        panic!("none of {MOST_ENDINGS} versions is shown a number in the middle of the range");
    };
    let taken = acknowledge(acknowledged).await;
    assert!(
        taken.is_ok(),
        "the number the device was shown takes: {:?}",
        taken.as_ref().err()
    );

    // The turn ends again, until the number the device is shown for it is above the one it
    // acknowledged: an ordered compare that refuses a number below the current one would refuse
    // the acknowledged number then.
    let mut higher = None;
    for version in ended + 1..=ended + MOST_ENDINGS {
        let current = end_turn(version).await.current_version.get();
        if current > acknowledged {
            higher = Some(version);
            break;
        }
    }
    let Some(higher) = higher else {
        panic!(
            "none of {MOST_ENDINGS} later versions is shown a number above the acknowledged one, {acknowledged}"
        );
    };
    let again = acknowledge(acknowledged).await;
    assert!(
        again.is_ok(),
        "the number the device acknowledged takes while a higher number is shown, {acknowledged}: {:?}",
        again.as_ref().err()
    );
    let state = shown().await;
    assert_eq!(
        state.acknowledged_version,
        Nullable::some(U64::new(acknowledged))
    );
    assert!(state.outstanding, "the later version is not read yet");

    // And again, until the number shown is below the one acknowledged: an ordered compare that
    // refuses a number above the current one would refuse the acknowledged number then.
    let mut lower = None;
    for version in higher + 1..=higher + MOST_ENDINGS {
        let current = end_turn(version).await.current_version.get();
        if current < acknowledged {
            lower = Some((version, current));
            break;
        }
    }
    let Some((version, current)) = lower else {
        panic!(
            "none of {MOST_ENDINGS} later versions is shown a number below the acknowledged one, {acknowledged}"
        );
    };
    let again = acknowledge(acknowledged).await;
    assert!(
        again.is_ok(),
        "the number the device acknowledged takes while a lower number is shown, {acknowledged}: {:?}",
        again.as_ref().err()
    );
    let state = shown().await;
    assert_eq!(
        state.acknowledged_version,
        Nullable::some(U64::new(acknowledged))
    );
    assert!(state.outstanding, "the later version is not read yet");

    let refused = acknowledge(version)
        .await
        .expect_err("the host's own number is not one the device was shown");
    assert!(
        refused.to_string().contains(&current.to_string()),
        "the refusal states the number shown: {refused}"
    );
    // The number shown for the current version is below the last one acknowledged, and takes.
    let last = acknowledge(current).await;
    assert!(
        last.is_ok(),
        "the number shown for the current version, {current}, takes though it is below the acknowledged one, {acknowledged}: {:?}",
        last.as_ref().err()
    );
    assert!(!shown().await.outstanding);

    // The turn ends once more, until the number shown is above the one acknowledged last: an
    // ordered compare that refuses a number above the last one acknowledged would refuse it.
    let mut top = None;
    for next in version + 1..=version + MOST_ENDINGS {
        let shown_now = end_turn(next).await.current_version.get();
        if shown_now > current {
            top = Some(shown_now);
            break;
        }
    }
    let Some(top) = top else {
        panic!(
            "none of {MOST_ENDINGS} later versions is shown a number above the one acknowledged last, {current}"
        );
    };
    let climbed = acknowledge(top).await;
    assert!(
        climbed.is_ok(),
        "the number shown for the current version, {top}, takes though it is above the one acknowledged last, {current}: {:?}",
        climbed.as_ref().err()
    );
    assert!(!shown().await.outstanding);
    answers("the host's stop", ANSWER_WITHIN, host.stop()).await;
}

/// KR-REQ-23.45: a device whose grant carries `host.manage` and no `session.view` sees none of a
/// session's items, an acknowledgement naming one is stale, and it may set the quiet hours.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_with_only_host_manage_sees_no_session_item_and_sets_quiet_hours() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let session_id = SessionId::new(kr_ipc::new_uuid());
    host.controller()
        .attention()
        .observe(&[approval(session_id, "req-1")])
        .expect("the store records the approval");
    let mut control = host.client().await;
    let item = owner_inbox(&mut control).await[0].clone();
    let (_manager, managing) =
        net_support::paired_device(&host, &owner_keys, &[ActionRight::HostManage]).await;
    let managed = device_inbox(&managing).await;
    assert!(managed.items.is_empty(), "{managed:?}");
    let blind: AttentionAcknowledgeResult = device_mutation(
        &managing,
        ActionTarget::environment(host.environment_id),
        Method::AttentionAcknowledge,
        &AttentionAcknowledgeParams {
            items: vec![AttentionItemRevision {
                key: item.key.clone(),
                revision: item.revision,
            }],
        },
    )
    .await
    .expect("the acknowledgement is answered");
    assert!(blind.acknowledged.is_empty());
    assert_eq!(blind.stale, vec![item.key]);
    let quiet: AttentionQuietHoursResult = device_mutation(
        &managing,
        ActionTarget::environment(host.environment_id),
        Method::AttentionQuietHours,
        &AttentionQuietHoursParams {
            quiet_hours: Nullable::some(night()),
        },
    )
    .await
    .expect("a host manager sets the quiet hours");
    assert_eq!(quiet.quiet_hours, Nullable::some(night()));
    host.stop().await;
}

/// KR-REQ-23.45: a device whose grant carries only `automation.manage` sees none of a session's
/// items and sets no quiet hours.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_with_only_automation_manage_sees_no_session_item() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let session_id = SessionId::new(kr_ipc::new_uuid());
    host.controller()
        .attention()
        .observe(&[approval(session_id, "req-1")])
        .expect("the store records the approval");
    let (_automator, automating) =
        net_support::paired_device(&host, &owner_keys, &[ActionRight::AutomationManage]).await;
    let seen = device_inbox(&automating).await;
    assert!(seen.items.is_empty(), "{seen:?}");
    let refused = device_mutation::<AttentionQuietHoursResult>(
        &automating,
        ActionTarget::environment(host.environment_id),
        Method::AttentionQuietHours,
        &AttentionQuietHoursParams {
            quiet_hours: Nullable::some(night()),
        },
    )
    .await
    .expect_err("quiet hours are the host's to manage");
    assert_eq!(refused.code(), ErrorCode::PermissionDenied);
    host.stop().await;
}

/// KR-REQ-24.11: the daemon finishes a session as soon as it records the session's closure, and the
/// closure decides how. One that names no unaccounted worker ends the session's pending approval;
/// one written over a worker this host could not confirm had ended ends nothing, and the approval
/// stays, uncertain.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_recorded_closure_decides_how_the_daemon_finishes_a_session() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let controller = host.controller();
    let ended = SessionId::new(kr_ipc::new_uuid());
    let unconfirmed = SessionId::new(kr_ipc::new_uuid());
    controller
        .attention()
        .observe(&[approval(ended, "req-1"), approval(unconfirmed, "req-2")])
        .expect("the store records both approvals");
    controller
        .retire(&closure(ended, Vec::new()))
        .await
        .expect("the closure is recorded");
    controller
        .retire(&closure(
            unconfirmed,
            vec![kr_protocol::session::SurvivingResource {
                kind: "unaccounted_worker".to_owned(),
                detail: "this host closed the session without confirming that its worker ended"
                    .to_owned(),
            }],
        ))
        .await
        .expect("the closure is recorded");
    let mut control = host.client().await;
    let deadline = Instant::now() + Duration::from_secs(10);
    let items = loop {
        let items = owner_inbox(&mut control).await;
        let finished = !items
            .iter()
            .any(|item| item.session_id == Nullable::some(ended));
        let marked = items
            .iter()
            .any(|item| item.session_id == Nullable::some(unconfirmed) && item.uncertain);
        if finished && marked {
            break items;
        }
        assert!(
            Instant::now() < deadline,
            "the closures were not handled in ten seconds: {items:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let kept = of_rule(&items, AttentionRule::PendingApproval);
    assert_eq!(kept.len(), 1, "{items:?}");
    assert_eq!(kept[0].session_id, Nullable::some(unconfirmed));
    host.stop().await;
}

/// An acknowledgement admitted under authority that is withdrawn before the store's transaction
/// writes nothing: the admission is asked again inside it, before the first write.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revocation_before_the_store_s_transaction_writes_nothing() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let controller = host.controller();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    controller
        .attention()
        .observe(&[approval(session_id, "req-1")])
        .expect("the store records the approval");
    let mut control = host.client().await;
    let item = owner_inbox(&mut control).await[0].clone();
    let admission = AdmittedMutation {
        connection_id: control.acknowledgement().connection_id,
        admitted_revision: controller.authority_revision().await.expect("the revision"),
        deadline: controller
            .continuous_now()
            .checked_add(Duration::from_secs(120)),
    };
    let mutation = control
        .compose(
            Method::AttentionAcknowledge,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &AttentionAcknowledgeParams {
                items: vec![AttentionItemRevision {
                    key: item.key.clone(),
                    revision: item.revision,
                }],
            },
        )
        .await
        .expect("the mutation is composed");
    controller
        .revoke_authority()
        .await
        .expect("the revocation is recorded");
    let refused = controller
        .attention()
        .write(
            controller,
            &Caller::Owner,
            &owner(),
            &mutation,
            Method::AttentionAcknowledge,
            &admission,
        )
        .await
        .into_answer_for_test()
        .expect_err("the admission no longer stands");
    assert_eq!(refused.code, ErrorCode::PermissionDenied);
    let reach = controller.attention_reach();
    let after: AttentionReadResult = controller
        .attention()
        .read(
            reach.as_ref(),
            &Caller::Owner,
            &owner(),
            &read_request(None),
        )
        .await
        .expect("the inbox reads")
        .to_typed()
        .expect("decodes");
    assert!(after.items.iter().all(|item| !item.acknowledged));
    assert!(
        controller
            .attention()
            .retained(
                &Caller::Owner,
                &owner(),
                &mutation,
                Method::AttentionAcknowledge
            )
            .await
            .is_none(),
        "no record of the action was kept"
    );
    host.stop().await;
}

/// KR-REQ-14.35: a review acknowledgement binds the version it was made against, and a later
/// version is new review work.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_review_acknowledgement_binds_a_version_and_a_later_one_reopens_the_work() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let session_id = SessionId::new(kr_ipc::new_uuid());
    host.controller()
        .attention()
        .observe(&[turn(session_id, 1)])
        .expect("the store records the turn");
    let mut control = host.client().await;
    let reviewed: ReviewAcknowledgeResult = owner_mutation(
        &mut control,
        &host,
        Method::ReviewAcknowledge,
        &ReviewAcknowledgeParams {
            session_id,
            subject: turn_subject(session_id),
            version: U64::new(1),
        },
    )
    .await;
    assert!(!reviewed.review.outstanding);
    assert_eq!(
        reviewed.review.acknowledged_version,
        Nullable::some(U64::new(1))
    );
    host.controller()
        .attention()
        .observe(&[turn(session_id, 2)])
        .expect("the store records the next version");
    let reopened = owner_reviews(&mut control, session_id).await;
    let state = reopened
        .iter()
        .find(|state| state.subject == turn_subject(session_id))
        .expect("the turn is a subject");
    assert_eq!(state.current_version, U64::new(2));
    assert!(state.outstanding, "a new change is new review work");
    host.stop().await;
}

/// KR-REQ-14.35: a review acknowledgement names a subject and a version this host holds. Anything
/// else is refused before the store performs anything, so no record of the action is kept, and
/// the same action is decided afresh once the subject exists.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_review_acknowledgement_names_a_subject_and_a_version_this_host_holds() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let mut control = host.client().await;
    let first = control
        .compose(
            Method::ReviewAcknowledge,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &ReviewAcknowledgeParams {
                session_id,
                subject: turn_subject(session_id),
                version: U64::new(1),
            },
        )
        .await
        .expect("the mutation is composed");
    let unknown = control
        .repeat(&first)
        .await
        .expect("the call reaches the daemon")
        .expect_err("a subject this host never held cannot be acknowledged");
    assert_eq!(unknown.code, ErrorCode::InvalidArgument);

    host.controller()
        .attention()
        .observe(&[turn(session_id, 1)])
        .expect("the store records the turn");
    let ahead = control
        .mutate(
            Method::ReviewAcknowledge,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &ReviewAcknowledgeParams {
                session_id,
                subject: turn_subject(session_id),
                version: U64::new(2),
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect_err("a version nobody produced cannot be acknowledged");
    assert_eq!(ahead.code, ErrorCode::DraftConflict);

    let decided: ReviewAcknowledgeResult = control
        .repeat(&first)
        .await
        .expect("the call reaches the daemon")
        .expect("the refused action kept no record, so it is decided afresh")
        .to_typed()
        .expect("decodes");
    assert!(!decided.review.outstanding);
    host.stop().await;
}

/// KR-REQ-14.35: no method of the group asks for a right that changes code, and acknowledging a
/// review moves nothing this host holds about what was reviewed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_method_of_the_group_can_reach_a_right_that_changes_code() {
    for entry in REGISTRY
        .iter()
        .filter(|entry| entry.group == MethodGroup::ReviewAndAttention)
    {
        for required in entry.required_rights {
            let kr_protocol::authority::RequiredAuthority::Right { right } = required.authority
            else {
                continue;
            };
            assert!(
                !matches!(
                    right,
                    ActionRight::FilesApplyDiff
                        | ActionRight::ChangesetCreate
                        | ActionRight::TerminalInput
                        | ActionRight::AgentApprovalRespond
                ),
                "{} would let a review method change something",
                entry.name
            );
        }
    }

    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let session_id = SessionId::new(kr_ipc::new_uuid());
    host.controller()
        .attention()
        .observe(&[turn(session_id, 1)])
        .expect("the store records the turn");
    let mut control = host.client().await;
    let before = owner_reviews(&mut control, session_id).await;
    let _: ReviewAcknowledgeResult = owner_mutation(
        &mut control,
        &host,
        Method::ReviewAcknowledge,
        &ReviewAcknowledgeParams {
            session_id,
            subject: turn_subject(session_id),
            version: U64::new(1),
        },
    )
    .await;
    let after = owner_reviews(&mut control, session_id).await;
    assert_eq!(
        after[0].current_version, before[0].current_version,
        "what was reviewed is unchanged by the review"
    );
    host.stop().await;
}

/// KR-REQ-25.27: a visit records the cursor it reached and the log views it had open, and the
/// changed view afterwards has nothing new and gives the views back as they were left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_visit_records_a_cursor_and_the_views_it_had_open() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let session_id = SessionId::new(kr_ipc::new_uuid());
    host.controller()
        .attention()
        .observe(&[turn(session_id, 1)])
        .expect("the store records the turn");
    let mut control = host.client().await;
    let changed = owner_changes(&mut control, session_id).await;
    assert_eq!(changed.from_cursor, U64::new(0));
    assert!(!changed.changes.is_empty());
    assert!(changed.views.is_empty());

    let visit: VisitAcknowledgeResult = owner_mutation(
        &mut control,
        &host,
        Method::VisitAcknowledge,
        &VisitAcknowledgeParams {
            session_id,
            acknowledged_cursor: changed.to_cursor,
            views: vec![LogViewState {
                view_id: "build".to_owned(),
                source_offset: U64::new(4_096),
                filter: "level=error".to_owned(),
            }],
        },
    )
    .await;
    assert_eq!(visit.acknowledged_cursor, changed.to_cursor);
    assert_eq!(visit.views.len(), 1);

    let after = owner_changes(&mut control, session_id).await;
    assert!(after.changes.is_empty(), "everything has been seen");
    assert_eq!(after.views.len(), 1, "and the view came back with it");
    assert_eq!(after.views[0].view.filter, "level=error");
    host.stop().await;
}

/// KR-REQ-25.27: a finished session's log views are measured against the output its spool still
/// retains, since retention goes on after the session ends: a view whose range retention took is
/// served from the oldest byte there is and told about the gap.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_finished_session_s_views_are_measured_against_what_its_spool_retains() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let controller = host.controller();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let mut control = host.client().await;
    let visited: VisitAcknowledgeResult = owner_mutation(
        &mut control,
        &host,
        Method::VisitAcknowledge,
        &VisitAcknowledgeParams {
            session_id,
            acknowledged_cursor: U64::new(0),
            views: vec![LogViewState {
                view_id: "build".to_owned(),
                source_offset: U64::new(50),
                filter: "level=error".to_owned(),
            }],
        },
    )
    .await;
    let reach = TestReach::default();
    reach.floor.store(100, Ordering::SeqCst);
    controller
        .attention()
        .session_closed(&reach, session_id)
        .await;
    let changed: VisitChangedResult = controller
        .attention()
        .read(
            &reach,
            &Caller::Owner,
            &visited.actor_id,
            &Request {
                request_id: RequestId::new(9),
                method: Method::VisitChanged.into(),
                method_version: MethodVersion::V1,
                params: ParamsValue::from_typed(&VisitChangedParams {
                    session_id,
                    max_changes: U64::new(50),
                    summarise: false,
                })
                .expect("encodes"),
            },
        )
        .await
        .expect("the changed view is served")
        .to_typed()
        .expect("decodes");
    assert_eq!(changed.views.len(), 1);
    let view = &changed.views[0];
    assert_eq!(view.view.source_offset, U64::new(100));
    assert_eq!(view.view.filter, "level=error");
    assert_eq!(view.requested_offset, Nullable::some(U64::new(50)));
    assert!(view.gap.is_present(), "{view:?}");
    host.stop().await;
}

/// A value the store could not write down as it was given is refused before the store performs
/// anything, and no record of the action is kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_value_the_store_could_not_write_down_as_it_was_given_is_refused() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let mut control = host.client().await;
    let visited: VisitAcknowledgeResult = owner_mutation(
        &mut control,
        &host,
        Method::VisitAcknowledge,
        &VisitAcknowledgeParams {
            session_id,
            acknowledged_cursor: U64::new(0),
            views: Vec::new(),
        },
    )
    .await;
    let refused = control
        .compose(
            Method::VisitAcknowledge,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &VisitAcknowledgeParams {
                session_id,
                acknowledged_cursor: U64::new(0),
                views: vec![LogViewState {
                    view_id: "build".to_owned(),
                    // One past the largest counter the store writes down.
                    source_offset: U64::new(9_223_372_036_854_775_808),
                    filter: String::new(),
                }],
            },
        )
        .await
        .expect("the mutation is composed");
    let error = control
        .repeat(&refused)
        .await
        .expect("the call reaches the daemon")
        .expect_err("an offset the store could not keep cannot be recorded");
    assert_eq!(error.code, ErrorCode::InvalidArgument);
    assert!(
        host.controller()
            .attention()
            .retained(
                &Caller::Owner,
                &visited.actor_id,
                &refused,
                Method::VisitAcknowledge
            )
            .await
            .is_none(),
        "no record of the action was kept"
    );
    host.stop().await;
}

/// One more actor than the store admits is refused before the store performs anything, so
/// nothing anybody has acknowledged is deleted to make room.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_more_actor_than_the_store_admits_is_refused() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let controller = host.controller();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let mut control = host.client().await;
    let admission = AdmittedMutation {
        connection_id: control.acknowledgement().connection_id,
        admitted_revision: controller.authority_revision().await.expect("the revision"),
        deadline: controller
            .continuous_now()
            .checked_add(Duration::from_secs(120)),
    };
    let visit = VisitAcknowledgeParams {
        session_id,
        acknowledged_cursor: U64::new(0),
        views: Vec::new(),
    };
    for index in 0..kr_protocol::attention::MAX_RETAINED_ACTORS {
        let mutation = control
            .compose(
                Method::VisitAcknowledge,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.environment_id),
                &visit,
            )
            .await
            .expect("the mutation is composed");
        controller
            .attention()
            .write(
                controller,
                &Caller::Owner,
                &ActorId::new(format!("device:phone-{index}")).expect("an actor"),
                &mutation,
                Method::VisitAcknowledge,
                &admission,
            )
            .await
            .into_answer_for_test()
            .expect("the store admits an actor inside its bound");
    }
    let refused = control
        .mutate(
            Method::VisitAcknowledge,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &visit,
        )
        .await
        .expect("the call reaches the daemon")
        .expect_err("an actor past the bound cannot be admitted");
    assert_eq!(refused.code, ErrorCode::QuotaExceeded);
    host.stop().await;
}

/// A daemon whose store was taken from it refuses each action rather than answering it as done:
/// the write that finds out is refused as unavailable, and every later one is refused before the
/// store performs anything. A later one cannot be told from a repeat of an action the store holds
/// a record of, since the store cannot be asked, so it is told that what became of it is not
/// known.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_action_the_store_can_no_longer_record_is_refused() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let session_id = SessionId::new(kr_ipc::new_uuid());
    // The store is taken from the running daemon: this opener is told the process that claimed it
    // has gone, which is what a daemon that had crashed would leave behind.
    let gone = |_: &kr_protocol::identity::ProcessStartIdentity| kr_attention::Liveness::Ended;
    let taker = kr_attention::Claimant::new(
        kr_ipc::identity::current_process_start_identity().expect("the kernel answers"),
        &gone,
    );
    let _taken = kr_attention::Attention::open(
        host.tree()
            .environment()
            .state_dir()
            .join("attention.sqlite3"),
        kr_attention::HostReading::new(
            kr_attention::time::BootMark::of(b"another daemon"),
            kr_ipc::clock::boot_elapsed_ms(),
            kr_ipc::now_ms().get(),
            true,
        ),
        &taker,
    )
    .expect("the store is taken from a process this opener is told has gone");

    let mut control = host.client().await;
    let discovered = control
        .mutate(
            Method::AttentionQuietHours,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &AttentionQuietHoursParams {
                quiet_hours: Nullable::some(night()),
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect_err("a store this daemon no longer holds records no window");
    assert_eq!(discovered.code, ErrorCode::StorageUnavailable);
    let refused = control
        .mutate(
            Method::VisitAcknowledge,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &VisitAcknowledgeParams {
                session_id,
                acknowledged_cursor: U64::new(0),
                views: Vec::new(),
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect_err("a store this daemon knows it lost records nothing");
    assert_eq!(refused.code, ErrorCode::OutcomeUnknown);
    host.stop().await;
}

/// An acknowledgement whose admission was asked and stood, and whose deadline then passes while it
/// waits for the store, is refused inside the store's transaction and writes nothing: the
/// admission is asked again there, before the store's first write.
///
/// The order is made, not hoped for. The action is stopped once its admission has been asked and
/// stood, where it takes the store (where a busy store keeps it waiting), and let go only once its
/// deadline has passed; the check inside the transaction is the only one left to refuse it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deadline_that_passes_while_the_action_waits_for_the_store_refuses_it() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let controller = Arc::clone(host.controller());
    let session_id = SessionId::new(kr_ipc::new_uuid());
    controller
        .attention()
        .observe(&[approval(session_id, "req-1")])
        .expect("the store records the approval");
    let mut control = host.client().await;
    let item = owner_inbox(&mut control).await[0].clone();
    let mutation = control
        .compose(
            Method::AttentionAcknowledge,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &AttentionAcknowledgeParams {
                items: vec![AttentionItemRevision {
                    key: item.key.clone(),
                    revision: item.revision,
                }],
            },
        )
        .await
        .expect("the mutation is composed");
    let admitted_revision = controller.authority_revision().await.expect("the revision");
    let connection_id = control.acknowledgement().connection_id;

    let deadline = controller
        .continuous_now()
        .checked_add(Duration::from_millis(500))
        .expect("a deadline");
    let admission = AdmittedMutation {
        connection_id,
        admitted_revision,
        deadline: Some(deadline),
    };
    let (arrived, release) = controller.attention().pause_before_store();
    let writing = {
        let controller = Arc::clone(&controller);
        let mutation = mutation.clone();
        tokio::spawn(async move {
            controller
                .attention()
                .write(
                    &controller,
                    &Caller::Owner,
                    &owner(),
                    &mutation,
                    Method::AttentionAcknowledge,
                    &admission,
                )
                .await
                .into_answer_for_test()
        })
    };
    // Bounded, because the module keeps the other end of this channel: an action that answered
    // without reaching the pause would leave an unbounded wait rather than a failure.
    tokio::task::spawn_blocking(move || {
        arrived
            .recv_timeout(Duration::from_secs(10))
            .expect("the action's admission stood and it reached the store")
    })
    .await
    .expect("the wait finishes");
    while controller.continuous_now() <= deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    release.send(()).expect("the action is let go");
    let refused = tokio::time::timeout(Duration::from_secs(10), writing)
        .await
        .expect("the action answers")
        .expect("the action finishes")
        .expect_err("the deadline passed while the action waited for the store");
    assert_eq!(refused.code, ErrorCode::PermissionDenied);
    let reach = controller.attention_reach();
    let after: AttentionReadResult = controller
        .attention()
        .read(
            reach.as_ref(),
            &Caller::Owner,
            &owner(),
            &read_request(Some(session_id)),
        )
        .await
        .expect("the inbox reads")
        .to_typed()
        .expect("decodes");
    assert!(after.items.iter().all(|item| !item.acknowledged));
    assert!(
        controller
            .attention()
            .retained(
                &Caller::Owner,
                &owner(),
                &mutation,
                Method::AttentionAcknowledge
            )
            .await
            .is_none()
    );
    host.stop().await;
}

/// A quiet-hours action answers its repeat exactly as it answered the first time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeated_quiet_hours_action_answers_what_it_first_answered() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let mut control = host.client().await;
    let composed = control
        .compose(
            Method::AttentionQuietHours,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &AttentionQuietHoursParams {
                quiet_hours: Nullable::some(night()),
            },
        )
        .await
        .expect("the mutation is composed");
    let first: AttentionQuietHoursResult = control
        .repeat(&composed)
        .await
        .expect("the call reaches the daemon")
        .expect("the window is set")
        .to_typed()
        .expect("decodes");
    // Another window is set in between; the repeat still answers what the first call did.
    let _: AttentionQuietHoursResult = owner_mutation(
        &mut control,
        &host,
        Method::AttentionQuietHours,
        &AttentionQuietHoursParams {
            quiet_hours: Nullable::null(),
        },
    )
    .await;
    let repeated: AttentionQuietHoursResult = control
        .repeat(&composed)
        .await
        .expect("the call reaches the daemon")
        .expect("the repeat is answered")
        .to_typed()
        .expect("the repeat has the first answer's shape");
    assert_eq!(repeated, first);
    host.stop().await;
}

/// A review acknowledgement names a subject of the session it names: one naming another session's
/// subject is refused and records nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_review_acknowledgement_names_a_subject_of_the_session_it_names() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let named = SessionId::new(kr_ipc::new_uuid());
    let other = SessionId::new(kr_ipc::new_uuid());
    host.controller()
        .attention()
        .observe(&[turn(other, 1)])
        .expect("the store records the turn");
    let mut control = host.client().await;
    let refused = control
        .mutate(
            Method::ReviewAcknowledge,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &ReviewAcknowledgeParams {
                session_id: named,
                subject: turn_subject(other),
                version: U64::new(1),
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect_err("the subject belongs to another session");
    assert_eq!(refused.code, ErrorCode::InvalidArgument);
    assert!(
        owner_reviews(&mut control, other)
            .await
            .iter()
            .any(|state| state.subject == turn_subject(other) && state.outstanding)
    );
    host.stop().await;
}

// ---------------------------------------------------------------------------------------------
// Helpers for the group's methods
// ---------------------------------------------------------------------------------------------

/// The closure of a session whose root exited, with the resources named as surviving it.
fn closure(
    session_id: SessionId,
    surviving: Vec<kr_protocol::session::SurvivingResource>,
) -> kr_protocol::session::ClosureRecord {
    kr_protocol::session::ClosureRecord {
        session_id,
        session_epoch: SessionEpoch::V1,
        reason: kr_protocol::session::ClosureReason::RootExit,
        root_exit_code: Nullable::some(U64::new(0)),
        root_signal: Nullable::null(),
        terminated: Vec::new(),
        surviving,
        ownership_coverage: kr_protocol::session::OwnershipCoverage::Complete,
        durability: kr_protocol::session::Durability::Durable,
        closed_at_ms: TimestampMs::new(kr_ipc::now_ms().get()),
    }
}

/// A completed turn in a session, as a host observes it, with the review subject it makes.
fn completed_turn(session_id: SessionId) -> (kr_attention::SourceEvent, ReviewSubject) {
    (turn(session_id, 1), turn_subject(session_id))
}

/// One version of a session's completed turn, recorded as the record of that number.
fn turn(session_id: SessionId, version: u64) -> kr_attention::SourceEvent {
    kr_attention::SourceEvent::new(
        kr_attention::EventCursor::in_session(session_id, AttentionSource::Semantic, version),
        TimestampMs::new(kr_ipc::now_ms().get()),
        kr_attention::EventKind::TurnCompleted {
            session_id,
            turn_id: AgentTurnId::new("turn-1").expect("an identifier"),
            version,
            change_set: None,
            summary: String::new(),
        },
    )
}

fn turn_subject(session_id: SessionId) -> ReviewSubject {
    ReviewSubject::CompletedTurn {
        session_id,
        turn_id: AgentTurnId::new("turn-1").expect("an identifier"),
    }
}

async fn owner_changes(control: &mut LocalClient, session_id: SessionId) -> VisitChangedResult {
    control
        .request(
            Method::VisitChanged,
            &VisitChangedParams {
                session_id,
                max_changes: U64::new(50),
                summarise: false,
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the changed view is served")
        .to_typed()
        .expect("decodes")
}

/// A window from ten at night to seven in the morning, UTC.
fn night() -> QuietHours {
    QuietHours {
        start_minute: U64::new(22 * 60),
        end_minute: U64::new(7 * 60),
        zone: Nullable::null(),
    }
}

async fn owner_inbox(control: &mut LocalClient) -> Vec<AttentionItem> {
    owner_read(control).await.items
}

async fn owner_read(control: &mut LocalClient) -> AttentionReadResult {
    control
        .request(
            Method::AttentionRead,
            &AttentionReadParams {
                session_id: Nullable::null(),
                include_acknowledged: true,
                max_items: U64::new(50),
                after: Nullable::null(),
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the inbox reads")
        .to_typed()
        .expect("decodes")
}

async fn owner_reviews(control: &mut LocalClient, session_id: SessionId) -> Vec<ReviewState> {
    let read: ReviewReadResult = control
        .request(
            Method::ReviewRead,
            &ReviewReadParams {
                session_id: Nullable::some(session_id),
                subject: Nullable::null(),
                max_reviews: U64::new(50),
                after: Nullable::null(),
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("review state reads")
        .to_typed()
        .expect("decodes");
    read.reviews
}

async fn owner_mutation<P, R>(
    control: &mut LocalClient,
    host: &net_support::Host,
    method: Method,
    params: &P,
) -> R
where
    P: serde::Serialize,
    R: kr_protocol::wire::WireMessage,
{
    control
        .mutate(
            method,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            params,
        )
        .await
        .expect("the call reaches the daemon")
        .unwrap_or_else(|error| panic!("{} is served: {error:?}", method.as_str()))
        .to_typed()
        .expect("decodes")
}

/// The record of an item that a program of a session offered, as the controller reads it.
fn an_item(session_id: SessionId, sequence: u64) -> kr_attention::SourceEvent {
    kr_attention::SourceEvent::new(
        kr_attention::EventCursor::in_session(session_id, AttentionSource::Questions, sequence),
        TimestampMs::new(kr_ipc::now_ms().get()),
        kr_attention::EventKind::ItemPending {
            question_id: kr_protocol::ids::QuestionId::new(kr_ipc::new_uuid()),
            session_id,
        },
    )
}

/// The entry of a quiet item reaches one reader only: a paired owner device whose build offered
/// the capability. The owner at the daemon's own socket, an owner device that did not offer it and
/// a device that offered it and is no owner device read the same inbox with no entry in it, and
/// each of them is told no more than that.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_item_entry_is_read_only_by_an_owner_device_that_offered_the_capability() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let owner_rights = [ActionRight::SessionView, ActionRight::HostManage];

    let offering_owner = net_support::Device::create().await;
    let record = net_support::pair_with(
        &host,
        &offering_owner,
        &owner_keys,
        net_support::proposal(&owner_rights),
    )
    .await;
    let offering_owner = net_support::connect_offering_items(&host, &offering_owner, &record).await;
    let (_silent, silent_owner) =
        net_support::paired_device(&host, &owner_keys, &owner_rights).await;
    let viewer = net_support::Device::create().await;
    let record = net_support::pair_with(
        &host,
        &viewer,
        &owner_keys,
        net_support::proposal(&[ActionRight::SessionView]),
    )
    .await;
    let offering_viewer = net_support::connect_offering_items(&host, &viewer, &record).await;

    // Before there is an item: every reader reads an empty inbox.
    assert!(device_inbox(&offering_owner).await.items.is_empty());
    host.controller()
        .attention()
        .observe(&[an_item(session_id, 1)])
        .expect("the store records the item");

    let entries = |items: &[AttentionItem]| of_rule(items, AttentionRule::QuietItem).len();
    let read = device_inbox(&offering_owner).await;
    assert_eq!(entries(&read.items), 1, "the owner device that offered it");
    assert!(
        read.items.iter().all(|item| item.summary.0.is_none()),
        "and the entry holds no words"
    );
    assert_eq!(
        entries(&device_inbox(&silent_owner).await.items),
        0,
        "an owner device that did not offer the capability"
    );
    assert_eq!(
        entries(&device_inbox(&offering_viewer).await.items),
        0,
        "a device that offered it and is no owner device"
    );
    let mut control = host.client().await;
    assert_eq!(
        entries(&owner_inbox(&mut control).await),
        0,
        "the owner at the daemon's own socket"
    );
}

async fn device_inbox(device: &kr_client::session::Session) -> AttentionReadResult {
    device
        .read(
            Method::AttentionRead,
            &AttentionReadParams {
                session_id: Nullable::null(),
                include_acknowledged: true,
                max_items: U64::new(50),
                after: Nullable::null(),
            },
        )
        .await
        .expect("a device's attention read is served")
}

/// A target naming one session, as a device's action on a session names it.
fn session_target(host: &net_support::Host, session_id: SessionId) -> ActionTarget {
    ActionTarget {
        session_id: Nullable::some(session_id),
        session_epoch: Nullable::some(SessionEpoch::V1),
        ..ActionTarget::environment(host.environment_id)
    }
}

async fn device_mutation<R>(
    device: &kr_client::session::Session,
    target: ActionTarget,
    method: Method,
    params: &impl serde::Serialize,
) -> Result<R, kr_client::error::ClientError>
where
    R: kr_protocol::wire::WireMessage,
{
    device
        .mutate(
            method,
            target,
            None,
            &ParamsValue::empty(),
            params,
            DurationMs::new(120_000),
        )
        .await
        .map(|settled| {
            settled
                .result()
                .cloned()
                .expect("a settled mutation answers with its result")
                .to_typed()
                .expect("decodes")
        })
}

/// How long a read, an acknowledgement or a stop of one case may go unanswered before the case
/// fails and names the one that did not answer.
const ANSWER_WITHIN: Duration = Duration::from_secs(120);

/// How long the host's start or a pairing may take: above the longest the helpers behind them go
/// on, so that it ends only a set-up that they would not have ended, and under the 3,600 seconds
/// that a box step gives a whole program. The start retries the bind up to five times, 120 seconds
/// each, and pairs the owner through the pairing helper; the pairing helper dials up to four times
/// (the dial and its three redials), 300 seconds each, and then the connection takes another 300.
const SETUP_WITHIN: Duration = Duration::from_secs(2_400);

/// Waits for `wait` for `within` at most, and fails the case, naming `what`, when it has not
/// finished by then.
async fn answers<T>(what: &str, within: Duration, wait: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(within, wait)
        .await
        .unwrap_or_else(|_| panic!("{what} did not answer within {within:?}"))
}

// ---------------------------------------------------------------------------------------------
// The privacy fence
// ---------------------------------------------------------------------------------------------

/// A daemon's attention connection to `worker` that acknowledges nothing, as a daemon that has
/// stopped answering does. It takes the worker's attention link from whichever it replaces.
async fn silent_daemon(worker: &Worker) -> BoundLink {
    let mut client = BoundLink::connect(&worker.known.endpoint, build())
        .await
        .expect("connects");
    client
        .send(&ControlFrame::ControllerRole(
            ControllerConnectionRole::Attention,
        ))
        .await
        .expect("declares the role");
    let _ = client.recv().await.expect("the role is accepted");
    let identity = Arc::clone(&worker.controller);
    let boot = worker.boot.clone();
    client
        .present_generation(move |nonce| {
            identity
                .generation_token(ControllerGeneration::new(1), &boot, nonce)
                .map_err(kr_ipc::IpcError::from)
        })
        .await
        .expect("the worker accepts the generation");
    client
}

/// An owner's connection for a read's answer to be written on, and the reader's end of it.
async fn owner_connection(
    temp: &kr_ipc::testing::TempHost,
) -> (kr_ipc::framed::FrameWriter, kr_ipc::framed::FrameReader) {
    let endpoint = temp
        .environment()
        .worker_endpoint(DisplayNumber::new(9))
        .expect("an endpoint");
    let listener = Listener::bind(&endpoint).expect("binds");
    let accepting = tokio::spawn(async move { listener.accept().await.expect("accepts").0 });
    let near = kr_ipc::endpoint::Connection::connect(&endpoint)
        .await
        .expect("connects");
    let far = accepting.await.expect("accepted");
    let (_, writer) = kr_ipc::framed::split(near, kr_protocol::frame::StreamKind::Control);
    let (reader, _) = kr_ipc::framed::split(far, kr_protocol::frame::StreamKind::Control);
    (writer, reader)
}

/// Writes a read's answer as the owner's connection does, and reads the inbox the reader gets.
async fn released_to_the_reader(
    temp: &kr_ipc::testing::TempHost,
    module: &AttentionModule,
    released: kr_controller::attention::Released,
) -> AttentionReadResult {
    let (mut writer, mut reader) = owner_connection(temp).await;
    module
        .write_released_held(
            &mut writer,
            kr_protocol::frame::StreamKind::Control,
            released,
            None,
        )
        .await
        .expect("an answer is written");
    let ControlFrame::Response(response) = reader
        .read_message::<ControlFrame>()
        .await
        .expect("the reader gets the answer")
    else {
        panic!("a response");
    };
    let kr_protocol::envelope::Outcome::Ok(value) = response.outcome else {
        panic!("the read was refused");
    };
    value.to_typed().expect("decodes")
}

fn summaries(read: &AttentionReadResult) -> Vec<Option<String>> {
    read.items
        .iter()
        .map(|item| item.summary.0.clone())
        .collect()
}

/// Enables privacy mode in a worker's session with the worker's attention subsystem driven, and
/// returns the subsystem, which reports whether the daemon has recorded the generation.
fn enable(worker: &Worker) -> kr_worker::attention_fence::AttentionPrivacy {
    let mut attention = worker.service.attention_privacy();
    {
        let mut session = worker.service.runtime().session();
        let next = session.privacy().generation().next();
        session
            .enable_privacy(next, &mut [&mut attention])
            .expect("privacy mode is enabled");
    }
    attention
}

/// Enables privacy mode in a worker's session at the generation after the one in force, as the
/// environment's record would name it.
fn enable_privacy(worker: &Worker) {
    let mut session = worker.service.runtime().session();
    let next = session.privacy().generation().next();
    session
        .enable_privacy(next, &mut [])
        .expect("privacy mode is enabled");
}

/// Disables privacy mode in a worker's session at the generation after the one in force.
fn disable_privacy(worker: &Worker) {
    let mut session = worker.service.runtime().session();
    let next = session.privacy().generation().next();
    session
        .disable_privacy(next)
        .expect("privacy mode is disabled");
}

fn completed(worker: &Worker, attention: &kr_worker::attention_fence::AttentionPrivacy) -> bool {
    worker
        .service
        .runtime()
        .session()
        .reconcile_privacy(&[attention])
        .is_complete()
}

/// Reads the inbox until the question asked has its text.
async fn with_text(module: &AttentionModule, reach: &TestReach) -> Vec<AttentionItem> {
    until(module, reach, |items| {
        of_rule(items, AttentionRule::PendingInput)
            .iter()
            .any(|item| item.summary.is_present())
    })
    .await
}

/// KR-REQ-24.11: text in flight when privacy mode is enabled and the daemon does not answer. An
/// owner's read the daemon holds across the commit, and a delivery's text it resolved before it,
/// are withheld when released after the commit: the worker committed only once the leases their
/// text carries had ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn text_held_across_a_commit_the_daemon_never_acknowledged_is_withheld() {
    let one = worker().await;
    ask(&one, "r-1", "which branch?");
    let temp = kr_ipc::testing::TempHost::create();
    let module = store_at(&temp);
    let reach = Arc::new(TestReach::default());
    reach.add(&one);
    module.watch(Arc::clone(&reach) as Arc<dyn Reach>, one.known.clone());
    let _ = with_text(&module, &reach).await;

    let held = module
        .read_released(&*reach, &Caller::Owner, &owner(), &read_request(None))
        .await;
    let question =
        kr_attention::EventCursor::in_session(one.session_id, AttentionSource::Questions, 1);
    let (resolved, ticket) = module.delivery_texts(&*reach, &[question]).await;
    assert_eq!(resolved, vec![Some("which branch?".to_owned())]);
    assert_eq!(
        module.release_delivery(&ticket, || ()).await,
        Some(()),
        "before the commit the delivery goes"
    );

    // The daemon stops answering: a connection that acknowledges nothing takes the worker's link,
    // and the store is kept from making another.
    *reach.stalled.lock().expect("not poisoned") = Some(one.known.endpoint.as_text());
    let _silent = silent_daemon(&one).await;
    let transition = one.service.raise_privacy_transition().await;
    let _attention = enable(&one);
    transition.settle().await;

    assert_eq!(
        module.release_delivery(&ticket, || ()).await,
        None,
        "after the commit it does not"
    );
    let read = released_to_the_reader(&temp, &module, held).await;
    assert!(!read.items.is_empty());
    assert!(
        summaries(&read).iter().all(Option::is_none),
        "{:?}",
        read.items
    );
    #[cfg(unix)]
    one.close().await;
}

/// A sender that meets `release_delivery`'s contract, for this test alone: no sender of this host
/// does, because each hands its bytes to a transport that sends them later on its own. It sends a
/// message in chunks, each chunk one transport write made through the release and nothing waited
/// for inside it, and the message ends at the first chunk the release refuses: no later chunk is
/// written, and what the transport already took is all there is of it. `before` runs ahead of each
/// chunk, which is where a test lets the ticket lapse.
async fn send_in_chunks(
    module: &AttentionModule,
    ticket: &kr_controller::attention::Ticket,
    text: &str,
    width: usize,
    mut before: impl AsyncFnMut(usize),
) -> (Vec<String>, bool) {
    let sent = std::sync::Mutex::new(Vec::new());
    for (index, chunk) in text.as_bytes().chunks(width).enumerate() {
        before(index).await;
        let chunk = String::from_utf8_lossy(chunk).into_owned();
        // The write to the transport is the release's own work, made while the release is held.
        let written = module
            .release_delivery(ticket, || {
                sent.lock().expect("not poisoned").push(chunk.clone());
            })
            .await;
        if written.is_none() {
            return (sent.into_inner().expect("not poisoned"), false);
        }
    }
    (sent.into_inner().expect("not poisoned"), true)
}

/// KR-REQ-18.08, KR-REQ-24.11: a message that carries session text goes out through the daemon's
/// release, one transport write at a time, and a ticket that lapses during the send ends the
/// message: privacy mode is enabled between two chunks, and no chunk after it is written. The
/// control: the same message with no change of privacy mode is written whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_sent_in_chunks_ends_at_the_chunk_the_ticket_lapses_before() {
    for lapses in [false, true] {
        let one = worker().await;
        ask(&one, "r-1", "which branch?");
        let temp = kr_ipc::testing::TempHost::create();
        let module = store_at(&temp);
        let reach = Arc::new(TestReach::default());
        reach.add(&one);
        module.watch(Arc::clone(&reach) as Arc<dyn Reach>, one.known.clone());
        let _ = with_text(&module, &reach).await;
        let question =
            kr_attention::EventCursor::in_session(one.session_id, AttentionSource::Questions, 1);
        let (resolved, ticket) = module.delivery_texts(&*reach, &[question]).await;
        let text = resolved[0].clone().expect("the question's words");
        assert_eq!(text, "which branch?");

        // The daemon stops answering, so the worker commits privacy mode only once the leases the
        // text carries have ended: the ticket lapses, and it is the commit that makes it.
        let mut held = Vec::new();
        let (sent, whole) = send_in_chunks(&module, &ticket, &text, 4, async |index| {
            if lapses && index == 2 {
                *reach.stalled.lock().expect("not poisoned") = Some(one.known.endpoint.as_text());
                held.push(silent_daemon(&one).await);
                let transition = one.service.raise_privacy_transition().await;
                let _attention = enable(&one);
                transition.settle().await;
            }
        })
        .await;
        drop(held);
        if lapses {
            assert_eq!(
                sent,
                vec!["whic", "h br"],
                "what was written before the lapse"
            );
            assert!(
                !whole,
                "the message ended at the chunk the ticket lapsed before"
            );
        } else {
            assert_eq!(sent.concat(), text, "the control: written whole");
            assert!(whole);
        }
        #[cfg(unix)]
        one.close().await;
    }
}

/// KR-REQ-24.11: text in flight when privacy mode is enabled and the transition then fails. The
/// acknowledged barrier withholds text the daemon holds; the worker's settling statement after a
/// commit that did not happen lowers it at the generation it left, and that text goes again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_raise_withholds_held_text_until_a_failed_commit_lowers_it() {
    let one = worker().await;
    ask(&one, "r-1", "which branch?");
    let temp = kr_ipc::testing::TempHost::create();
    let module = store_at(&temp);
    let reach = Arc::new(TestReach::default());
    reach.add(&one);
    module.watch(Arc::clone(&reach) as Arc<dyn Reach>, one.known.clone());
    let _ = with_text(&module, &reach).await;
    let first = module
        .read_released(&*reach, &Caller::Owner, &owner(), &read_request(None))
        .await;
    let second = module
        .read_released(&*reach, &Caller::Owner, &owner(), &read_request(None))
        .await;

    let transition = tokio::time::timeout(
        Duration::from_secs(2),
        one.service.raise_privacy_transition(),
    )
    .await
    .expect("the daemon acknowledges the raise at once");
    let during = released_to_the_reader(&temp, &module, first).await;
    assert!(summaries(&during).iter().all(Option::is_none));

    // Nothing is committed; the settlement says so. Once it has reached the daemon, a fresh read
    // serves the text again, and so does the answer held from before the raise.
    transition.settle().await;
    let _ = with_text(&module, &reach).await;
    let after = released_to_the_reader(&temp, &module, second).await;
    assert_eq!(
        summaries(&after),
        vec![Some("which branch?".to_owned())],
        "the lowered barrier releases what was held"
    );
    #[cfg(unix)]
    one.close().await;
}

/// KR-REQ-24.11: a link replaced during the transition. The barrier the old link raised stands
/// while the link is replaced and the new link states the transition again, and privacy mode
/// completes only once a request on the new connection names the generation committed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_replaced_during_the_transition_keeps_the_barrier_until_it_is_settled() {
    let one = worker().await;
    ask(&one, "r-1", "which branch?");
    let temp = kr_ipc::testing::TempHost::create();
    let module = store_at(&temp);
    let reach = Arc::new(TestReach::default());
    reach.add(&one);
    module.watch(Arc::clone(&reach) as Arc<dyn Reach>, one.known.clone());
    let _ = with_text(&module, &reach).await;
    let held = module
        .read_released(&*reach, &Caller::Owner, &owner(), &read_request(None))
        .await;
    let transition = tokio::time::timeout(
        Duration::from_secs(2),
        one.service.raise_privacy_transition(),
    )
    .await
    .expect("the daemon acknowledges the raise at once");

    // The same worker, reached again: the store closes its link and opens another.
    let mut again = one.known.clone();
    again.descriptor.published_at_ms = TimestampMs::new(again.descriptor.published_at_ms.get() + 1);
    module.watch(Arc::clone(&reach) as Arc<dyn Reach>, again);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let during = released_to_the_reader(&temp, &module, held).await;
    assert!(
        summaries(&during).iter().all(Option::is_none),
        "the barrier stands across the replacement"
    );

    let attention = enable(&one);
    transition.settle().await;
    assert!(!completed(&one, &attention));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !completed(&one, &attention) {
        assert!(
            Instant::now() < deadline,
            "the new connection never named the generation"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    #[cfg(unix)]
    one.close().await;
}

/// KR-REQ-24.11: a daemon restart during the transition. The new daemon acknowledges the raise at
/// once, and the commit still waits out the text the earlier daemon was given, whose barrier is
/// not the new daemon's to keep; text the new daemon was given later is covered by its own barrier
/// and not waited for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_daemon_s_acknowledgement_waits_out_what_the_earlier_one_was_given() {
    let lease = kr_protocol::attention::ATTENTION_TEXT_LEASE_MS;
    let one = worker().await;
    ask(&one, "r-1", "which branch?");
    let temp = kr_ipc::testing::TempHost::create();
    let earlier = store_at(&temp);
    let reach = Arc::new(TestReach::default());
    reach.add(&one);
    earlier.watch(Arc::clone(&reach) as Arc<dyn Reach>, one.known.clone());
    let _ = with_text(&earlier, &reach).await;
    let asked_at = kr_ipc::clock::boot_elapsed_ms();
    let read = inbox(&earlier, &reach).await;
    let answered_by = kr_ipc::clock::boot_elapsed_ms();
    assert!(read.items.iter().any(|item| item.summary.is_present()));
    drop(earlier);

    // The next daemon speaks for a later generation, opens the same store, and is given text of
    // its own two seconds later, with a lease that ends two seconds after the earlier one.
    let restarted = Arc::new(TestReach::default());
    restarted.later.store(true, Ordering::SeqCst);
    restarted.add(&one);
    let later = reopen(&temp).await;
    later.watch(Arc::clone(&restarted) as Arc<dyn Reach>, one.known.clone());
    while kr_ipc::clock::boot_elapsed_ms() < answered_by + 2_000 {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let given_at = kr_ipc::clock::boot_elapsed_ms();
    let _ = with_text(&later, &restarted).await;

    let raised_at = kr_ipc::clock::boot_elapsed_ms();
    assert!(
        raised_at + 500 < asked_at + lease,
        "the earlier daemon's lease still holds when the raise begins"
    );
    let transition = one.service.raise_privacy_transition().await;
    let returned = kr_ipc::clock::boot_elapsed_ms();
    assert!(
        returned >= asked_at + lease,
        "returned at {returned}, before the earlier daemon's lease from {asked_at} ended"
    );
    assert!(
        returned < given_at + lease,
        "returned at {returned}: the later daemon acknowledged, so its own lease from {given_at} \
         was not waited for"
    );
    let _attention = enable(&one);
    transition.settle().await;
    #[cfg(unix)]
    one.close().await;
}

/// KR-REQ-24.11: text held across enable, disable and enable in quick succession, each enable
/// raised with the daemon and acknowledged, is withheld afterwards: the generation it was decided
/// under is three transitions behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn text_held_across_enable_disable_and_enable_is_withheld() {
    let one = worker().await;
    ask(&one, "r-1", "which branch?");
    let temp = kr_ipc::testing::TempHost::create();
    let module = store_at(&temp);
    let reach = Arc::new(TestReach::default());
    reach.add(&one);
    module.watch(Arc::clone(&reach) as Arc<dyn Reach>, one.known.clone());
    let _ = with_text(&module, &reach).await;
    let held = module
        .read_released(&*reach, &Caller::Owner, &owner(), &read_request(None))
        .await;

    let first = tokio::time::timeout(
        Duration::from_secs(2),
        one.service.raise_privacy_transition(),
    )
    .await
    .expect("the daemon acknowledges the first raise");
    let _enabled = enable(&one);
    first.settle().await;
    disable_privacy(&one);
    let second = tokio::time::timeout(
        Duration::from_secs(2),
        one.service.raise_privacy_transition(),
    )
    .await
    .expect("the daemon acknowledges the second raise");
    let _again = enable(&one);
    second.settle().await;

    let read = released_to_the_reader(&temp, &module, held).await;
    assert!(
        summaries(&read).iter().all(Option::is_none),
        "{:?}",
        read.items
    );
    #[cfg(unix)]
    one.close().await;
}

// ---------------------------------------------------------------------------------------------
// The workflow journal's alerts
// ---------------------------------------------------------------------------------------------

/// The limit each paused revision here is paused for.
const BREACH: &str = "concurrency limit 4 exceeded";

/// The workflow journal of a test environment, opened where the daemon keeps it, as a daemon opens
/// it.
fn workflow_journal(temp: &kr_ipc::testing::TempHost) -> Arc<kr_automation::WorkflowStore> {
    let state = temp.environment().state_dir().to_path_buf();
    std::fs::create_dir_all(&state).expect("the state directory");
    Arc::new(kr_automation::WorkflowStore::open(&state).expect("the workflow journal opens"))
}

/// The workflow journal's database file, for a test that stands in for a fault.
fn journal_file(temp: &kr_ipc::testing::TempHost) -> PathBuf {
    temp.environment()
        .state_dir()
        .join(kr_automation::store::WORKFLOW_DB_NAME)
}

/// Installs one revision of a workflow naming `grant`, as the owner at this machine installs one.
fn install(
    journal: &kr_automation::WorkflowStore,
    workflow_id: WorkflowId,
    revision: u64,
    grant: GrantId,
) -> WorkflowDefinition {
    let definition = kr_automation::create_workflow_definition(
        workflow_id,
        revision,
        "a workflow",
        grant,
        Vec::new(),
        Vec::new(),
    );
    journal
        .save_definition(&definition, kr_ipc::now_ms().get())
        .expect("the revision installs");
    definition
}

/// Installs the first revision of a new workflow naming `grant`.
fn workflow(journal: &kr_automation::WorkflowStore, grant: GrantId) -> WorkflowDefinition {
    install(journal, WorkflowId::new(kr_ipc::new_uuid()), 1, grant)
}

/// The sequence of the newest attention record the journal holds.
fn newest_record(journal: &kr_automation::WorkflowStore) -> u64 {
    journal
        .events_after(0, kr_automation::store::ATTENTION_EVENTS, usize::MAX)
        .expect("the stream reads")
        .last()
        .expect("an attention record")
        .sequence
}

/// Pauses a revision for a breach of one of its own limits, which records the attention record the
/// pause owes, and does not read the journal back. A test with a daemon reading the journal uses
/// this one: the daemon takes each record as it is committed and the journal keeps no record every
/// reader has passed, so there may be no record left to ask for.
fn pause_unread(journal: &kr_automation::WorkflowStore, definition: &WorkflowDefinition) {
    journal
        .pause_workflow_on_breach(
            definition.workflow_id,
            definition.revision.get(),
            BREACH,
            kr_ipc::now_ms().get(),
        )
        .expect("the pause is recorded");
}

/// As [`pause_unread`], and returns the sequence of the record the pause owes. For a test with no
/// daemon reading the journal.
fn pause(journal: &kr_automation::WorkflowStore, definition: &WorkflowDefinition) -> u64 {
    pause_unread(journal, definition);
    newest_record(journal)
}

/// Enables a paused revision again, which records the end of its item's condition. Returns that
/// record's sequence.
fn resume(journal: &kr_automation::WorkflowStore, definition: &WorkflowDefinition) -> u64 {
    journal
        .resume_workflow(
            definition.workflow_id,
            definition.revision.get(),
            kr_ipc::now_ms().get(),
        )
        .expect("the resumption is recorded");
    newest_record(journal)
}

/// Records a run of the revision under a causal root of its own, which commits the run's events to
/// the journal's stream and gives the chain its budget. Returns the chain's root.
fn run(journal: &kr_automation::WorkflowStore, definition: &WorkflowDefinition) -> CausalRootId {
    let causal = kr_automation::CausalContext::new_root();
    journal
        .commit_trigger_and_run(
            WorkflowRunId::new(kr_ipc::new_uuid()),
            definition,
            &format!("event-{}", kr_ipc::new_uuid()),
            &causal,
            kr_ipc::now_ms().get(),
        )
        .expect("the run is recorded");
    causal.root_id
}

/// Asks a chain's budget for an action after the chain's lifetime has run out, which exhausts it and
/// records the chain's one attention record, and does not read the journal back (see
/// [`pause_unread`]).
fn exhaust_unread(journal: &kr_automation::WorkflowStore, root: CausalRootId) {
    let later = kr_ipc::now_ms().get() + kr_protocol::automation::DEFAULT_CAUSAL_LIFETIME_MS + 1;
    journal
        .reserve_budget_action(root, 0, 0, later)
        .expect_err("the chain has outlived its budget");
}

/// As [`exhaust_unread`], and returns the sequence of the chain's record. For a test with no daemon
/// reading the journal.
fn exhaust(journal: &kr_automation::WorkflowStore, root: CausalRootId) -> u64 {
    exhaust_unread(journal, root);
    newest_record(journal)
}

/// Re-arms an exhausted chain's budget at `now_ms`, which records the record that ends the chain's
/// item, and does not read the journal back (see [`pause_unread`]).
fn rearm(journal: &kr_automation::WorkflowStore, root: CausalRootId, leaves: u64, now_ms: u64) {
    journal
        .guarded(&|| Ok(()), |journal| {
            journal.rearm_budget(root, leaves, now_ms, |_, _, _| Ok(None::<()>))
        })
        .expect("the chain is re-armed");
}

/// How far the journal records the attention store as having read.
fn journal_position(journal: &kr_automation::WorkflowStore) -> u64 {
    journal
        .consumer_position(kr_automation::store::ATTENTION_CONSUMER)
        .expect("the journal reads")
        .unwrap_or_default()
}

fn workflow_subject(definition: &WorkflowDefinition) -> AttentionAutomationSubject {
    AttentionAutomationSubject::Workflow {
        workflow_id: definition.workflow_id,
        revision: definition.revision,
    }
}

const fn chain_subject(causal_root_id: CausalRootId) -> AttentionAutomationSubject {
    AttentionAutomationSubject::CausalChain { causal_root_id }
}

/// What each automation item among `items` is about, in order.
fn automation_subjects(items: &[AttentionItem]) -> Vec<AttentionAutomationSubject> {
    let mut subjects: Vec<_> = of_rule(items, AttentionRule::AutomationPaused)
        .into_iter()
        .map(|item| {
            item.automation
                .0
                .expect("an automation item names its subject")
        })
        .collect();
    subjects.sort();
    subjects
}

fn sorted<T: Ord>(mut values: Vec<T>) -> Vec<T> {
    values.sort();
    values
}

/// The gap a store that lost what it had read records: the range after its cursor up to what the
/// journal records it as having read.
fn automation_gap(kept: u64, recorded: u64) -> AttentionGap {
    AttentionGap {
        source: AttentionSource::Automation,
        session_id: Nullable::null(),
        from_sequence: U64::new(kept + 1),
        to_sequence: Nullable::some(U64::new(recorded + 1)),
    }
}

/// The store's files as they stand while no daemon holds the store.
fn store_copy(temp: &kr_ipc::testing::TempHost) -> Vec<(PathBuf, Vec<u8>)> {
    std::fs::read_dir(temp.environment().state_dir())
        .expect("the state directory reads")
        .map(|entry| entry.expect("an entry").path())
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("attention.sqlite3"))
        })
        .map(|path| {
            let bytes = std::fs::read(&path).expect("the store's file reads");
            (path, bytes)
        })
        .collect()
}

/// Puts the store back to an earlier copy of its files, as a restore from a backup does.
fn put_back(temp: &kr_ipc::testing::TempHost, copy: &[(PathBuf, Vec<u8>)]) {
    for (path, _) in store_copy(temp) {
        std::fs::remove_file(path).expect("the store's file is removed");
    }
    for (path, bytes) in copy {
        std::fs::write(path, bytes).expect("the store's file is put back");
    }
}

/// KR-REQ-17.57 and KR-REQ-25.16: a workflow revision one of its own limits paused is one item in
/// the environment's inbox, raised from the workflow journal's record and announced, and a daemon
/// that restarts finds the same one item rather than raising it again. The journal learns that the
/// record was taken, so it no longer shows it as an alert nobody took, and the item stays after the
/// journal lets the record go.
#[tokio::test(flavor = "multi_thread")]
async fn a_paused_workflow_raises_one_item_across_a_daemon_restart() {
    let temp = kr_ipc::testing::TempHost::create();
    let reach = TestReach::default();
    let before = {
        let journal = workflow_journal(&temp);
        let definition = workflow(&journal, GrantId::new(kr_ipc::new_uuid()));
        pause(&journal, &definition);
        let module = store_at(&temp);
        module
            .take_automation(&journal)
            .await
            .expect("the store takes the journal's records");
        let items = inbox(&module, &reach).await.items;
        let paused = of_rule(&items, AttentionRule::AutomationPaused);
        assert_eq!(paused.len(), 1, "{items:?}");
        let item = &paused[0];
        assert_eq!(
            item.automation,
            Nullable::some(workflow_subject(&definition))
        );
        assert_eq!(item.source, AttentionSource::Automation);
        assert_eq!(item.session_id, Nullable::null());
        assert_eq!(item.level, AttentionLevel::Notable);
        assert!(item.trusted);
        assert!(!item.uncertain);
        assert_eq!(
            item.summary,
            Nullable::some(format!(
                "workflow {} revision 1 paused: {BREACH}",
                definition.workflow_id
            ))
        );
        assert!(
            item.awaiting_delivery,
            "announced once the read reached the end of the journal's records"
        );
        assert!(
            journal
                .pending_attention()
                .expect("the journal reads")
                .is_empty(),
            "the journal knows the record was taken"
        );
        items
    };

    // The daemon restarts, and both stores are opened again from their files.
    let journal = workflow_journal(&temp);
    let module = reopen(&temp).await;
    module
        .take_automation(&journal)
        .await
        .expect("the store takes the journal's records");
    let after = inbox(&module, &reach).await;
    assert_eq!(keys(&after.items), keys(&before));
    assert!(after.gaps.is_empty(), "{:?}", after.gaps);

    // Every consumer of the record has passed it, so the journal lets it go; the item stays.
    assert_eq!(journal.prune().expect("the journal prunes"), 1);
    module
        .take_automation(&journal)
        .await
        .expect("the store takes the journal's records");
    let pruned = inbox(&module, &reach).await;
    assert_eq!(keys(&pruned.items), keys(&before));
    assert!(pruned.gaps.is_empty(), "{:?}", pruned.gaps);
}

/// KR-REQ-24.11: a daemon that stops after reading the journal's records and before the store
/// commits them leaves the journal where it was. The next daemon takes the same records with no
/// later one to prompt it, and raises their item once, with no gap.
///
/// The first daemon stops at its commit because the store is taken from it there, which is what a
/// daemon that had crashed would leave to the next.
#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_that_stops_before_the_store_commits_leaves_the_records_to_the_next() {
    let temp = kr_ipc::testing::TempHost::create();
    let reach = TestReach::default();
    let journal = workflow_journal(&temp);
    let definition = workflow(&journal, GrantId::new(kr_ipc::new_uuid()));
    let paused = pause(&journal, &definition);
    let first = store_at(&temp);
    let gone = |_: &kr_protocol::identity::ProcessStartIdentity| kr_attention::Liveness::Ended;
    let taker = kr_attention::Attention::open(
        temp.environment().state_dir().join("attention.sqlite3"),
        kr_attention::HostReading::new(
            kr_attention::time::BootMark::of(b"another daemon"),
            kr_ipc::clock::boot_elapsed_ms(),
            kr_ipc::now_ms().get(),
            true,
        ),
        &kr_attention::Claimant::new(
            kr_ipc::identity::current_process_start_identity().expect("the kernel answers"),
            &gone,
        ),
    )
    .expect("the store is taken from a daemon this opener is told has gone");
    first
        .take_automation(&journal)
        .await
        .expect_err("a store this daemon no longer holds commits nothing");
    assert_eq!(
        journal_position(&journal),
        0,
        "the journal is told nothing the store did not commit"
    );
    assert_eq!(
        journal
            .pending_attention()
            .expect("the journal reads")
            .len(),
        1
    );
    drop(first);
    drop(taker);

    let next = reopen(&temp).await;
    next.take_automation(&journal)
        .await
        .expect("the store takes the journal's records");
    let read = inbox(&next, &reach).await;
    assert_eq!(
        automation_subjects(&read.items),
        vec![workflow_subject(&definition)]
    );
    assert!(read.items.iter().all(|item| !item.uncertain));
    assert!(read.gaps.is_empty(), "{:?}", read.gaps);
    assert_eq!(journal_position(&journal), paused);
}

/// KR-REQ-24.11: a daemon that stops after the store commits the journal's records and before the
/// journal is told leaves nothing for the next to take, and the next tells the journal all the same,
/// with no later record to prompt it. The item is still the one item it was.
///
/// The first daemon stops there because the journal refuses the position it is told, which is what
/// a daemon that crashed between the two writes would leave to the next.
#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_that_stops_before_the_journal_is_told_leaves_the_next_to_tell_it() {
    let temp = kr_ipc::testing::TempHost::create();
    let reach = TestReach::default();
    let journal = workflow_journal(&temp);
    let definition = workflow(&journal, GrantId::new(kr_ipc::new_uuid()));
    let paused = pause(&journal, &definition);
    let fault = rusqlite::Connection::open(journal_file(&temp)).expect("the journal's file opens");
    fault
        .execute_batch(
            "CREATE TRIGGER the_daemon_stops_here BEFORE UPDATE ON event_consumers
             WHEN NEW.consumer = 'attention'
             BEGIN SELECT RAISE(ABORT, 'the daemon stopped here'); END;",
        )
        .expect("the fault is put in place");
    let committed = {
        let first = store_at(&temp);
        first
            .take_automation(&journal)
            .await
            .expect_err("the journal is not told");
        let items = inbox(&first, &reach).await.items;
        assert_eq!(
            automation_subjects(&items),
            vec![workflow_subject(&definition)],
            "the store committed the record"
        );
        assert_eq!(journal_position(&journal), 0);
        items
    };
    fault
        .execute_batch("DROP TRIGGER the_daemon_stops_here;")
        .expect("the fault is taken away");

    let journal = workflow_journal(&temp);
    let next = reopen(&temp).await;
    next.take_automation(&journal)
        .await
        .expect("the store takes the journal's records");
    assert_eq!(
        journal_position(&journal),
        paused,
        "told with no later record"
    );
    let read = inbox(&next, &reach).await;
    assert_eq!(keys(&read.items), keys(&committed));
    assert!(read.gaps.is_empty(), "{:?}", read.gaps);
}

/// A store put back to an earlier copy while the journal keeps every record since: the store's
/// cursor stands at `kept`, where `first` was paused, and the journal records the store as having
/// read through `recorded`, where `first` was enabled again. `third` and then `second` were paused
/// in between, with a run's events among them.
struct RolledBack {
    journal: Arc<kr_automation::WorkflowStore>,
    first: WorkflowDefinition,
    second: WorkflowDefinition,
    third: WorkflowDefinition,
    kept: u64,
    recorded: u64,
    // Declared last: the directory is removed after every field above has let go of its files.
    temp: kr_ipc::testing::TempHost,
}

async fn rolled_back() -> RolledBack {
    let temp = kr_ipc::testing::TempHost::create();
    let journal = workflow_journal(&temp);
    let grant = GrantId::new(kr_ipc::new_uuid());
    let first = workflow(&journal, grant);
    let second = workflow(&journal, grant);
    let third = workflow(&journal, grant);
    let kept = pause(&journal, &first);
    store_at(&temp)
        .take_automation(&journal)
        .await
        .expect("the store takes the journal's records");
    let copy = store_copy(&temp);
    let module = reopen(&temp).await;
    pause(&journal, &third);
    run(&journal, &first);
    pause(&journal, &second);
    let recorded = resume(&journal, &first);
    module
        .take_automation(&journal)
        .await
        .expect("the store takes the journal's records");
    assert_eq!(journal_position(&journal), recorded);
    drop(module);
    put_back(&temp, &copy);
    RolledBack {
        temp,
        journal,
        first,
        second,
        third,
        kept,
        recorded,
    }
}

/// KR-REQ-24.11: a store put back to an earlier copy is behind what the journal records it as
/// having read. The daemon reads again what the journal still keeps of that range and records the
/// whole range as a gap, in one write: the revision enabled again leaves the inbox, the revisions
/// paused since come in, and every automation item left is uncertain, because the journal may have
/// let records of that range go. A gap is never taken for a resumption.
#[tokio::test(flavor = "multi_thread")]
async fn a_store_put_back_to_an_earlier_copy_reads_the_range_again_as_a_gap() {
    let rolled = rolled_back().await;
    let reach = TestReach::default();
    let module = reopen(&rolled.temp).await;
    assert_eq!(
        automation_subjects(&inbox(&module, &reach).await.items),
        vec![workflow_subject(&rolled.first)],
        "the copy held the first pause alone"
    );
    module
        .take_automation(&rolled.journal)
        .await
        .expect("the store takes the journal's records");
    let read = inbox(&module, &reach).await;
    assert_eq!(
        automation_subjects(&read.items),
        sorted(vec![
            workflow_subject(&rolled.second),
            workflow_subject(&rolled.third)
        ])
    );
    assert!(read.items.iter().all(|item| item.uncertain), "{read:?}");
    assert_eq!(
        read.gaps,
        vec![automation_gap(rolled.kept, rolled.recorded)]
    );
    assert_eq!(journal_position(&rolled.journal), rolled.recorded);

    // The recovery is done: a later pass finds nothing more to read again.
    module
        .take_automation(&rolled.journal)
        .await
        .expect("the store takes the journal's records");
    let again = inbox(&module, &reach).await;
    assert_eq!(keys(&again.items), keys(&read.items));
    assert_eq!(again.gaps, read.gaps);
}

/// KR-REQ-24.11: a recovery that stops part way writes nothing, so the next daemon does it again,
/// whole.
///
/// The pass stops after it has read the first record of the range, at the next one, whose grant the
/// journal cannot read until it is repaired: where a daemon that crashed there would stop. Nothing
/// of the range is in the store afterwards and the journal is told nothing; the next daemon's
/// recovery raises everything the range raised and records the gap.
#[tokio::test(flavor = "multi_thread")]
async fn a_recovery_stopped_part_way_writes_nothing_and_is_done_again_whole() {
    let rolled = rolled_back().await;
    let reach = TestReach::default();
    let file =
        rusqlite::Connection::open(journal_file(&rolled.temp)).expect("the journal's file opens");
    let second = rolled.second.workflow_id.to_string();
    let installed: String = file
        .query_row(
            "SELECT definition_json FROM workflow_definitions WHERE workflow_id = ?1",
            [&second],
            |row| row.get(0),
        )
        .expect("the second revision is installed");
    file.execute(
        "UPDATE workflow_definitions SET definition_json = '{' WHERE workflow_id = ?1",
        [&second],
    )
    .expect("the second revision cannot be read");
    {
        let module = reopen(&rolled.temp).await;
        let before = inbox(&module, &reach).await;
        module
            .take_automation(&rolled.journal)
            .await
            .expect_err("the recovery stops at the grant it cannot read");
        let after = inbox(&module, &reach).await;
        assert_eq!(
            keys(&after.items),
            keys(&before.items),
            "nothing of the range is written"
        );
        assert_eq!(
            automation_subjects(&after.items),
            vec![workflow_subject(&rolled.first)]
        );
        assert!(after.items.iter().all(|item| !item.uncertain));
        assert!(after.gaps.is_empty(), "{:?}", after.gaps);
        assert_eq!(journal_position(&rolled.journal), rolled.recorded);
    }
    file.execute(
        "UPDATE workflow_definitions SET definition_json = ?1 WHERE workflow_id = ?2",
        [&installed, &second],
    )
    .expect("the second revision is repaired");

    let module = reopen(&rolled.temp).await;
    module
        .take_automation(&rolled.journal)
        .await
        .expect("the store takes the journal's records");
    let read = inbox(&module, &reach).await;
    assert_eq!(
        automation_subjects(&read.items),
        sorted(vec![
            workflow_subject(&rolled.second),
            workflow_subject(&rolled.third)
        ])
    );
    assert!(read.items.iter().all(|item| item.uncertain), "{read:?}");
    assert_eq!(
        read.gaps,
        vec![automation_gap(rolled.kept, rolled.recorded)]
    );
    assert_eq!(journal_position(&rolled.journal), rolled.recorded);
}

/// KR-REQ-24.11 and KR-REQ-25.16: the workflow journal numbers every event in one stream, so a
/// run's events sit between two attention records. The store reads past them to its own records, so
/// neither a pass that finds none of its records nor the next record is a gap, and nothing is
/// uncertain.
#[tokio::test(flavor = "multi_thread")]
async fn run_events_between_alert_records_record_no_gap() {
    let temp = kr_ipc::testing::TempHost::create();
    let reach = TestReach::default();
    let journal = workflow_journal(&temp);
    let grant = GrantId::new(kr_ipc::new_uuid());
    let first = workflow(&journal, grant);
    let second = workflow(&journal, grant);
    let paused = pause(&journal, &first);
    let module = store_at(&temp);
    module
        .take_automation(&journal)
        .await
        .expect("the store takes the journal's records");
    run(&journal, &first);
    run(&journal, &second);
    module
        .take_automation(&journal)
        .await
        .expect("a pass with no record of its own");
    let root = run(&journal, &second);
    let exhausted = exhaust(&journal, root);
    assert!(exhausted > paused + 1, "a run's events sit between the two");
    module
        .take_automation(&journal)
        .await
        .expect("the store takes the journal's records");
    let read = inbox(&module, &reach).await;
    assert_eq!(
        automation_subjects(&read.items),
        sorted(vec![workflow_subject(&first), chain_subject(root)])
    );
    assert!(read.items.iter().all(|item| !item.uncertain), "{read:?}");
    assert!(read.gaps.is_empty(), "{:?}", read.gaps);
    assert_eq!(journal_position(&journal), exhausted);
}

/// KR-REQ-17.57: enabling a paused revision again ends its item, and only its item: another
/// revision of the same workflow paused beside it, and a chain one of its limits stopped, stay. A
/// revision paused again is outstanding again, under a later revision of the item.
#[tokio::test(flavor = "multi_thread")]
async fn a_revision_enabled_again_leaves_the_inbox() {
    let temp = kr_ipc::testing::TempHost::create();
    let reach = TestReach::default();
    let journal = workflow_journal(&temp);
    let grant = GrantId::new(kr_ipc::new_uuid());
    let workflow_id = WorkflowId::new(kr_ipc::new_uuid());
    let first = install(&journal, workflow_id, 1, grant);
    let second = install(&journal, workflow_id, 2, grant);
    pause(&journal, &first);
    pause(&journal, &second);
    let root = run(&journal, &first);
    exhaust(&journal, root);
    let module = store_at(&temp);
    module
        .take_automation(&journal)
        .await
        .expect("the store takes the journal's records");
    let raised = inbox(&module, &reach).await.items;
    assert_eq!(
        automation_subjects(&raised),
        sorted(vec![
            workflow_subject(&first),
            workflow_subject(&second),
            chain_subject(root)
        ])
    );

    resume(&journal, &first);
    module
        .take_automation(&journal)
        .await
        .expect("the store takes the journal's records");
    let items = inbox(&module, &reach).await.items;
    assert_eq!(
        automation_subjects(&items),
        sorted(vec![workflow_subject(&second), chain_subject(root)])
    );

    pause(&journal, &first);
    module
        .take_automation(&journal)
        .await
        .expect("the store takes the journal's records");
    let again = inbox(&module, &reach).await.items;
    let revision_of = |items: &[AttentionItem]| {
        of_rule(items, AttentionRule::AutomationPaused)
            .into_iter()
            .find(|item| item.automation == Nullable::some(workflow_subject(&first)))
            .map(|item| item.revision.get())
    };
    let latest = raised
        .iter()
        .map(|item| item.revision.get())
        .max()
        .expect("items");
    assert!(
        revision_of(&again).is_some_and(|revision| revision > latest),
        "{again:?}"
    );
}

/// KR-REQ-25.17: re-arming an exhausted chain ends the chain's item, and only its item: a revision
/// paused beside it stays. A chain that runs out again is outstanding again, under a later
/// revision of the item.
#[tokio::test(flavor = "multi_thread")]
async fn a_chain_re_armed_leaves_the_inbox() {
    let temp = kr_ipc::testing::TempHost::create();
    let reach = TestReach::default();
    let journal = workflow_journal(&temp);
    let definition = workflow(&journal, GrantId::new(kr_ipc::new_uuid()));
    pause(&journal, &definition);
    let root = run(&journal, &definition);
    exhaust(&journal, root);
    let module = store_at(&temp);
    module
        .take_automation(&journal)
        .await
        .expect("the store takes the journal's records");
    let raised = inbox(&module, &reach).await.items;
    assert_eq!(
        automation_subjects(&raised),
        sorted(vec![workflow_subject(&definition), chain_subject(root)])
    );

    let rearmed_at =
        kr_ipc::now_ms().get() + kr_protocol::automation::DEFAULT_CAUSAL_LIFETIME_MS + 2;
    rearm(&journal, root, 0, rearmed_at);
    module
        .take_automation(&journal)
        .await
        .expect("the store takes the journal's records");
    let items = inbox(&module, &reach).await.items;
    assert_eq!(
        automation_subjects(&items),
        vec![workflow_subject(&definition)],
        "the chain's item ended and the paused revision's did not"
    );
    assert!(
        journal
            .pending_attention()
            .expect("the journal reads")
            .is_empty(),
        "the journal knows the ending was taken"
    );

    journal
        .reserve_budget_action(
            root,
            1,
            0,
            rearmed_at + kr_protocol::automation::DEFAULT_CAUSAL_LIFETIME_MS + 1,
        )
        .expect_err("the new budget runs out too");
    module
        .take_automation(&journal)
        .await
        .expect("the store takes the journal's records");
    let again = inbox(&module, &reach).await.items;
    assert_eq!(
        automation_subjects(&again),
        sorted(vec![workflow_subject(&definition), chain_subject(root)])
    );
    let chain_revision = |items: &[AttentionItem]| {
        of_rule(items, AttentionRule::AutomationPaused)
            .into_iter()
            .find(|item| item.automation == Nullable::some(chain_subject(root)))
            .map(|item| item.revision.get())
            .expect("the chain's item")
    };
    assert!(
        chain_revision(&again) > chain_revision(&raised),
        "outstanding again under a later revision: {again:?}"
    );
}

/// Pairs a device under a grant carrying `rights`, and connects it. Returns the grant it holds.
async fn device_under(
    host: &net_support::Host,
    owner_keys: &DeviceKeys,
    rights: &[ActionRight],
) -> (net_support::Device, GrantId, kr_client::session::Session) {
    let device = net_support::Device::create().await;
    let record =
        net_support::pair_with(host, &device, owner_keys, net_support::proposal(rights)).await;
    let session = net_support::connect(host, &device, &record).await;
    (device, record.grant.grant_id, session)
}

/// Reads the owner's inbox at the daemon until `done` holds, or ten seconds pass.
async fn owner_inbox_until(
    control: &mut LocalClient,
    done: impl Fn(&[AttentionItem]) -> bool,
) -> Vec<AttentionItem> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let items = owner_inbox(control).await;
        if done(&items) {
            return items;
        }
        assert!(
            Instant::now() < deadline,
            "the inbox did not get there in ten seconds: {items:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// KR-REQ-25.16, KR-REQ-17.57 and KR-REQ-23.45: the daemon reads its own workflow journal into the
/// environment's inbox, and a paired device is shown an automation item only when its grant carries
/// `automation.manage` and the paused revision or chain acts under that same grant. A chain whose
/// grant the journal cannot name is the owner's alone, a grant without `automation.manage` is shown
/// none of them, and a device's acknowledgement of an item under another grant is stale and records
/// nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_sees_an_automation_item_only_under_its_grant() {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let (_first_device, first_grant, first) =
        device_under(&host, &owner_keys, &[ActionRight::AutomationManage]).await;
    let (_second_device, second_grant, second) =
        device_under(&host, &owner_keys, &[ActionRight::AutomationManage]).await;
    let (_manager, managing) =
        net_support::paired_device(&host, &owner_keys, &[ActionRight::HostManage]).await;

    let journal = Arc::clone(host.controller().automation().journal());
    let mine = workflow(&journal, first_grant);
    let theirs = workflow(&journal, second_grant);
    pause_unread(&journal, &mine);
    pause_unread(&journal, &theirs);
    let chain = run(&journal, &mine);
    exhaust_unread(&journal, chain);
    let nobodys = CausalRootId::new(kr_ipc::new_uuid());
    journal
        .save_budget(&kr_automation::CausalBudget::new(
            nobodys,
            kr_ipc::now_ms().get(),
            kr_automation::Inherited::DEFAULTS,
        ))
        .expect("a chain with no run of its own");
    exhaust_unread(&journal, nobodys);

    let mut control = host.client().await;
    let everything =
        owner_inbox_until(&mut control, |items| automation_subjects(items).len() == 4).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while !journal
        .pending_attention()
        .expect("the journal reads")
        .is_empty()
    {
        assert!(
            Instant::now() < deadline,
            "the journal is told the records were taken"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let first_read = device_inbox(&first).await;
    assert_eq!(
        automation_subjects(&first_read.items),
        sorted(vec![workflow_subject(&mine), chain_subject(chain)])
    );
    assert!(
        first_read.items.iter().all(|item| item.summary.0.is_some()),
        "the host's own words about its own journal are served to a device"
    );
    assert_eq!(
        automation_subjects(&device_inbox(&second).await.items),
        vec![workflow_subject(&theirs)]
    );
    assert!(
        device_inbox(&managing).await.items.is_empty(),
        "host management alone shows no automation item"
    );

    let batch: AttentionAcknowledgeResult = device_mutation(
        &first,
        ActionTarget::environment(host.environment_id),
        Method::AttentionAcknowledge,
        &AttentionAcknowledgeParams {
            // The device names the number it was shown for each item it sees, and the host's own
            // for the others.
            items: everything
                .iter()
                .map(|item| AttentionItemRevision {
                    key: item.key.clone(),
                    revision: first_read
                        .items
                        .iter()
                        .find(|shown| shown.key == item.key)
                        .map_or(item.revision, |shown| shown.revision),
                })
                .collect(),
        },
    )
    .await
    .expect("the batch is answered");
    let key_of = |subject: &AttentionAutomationSubject| {
        everything
            .iter()
            .find(|item| item.automation.0.as_ref() == Some(subject))
            .expect("the owner sees every item")
            .key
            .clone()
    };
    let by_key = |mut keys: Vec<kr_protocol::attention::AttentionKey>| {
        keys.sort_by(|left, right| left.as_str().cmp(right.as_str()));
        keys
    };
    assert_eq!(
        by_key(batch.acknowledged),
        by_key(vec![
            key_of(&workflow_subject(&mine)),
            key_of(&chain_subject(chain))
        ])
    );
    assert_eq!(
        by_key(batch.stale),
        by_key(vec![
            key_of(&workflow_subject(&theirs)),
            key_of(&chain_subject(nobodys))
        ])
    );
    let owner_view = owner_inbox(&mut control).await;
    assert!(
        owner_view.iter().all(|item| !item.acknowledged),
        "a device's acknowledgement is its own"
    );
    host.stop().await;
}

/// KR-REQ-09.09: a copy of an attention action that passed the door with no record, when the store
/// then cannot read its record of actions where the action is performed, is told that what became
/// of the action is not known. An earlier copy may have been performed in it, and a transient word
/// would say that nothing took effect and have the action sent again as though nothing had. The
/// store cannot tell a first action from a repeat then, so a first action is told the same; a write
/// that fails keeps its own code.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_attention_action_whose_record_cannot_be_read_where_it_is_performed_is_told_the_outcome_is_unknown()
 {
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let controller = Arc::clone(host.controller());
    let mut control = host.client().await;
    let mutation = control
        .compose(
            Method::AttentionQuietHours,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &AttentionQuietHoursParams {
                quiet_hours: Nullable::some(night()),
            },
        )
        .await
        .expect("the mutation is composed");
    let admitted_revision = controller.authority_revision().await.expect("the revision");
    let admission = AdmittedMutation {
        connection_id: control.acknowledgement().connection_id,
        admitted_revision,
        deadline: Some(
            controller
                .continuous_now()
                .checked_add(Duration::from_secs(30))
                .expect("a deadline"),
        ),
    };

    // The action is stopped once it has reached the store, where it looks for a record of itself.
    let (arrived, release) = controller.attention().pause_before_store();
    let writing = {
        let controller = Arc::clone(&controller);
        let mutation = mutation.clone();
        tokio::spawn(async move {
            controller
                .attention()
                .write(
                    &controller,
                    &Caller::Owner,
                    &owner(),
                    &mutation,
                    Method::AttentionQuietHours,
                    &admission,
                )
                .await
                .into_answer_for_test()
        })
    };
    tokio::task::spawn_blocking(move || {
        arrived
            .recv_timeout(Duration::from_secs(10))
            .expect("the action reached the store")
    })
    .await
    .expect("the wait finishes");
    let store =
        rusqlite::Connection::open(host.attention_database()).expect("opens the attention store");
    store
        .busy_timeout(Duration::from_secs(10))
        .expect("waits for the daemon's own writes");
    store
        .execute_batch("ALTER TABLE attention_actions RENAME TO attention_actions_aside;")
        .expect("the record cannot be read");
    release.send(()).expect("the action is let go");
    let told = tokio::time::timeout(Duration::from_secs(10), writing)
        .await
        .expect("the action answers")
        .expect("the action finishes")
        .expect_err("a record that cannot be read does not let the action begin");
    store
        .execute_batch("ALTER TABLE attention_actions_aside RENAME TO attention_actions;")
        .expect("the record can be read again");
    assert_eq!(told.code, ErrorCode::OutcomeUnknown, "{told:?}");

    // Nothing was performed, so the action is performed when it is sent again.
    let performed = controller
        .attention()
        .write(
            &controller,
            &Caller::Owner,
            &owner(),
            &mutation,
            Method::AttentionQuietHours,
            &admission,
        )
        .await
        .into_answer_for_test();
    assert!(performed.is_ok(), "{performed:?}");
    host.stop().await;
}

/// KR-REQ-09.09: a visit that finds the store taken from the daemon before it is performed is told,
/// as every other attention action is, that what became of it is not known: the store cannot be
/// asked what it holds of the action. The visit looks up the numbering its reader is shown before
/// the store is asked for the action's record, and that read is the first to find the store gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_visit_that_finds_the_store_taken_before_it_is_performed_is_told_the_outcome_is_unknown()
{
    let owner_keys = DeviceKeys::generate().expect("owner keys");
    let host = net_support::Host::start(&owner_keys).await;
    let controller = Arc::clone(host.controller());
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let mut control = host.client().await;
    let mutation = control
        .compose(
            Method::VisitAcknowledge,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &VisitAcknowledgeParams {
                session_id,
                acknowledged_cursor: U64::new(0),
                views: Vec::new(),
            },
        )
        .await
        .expect("the mutation is composed");
    let admission = AdmittedMutation {
        connection_id: control.acknowledgement().connection_id,
        admitted_revision: controller.authority_revision().await.expect("the revision"),
        deadline: Some(
            controller
                .continuous_now()
                .checked_add(Duration::from_secs(30))
                .expect("a deadline"),
        ),
    };

    // The visit is stopped before it reaches the store.
    let (arrived, release) = controller.attention().pause_before_store();
    let visiting = {
        let controller = Arc::clone(&controller);
        tokio::spawn(async move {
            controller
                .attention()
                .write(
                    &controller,
                    &Caller::Owner,
                    &owner(),
                    &mutation,
                    Method::VisitAcknowledge,
                    &admission,
                )
                .await
                .into_answer_for_test()
        })
    };
    tokio::task::spawn_blocking(move || {
        arrived
            .recv_timeout(Duration::from_secs(10))
            .expect("the visit reached the store")
    })
    .await
    .expect("the wait finishes");

    // The store is taken from the daemon, and a write that finds out marks it so.
    let gone = |_: &kr_protocol::identity::ProcessStartIdentity| kr_attention::Liveness::Ended;
    let taker = kr_attention::Claimant::new(
        kr_ipc::identity::current_process_start_identity().expect("the kernel answers"),
        &gone,
    );
    let _taken = kr_attention::Attention::open(
        host.tree()
            .environment()
            .state_dir()
            .join("attention.sqlite3"),
        kr_attention::HostReading::new(
            kr_attention::time::BootMark::of(b"another daemon"),
            kr_ipc::clock::boot_elapsed_ms(),
            kr_ipc::now_ms().get(),
            true,
        ),
        &taker,
    )
    .expect("the store is taken from a process this opener is told has gone");
    controller
        .attention()
        .observe(&[approval(session_id, "req-1")])
        .expect_err("a store this daemon no longer holds records nothing");

    release.send(()).expect("the visit is let go");
    let told = tokio::time::timeout(Duration::from_secs(10), visiting)
        .await
        .expect("the visit answers")
        .expect("the visit finishes")
        .expect_err("a store that is gone performs nothing");
    assert_eq!(told.code, ErrorCode::OutcomeUnknown, "{told:?}");
    host.stop().await;
}

// ---------------------------------------------------------------------------------------------
// A session's own work: agent turns that end and commands that fail
// ---------------------------------------------------------------------------------------------

/// A terminal behind a gateway runs a turn in a session its worker serves, and a shell reports the
/// commands that finish in it. Nothing is handed to the store: the worker records what it saw in
/// its journal, and the daemon reads it from there.
#[cfg(unix)]
mod session_work {
    use super::*;

    use crate::gateway_support::Gateway;
    use kr_protocol::attention::SemanticChangeKind;

    /// How long a condition is waited for before the test gives up on it. A bound for a machine
    /// under load, never a figure a test depends on.
    const PATIENCE: Duration = Duration::from_secs(120);

    /// A worker for a session of a new identity whose shell outlasts the case.
    async fn lasting_worker() -> Worker {
        worker_running(SessionId::new(kr_ipc::new_uuid()), LASTING).await
    }

    /// A daemon that reads the worker's session, and the owner's connection to it.
    async fn daemon_over(worker: &Worker) -> (net_support::Host, LocalClient, Arc<TestReach>) {
        let owner_keys = DeviceKeys::generate().expect("owner keys");
        let host = net_support::Host::start(&owner_keys).await;
        let reach = Arc::new(TestReach::default());
        reach.add(worker);
        host.controller()
            .attention()
            .watch(Arc::clone(&reach) as Arc<dyn Reach>, worker.known.clone());
        let control = host.client().await;
        (host, control, reach)
    }

    /// The completed turn the worker's stand-in runs, as a review subject.
    fn the_turn(worker: &Worker) -> ReviewSubject {
        ReviewSubject::CompletedTurn {
            session_id: worker.session_id,
            turn_id: AgentTurnId::new("turn-1").expect("an identifier"),
        }
    }

    /// The conversation the stand-in's server makes first, and so the one every terminal of a case
    /// is in.
    const CONVERSATION: &str = "thread-1";

    /// Waits until the worker's broker has let go of the conversation a terminal that has ended
    /// was in.
    ///
    /// The broker sees a program end when it next looks at it. A terminal that starts in the
    /// conversation before then is told that another execution still runs in it, so it is bound
    /// to none and no turn it ends is reviewed.
    async fn conversation_left(worker: &Worker) {
        let deadline = Instant::now() + PATIENCE;
        while worker
            .service
            .broker()
            .conversation_owner(CONVERSATION)
            .is_some()
        {
            assert!(
                Instant::now() < deadline,
                "the broker still holds the conversation of the terminal that ended"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The review state of `subject` once `holds` says it is the one waited for.
    async fn review_when(
        control: &mut LocalClient,
        subject: &ReviewSubject,
        holds: impl Fn(&ReviewState) -> bool,
    ) -> ReviewState {
        let session_id = match subject {
            ReviewSubject::CompletedTurn { session_id, .. }
            | ReviewSubject::ChangeSet { session_id, .. } => *session_id,
        };
        let deadline = Instant::now() + PATIENCE;
        loop {
            let reviews = owner_reviews(control, session_id).await;
            if let Some(state) = reviews
                .iter()
                .find(|state| state.subject == *subject && holds(state))
            {
                return state.clone();
            }
            assert!(
                Instant::now() < deadline,
                "the review state did not get there: {reviews:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The sequence of the newest host event the worker's journal holds, which is the version of the
    /// turn that ended last and the identity of the command that failed last.
    fn newest_event(worker: &Worker) -> u64 {
        worker
            .service
            .runtime()
            .session()
            .journal()
            .expect("the worker keeps a journal")
            .host_events_head()
            .expect("the journal reads")
    }

    /// Reports a command block to the session as the shell integration's hook does.
    fn report(worker: &Worker, generation: u64, command: &str, status: u64) {
        use kr_protocol::root::{CwdRevision, PromptGeneration, RootCommandBlockParams};
        use kr_worker::fence::{CommandHook, Effects, Step};

        let block = RootCommandBlockParams {
            session_id: worker.session_id,
            prompt_generation: PromptGeneration::new(generation),
            command: command.to_owned(),
            started_at_ms: TimestampMs::new(1),
            duration_ms: Nullable::some(DurationMs::new(1)),
            exit_status: Nullable::some(U64::new(status)),
            cwd: "/tmp".to_owned(),
            cwd_revision: CwdRevision::new(0),
        };
        let _ = worker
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

    /// KR-REQ-14.35, KR-REQ-25.04 and KR-REQ-18.01: a turn that ends in a session is review work at
    /// a version of its own, one item the owner is served, and one change since the last visit,
    /// all read from the worker's journal by the daemon and with nothing handed to the store. The
    /// turn is an agent's, run through the gateway by a stand-in for the application.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_turn_that_ends_is_review_work_an_item_and_a_change_since_the_visit() {
        let worker = lasting_worker().await;
        let gateway = Gateway::over(&worker.service, worker.session_id);
        let (host, mut control, _reach) = daemon_over(&worker).await;
        assert!(
            owner_reviews(&mut control, worker.session_id)
                .await
                .is_empty(),
            "nothing has ended, so nothing is waiting for review"
        );

        let mut terminal = gateway.run_a_turn("first");
        terminal.prints("TUI: turn/completed").await;
        let subject = the_turn(&worker);
        let state = review_when(&mut control, &subject, |_| true).await;
        assert_eq!(state.current_version, U64::new(newest_event(&worker)));
        assert!(state.outstanding, "nobody has reviewed it");

        let items = owner_inbox(&mut control).await;
        let ready = of_rule(&items, AttentionRule::ReviewReady);
        assert_eq!(ready.len(), 1, "one item for the turn: {items:?}");
        assert_eq!(ready[0].session_id.0, Some(worker.session_id));
        assert!(
            ready[0].summary.0.is_some(),
            "the owner is served what the worker says of it"
        );

        let changed = owner_changes(&mut control, worker.session_id).await;
        let turns: Vec<_> = changed
            .changes
            .iter()
            .filter(|change| change.kind == SemanticChangeKind::TurnCompleted)
            .collect();
        assert_eq!(turns.len(), 1, "one change since the visit: {changed:?}");
        let words = turns[0]
            .summary
            .0
            .as_deref()
            .expect("the owner may be served it");
        assert!(
            !words.contains('\n'),
            "the words hold no line of identifiers: {words:?}"
        );

        terminal.ends().await;
        gateway.finish().await;
        host.stop().await;
        worker.close().await;
    }

    fn consumed(host: &net_support::Host, session_id: SessionId) -> u64 {
        let db = rusqlite::Connection::open_with_flags(
            host.attention_database(),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .expect("open the attention store for reading");
        db.busy_timeout(Duration::from_secs(10))
            .expect("wait for a concurrent write");
        db.query_row(
            "SELECT sequence FROM attention_consumed WHERE origin = ?1 AND source = ?2",
            [
                session_id.to_string(),
                AttentionSource::HostEvents.as_str().to_owned(),
            ],
            |row| row.get::<_, i64>(0),
        )
        .expect("the session's host event cursor")
        .try_into()
        .expect("a nonnegative cursor")
    }

    async fn reconnect(
        first: Worker,
        host: &net_support::Host,
        reach: &Arc<TestReach>,
        control: &mut LocalClient,
        before: &ReviewState,
    ) -> Worker {
        let cursor = consumed(host, first.session_id);
        assert_eq!(cursor, before.current_version.get());
        assert_eq!(cursor, newest_event(&first));
        let second = first.reopen_service().await;
        reach.add(&second);
        host.controller()
            .attention()
            .watch(Arc::clone(reach) as Arc<dyn Reach>, second.known.clone());

        // The new reader has opened the journal and caught up before the next event.
        let deadline = Instant::now() + PATIENCE;
        while second.service.held_attention_requests() == 0 {
            assert!(
                Instant::now() < deadline,
                "no request held at the new endpoint"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(second.service.attention_pages_read() > 0);
        assert_eq!(newest_event(&second), cursor);
        assert_eq!(consumed(host, second.session_id), cursor);
        let kept = review_when(control, &before.subject, |_| true).await;
        assert_eq!(kept.current_version, before.current_version);
        assert_eq!(
            kept.acknowledged_version,
            Nullable::some(before.current_version)
        );
        assert!(!kept.outstanding);
        second
    }

    async fn check_later_turn(
        host: &net_support::Host,
        control: &mut LocalClient,
        worker: &Worker,
        before: &ReviewState,
        reopened: &ReviewState,
    ) {
        assert_eq!(reopened.subject, before.subject);
        assert_eq!(reopened.current_version.get(), newest_event(worker));
        assert_eq!(
            consumed(host, worker.session_id),
            reopened.current_version.get()
        );
        assert_eq!(
            reopened.acknowledged_version,
            Nullable::some(before.current_version)
        );
        assert!(reopened.outstanding);
        let items = owner_inbox(control).await;
        assert_eq!(
            of_rule(&items, AttentionRule::ReviewReady).len(),
            1,
            "one review for the same subject"
        );
        let changes = owner_changes(control, worker.session_id).await;
        let turns = changes
            .changes
            .iter()
            .filter(|change| change.kind == SemanticChangeKind::TurnCompleted)
            .count();
        assert_eq!(turns, 2, "one change for each completion: {changes:?}");
    }

    /// KR-REQ-14.35: the worker service reopens on the live terminal. A second end of
    /// the same turn has a later journal version than the one the owner acknowledged.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_turn_that_ends_again_after_the_worker_restarted_reopens_the_review() {
        let first = lasting_worker().await;
        let gateway = Gateway::over(&first.service, first.session_id);
        let (host, mut control, reach) = daemon_over(&first).await;
        let mut terminal = gateway.run_a_turn("first");
        terminal.prints("TUI: turn/completed").await;
        terminal.ends().await;
        gateway.finish().await;
        let subject = the_turn(&first);
        let before = review_when(&mut control, &subject, |_| true).await;
        let _: ReviewAcknowledgeResult = owner_mutation(
            &mut control,
            &host,
            Method::ReviewAcknowledge,
            &ReviewAcknowledgeParams {
                session_id: first.session_id,
                subject: subject.clone(),
                version: before.current_version,
            },
        )
        .await;
        let acknowledged = review_when(&mut control, &subject, |state| !state.outstanding).await;
        assert_eq!(
            acknowledged.acknowledged_version,
            Nullable::some(before.current_version)
        );

        drop(gateway);
        let second = reconnect(first, &host, &reach, &mut control, &before).await;
        let again = Gateway::over(&second.service, second.session_id);
        let mut terminal = again.run_a_turn("second");
        terminal.prints("TUI: turn/completed").await;
        let reopened = review_when(&mut control, &subject, |state| {
            state.current_version > before.current_version
        })
        .await;
        assert!(reopened.outstanding, "a later version is new review work");
        assert_eq!(
            reopened.acknowledged_version,
            Nullable::some(before.current_version),
            "and what was acknowledged is still the earlier version"
        );

        check_later_turn(&host, &mut control, &second, &before, &reopened).await;
        terminal.ends().await;
        again.finish().await;
        host.stop().await;
        second.close().await;
    }

    /// The thread a hook of the native bridge reports for, which is also the name of the turns it
    /// ends.
    const HOOK_THREAD: &str = "4d1c0a57-1b1e-4c3a-9d2e-6a0f0c5b7e11";

    /// The frame the forwarder sends for Claude Code's `SessionStart` of the first thread.
    const SESSION_STARTED: &str = r#"{"kr_observation":{"event":"thread_started","thread":"4d1c0a57-1b1e-4c3a-9d2e-6a0f0c5b7e11","detail":"startup"}}"#;

    /// The frame the forwarder sends for Claude Code's `Stop` of the first thread.
    const TURN_ENDED: &str = r#"{"kr_observation":{"event":"turn_ended","thread":"4d1c0a57-1b1e-4c3a-9d2e-6a0f0c5b7e11"}}"#;

    /// The turn a hook of the native bridge ends in the first thread, as a review subject.
    fn the_hook_turn(worker: &Worker) -> ReviewSubject {
        ReviewSubject::CompletedTurn {
            session_id: worker.session_id,
            turn_id: AgentTurnId::new(HOOK_THREAD).expect("an identifier"),
        }
    }

    /// An application of the native bridge, held by the worker's own broker as a launch registers
    /// one, whose hooks report to that broker. The application is this process, which the broker
    /// can name; each hook is started by it, at a tick of the kernel's clock the case chooses.
    struct HookRoute {
        broker: Arc<kr_worker::broker::Broker>,
        id: kr_protocol::ids::ApplicationInstanceId,
        application: kr_protocol::identity::ProcessStartIdentity,
    }

    impl HookRoute {
        fn over(worker: &Worker) -> Self {
            use kr_worker::broker::{BrokerTransport, Credential, ManagedProcess, TransportHandle};

            let id = kr_protocol::ids::ApplicationInstanceId::new(kr_ipc::new_uuid());
            let application =
                kr_ipc::identity::current_process_start_identity().expect("this process");
            let process = ManagedProcess::new(
                id,
                application.clone(),
                TransportHandle {
                    transport: BrokerTransport::PrivateSocket,
                    application_instance_id: id,
                    executable_digest: kr_protocol::scalars::Digest256::from_bytes([3; 32]),
                    process: application.clone(),
                },
                Credential::generate().expect("a credential"),
                kr_ipc::now_ms(),
            );
            let broker = Arc::clone(worker.service.broker());
            broker
                .register_instance(
                    id,
                    kr_protocol::broker::IntegrationMode::NativeBridge,
                    None,
                    Some(process),
                )
                .expect("the application is registered");
            Self {
                broker,
                id,
                application,
            }
        }

        /// What the worker does with the frame a hook the application started at `tick` sends.
        fn hook(&self, tick: u64, frame: &str) -> kr_worker::broker::ThreadChange {
            use kr_worker::broker::{BridgeProcess, Observation};

            let read = Observation::from_frame(frame.as_bytes());
            assert!(read.is_ok(), "{read:?}");
            let reporter = BridgeProcess {
                identity: kr_protocol::identity::ProcessStartIdentity::new(
                    10_000 + tick,
                    kr_protocol::identity::ProcessStartSource::LinuxProcStat,
                    tick,
                ),
                starter: Some(self.application.clone()),
                started: Some(tick),
            };
            self.broker
                .observe_bridge(
                    self.id,
                    &reporter,
                    &read.expect("an observation"),
                    kr_ipc::now_ms(),
                    kr_worker::broker::observation::PrivacyMark::default(),
                )
                .expect("the observation is applied")
                .0
        }
    }

    /// KR-REQ-14.35, KR-REQ-25.04 and KR-REQ-18.01: a turn that a hook of the native bridge reports
    /// ended is review work at a version of its own, one item the owner is served and one change
    /// since the last visit, read from the worker's journal by the daemon and with nothing handed
    /// to the store, and a session starting is none of them. The case starts at the frame the
    /// worker reads from a hook (the forwarder's translation is held by its own cases), for an
    /// application whose hook the worker's own broker applies.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_turn_that_a_hook_reports_ended_is_review_work_an_item_and_a_change_since_the_visit()
    {
        let worker = lasting_worker().await;
        let (host, mut control, _reach) = daemon_over(&worker).await;
        let route = HookRoute::over(&worker);
        assert!(matches!(
            route.hook(10, SESSION_STARTED),
            kr_worker::broker::ThreadChange::Selected(_)
        ));
        assert!(
            owner_reviews(&mut control, worker.session_id)
                .await
                .is_empty(),
            "a thread that started has no turn to review"
        );

        route.hook(20, TURN_ENDED);
        let subject = the_hook_turn(&worker);
        let deadline = Instant::now() + PATIENCE;
        let state = loop {
            let reviews = owner_reviews(&mut control, worker.session_id).await;
            if let Some(state) = reviews.iter().find(|state| state.subject == subject) {
                break state.clone();
            }
            assert!(
                Instant::now() < deadline,
                "one item for the turn the hook reported: {reviews:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        assert_eq!(state.current_version, U64::new(newest_event(&worker)));
        assert!(state.outstanding, "nobody has reviewed it");

        let items = owner_inbox(&mut control).await;
        let ready = of_rule(&items, AttentionRule::ReviewReady);
        assert_eq!(ready.len(), 1, "one item for the turn: {items:?}");
        assert_eq!(ready[0].session_id.0, Some(worker.session_id));
        let changed = owner_changes(&mut control, worker.session_id).await;
        let turns = changed
            .changes
            .iter()
            .filter(|change| change.kind == SemanticChangeKind::TurnCompleted)
            .count();
        assert_eq!(turns, 1, "one change since the visit: {changed:?}");
        host.stop().await;
        worker.close().await;
    }

    /// KR-REQ-14.35: a review acknowledgement binds the version it was made against, and a later end
    /// of a turn the hook reports in the same thread is a later version of the same subject: new
    /// review work, one item still, with what was acknowledged still the earlier version.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_later_turn_a_hook_reports_ended_reopens_the_acknowledged_review() {
        let worker = lasting_worker().await;
        let (host, mut control, _reach) = daemon_over(&worker).await;
        let route = HookRoute::over(&worker);
        route.hook(10, SESSION_STARTED);
        route.hook(20, TURN_ENDED);
        let subject = the_hook_turn(&worker);
        let deadline = Instant::now() + PATIENCE;
        let before = loop {
            let reviews = owner_reviews(&mut control, worker.session_id).await;
            if let Some(state) = reviews.iter().find(|state| state.subject == subject) {
                break state.clone();
            }
            assert!(
                Instant::now() < deadline,
                "no review for the first turn: {reviews:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let _: ReviewAcknowledgeResult = owner_mutation(
            &mut control,
            &host,
            Method::ReviewAcknowledge,
            &ReviewAcknowledgeParams {
                session_id: worker.session_id,
                subject: subject.clone(),
                version: before.current_version,
            },
        )
        .await;
        let acknowledged = review_when(&mut control, &subject, |state| !state.outstanding).await;
        assert_eq!(
            acknowledged.acknowledged_version,
            Nullable::some(before.current_version)
        );

        route.hook(30, TURN_ENDED);
        let reopened = review_when(&mut control, &subject, |state| {
            state.current_version > before.current_version
        })
        .await;
        assert!(reopened.outstanding, "a later version is new review work");
        assert_eq!(
            reopened.acknowledged_version,
            Nullable::some(before.current_version),
            "and what was acknowledged is still the earlier version"
        );
        let items = owner_inbox(&mut control).await;
        assert_eq!(
            of_rule(&items, AttentionRule::ReviewReady).len(),
            1,
            "one item for the subject: {items:?}"
        );
        host.stop().await;
        worker.close().await;
    }

    /// KR-REQ-14.35: the new reader resumes at the acknowledged turn. A failed
    /// command advances the cursor, and only another turn reopens the review.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_worker_started_again_over_the_journal_is_read_on_from_the_cursor_it_had() {
        let first = lasting_worker().await;
        let (host, mut control, reach) = daemon_over(&first).await;
        let route = HookRoute::over(&first);
        route.hook(10, SESSION_STARTED);
        route.hook(20, TURN_ENDED);
        let subject = the_hook_turn(&first);
        let deadline = Instant::now() + PATIENCE;
        let before = loop {
            let reviews = owner_reviews(&mut control, first.session_id).await;
            if let Some(state) = reviews.iter().find(|state| state.subject == subject) {
                break state.clone();
            }
            assert!(
                Instant::now() < deadline,
                "no review for the turn: {reviews:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let _: ReviewAcknowledgeResult = owner_mutation(
            &mut control,
            &host,
            Method::ReviewAcknowledge,
            &ReviewAcknowledgeParams {
                session_id: first.session_id,
                subject: subject.clone(),
                version: before.current_version,
            },
        )
        .await;
        review_when(&mut control, &subject, |state| !state.outstanding).await;

        drop(route);
        let second = reconnect(first, &host, &reach, &mut control, &before).await;
        report(&second, 1, "make", 1);
        let deadline = Instant::now() + PATIENCE;
        loop {
            let items = owner_inbox(&mut control).await;
            if !of_rule(&items, AttentionRule::CommandFailed).is_empty() {
                break;
            }
            assert!(Instant::now() < deadline, "the journal was not read again");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let replayed = review_when(&mut control, &subject, |_| true).await;
        assert_eq!(replayed.current_version, before.current_version);
        assert!(
            !replayed.outstanding,
            "the replay of the same record is no later end: {replayed:?}"
        );
        assert_eq!(
            replayed.acknowledged_version,
            Nullable::some(before.current_version)
        );
        let after_command = consumed(&host, second.session_id);
        assert!(after_command > before.current_version.get());
        assert_eq!(after_command, newest_event(&second));

        let route = HookRoute::over(&second);
        route.hook(30, SESSION_STARTED);
        route.hook(40, TURN_ENDED);
        let reopened = review_when(&mut control, &subject, |state| {
            state.current_version.get() > after_command
        })
        .await;
        check_later_turn(&host, &mut control, &second, &before, &reopened).await;
        host.stop().await;
        second.close().await;
    }

    /// KR-REQ-14.35: the page of the worker's journal that holds the end of a turn a hook reported,
    /// delivered to the store again after the review was acknowledged and with the sequence it
    /// had, is a record the store has read: the review keeps its version and its acknowledgement,
    /// no review is outstanding, and the one item is as it was. Two guards each hold alone: the
    /// engine stops any record at or below the cursor it has consumed, whatever version it names,
    /// and the host stops the end of a turn at a version it already holds, whatever its sequence;
    /// the steps below leave each one to decide for the item; the review keeps its version by the
    /// host's own cursor test and by its version, which only goes forward. A record that passes
    /// both and names a later version is a later end, so the delivery does reach the review.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_page_of_a_turn_a_hook_reported_delivered_again_changes_nothing() {
        let first = lasting_worker().await;
        let (host, mut control, _reach) = daemon_over(&first).await;
        let route = HookRoute::over(&first);
        route.hook(10, SESSION_STARTED);
        route.hook(20, TURN_ENDED);
        let subject = the_hook_turn(&first);
        let deadline = Instant::now() + PATIENCE;
        let before = loop {
            let reviews = owner_reviews(&mut control, first.session_id).await;
            if let Some(state) = reviews.iter().find(|state| state.subject == subject) {
                break state.clone();
            }
            assert!(
                Instant::now() < deadline,
                "no review for the turn: {reviews:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        };

        // The page the worker's journal gives for the turn, read the way the worker reads it.
        let journal = kr_worker::journal::Journal::open_read_only(first.journal_path.clone())
            .expect("the journal opens for reading");
        let page = kr_worker::attention_source::page(
            &journal,
            &kr_protocol::attention::AttentionSourcesRequest {
                request_id: RequestId::new(1),
                questions_after: U64::new(0),
                approvals_after: U64::new(0),
                host_events_after: U64::new(0),
                receipts_after: U64::new(0),
                max_records: U64::new(50),
                wait_ms: U64::new(0),
                fingerprint_key: kr_protocol::scalars::SecretBytes32::from_bytes([5; 32]),
                recorded_generation: Nullable::null(),
                item_forms: false,
            },
            0,
            1 << 20,
            true,
        )
        .expect("the journal gives a page");
        let events = kr_controller::attention::events_of(first.session_id, &page);
        let version_of = |events: &[kr_attention::event::SourceEvent]| {
            events
                .iter()
                .filter_map(|event| match &event.kind {
                    kr_attention::event::EventKind::TurnCompleted { version, .. } => Some(*version),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            version_of(&events),
            vec![before.current_version.get()],
            "the page holds the one end the store reviewed, under its sequence"
        );

        let _: ReviewAcknowledgeResult = owner_mutation(
            &mut control,
            &host,
            Method::ReviewAcknowledge,
            &ReviewAcknowledgeParams {
                session_id: first.session_id,
                subject: subject.clone(),
                version: before.current_version,
            },
        )
        .await;
        review_when(&mut control, &subject, |state| !state.outstanding).await;
        let item_of = |items: Vec<AttentionItem>| {
            let mut items = of_rule(&items, AttentionRule::ReviewReady);
            assert_eq!(items.len(), 1, "one item for the subject: {items:?}");
            items.remove(0)
        };
        let item = item_of(owner_inbox(&mut control).await);
        assert!(
            item.acknowledged,
            "the item is acknowledged with its review"
        );

        let attention = host.controller().attention();
        attention.observe(&events).expect("the page is delivered");
        let replayed = review_when(&mut control, &subject, |_| true).await;
        assert_eq!(replayed.current_version, before.current_version);
        assert_eq!(
            replayed.acknowledged_version,
            Nullable::some(before.current_version),
            "the acknowledgement is kept"
        );
        assert!(
            !replayed.outstanding,
            "the page again is no later end: {replayed:?}"
        );
        let again = item_of(owner_inbox(&mut control).await);
        assert!(again.acknowledged, "the item stays acknowledged");
        assert_eq!(again.occurrences, item.occurrences);
        assert_eq!(again.last_seen_ms, item.last_seen_ms);

        // The guards one at a time. Under its own sequence the page is at the cursor, so the
        // engine stops it though it names a later version, which the host does not hold. Under the
        // next sequence it is past the cursor, so the host stops it, for it names the version the
        // host holds.
        let mut under_its_sequence = events.clone();
        for event in &mut under_its_sequence {
            if let kr_attention::event::EventKind::TurnCompleted { version, .. } = &mut event.kind {
                *version += 1;
            }
        }
        let mut under_the_next = events.clone();
        for event in &mut under_the_next {
            event.cursor.sequence += 1;
        }
        for (what, page) in [
            (
                "the page under its own sequence, naming a later version",
                under_its_sequence,
            ),
            (
                "the page under the next sequence, naming the version held",
                under_the_next,
            ),
        ] {
            attention.observe(&page).expect("the page is delivered");
            let read = review_when(&mut control, &subject, |_| true).await;
            assert_eq!(read.current_version, before.current_version, "{what}");
            assert_eq!(
                read.acknowledged_version,
                Nullable::some(before.current_version),
                "{what}: the acknowledgement is kept"
            );
            assert!(!read.outstanding, "{what}: no later end: {read:?}");
            let still = item_of(owner_inbox(&mut control).await);
            assert!(still.acknowledged, "{what}: the item stays acknowledged");
            assert_eq!(still.occurrences, item.occurrences, "{what}");
            assert_eq!(still.last_seen_ms, item.last_seen_ms, "{what}");
        }

        // A record past the cursor that names a later version is a later end of the turn, so the
        // delivery reaches the review and the deliveries above changed nothing there.
        let mut later = events;
        for event in &mut later {
            event.cursor.sequence += 2;
            if let kr_attention::event::EventKind::TurnCompleted { version, .. } = &mut event.kind {
                *version += 1;
            }
        }
        attention
            .observe(&later)
            .expect("the next end is delivered");
        let reopened = review_when(&mut control, &subject, |state| {
            state.current_version > before.current_version
        })
        .await;
        assert!(reopened.outstanding, "a later end is new review work");
        host.stop().await;
        first.close().await;
    }

    /// KR-REQ-18.01: a command that finishes with a status other than nought raises
    /// `attention.command_failed`, one that finishes well raises nothing, and a command is told
    /// from another by the record of its ending and not by its words: the same line failing twice
    /// is two items, and while privacy mode is on the item is raised and says nothing of the
    /// command, nor does any record written before it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_command_that_fails_is_an_item_of_its_own_whatever_it_says() {
        let worker = lasting_worker().await;
        let (host, mut control, _reach) = daemon_over(&worker).await;
        let failed = |items: &[AttentionItem]| of_rule(items, AttentionRule::CommandFailed);

        report(&worker, 1, "make", 1);
        let deadline = Instant::now() + PATIENCE;
        let first = loop {
            let items = failed(&owner_inbox(&mut control).await);
            if !items.is_empty() {
                break items;
            }
            assert!(Instant::now() < deadline, "the failure was not raised");
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        assert_eq!(first.len(), 1);
        assert!(
            first[0].summary.0.is_some(),
            "the owner is served the words"
        );

        // A command that ends well, then the very same line failing again, then once more under
        // privacy mode.
        report(&worker, 2, "true", 0);
        report(&worker, 3, "make", 1);
        enable_privacy(&worker);
        report(&worker, 4, "make", 1);
        let deadline = Instant::now() + PATIENCE;
        let items = loop {
            let items = failed(&owner_inbox(&mut control).await);
            if items.len() >= 3 {
                break items;
            }
            assert!(
                Instant::now() < deadline,
                "the failures were not raised: {items:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        assert_eq!(
            items.len(),
            3,
            "three failures are three items, and the success is none: {items:?}"
        );
        assert!(
            items.iter().all(|item| item.summary.0.is_none()),
            "and once privacy mode has been on, none of them is served words: {items:?}"
        );
        host.stop().await;
        worker.close().await;
    }

    /// KR-REQ-18.01 and KR-REQ-25.04: privacy mode serves the identifiers of a turn and withholds
    /// its words, and a turn that ends after privacy mode is off is served its own while the
    /// earlier one stays withheld.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_turn_that_ends_under_privacy_mode_is_listed_and_says_nothing() {
        let worker = lasting_worker().await;
        let gateway = Gateway::over(&worker.service, worker.session_id);
        let (host, mut control, _reach) = daemon_over(&worker).await;
        enable_privacy(&worker);

        let mut terminal = gateway.run_a_turn("private");
        terminal.prints("TUI: turn/completed").await;
        terminal.ends().await;
        conversation_left(&worker).await;
        let subject = the_turn(&worker);
        let state = review_when(&mut control, &subject, |_| true).await;
        assert!(
            state.outstanding,
            "the turn is listed whatever privacy mode says"
        );
        let items = owner_inbox(&mut control).await;
        let ready = of_rule(&items, AttentionRule::ReviewReady);
        assert_eq!(ready.len(), 1, "{items:?}");
        assert_eq!(ready[0].summary, Nullable::null(), "and says nothing");

        disable_privacy(&worker);
        let mut terminal = gateway.run_a_turn("open");
        terminal.prints("TUI: turn/completed").await;
        terminal.ends().await;
        let deadline = Instant::now() + PATIENCE;
        let turns = loop {
            let changed = owner_changes(&mut control, worker.session_id).await;
            let turns: Vec<_> = changed
                .changes
                .into_iter()
                .filter(|change| change.kind == SemanticChangeKind::TurnCompleted)
                .map(|change| change.summary.0)
                .collect();
            if turns.len() >= 2 {
                break turns;
            }
            assert!(
                Instant::now() < deadline,
                "the second turn was not seen: {turns:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        assert_eq!(turns[0], None, "the earlier turn stays withheld");
        assert!(turns[1].is_some(), "the later one is served: {turns:?}");

        gateway.finish().await;
        host.stop().await;
        worker.close().await;
    }
}
