//! Section 24 at the worker: the durability contract, the outbox, retention, the journal-fault
//! seam, local state and forward-only migration.
//!
//! Every test here names the row it closes. Where the contract is about the *store* the test
//! drives the journal directly, because that is where the durability order lives. Where it is
//! about what a caller is told, the test goes through the real endpoint, the real handshake and
//! the real signatures, because a rule that only holds when called directly is not a rule.
//!
//! The journal and every runtime path a test opens live on the internal disk, under the temporary
//! host this harness creates. Nothing here reaches the workspace, and nothing here touches the
//! operating system's credential store.

use std::sync::Arc;

use kr_ipc::client::LocalClient;
use kr_ipc::endpoint::Listener;
use kr_ipc::verify::{ControllerIdentity, WorkerIdentity};
use kr_protocol::envelope::ActionTarget;
use kr_protocol::error::ErrorCode;
use kr_protocol::hello::PROTOCOL_VERSION;
use kr_protocol::identity::{DesktopBinding, WorkerProfile};
use kr_protocol::ids::{ActionId, ActorId, BuildId, ControllerGeneration, SessionEpoch, SessionId};
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::receipt::ReceiptState;
use kr_protocol::recovery::HistoryGapCause;
use kr_protocol::scalars::{Digest256, Nullable, TimestampMs, U64, Uuid};
use kr_protocol::session::{Dimensions, DisplayNumber, Durability, ShellMode};
use kr_worker::history::SpoolLayout;
use kr_worker::journal::{Journal, RETENTION_MS, Submission};
use kr_worker::persistence::contract::{CommitPoint, FlushPolicy, WriteKind, flush_policy};
use kr_worker::persistence::fault::{FaultKind, WorkClass};
use kr_worker::persistence::migration::{self, MigrationError};
use kr_worker::persistence::retention::{OutputRetention, RetentionLimit};
use kr_worker::persistence::stores;
use kr_worker::pty::ShellCommand;
use kr_worker::runtime::SessionRuntime;
use kr_worker::service::{ServiceBinding, WorkerService};
use kr_worker::session::{Session, SessionConfig};

mod common;
#[path = "common/shutdown.rs"]
mod shutdown;

use common::LIVENESS_DEADLINE;
#[cfg(unix)]
use common::{carried_times, carries, produced, retained};

// ---------------------------------------------------------------------------------------------
// The harness
// ---------------------------------------------------------------------------------------------

struct Host {
    _shutdown: Option<shutdown::Shutdown>,
    _serving: Option<kr_ipc::testing::Serving>,
    #[cfg_attr(not(unix), allow(dead_code))]
    service: Arc<WorkerService>,
    runtime: Arc<SessionRuntime>,
    session_id: SessionId,
    journal_path: std::path::PathBuf,
    endpoint: kr_ipc::paths::Endpoint,
    environment_id: kr_protocol::ids::EnvironmentId,
    // Declared last: the directory is removed after every field above has let go of its files.
    _temp: kr_ipc::testing::TempHost,
}

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

/// Prepare live output after launch, before the runtime and maintenance start.
async fn host_started(
    resident_bytes: usize,
    prepare: impl FnOnce(&mut Session, &std::path::Path),
    time: kr_worker::action::time::TimeSources,
    script: &str,
) -> Host {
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
    // The secret-store seam: the daemon's keys live in a file store under this temporary
    // environment's own secrets directory, so nothing test-driven reaches the operating system's
    // credential store.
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
    let config = session_config(&environment, session_id, script, resident_bytes, time);
    let mut session = Session::open(config).expect("opens the session");
    session.launch().expect("launches the shell");
    prepare(&mut session, &environment.session_spool(session_id));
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
                boot_identity: boot,
                controller_public_key: *controller.public_key(),
                controller_generation: ControllerGeneration::new(1),
                journal_path: Some(journal_path.clone()),
                build_id: build(),
            },
        )
        .expect("a worker service"),
    );
    let serving = kr_ipc::testing::Serving::spawn(Arc::clone(&service).serve(listener));
    // The checked guard needs another thread to run the close. Windows owns the shell through its job.
    let mut serving = Some(serving);
    let shutdown = (cfg!(unix)
        && tokio::runtime::Handle::current().runtime_flavor()
            == tokio::runtime::RuntimeFlavor::MultiThread)
        .then(|| shutdown::Shutdown::new(&temp, &runtime, serving.take()));
    Host {
        _shutdown: shutdown,
        _serving: serving,
        _temp: temp,
        service,
        runtime,
        session_id,
        journal_path,
        endpoint,
        environment_id,
    }
}

async fn host() -> Host {
    host_running("sleep 30").await
}

/// Starts a worker whose root program is `script`, for a test that watches what reaches it.
async fn host_running(script: &str) -> Host {
    host_started(
        64 * 1024,
        |_, _| {},
        kr_worker::action::time::TimeSources::system(),
        script,
    )
    .await
}

fn session_config(
    environment: &kr_ipc::paths::EnvironmentPaths,
    session_id: SessionId,
    script: &str,
    resident_bytes: usize,
    time: kr_worker::action::time::TimeSources,
) -> SessionConfig {
    SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id: environment.environment_id(),
        display_number: DisplayNumber::new(1),
        shell: root_shell(script),
        shell_mode: ShellMode::NativeCompat,
        worker_profile: WorkerProfile::HeadlessUser,
        launch_profile: kr_protocol::session::LaunchProfile::default(),
        worker_endpoint: None,
        desktop: DesktopBinding::none(),
        dimensions: Dimensions::new(80, 24),
        journal_path: Some(environment.journal_database(session_id)),
        spool_directory: Some(environment.session_spool(session_id)),
        send_queue_bytes: 1024 * 1024,
        resident_bytes,
        time,
    }
}

/// Builds the command that runs one script as a session's root shell on this platform.
///
/// The scripts here are POSIX, so on Unix this is `/bin/sh`. On Windows it is PowerShell 7, the
/// shell this product launches there, with the platform's own working directory and search path
/// rather than a `/bin/sh` the platform has not got; a test whose script is POSIX-only says so and
/// runs on Unix alone.
#[cfg(unix)]
fn root_shell(script: &str) -> ShellCommand {
    kr_worker::testing::posix_script(script)
}

/// Builds the command that runs one script as a session's root shell on this platform.
#[cfg(windows)]
fn root_shell(script: &str) -> ShellCommand {
    kr_worker::testing::powershell_command(script)
}

async fn cli(host: &Host) -> LocalClient {
    LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects")
}

fn target(host: &Host) -> ActionTarget {
    ActionTarget {
        environment_id: host.environment_id,
        session_id: Nullable::some(host.session_id),
        session_epoch: Nullable::some(SessionEpoch::V1),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    }
}

async fn close(client: &mut LocalClient, host: &Host) -> kr_protocol::session::SessionCloseResult {
    let outcome = client
        .mutate(
            Method::SessionClose,
            ActionId::new(kr_ipc::new_uuid()),
            target(host),
            &kr_protocol::session::SessionCloseParams {
                session_id: host.session_id,
            },
        )
        .await
        .expect("the call reaches the worker");
    outcome
        .map(|value| value.to_typed().expect("decodes"))
        .unwrap_or_else(|error| panic!("the authorised stop was refused: {error}"))
}

/// [`close`], and then the wait for the closure to end: the close goes on after it is accepted,
/// and its own steps, the drain among them, finish before the fixture's directory is removed,
/// which would otherwise be refused the journal they hold.
async fn closed(client: &mut LocalClient, host: &Host) -> kr_protocol::session::SessionCloseResult {
    let result = close(client, host).await;
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        host.runtime.wait_closed(),
    )
    .await
    .expect("the session's closure finishes after the stop was answered");
    result
}

fn actor() -> ActorId {
    ActorId::new("test:persistence").expect("an actor")
}

fn attach_params(session_id: SessionId) -> kr_protocol::attachment::SessionAttachParams {
    let mut requested = kr_protocol::scalars::CanonicalSet::new();
    requested.insert(kr_protocol::attachment::AttachmentCapability::ObserveTerminal);
    // The native terminal exception is about raw input under the live lease, so the attachment
    // this suite uses asks for input as well as for output.
    requested.insert(kr_protocol::attachment::AttachmentCapability::Input);
    kr_protocol::attachment::SessionAttachParams {
        session_id,
        mode: kr_protocol::attachment::AttachMode::Terminal,
        claim_geometry: false,
        dimensions: Nullable::some(Dimensions::new(80, 24)),
        terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
        requested,
    }
}

fn submission(action: u8, digest: u8) -> Submission {
    Submission {
        actor_id: actor(),
        action_id: kr_worker::journal::action_id_from([action; 16]),
        method: Method::AgentApprovalRespond.into(),
        method_version: MethodVersion::V1,
        payload_digest: Digest256::from_bytes([digest; 32]),
        subject_digest: Digest256::from_bytes([digest; 32]),
        intent: vec![0xa0],
        accepted_deadline_ms: Some(TimestampMs::new(kr_ipc::now_ms().get() + 120_000)),
        now_ms: kr_ipc::now_ms(),
    }
}

/// Stops the journal growing and then fills the space it has left, so the next durable write is
/// refused by the store itself rather than by anything this test arranged.
///
/// It returns the refusal the store gave, so a caller can say what kind it was.
fn fill_the_store(journal: &mut Journal) -> kr_worker::WorkerError {
    journal.cap_at_current_size().expect("caps the store");
    let mut action = 100_u8;
    loop {
        match journal.accept(&submission(action, action)) {
            Ok(_) => {
                action = action
                    .checked_add(1)
                    .expect("the bounded store never filled");
            }
            Err(error) => return error,
        }
    }
}

/// A journal path on the internal disk, named so two tests never share one.
fn journal_path(name: &str) -> std::path::PathBuf {
    let directory = std::env::temp_dir().join(format!("kr-persist-{name}-{}", kr_ipc::new_uuid()));
    std::fs::create_dir_all(&directory).expect("the journal directory");
    directory.join("journal.sqlite3")
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-24.02, 24.03: the commit order, and what never waits for a flush
// ---------------------------------------------------------------------------------------------

/// KR-REQ-02.04: a worker's receipt journal is a SQLite database in write-ahead mode with full
/// synchronisation.
#[test]
fn the_store_is_write_ahead_logged_with_full_synchronisation() {
    // KR-REQ-04.06: the receipt journal is an SQLite database, opened in-process.
    // KR-REQ-24.02. Section 24 permits WAL plus full durability and forbids weakening it to meet
    // a latency number, so the settings are asserted rather than assumed.
    let path = journal_path("pragmas");
    let journal = Journal::open(&path).expect("opens");
    let mode = journal.pragma_string("journal_mode").expect("the mode");
    assert_eq!(mode.to_lowercase(), "wal");
    let synchronous = journal.pragma_i64("synchronous").expect("the setting");
    assert_eq!(synchronous, 2, "2 is FULL");
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

#[test]
fn the_intent_is_committed_before_the_caller_could_have_been_answered() {
    // KR-REQ-04.06: an action receipt is a row in that SQLite journal, which a second connection
    // reads back.
    // KR-REQ-24.02, first half: acceptance is *committed* before the acknowledgement returns. A
    // second connection to the same file sees the row while the accepting journal is still open,
    // which is true only of a committed transaction. What the store then does with a committed
    // transaction is the store's contract, and the settings test above is what holds it to it:
    // this test proves the commit point, not the fsync.
    let path = journal_path("accept-durable");
    let mut journal = Journal::open(&path).expect("opens");
    journal.accept(&submission(1, 1)).expect("accepts");
    let reader = Journal::open_read_only(&path).expect("opens read-only");
    let receipt = reader
        .read(actor(), kr_worker::journal::action_id_from([1; 16]))
        .expect("reads")
        .expect("the intent is already on disk");
    assert_eq!(receipt.state, ReceiptState::Accepted);
    drop(reader);
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

#[test]
fn the_dispatch_marker_is_committed_before_the_effect_could_have_left() {
    // KR-REQ-24.02, second half: the marker is committed before dispatch, which is what makes a
    // lost outcome recoverable rather than repeatable. Committed, on the same evidence as above.
    let path = journal_path("marker-durable");
    let mut journal = Journal::open(&path).expect("opens");
    journal.accept(&submission(2, 2)).expect("accepts");
    journal
        .mark_dispatching(
            actor(),
            kr_worker::journal::action_id_from([2; 16]),
            TimestampMs::new(1_100),
        )
        .expect("marks");
    let reader = Journal::open_read_only(&path).expect("opens read-only");
    let receipt = reader
        .read(actor(), kr_worker::journal::action_id_from([2; 16]))
        .expect("reads")
        .expect("the marker is already on disk");
    assert_eq!(receipt.state, ReceiptState::Dispatching);
    drop(reader);
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn output_bytes_write_no_row_to_the_journal_at_all() {
    // KR-REQ-24.03, first half. The live parser is in worker memory and the retained output is a
    // bounded indexed spool, so a session producing output leaves the journal exactly as it found
    // it. What is counted is rows written on this connection, which is what "waits for an fsync"
    // reduces to here: a write that never happens never flushes. The spool's own files are a
    // separate store, declared `BestEffortFile`, and they are what output does reach.
    let host = host().await;
    let before = host
        .runtime
        .session()
        .journal()
        .expect("a journal")
        .total_changes();
    {
        let mut session = host.runtime.session();
        for _ in 0..64 {
            session
                .ingest_output(b"hello world\r\n")
                .expect("ingest output");
        }
    }
    let after = host
        .runtime
        .session()
        .journal()
        .expect("a journal")
        .total_changes();
    assert_eq!(
        before, after,
        "output must not write a durable row, let alone flush one"
    );
}

/// KR-REQ-25.25: the time each part of a session's output was produced is kept beside its spool by
/// the worker, written by the maintenance pass with the session let go of, and finished by the
/// session's closure, so a reader that finds the closure finds the times of the output up to it.
#[cfg(unix)]
#[tokio::test]
async fn a_sessions_output_has_times_that_are_written_by_maintenance_and_finished_by_the_closure() {
    let host = host().await;
    let index = kr_ipc::paths::output_times_beside(
        &host._temp.environment().session_spool(host.session_id),
    )
    .expect("an index beside the spool");
    let before = kr_ipc::now_ms().get();
    host.runtime
        .session()
        .ingest_output(b"first\r\n")
        .expect("ingest output");
    host.service.maintain_now();
    let read = kr_worker::output_times::read(&index, 0, 64, 16).expect("the pass wrote the times");
    let first = read.marks.first().expect("an interval");
    assert_eq!(
        (first.from, first.to),
        (0, 7),
        "the interval ends where the output had got to"
    );
    assert!(first.at_ms >= before && first.at_ms <= kr_ipc::now_ms().get());

    // Output after the pass is in the file by the time the closure is recorded. The connection is
    // made first: this runtime runs the maintenance pass at an await, so nothing may await between
    // the output and the look at the file that shows the pass has not written it.
    let mut client = cli(&host).await;
    host.runtime
        .session()
        .ingest_output(b"last\r\n")
        .expect("ingest output");
    let unfinished = kr_worker::output_times::read(&index, 0, 64, 16).expect("reads");
    assert_eq!(
        unfinished.marks.last().map(|mark| mark.to),
        Some(7),
        "only the closure writes the output after the pass: {:?}",
        unfinished.marks
    );
    closed(&mut client, &host).await;
    let finished = kr_worker::output_times::read(&index, 0, 64, 16).expect("reads");
    assert_eq!(
        finished.marks.last().map(|mark| mark.to),
        Some(13),
        "the closure wrote the rest: {:?}",
        finished.marks
    );
}

#[test]
fn no_commit_point_shares_a_flush_and_the_writes_that_may_are_named() {
    // KR-REQ-24.03, second half, as a policy: grouped commits share a flush without moving the
    // dispatch boundary ahead of durability, which means a commit point is never grouped.
    for point in CommitPoint::ALL {
        assert_eq!(
            flush_policy(WriteKind::Commit(*point)),
            FlushPolicy::Immediate
        );
    }
    assert_eq!(flush_policy(WriteKind::Keystroke), FlushPolicy::NotDurable);
    assert_eq!(flush_policy(WriteKind::OutputByte), FlushPolicy::NotDurable);
    assert_eq!(
        flush_policy(WriteKind::PromptTelemetry),
        FlushPolicy::Grouped
    );
}

#[test]
fn a_transition_its_event_and_its_outbox_row_go_back_together_when_one_fails() {
    // KR-REQ-24.20's "same local transaction", proved by failure rather than by success: the
    // outbox insert is the last write of the transaction, and a store that refuses it leaves the
    // receipt where it was and the event unwritten. What that establishes is the transaction
    // boundary, which is what lets the three rows share one commit; it does not count flushes,
    // and the store's own settings are what the pragma test above holds it to.
    let path = journal_path("one-transaction");
    let mut journal = Journal::open(&path).expect("opens");
    journal.accept(&submission(4, 4)).expect("accepts");
    let before = journal
        .read(actor(), kr_worker::journal::action_id_from([4; 16]))
        .expect("reads")
        .expect("a receipt");
    let events_before = journal.events_after(0, 64).expect("reads").len();

    rusqlite::Connection::open(&path)
        .expect("the same database")
        .execute_batch(
            "CREATE TRIGGER refuse_outbox BEFORE INSERT ON outbox
             BEGIN SELECT RAISE(ABORT, 'this store refused the outbox row'); END;",
        )
        .expect("the store will refuse the outbox row");
    let refused = journal.mark_dispatching(
        actor(),
        kr_worker::journal::action_id_from([4; 16]),
        TimestampMs::new(2_000),
    );
    assert!(refused.is_err(), "the transition could not be recorded");

    let after = journal
        .read(actor(), kr_worker::journal::action_id_from([4; 16]))
        .expect("reads")
        .expect("a receipt");
    assert_eq!(after.state, before.state, "the receipt went back with it");
    assert_eq!(after.revision, before.revision);
    assert_eq!(
        journal.events_after(0, 64).expect("reads").len(),
        events_before,
        "the event went back with it"
    );

    rusqlite::Connection::open(&path)
        .expect("the same database")
        .execute_batch("DROP TRIGGER refuse_outbox;")
        .expect("the store will take it now");
    journal
        .mark_dispatching(
            actor(),
            kr_worker::journal::action_id_from([4; 16]),
            TimestampMs::new(2_100),
        )
        .expect("marks");
    assert_eq!(
        journal.events_after(0, 64).expect("reads").len(),
        events_before + 1
    );
    assert_eq!(journal.outbox_after(0, 64).expect("reads").len(), 2);
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-24.20, 24.21: the outbox, and what never reaches the control log
// ---------------------------------------------------------------------------------------------

#[test]
fn every_transition_leaves_one_outbox_row_in_this_journals_own_order() {
    // KR-REQ-24.20, first half, for the happy path: each transition leaves exactly one outbox
    // row, visible to a second connection the moment the transition is. That the two are one
    // transaction rather than two in a row is what the rollback test below establishes.
    let path = journal_path("outbox-transaction");
    let mut journal = Journal::open(&path).expect("opens");
    journal.accept(&submission(3, 3)).expect("accepts");
    let reader = Journal::open_read_only(&path).expect("opens read-only");
    let after_accept = reader.outbox_after(0, 64).expect("reads the outbox");
    assert_eq!(after_accept.len(), 1);
    assert_eq!(after_accept[0].event.detail, "accepted");
    assert_eq!(
        after_accept[0].event.actor_id.as_ref().map(ActorId::as_str),
        Some("test:persistence")
    );

    journal
        .mark_dispatching(
            actor(),
            kr_worker::journal::action_id_from([3; 16]),
            TimestampMs::new(1_100),
        )
        .expect("marks");
    journal
        .settle(
            actor(),
            kr_worker::journal::action_id_from([3; 16]),
            ReceiptState::Applied,
            Some(b"result"),
            None,
            TimestampMs::new(1_200),
        )
        .expect("settles");
    let records = reader.outbox_after(0, 64).expect("reads the outbox");
    let states: Vec<&str> = records
        .iter()
        .map(|record| record.event.detail.as_str())
        .collect();
    assert_eq!(states, vec!["accepted", "dispatching", "applied"]);
    // The cursor orders this journal's own events and nothing else.
    let cursors: Vec<u64> = records.iter().map(|record| record.cursor).collect();
    assert!(cursors.windows(2).all(|pair| pair[0] < pair[1]));
    drop(reader);
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

#[test]
fn collecting_receipts_never_takes_an_event_a_consumer_still_owes() {
    // KR-REQ-24.20 again, and the failure it guards against: a receipt written thirty days ago
    // can have produced its outcome event this minute, and a consumer that has recorded no
    // cursor past it has never been offered it. A new journal holds its consumer from creation;
    // this case sets that row to where a consumer that has read nothing stands, in the store
    // itself.
    let path = journal_path("outbox-collection");
    let mut journal = Journal::open(&path).expect("opens");
    journal.accept(&submission(1, 1)).expect("accepts");
    let store = rusqlite::Connection::open(&path).expect("the same database");
    store
        .execute(
            "INSERT OR REPLACE INTO outbox_cursors (consumer, cursor, delivered)
             VALUES ('attention', 0, 0)",
            [],
        )
        .expect("a consumer registers");
    // Long past the retention period, so the receipt itself is collectable.
    let later = TimestampMs::new(kr_ipc::now_ms().get() + RETENTION_MS + 60_000);
    journal.prune(later).expect("prunes");
    let owed = journal.outbox_after(0, 64).expect("a page");
    assert_eq!(owed.len(), 1, "the registered consumer is still owed it");

    // Once it has taken it, collection may have it: the daemon's next request names the cursor,
    // and the journal records it as acknowledged.
    journal
        .acknowledge_receipts(owed[0].cursor)
        .expect("records the acknowledged cursor");
    assert_eq!(
        consumer_row(&store, "attention"),
        Some((owed[0].cursor, owed[0].cursor)),
        "the acknowledged cursor, not a count of rows"
    );
    journal.prune(later).expect("prunes");
    assert!(journal.outbox_after(0, 64).expect("a page").is_empty());
    drop(store);
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

/// What the store holds for one consumer: its retention cursor and its acknowledged cursor.
fn consumer_row(store: &rusqlite::Connection, consumer: &str) -> Option<(u64, u64)> {
    use rusqlite::OptionalExtension as _;

    let row: Option<(i64, i64)> = store
        .query_row(
            "SELECT cursor, delivered FROM outbox_cursors WHERE consumer = ?1",
            [consumer],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .expect("reads the consumer row");
    row.map(|(cursor, delivered)| {
        (
            u64::try_from(cursor).expect("a cursor is not negative"),
            u64::try_from(delivered).expect("an acknowledged cursor is not negative"),
        )
    })
}

#[test]
fn a_new_journal_owes_its_first_row_to_the_attention_consumer_and_records_what_it_acknowledged() {
    // KR-REQ-24.20: the row exists from creation, so a session is owed from its first row even
    // when the daemon is away at its start; `delivered` is the highest cursor the daemon
    // acknowledged, which is the progress itself and not a count of rows.
    let path = journal_path("acknowledgement");
    let mut journal = Journal::open(&path).expect("opens");
    let store = rusqlite::Connection::open(&path).expect("the same database");
    assert_eq!(
        consumer_row(&store, "attention"),
        Some((0, 0)),
        "a journal this build creates holds the consumer at nought"
    );

    for action in 1..=4_u8 {
        journal
            .accept(&submission(action, action))
            .expect("accepts");
    }
    // A request that has read nothing moves nothing.
    journal.acknowledge_receipts(0).expect("acknowledges");
    assert_eq!(consumer_row(&store, "attention"), Some((0, 0)));
    journal.acknowledge_receipts(3).expect("acknowledges");
    assert_eq!(consumer_row(&store, "attention"), Some((3, 3)));
    // The acknowledged cursor does not go back for a request from an engine that is behind.
    journal.acknowledge_receipts(1).expect("acknowledges");
    assert_eq!(consumer_row(&store, "attention"), Some((3, 3)));
    // A request above the head names rows the journal has not written, and writes nothing.
    journal.acknowledge_receipts(99).expect("acknowledges");
    assert_eq!(consumer_row(&store, "attention"), Some((3, 3)));
    journal.acknowledge_receipts(4).expect("acknowledges");
    assert_eq!(consumer_row(&store, "attention"), Some((4, 4)));

    // Rows that expire do not make the cursor a count: a hole is passed like a row.
    store
        .execute("DELETE FROM outbox WHERE cursor <= 2", [])
        .expect("two rows expire");
    journal.acknowledge_receipts(4).expect("acknowledges");
    assert_eq!(consumer_row(&store, "attention"), Some((4, 4)));
    drop(store);
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

#[test]
fn a_journal_made_without_the_consumer_row_is_registered_at_its_first_request() {
    // KR-REQ-24.20: a journal a 0.79 worker made, or the importer, has no row and gets one from
    // the first request, placed where the journal's own history says the consumer stood.
    let path = journal_path("registration");
    let mut journal = Journal::open(&path).expect("opens");
    for action in 1..=5_u8 {
        journal
            .accept(&submission(action, action))
            .expect("accepts");
    }
    let store = rusqlite::Connection::open(&path).expect("the same database");
    let without_the_row = |store: &rusqlite::Connection| {
        store
            .execute(
                "DELETE FROM outbox_cursors WHERE consumer = 'attention'",
                [],
            )
            .expect("the journal has no consumer row");
    };

    // Rows 1 and 2 were collected before the first read: the first request, with nothing read,
    // registers just below the oldest row held, and the consumer has acknowledged nothing.
    store
        .execute("DELETE FROM outbox WHERE cursor <= 2", [])
        .expect("two rows expire");
    without_the_row(&store);
    journal.acknowledge_receipts(0).expect("registers");
    assert_eq!(consumer_row(&store, "attention"), Some((2, 0)));

    // A first request that names a cursor records it as acknowledged: the evidence of earlier
    // consumption that a count of the rows held could not give.
    without_the_row(&store);
    journal.acknowledge_receipts(4).expect("registers");
    assert_eq!(consumer_row(&store, "attention"), Some((4, 4)));

    // A cursor below the oldest row keeps the prune where the history ends.
    without_the_row(&store);
    journal.acknowledge_receipts(1).expect("registers");
    assert_eq!(consumer_row(&store, "attention"), Some((2, 1)));

    // A first request above the head registers nothing.
    without_the_row(&store);
    journal.acknowledge_receipts(99).expect("acknowledges");
    assert_eq!(consumer_row(&store, "attention"), None);
    drop(store);
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

#[test]
fn only_the_row_named_attention_is_read_or_moved_by_the_acknowledgement() {
    // KR-REQ-24.20: a row under another name, such as the one a build of the first weeks of the
    // outbox could have left, changes nothing about what the attention consumer is owed, and the
    // acknowledgement does not touch it.
    let path = journal_path("other-consumer");
    let mut journal = Journal::open(&path).expect("opens");
    for action in 1..=3_u8 {
        journal
            .accept(&submission(action, action))
            .expect("accepts");
    }
    let store = rusqlite::Connection::open(&path).expect("the same database");
    store
        .execute(
            "INSERT INTO outbox_cursors (consumer, cursor, delivered) VALUES ('another', 1, 7)",
            [],
        )
        .expect("another consumer registers");
    store
        .execute(
            "DELETE FROM outbox_cursors WHERE consumer = 'attention'",
            [],
        )
        .expect("the journal has no consumer row");
    journal.acknowledge_receipts(2).expect("registers");
    assert_eq!(consumer_row(&store, "attention"), Some((2, 2)));
    assert_eq!(consumer_row(&store, "another"), Some((1, 7)));
    journal.acknowledge_receipts(3).expect("acknowledges");
    assert_eq!(consumer_row(&store, "attention"), Some((3, 3)));
    assert_eq!(consumer_row(&store, "another"), Some((1, 7)));
    drop(store);
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

fn action(number: u8) -> ActionId {
    kr_worker::journal::action_id_from([number; 16])
}

/// Takes `number`'s action to `unknown`: accepted, marked as dispatching, and then resolved by the
/// restart that finds the marker without an outcome.
fn left_unknown(journal: &mut Journal, number: u8) {
    journal
        .accept(&submission(number, number))
        .expect("accepts");
    journal
        .mark_dispatching(actor(), action(number), TimestampMs::new(2_000))
        .expect("marks");
    journal
        .resolve_unfinished_dispatches(TimestampMs::new(3_000))
        .expect("resolves");
}

/// Takes a channel's action to `unknown` and ends it there, as the worker settles it on its own.
fn left_at_a_channel_end(journal: &mut Journal, number: u8) {
    journal
        .accept(&submission(number, number))
        .expect("accepts");
    journal
        .mark_dispatching(actor(), action(number), TimestampMs::new(2_000))
        .expect("marks");
    journal
        .settle_channel_end(
            actor(),
            action(number),
            kr_protocol::error::ProtocolError::new(ErrorCode::OutcomeUnknown, "a channel"),
            kr_protocol::broker::ActionProvenance::TerminalInput,
            TimestampMs::new(3_000),
        )
        .expect("ends at the channel");
}

/// Takes away what a journal that did not hold the receipt would not have: the receipt, its
/// events and its result, as an earlier build's prune removed them.
fn take_the_receipt_group_of(store: &rusqlite::Connection, number: u8) {
    for table in ["results", "receipt_events", "receipts"] {
        store
            .execute(
                &format!("DELETE FROM {table} WHERE action_id = ?1"),
                [vec![number; 16]],
            )
            .expect("removes the group");
    }
}

/// Reads the whole outbox from the start, page by page as the daemon does: the ranges the pages
/// state and the records they carry.
fn read_through(
    journal: &Journal,
) -> (
    Vec<(u64, u64)>,
    Vec<kr_protocol::attention::AttentionReceiptRecord>,
) {
    let (mut stated, mut records, mut after) = (Vec::new(), Vec::new(), 0);
    loop {
        let page = journal.receipt_page(after, 256).expect("reads");
        stated.extend(
            page.missing
                .0
                .map(|range| (range.from.get(), range.to.get())),
        );
        records.extend(page.records);
        if page.through.get() >= page.head.get() {
            return (stated, records);
        }
        assert!(page.through.get() > after, "every page moves on");
        after = page.through.get();
    }
}

#[test]
fn a_result_row_is_read_with_its_own_receipt_and_a_row_that_lost_it_is_a_hole() {
    // KR-REQ-24.20: a row that tells of a result carries the method and the occurrence of the
    // receipt that was written with it, and a row whose receipt group is gone is unreadable: a
    // range in `missing`, never a record with no method.
    let path = journal_path("receipt-page");
    let mut journal = Journal::open(&path).expect("opens");
    let store = rusqlite::Connection::open(&path).expect("the same database");
    left_unknown(&mut journal, 1);
    left_at_a_channel_end(&mut journal, 2);
    let page = journal.receipt_page(0, 256).expect("reads");
    assert_eq!(
        page.missing.0, None,
        "everything the consumer was owed is here"
    );
    assert_eq!(page.records.len(), 2, "one unknown and one channel end");
    let [ordinary, channel] = [&page.records[0], &page.records[1]];
    assert_eq!(ordinary.state, ReceiptState::Unknown);
    assert!(!ordinary.channel_end);
    assert_eq!(ordinary.action_id, action(1));
    assert!(ordinary.method.0.is_some() && ordinary.method_version.0.is_some());
    // The occurrence is where the action began in the journal's own order, and the channel's is
    // its own.
    assert_eq!(ordinary.occurrence.get(), 1);
    assert!(
        channel.channel_end,
        "the journal's own definition of a channel end"
    );
    assert!(channel.occurrence.get() > ordinary.occurrence.get());
    assert_eq!(page.through.get(), page.head.get());

    // The ordinary row loses its group, and its identity is used again by a channel's action: the
    // old row is unreadable, and the newer receipt cannot stand in for it.
    take_the_receipt_group_of(&store, 1);
    left_at_a_channel_end(&mut journal, 1);
    let page = journal.receipt_page(0, 256).expect("reads");
    let missing = page.missing.0.expect("the old row is a hole");
    let old_row = ordinary.cursor.get();
    assert_eq!(
        (missing.from.get(), missing.to.get()),
        (old_row, old_row + 1)
    );
    assert!(
        page.records
            .iter()
            .all(|record| record.cursor.get() != old_row),
        "no record stands for the row whose receipt is gone"
    );
    // The reverse: a channel result whose group is gone, and a newer ordinary receipt under the
    // same identity, gives no wrong item either.
    take_the_receipt_group_of(&store, 2);
    left_unknown(&mut journal, 2);
    let (stated, records) = read_through(&journal);
    let channel_row = channel.cursor.get();
    assert!(
        stated
            .iter()
            .any(|&(from, to)| from <= channel_row && channel_row < to),
        "the channel's old row is stated as a hole: {stated:?}"
    );
    assert!(
        records
            .iter()
            .all(|record| record.cursor.get() != channel_row),
        "an older channel result is not read through a newer receipt"
    );
    drop(store);
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

#[test]
fn an_identity_with_two_accepted_events_reads_each_row_through_the_newest_one_below_it() {
    // KR-REQ-24.20: the occurrence of a row is the latest `accepted` event of its identity at or
    // below the row's own event. An identity that began a second occurrence while the first one's
    // events still stand gives the later row the later occurrence, and leaves the earlier row with
    // its own.
    let path = journal_path("two-accepted");
    let mut journal = Journal::open(&path).expect("opens");
    let store = rusqlite::Connection::open(&path).expect("the same database");
    // The events 1 to 3 (accepted, dispatching, unknown) and their rows are the first occurrence.
    left_unknown(&mut journal, 1);
    // A second `accepted` event (4) and a second `unknown` event (5) of the same identity, each
    // with the row that the journal writes beside its event.
    store
        .execute_batch(
            "INSERT INTO receipt_events (actor_id, action_id, revision, state, recorded_at_ms)
             SELECT actor_id, action_id, revision, state, recorded_at_ms
               FROM receipt_events WHERE sequence = 1;
             INSERT INTO receipt_events (actor_id, action_id, revision, state, recorded_at_ms)
             SELECT actor_id, action_id, revision, state, recorded_at_ms
               FROM receipt_events WHERE sequence = 3;
             INSERT INTO outbox (event_id, stream, source, actor_id, action_id, subject_revision,
                                 content, detail, recorded_at_ms)
             SELECT randomblob(16), stream, source, actor_id, action_id, subject_revision,
                    content, detail, recorded_at_ms
               FROM outbox WHERE cursor = 1;
             INSERT INTO outbox (event_id, stream, source, actor_id, action_id, subject_revision,
                                 content, detail, recorded_at_ms)
             SELECT randomblob(16), stream, source, actor_id, action_id, subject_revision,
                    content, detail, recorded_at_ms
               FROM outbox WHERE cursor = 3;",
        )
        .expect("writes the second occurrence");
    let page = journal.receipt_page(0, 256).expect("reads");
    assert_eq!(page.head.get(), 5, "the second occurrence is in the outbox");
    assert_eq!(
        page.missing.0, None,
        "each row is proved by an event of its own"
    );
    let read: Vec<(u64, u64)> = page
        .records
        .iter()
        .map(|record| (record.cursor.get(), record.occurrence.get()))
        .collect();
    assert_eq!(
        read,
        vec![(3, 1), (5, 4)],
        "each row carries the newest `accepted` event at or below its own event"
    );
    drop(store);
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

/// Opens a journal that a build of schema version 3 left, and so migrates it: the tables that
/// version did not have are dropped, the recorded version is set back to 3, and `Journal::open`
/// runs the ladder from there. The outbox that the migration then creates is empty and counts from
/// 1, while `receipt_events` keeps the sequence its earlier life allocated: with `allocated` above
/// 0, an event is written at that sequence and removed, as a version-3 prune left the table, and
/// the first event of the migrated journal takes the sequence after it.
fn journal_migrated_from_three(name: &str, allocated: u64) -> (std::path::PathBuf, Journal) {
    let path = journal_path(name);
    drop(Journal::open(&path).expect("creates"));
    {
        let store = rusqlite::Connection::open(&path).expect("the same database");
        store
            .execute_batch(
                "DROP TABLE outbox; DROP TABLE outbox_cursors; DROP TABLE journal_gaps;
                 DROP TABLE privacy; DROP TABLE owned_processes;
                 UPDATE schema_version SET version = 3;",
            )
            .expect("leaves the tables of version 3");
        if allocated > 0 {
            store
                .execute(
                    "INSERT INTO receipt_events
                         (sequence, actor_id, action_id, revision, state, recorded_at_ms)
                     VALUES (?1, 'local:0', randomblob(16), 1, 'accepted', 1000)",
                    [i64::try_from(allocated).expect("a small sequence")],
                )
                .expect("allocates a sequence");
            store
                .execute("DELETE FROM receipt_events", [])
                .expect("empties the table");
        }
    }
    let journal = Journal::open(&path).expect("migrates");
    assert_eq!(
        Journal::recorded_schema_version(&path).expect("reads the version"),
        kr_worker::journal::SCHEMA_VERSION,
        "the ladder ran to the end"
    );
    (path, journal)
}

#[test]
fn a_journal_migrated_with_no_event_sequence_ever_allocated_reads_every_row_as_aligned() {
    // KR-REQ-24.20: a version-3 journal whose `receipt_events` never allocated a sequence is
    // migrated into an outbox that counts from the same start, so each row's event lies at its own
    // cursor and every row is proved.
    let (path, mut journal) = journal_migrated_from_three("migrated-aligned", 0);
    let store = rusqlite::Connection::open(&path).expect("the same database");
    left_unknown(&mut journal, 1);
    left_at_a_channel_end(&mut journal, 2);
    assert_eq!(
        count_of(
            &store,
            "SELECT COUNT(*) FROM outbox AS o JOIN receipt_events AS e ON e.sequence = o.cursor"
        ),
        6,
        "each of the six rows has the event of its own transition at its cursor"
    );
    let (stated, records) = read_through(&journal);
    assert!(stated.is_empty(), "nothing is missing: {stated:?}");
    let read: Vec<(u64, u64, bool)> = records
        .iter()
        .map(|record| {
            (
                record.cursor.get(),
                record.occurrence.get(),
                record.channel_end,
            )
        })
        .collect();
    assert_eq!(
        read,
        vec![(3, 1, false), (6, 4, true)],
        "both result rows are read, each with its own occurrence"
    );
    drop(store);
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

#[test]
fn a_journal_migrated_over_an_emptied_event_table_states_each_misaligned_row_as_missing() {
    // KR-REQ-24.20: a version-3 prune emptied `receipt_events` and its sequence kept the mark, so
    // the migrated journal's events lie ahead of the outbox's cursors. Where the event at a row's
    // cursor is another transition's, even another action's `unknown`, the row is not joined to
    // it: each result row is a range in `missing`, never a record read through the wrong receipt.
    for allocated in [1_u64, 2, 3, 5] {
        let (path, mut journal) =
            journal_migrated_from_three(&format!("migrated-ahead-{allocated}"), allocated);
        left_unknown(&mut journal, 1);
        left_unknown(&mut journal, 2);
        let (stated, records) = read_through(&journal);
        assert!(
            records.is_empty(),
            "a mark of {allocated}: no row is read through an event that is not its own: {records:?}"
        );
        assert_eq!(
            stated,
            vec![(3, 4), (6, 7)],
            "a mark of {allocated}: each `unknown` row is stated as missing"
        );
        drop(journal);
        std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
    }
}

/// Writes `count` rows that tell of an `unknown` result and have no receipt, each beside an event
/// of its own, so that the journal's two orders stay aligned for the rows that follow.
fn unreadable_rows(store: &rusqlite::Connection, count: u32) {
    let series = format!(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {count})"
    );
    store
        .execute_batch(&format!(
            "{series}
             INSERT INTO receipt_events (actor_id, action_id, revision, state, recorded_at_ms)
             SELECT 'local:0', randomblob(16), 1, 'rejected', 1000 FROM n;
             {series}
             INSERT INTO outbox (event_id, stream, source, actor_id, action_id, subject_revision,
                                 content, detail, recorded_at_ms)
             SELECT randomblob(16), 'receipts', 'receipts', 'local:0', randomblob(16), 1,
                    'metadata', 'unknown', 1000 FROM n;"
        ))
        .expect("writes the rows");
}

#[test]
fn a_run_of_unreadable_rows_longer_than_the_window_reaches_the_reader_in_ranges() {
    // KR-REQ-24.20: runs of 1,023, 1,024 and 1,025 rows that cannot be read, then a result that
    // can. A run inside the window is one range; a run that fills it states the part examined and
    // never certifies past it, and the result arrives on a later page and is never skipped.
    for (count, ranges) in [
        (1_023_u32, vec![(1_u64, 1_024_u64)]),
        (1_024, vec![(1, 1_025)]),
        (1_025, vec![(1, 1_025), (1_025, 1_026)]),
    ] {
        let path = journal_path("window");
        let mut journal = Journal::open(&path).expect("opens");
        let store = rusqlite::Connection::open(&path).expect("the same database");
        unreadable_rows(&store, count);
        left_unknown(&mut journal, 1);
        let mut stated = Vec::new();
        let mut cursors = Vec::new();
        let mut after = 0;
        loop {
            let page = journal.receipt_page(after, 256).expect("reads");
            if let Some(range) = page.missing.0 {
                assert!(
                    range.to.get() - 1 <= page.through.get(),
                    "a page never certifies less than it states"
                );
                stated.push((range.from.get(), range.to.get()));
            }
            cursors.extend(page.records.iter().map(|record| record.cursor.get()));
            if page.through.get() >= page.head.get() {
                break;
            }
            assert!(page.through.get() > after, "every page moves on");
            after = page.through.get();
        }
        assert_eq!(stated, ranges, "{count} unreadable rows");
        assert_eq!(
            cursors,
            vec![u64::from(count) + 3],
            "the result after {count} unreadable rows is read once"
        );
        drop(store);
        drop(journal);
        std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
    }
}

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
const START_MS: u64 = 1_000_000_000_000;

/// A time of the synthetic calendar the prune cases run on.
fn day(count: u64) -> TimestampMs {
    TimestampMs::new(START_MS + count * DAY_MS)
}

fn count_of(store: &rusqlite::Connection, sql: &str) -> i64 {
    store.query_row(sql, [], |row| row.get(0)).expect("counts")
}

/// Makes every receipt collectable whatever boot it was made in, so the case runs on the age rules
/// and not on the boot guard.
fn collectable(store: &rusqlite::Connection) {
    store
        .execute(
            "UPDATE receipts SET created_boot = NULL, created_continuous_ms = NULL",
            [],
        )
        .expect("the receipts are collectable");
}

/// Accepts an action on `accepted_day` and leaves it `unknown` on `unknown_day`.
fn unknown_on(journal: &mut Journal, number: u8, accepted_day: u64, unknown_day: u64) {
    journal
        .accept(&Submission {
            now_ms: day(accepted_day),
            ..submission(number, number)
        })
        .expect("accepts");
    journal
        .mark_dispatching(actor(), action(number), day(accepted_day))
        .expect("marks");
    journal
        .resolve_unfinished_dispatches(day(unknown_day))
        .expect("resolves");
}

/// Accepts an action on `accepted_day` and settles it `applied` on `applied_day`.
fn applied_on(journal: &mut Journal, number: u8, accepted_day: u64, applied_day: u64) {
    journal
        .accept(&Submission {
            now_ms: day(accepted_day),
            ..submission(number, number)
        })
        .expect("accepts");
    journal
        .mark_dispatching(actor(), action(number), day(accepted_day))
        .expect("marks");
    journal
        .settle(
            actor(),
            action(number),
            ReceiptState::Applied,
            Some(b"result"),
            None,
            day(applied_day),
        )
        .expect("settles");
}

fn head_of(store: &rusqlite::Connection) -> u64 {
    u64::try_from(count_of(
        store,
        "SELECT seq FROM sqlite_sequence WHERE name = 'outbox'",
    ))
    .expect("a head")
}

#[test]
fn a_receipt_is_kept_while_an_unknown_row_of_it_stands_and_goes_in_the_prune_that_finds_none() {
    // KR-REQ-24.20: the row's classification, method and identity live in its receipt, so the
    // prune keeps the receipt while the row stands, read or not.
    let path = journal_path("hold-unknown");
    let mut journal = Journal::open(&path).expect("opens");
    let store = rusqlite::Connection::open(&path).expect("the same database");
    unknown_on(&mut journal, 1, 0, 29);
    journal
        .acknowledge_receipts(head_of(&store))
        .expect("the consumer has read it all");
    collectable(&store);

    // Day 31: the receipt is past its thirty days, the `unknown` row is two days old.
    journal.prune(day(31)).expect("prunes");
    assert_eq!(count_of(&store, "SELECT COUNT(*) FROM receipts"), 1);
    assert_eq!(count_of(&store, "SELECT COUNT(*) FROM receipt_events"), 3);
    // Day 60: the row is past its thirty days and acknowledged, so it goes, and the receipt goes
    // with it in the same prune: nothing is left that needs it.
    journal.prune(day(60)).expect("prunes");
    assert_eq!(count_of(&store, "SELECT COUNT(*) FROM outbox"), 0);
    assert_eq!(count_of(&store, "SELECT COUNT(*) FROM receipts"), 0);
    assert_eq!(count_of(&store, "SELECT COUNT(*) FROM receipt_events"), 0);
    drop(store);
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

#[test]
fn an_unread_settlement_row_keeps_the_group_that_proves_it_until_the_consumer_passes_it() {
    // KR-REQ-24.20: accepted on day 0, `unknown` on day 29 and read, `applied` on day 58 while the
    // consumer is away, a prune on day 60. Without the hold the group would go with the `unknown`
    // row and leave the `applied` row unprovable.
    let path = journal_path("hold-settlement");
    let mut journal = Journal::open(&path).expect("opens");
    let store = rusqlite::Connection::open(&path).expect("the same database");
    unknown_on(&mut journal, 1, 0, 29);
    journal
        .acknowledge_receipts(head_of(&store))
        .expect("the consumer has read the `unknown` row");
    journal
        .settle(
            actor(),
            action(1),
            ReceiptState::Applied,
            Some(b"result"),
            None,
            day(58),
        )
        .expect("settles");
    collectable(&store);

    journal.prune(day(60)).expect("prunes");
    assert_eq!(
        count_of(&store, "SELECT COUNT(*) FROM outbox"),
        1,
        "only the unread `applied` row is left"
    );
    assert_eq!(count_of(&store, "SELECT COUNT(*) FROM receipts"), 1);
    let consumed = head_of(&store) - 1;
    let page = journal.receipt_page(consumed, 256).expect("reads");
    assert!(
        page.missing.0.is_none(),
        "the row is proved through the group the hold kept"
    );
    assert_eq!(page.records.len(), 1);
    assert_eq!(page.records[0].state, ReceiptState::Applied);
    assert_eq!(
        page.records[0].occurrence.get(),
        1,
        "the token of the occurrence that the `unknown` row had"
    );

    // The consumer reads it and acknowledges it: the first prune after releases the group while
    // the row, younger than thirty days, still stands.
    journal
        .acknowledge_receipts(head_of(&store))
        .expect("the consumer has read the `applied` row");
    journal.prune(day(61)).expect("prunes");
    assert_eq!(count_of(&store, "SELECT COUNT(*) FROM outbox"), 1);
    assert_eq!(count_of(&store, "SELECT COUNT(*) FROM receipts"), 0);
    // A page that reads that row again finds it unreadable: a range in `missing`.
    let page = journal.receipt_page(consumed, 256).expect("reads");
    let missing = page.missing.0.expect("the row has lost its group");
    assert_eq!(missing.from.get(), consumed + 1);
    assert!(page.records.is_empty());
    drop(store);
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

#[test]
fn the_hold_is_made_of_rows_that_name_a_receipt_and_of_the_consumer_that_owes_them() {
    // KR-REQ-24.20: an action with no `unknown` row and no unread settlement row goes at thirty
    // days as before; a row that names no action holds nothing; a journal with no `attention` row
    // holds nothing for a settlement row.
    let path = journal_path("hold-edges");
    let mut journal = Journal::open(&path).expect("opens");
    let store = rusqlite::Connection::open(&path).expect("the same database");
    applied_on(&mut journal, 1, 0, 1);
    applied_on(&mut journal, 2, 0, 1);
    applied_on(&mut journal, 3, 0, 1);
    // Rows of another writer or an import that name no actor or no action.
    store
        .execute_batch(
            "INSERT INTO outbox (event_id, stream, source, actor_id, action_id, subject_revision,
                                 content, detail, recorded_at_ms)
             VALUES (randomblob(16), 'receipts', 'receipts', NULL, NULL, 1, 'metadata',
                     'unknown', 1000),
                    (randomblob(16), 'receipts', 'receipts', 'local:0', NULL, 1, 'metadata',
                     'applied', 1000);",
        )
        .expect("rows that name no action");
    collectable(&store);
    // Consumer has read action 1 and 2's rows and not 3's? The cursor is one position: it has
    // read through action 2's `applied` row (cursor 6), so action 3's rows (7 to 9) are unread
    // and its `applied` row holds the group.
    journal.acknowledge_receipts(6).expect("acknowledges");
    journal.prune(day(40)).expect("prunes");
    let held: Vec<i64> = {
        let mut statement = store
            .prepare("SELECT action_id FROM receipts ORDER BY created_at_ms, action_id")
            .expect("prepares");
        statement
            .query_map([], |row| row.get::<_, Vec<u8>>(0))
            .expect("reads")
            .map(|id| i64::from(id.expect("an id")[0]))
            .collect()
    };
    assert_eq!(
        held,
        vec![3],
        "only the action whose settlement row is unread is held"
    );

    // With no row of the consumer there is nothing to owe, and the head stands for its cursor.
    store
        .execute(
            "DELETE FROM outbox_cursors WHERE consumer = 'attention'",
            [],
        )
        .expect("no consumer");
    journal.prune(day(41)).expect("prunes");
    assert_eq!(count_of(&store, "SELECT COUNT(*) FROM receipts"), 0);
    drop(store);
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

/// Writes an outbox row that tells of no result, stamped `at_ms`.
fn stamped_row(store: &rusqlite::Connection, at_ms: i64) {
    store
        .execute(
            "INSERT INTO outbox (event_id, stream, source, actor_id, action_id, subject_revision,
                                 content, detail, recorded_at_ms)
             VALUES (randomblob(16), 'receipts', 'receipts', 'local:0', randomblob(16), 1,
                     'metadata', 'accepted', ?1)",
            [at_ms],
        )
        .expect("writes the row");
}

fn cursors_held(store: &rusqlite::Connection) -> Vec<i64> {
    let mut statement = store
        .prepare("SELECT cursor FROM outbox ORDER BY cursor")
        .expect("prepares");
    statement
        .query_map([], |row| row.get(0))
        .expect("reads")
        .map(|cursor| cursor.expect("a cursor"))
        .collect()
}

fn ms(count: u64) -> i64 {
    i64::try_from(START_MS + count * DAY_MS).expect("fits")
}

#[test]
fn a_row_goes_by_age_only_as_a_prefix_and_never_leaves_a_hole_above_the_consumer() {
    // KR-REQ-24.20: thirty days with the consumer behind, ninety days as a prefix whatever the
    // cursor, and the stated limits of a prefix.
    let now = day(200);
    let prune_fresh = |name: &str, stamps: &[i64]| {
        let path = journal_path(name);
        let mut journal = Journal::open(&path).expect("opens");
        let store = rusqlite::Connection::open(&path).expect("the same database");
        for stamp in stamps {
            stamped_row(&store, *stamp);
        }
        journal.prune(now).expect("prunes");
        (path, journal, store)
    };
    let finish = |path: std::path::PathBuf, journal: Journal, store: rusqlite::Connection| {
        drop(store);
        drop(journal);
        std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
    };

    // A row past ninety days goes whatever the cursor, and the next page states it as missing.
    let (path, journal, store) = prune_fresh("ninety", &[ms(100), ms(190)]);
    assert_eq!(cursors_held(&store), vec![2]);
    let page = journal.receipt_page(0, 256).expect("reads");
    let missing = page.missing.0.expect("the consumer was owed the first row");
    assert_eq!((missing.from.get(), missing.to.get()), (1, 2));
    finish(path, journal, store);

    // Two rows stamped in reverse order across the line: the older row stays behind the younger
    // row of lower cursor, so no hole is left above the consumer.
    let (path, journal, store) = prune_fresh("reverse", &[ms(190), ms(100)]);
    assert_eq!(cursors_held(&store), vec![1, 2]);
    finish(path, journal, store);

    // A future-stamped row at a low cursor keeps the line for a silent consumer: the stated limit.
    let (path, journal, store) = prune_fresh("future", &[ms(210), ms(100), ms(100)]);
    assert_eq!(cursors_held(&store), vec![1, 2, 3]);
    finish(path, journal, store);

    // Past thirty days and younger than ninety: held while the consumer is behind, gone once it
    // has passed.
    let (path, mut journal, store) = prune_fresh("behind", &[ms(150)]);
    assert_eq!(cursors_held(&store), vec![1]);
    journal
        .acknowledge_receipts(1)
        .expect("the consumer passes it");
    journal.prune(now).expect("prunes");
    assert_eq!(cursors_held(&store), Vec::<i64>::new());
    finish(path, journal, store);

    // A journal that never registered a consumer is collected by age alone.
    let path = journal_path("unregistered");
    let mut journal = Journal::open(&path).expect("opens");
    let store = rusqlite::Connection::open(&path).expect("the same database");
    store
        .execute(
            "DELETE FROM outbox_cursors WHERE consumer = 'attention'",
            [],
        )
        .expect("no consumer");
    stamped_row(&store, ms(150));
    journal.prune(now).expect("prunes");
    assert_eq!(cursors_held(&store), Vec::<i64>::new());
    finish(path, journal, store);
}

#[test]
fn a_request_above_the_head_reports_where_the_journal_stands_and_writes_nothing() {
    // KR-REQ-24.20: a journal behind the engine, as a replaced copy is, answers with its own head
    // and the position it recorded, and a row above the head that it writes later is read once
    // the engine's cursor is back under it.
    let path = journal_path("above-the-head");
    let mut journal = Journal::open(&path).expect("opens");
    let store = rusqlite::Connection::open(&path).expect("the same database");
    left_unknown(&mut journal, 1);
    let head = journal.receipt_page(0, 256).expect("reads").head.get();
    journal.acknowledge_receipts(head).expect("acknowledges");
    journal
        .acknowledge_receipts(head + 50)
        .expect("acknowledges");
    assert_eq!(consumer_row(&store, "attention"), Some((head, head)));
    let page = journal.receipt_page(head + 50, 256).expect("reads");
    assert_eq!(page.head.get(), head);
    assert_eq!(page.recorded.get(), head, "where the journal itself stands");
    assert_eq!(page.through.get(), head);
    assert!(page.records.is_empty() && page.missing.0.is_none());
    left_unknown(&mut journal, 2);
    let page = journal.receipt_page(head, 256).expect("reads");
    assert_eq!(page.records.len(), 1, "the new row is read");
    drop(store);
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

#[test]
fn what_the_consumer_was_owed_decides_which_holes_are_stated() {
    // KR-REQ-24.20: rows that expired before the first read are a gap for a consumer that was
    // registered when the journal was made; a journal with no row owes nothing below what it
    // holds at the first request; a hole above an established cursor is stated, and so are a
    // trailing hole and an emptied outbox that keeps its head.
    let path = journal_path("owed");
    let mut journal = Journal::open(&path).expect("opens");
    let store = rusqlite::Connection::open(&path).expect("the same database");
    left_unknown(&mut journal, 1);
    left_unknown(&mut journal, 2);
    let head = journal.receipt_page(0, 256).expect("reads").head.get();
    // The first two rows expired before the first read of a journal that holds its consumer
    // from creation: the daemon was away longer than a row is held.
    store
        .execute("DELETE FROM outbox WHERE cursor <= 2", [])
        .expect("two rows expire");
    let page = journal.receipt_page(0, 256).expect("reads");
    let missing = page.missing.0.expect("a gap");
    assert_eq!((missing.from.get(), missing.to.get()), (1, 3));
    // A journal with no row owes the consumer nothing below what it holds.
    store
        .execute(
            "DELETE FROM outbox_cursors WHERE consumer = 'attention'",
            [],
        )
        .expect("no row");
    assert!(
        journal
            .receipt_page(0, 256)
            .expect("reads")
            .missing
            .0
            .is_none()
    );
    // Once the engine has read, every hole above its cursor is stated, with or without a row.
    let page = journal.receipt_page(1, 256).expect("reads");
    let missing = page.missing.0.expect("a gap above an established cursor");
    assert_eq!((missing.from.get(), missing.to.get()), (2, 3));
    // A trailing hole, and an emptied outbox that keeps the cursor it reached.
    store
        .execute(
            "DELETE FROM outbox WHERE cursor > ?1",
            [i64::try_from(head - 1).expect("fits")],
        )
        .expect("the newest row expires");
    let page = journal.receipt_page(head - 2, 256).expect("reads");
    let missing = page.missing.0.expect("a trailing hole");
    assert_eq!(missing.to.get(), head + 1);
    store.execute("DELETE FROM outbox", []).expect("empty");
    let page = journal.receipt_page(2, 256).expect("reads");
    assert_eq!(page.head.get(), head, "the head outlives the rows");
    let missing = page
        .missing
        .0
        .expect("everything above the cursor is a hole");
    assert_eq!((missing.from.get(), missing.to.get()), (3, head + 1));
    drop(store);
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn no_terminal_body_and_no_provider_key_reaches_the_control_log() {
    // KR-REQ-24.21. The check is a search of the journal's own bytes after a session has produced
    // output carrying a recognisable provider key, and after the acceptance and dispatch commit
    // points have been driven: none of the terminal's body is in the durable control record. The
    // key and the command line are supplied as output rather than typed, because output is the
    // path section 24 names and the one this suite can drive without an application to type at.
    const SECRET: &str = "sk-provider-key-4d2f8a1b";
    const TYPED: &str = "export ANTHROPIC_API_KEY=sk-provider-key-4d2f8a1b";
    let host = host().await;
    {
        let mut session = host.runtime.session();
        session
            .ingest_output(TYPED.as_bytes())
            .expect("ingest output");
        session.ingest_output(b"\r\n").expect("ingest output");
        // And a host event, which is the one thing an application can put into the journal: with
        // nothing holding the input lease, a notification becomes a durable record of its own.
        let effect = kr_term::sideeffect::SideEffect {
            kind: kr_term::sideeffect::SideEffectKind::Notification {
                title: Some("a notification title".to_owned()),
                body: "a notification body".to_owned(),
                id: None,
                urgency: kr_term::sideeffect::NotificationUrgency::Normal,
                display: kr_term::sideeffect::NotificationDisplay::Always,
            },
            destination: kr_term::sideeffect::SideEffectDestination::HostEvent,
            at: 0,
        };
        session
            .journal_mut()
            .expect("a journal")
            .record_host_events([&effect], TimestampMs::new(1_500))
            .expect("records the host event");
    }
    // The acceptance and dispatch commit points, so the search covers the mutation path as well
    // as the output one. The checkpoint moves the write-ahead log into the file, so what is
    // searched is everything this session has written rather than what has been merged.
    {
        let mut session = host.runtime.session();
        let journal = session.journal_mut().expect("a journal");
        journal.accept(&submission(9, 9)).expect("accepts");
        journal
            .mark_dispatching(
                actor(),
                kr_worker::journal::action_id_from([9; 16]),
                TimestampMs::new(2_000),
            )
            .expect("marks");
        journal.checkpoint().expect("checkpoints the log");
    }
    let bytes = std::fs::read(&host.journal_path).expect("reads the journal");
    assert!(
        !contains(&bytes, SECRET.as_bytes()),
        "a provider key reached the durable control log"
    );
    assert!(
        !contains(&bytes, TYPED.as_bytes()),
        "a keystroke line reached the durable control log"
    );
    // What the journal does keep is the application's own notice, which section 25 retains and
    // which this store declares as exactly that rather than as metadata.
    assert!(contains(&bytes, b"a notification body"));
    assert_eq!(
        stores::store("host_events").expect("a declaration").content,
        stores::ContentClass::ApplicationNotice
    );
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-24.22, 24.23: the per-store declaration, and a full store before dispatch
// ---------------------------------------------------------------------------------------------

#[test]
fn every_store_declares_its_durability_retention_cleanup_and_reconciliation() {
    // KR-REQ-24.22, first half. Every table the journal creates is declared, and every
    // declaration is one a reader can act on rather than a name.
    let path = journal_path("store-declarations");
    let journal = Journal::open(&path).expect("opens");
    let tables = journal.table_names().expect("reads the schema");
    for table in &tables {
        if table == "schema_version" || table.starts_with("sqlite_") {
            continue;
        }
        assert!(
            stores::store(table).is_some(),
            "{table} is a store with no declaration"
        );
    }
    for store in stores::STORES {
        assert!(!store.holds.is_empty(), "{} says nothing", store.name);
    }
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

#[test]
fn authority_and_dispatch_data_is_never_evicted_under_a_history_cap() {
    // KR-REQ-24.22, second half, and KR-REQ-20.21's "history pressure cannot silently delete a
    // live dispatch barrier or deduplication record".
    for name in ["receipts", "outbox", "fence_evidence", "host_time"] {
        let store = stores::store(name).expect("a declaration");
        assert!(!store.evictable_under_history_cap);
    }
    let evictable: Vec<&str> = stores::STORES
        .iter()
        .filter(|store| store.evictable_under_history_cap)
        .map(|store| store.name)
        .collect();
    assert_eq!(
        evictable,
        vec![
            "host_events",
            "output spool",
            "output times",
            "resident history"
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_durable_store_refuses_a_new_mutation_before_anything_is_dispatched() {
    // KR-REQ-24.23. The store is made full for real, with the page bound SQLite enforces itself,
    // so what refuses the mutation is the store rather than a flag this test set.
    let host = host().await;
    {
        let mut session = host.runtime.session();
        let refusal = fill_the_store(session.journal_mut().expect("a journal"));
        assert!(refusal.to_string().contains("full"), "{refusal}");
    }
    let mut client = cli(&host).await;
    // A mutation that is not an authorised stop. A geometry resize is a write this worker serves
    // and it needs a durable receipt, so a full store refuses it before anything is dispatched.
    let outcome = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &attach_params(host.session_id),
        )
        .await
        .expect("the call reaches the worker");
    let failure = outcome.expect_err("a full store refuses the mutation");
    assert_eq!(failure.code, ErrorCode::StorageUnavailable);
    // And the seam says why, classified from the store's own result code.
    let condition = host.runtime.session().health().condition();
    assert_eq!(
        condition.fault().map(|fault| fault.kind),
        Some(FaultKind::Full)
    );
    assert!(
        !host
            .runtime
            .session()
            .durability_posture()
            .admits(WorkClass::RichMutation)
    );
}

/// KR-REQ-07.57: a full journal does not stop an authorised close, whose answer says its
/// durability is volatile.
#[tokio::test(flavor = "multi_thread")]
async fn a_full_store_still_admits_the_authorised_stop_and_says_its_durability_is_volatile() {
    // KR-REQ-24.23's exceptions, which are exactly two and are stated in sections 7 and 11 rather
    // than invented here. This is the section 7 one.
    let host = host().await;
    {
        let mut session = host.runtime.session();
        let refusal = fill_the_store(session.journal_mut().expect("a journal"));
        assert!(refusal.to_string().contains("full"), "{refusal}");
    }
    let mut client = cli(&host).await;
    let result = closed(&mut client, &host).await;
    assert_eq!(result.durability, Durability::Volatile);
}

// ---------------------------------------------------------------------------------------------
// The journal-fault and recovery seam
// ---------------------------------------------------------------------------------------------

#[test]
fn a_fault_fences_rich_work_and_recovery_writes_the_interval_down_before_it_clears() {
    let path = journal_path("fault-and-recovery");
    let mut journal = Journal::open(&path).expect("opens");
    journal.accept(&submission(5, 5)).expect("accepts");
    assert!(journal.health().condition().is_healthy());

    let failure = fill_the_store(&mut journal);
    assert!(failure.to_string().contains("full"), "{failure}");
    let condition = journal.health().condition();
    let fault = condition.fault().expect("the seam holds the fault");
    assert_eq!(fault.kind, FaultKind::Full);
    assert!(
        fault.durable_through > 0,
        "the mark is the last sequence this host really wrote"
    );
    // What is recorded of a fault names the result code the store answered with, because its
    // message names only the family of the failure.
    assert!(
        fault.detail.contains("result code 13"),
        "the fault says which failure it was: {}",
        fault.detail
    );
    let posture = journal.health().posture();
    assert!(!posture.admits(WorkClass::RichMutation));
    assert!(posture.admits(WorkClass::AuthorisedStop));
    assert!(posture.admits(WorkClass::NativeTerminal));

    // The gap is committed before the condition is cleared. A store that refuses the gap is a
    // store this host may not call recovered, because the record would then read as continuous
    // over an interval it knows it did not write.
    journal.release_size_cap().expect("releases the cap");
    rusqlite::Connection::open(&path)
        .expect("the same database")
        .execute_batch(
            "CREATE TRIGGER refuse_gap BEFORE INSERT ON journal_gaps
             BEGIN SELECT RAISE(ABORT, 'this store refused the gap'); END;",
        )
        .expect("the store will refuse the gap");
    assert!(journal.recover(TimestampMs::new(9_000)).is_err());
    assert!(!journal.health().condition().is_healthy());
    assert!(journal.recovery_gaps().expect("reads the gaps").is_empty());

    rusqlite::Connection::open(&path)
        .expect("the same database")
        .execute_batch("DROP TRIGGER refuse_gap;")
        .expect("the store will take the gap now");
    let gap = journal
        .recover(TimestampMs::new(9_100))
        .expect("recovers")
        .expect("a fault was open");
    assert_eq!(gap.kind, FaultKind::Full);
    assert_eq!(gap.recovered_at_ms.get(), 9_100);
    assert!(journal.health().condition().is_healthy());
    let recorded = journal.recovery_gaps().expect("reads the gaps");
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].durable_through, gap.durable_through);
    assert!(
        recorded[0].detail.contains("result code 13"),
        "and the gap that is kept says it too: {}",
        recorded[0].detail
    );
    // A second recovery has nothing to record.
    assert!(
        journal
            .recover(TimestampMs::new(9_200))
            .expect("recovers")
            .is_none()
    );
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

#[test]
fn the_mark_a_gap_starts_from_survives_receipt_collection() {
    // Collection removes events. A mark taken from what the journal still holds would go
    // backwards every time it ran, and a gap would then claim an interval that reached back
    // before work this host had certainly written.
    let path = journal_path("mark-survives-collection");
    let mut journal = Journal::open(&path).expect("opens");
    for action in 1..=3 {
        journal
            .accept(&submission(action, action))
            .expect("accepts");
    }
    // A record of an earlier boot needs no window guard, which is what lets a live journal
    // collect it at all: retention keeps a record of *this* boot while a window could still admit
    // its action.
    rusqlite::Connection::open(&path)
        .expect("the same database")
        .execute("UPDATE receipts SET created_boot = NULL", [])
        .expect("marks the records as an earlier boot's");
    let later = TimestampMs::new(kr_ipc::now_ms().get() + RETENTION_MS + 60_000);
    assert!(journal.prune(later).expect("prunes") > 0);
    assert_eq!(
        journal.event_high_water().expect("reads"),
        0,
        "collection took every event"
    );
    // Reopening over the collected store still starts the mark where the store got to.
    drop(journal);
    let mut journal = Journal::open(&path).expect("reopens");
    let failure = fill_the_store(&mut journal);
    assert!(failure.to_string().contains("full"), "{failure}");
    let condition = journal.health().condition();
    let fault = condition.fault().expect("a fault");
    assert!(
        fault.durable_through >= 3,
        "the mark is what the store allocated, not what it still holds: {}",
        fault.durable_through
    );
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

#[test]
fn a_stored_value_this_build_cannot_read_leaves_the_store_faulted() {
    // Section 24: a lost or corrupt journal produces an explicit incomplete archive rather than
    // an invented success. A write that happens to succeed says nothing about a row this build
    // could not decode, and neither does a structural check: nothing here repairs such a row, so
    // the fault stays rather than being cleared over a reader that still cannot read it.
    let path = journal_path("corrupt-stays-faulted");
    let mut journal = Journal::open(&path).expect("opens");
    journal.accept(&submission(1, 1)).expect("accepts");
    rusqlite::Connection::open(&path)
        .expect("the same database")
        .execute(
            "UPDATE outbox SET stream = 'a stream no build writes' WHERE cursor = 1",
            [],
        )
        .expect("writes an undecodable row");
    let refused = journal.outbox_after(0, 64);
    assert!(refused.is_err(), "the row cannot be decoded");
    assert_eq!(
        journal.health().condition().fault().map(|fault| fault.kind),
        Some(FaultKind::Corrupt)
    );

    // The store's pages are sound - what this build cannot read is a value rather than a page -
    // and recovery still refuses, because a sound page says nothing about an unreadable value.
    assert!(
        journal
            .recover(TimestampMs::new(7_000))
            .expect("recovery answers")
            .is_none(),
        "a value this build cannot read is not recovered from"
    );
    assert_eq!(
        journal.health().condition().fault().map(|fault| fault.kind),
        Some(FaultKind::Corrupt)
    );
    assert!(journal.recovery_gaps().expect("reads the gaps").is_empty());
    assert!(
        !journal.health().posture().admits(WorkClass::RichMutation),
        "rich work stays fenced while the store holds a value nothing can read"
    );
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

#[test]
fn a_boundary_this_host_cannot_publish_stops_the_eviction_it_describes() {
    // A full disk can refuse the boundary write and still allow the deletions after it. A spool
    // that deleted its segments over an unpublished boundary would come back from a restart with
    // no record of where its output had reached, so nothing is deleted until it is published.
    let directory =
        std::env::temp_dir().join(format!("kr-persist-unwritable-{}", kr_ipc::new_uuid()));
    let mut history =
        kr_worker::history::OutputHistory::with_spool(4, &directory, SpoolLayout::new(8, 1 << 20))
            .expect("a spool");
    for _ in 0..4 {
        history.append(&[b'x'; 8]).expect("append output");
    }
    let retained = history.oldest_retained_cursor();
    // A directory whose boundary cannot be written: a directory of that name is in the way.
    std::fs::create_dir(directory.join("boundary")).expect("blocks the boundary file");
    let taken = history.apply_retention(
        OutputRetention::new(std::time::Duration::from_secs(7 * 24 * 60 * 60), 1 << 30, 0),
        32,
        kr_ipc::now_ms(),
        true,
    );
    assert!(
        taken.is_empty(),
        "nothing is deleted while the boundary is unpublished"
    );
    assert!(
        history
            .left_behind()
            .is_some_and(|why| why.contains("boundary")),
        "and the pass says why it removed nothing: {:?}",
        history.left_behind()
    );
    assert_eq!(history.oldest_retained_cursor(), retained);
    assert_eq!(
        history.page(0, 64).expect("a page").bytes.len(),
        28,
        "the retained output is still there"
    );
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn a_recovery_gap_survives_reopening_the_journal() {
    let path = journal_path("gap-survives");
    {
        let mut journal = Journal::open(&path).expect("opens");
        fill_the_store(&mut journal);
        journal.release_size_cap().expect("releases the cap");
        journal.recover(TimestampMs::new(5_000)).expect("recovers");
    }
    let journal = Journal::open(&path).expect("reopens");
    let gaps = journal.recovery_gaps().expect("reads the gaps");
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0].kind, FaultKind::Full);
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

// ---------------------------------------------------------------------------------------------
// A journal opened while the process that held it is still letting go
// ---------------------------------------------------------------------------------------------

#[cfg(windows)]
use kr_flush::release::held_index;

/// A journal with one receipt in it, closed again, and the path of its index file.
#[cfg(windows)]
fn a_closed_journal(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let path = journal_path(name);
    {
        let mut journal = Journal::open(&path).expect("opens");
        journal.accept(&submission(5, 5)).expect("accepts");
    }
    let mut index = path.clone().into_os_string();
    index.push("-shm");
    (path, std::path::PathBuf::from(index))
}

/// A process that is ending has released its locks on a journal's index and not yet its mapping
/// of it. Every way of opening a journal opens it at once then, and the journal holds what that
/// process committed.
#[cfg(windows)]
#[test]
fn every_way_of_opening_a_journal_goes_on_while_the_previous_holders_mapping_of_its_index_stands() {
    use std::path::Path;

    let (path, index) = a_closed_journal("previous-holder-lets-go");
    type Opener = fn(&Path) -> kr_worker::Result<()>;

    let openers: [(&str, Opener); 4] = [
        ("open", |path| Journal::open(path).map(drop)),
        ("open_existing", |path| {
            Journal::open_existing(path).map(drop)
        }),
        ("open_read_only", |path| {
            Journal::open_read_only(path).map(drop)
        }),
        ("recorded_schema_version", |path| {
            Journal::recorded_schema_version(path).map(drop)
        }),
    ];
    for (name, open) in openers {
        let held = held_index::HeldIndex::on(&index);
        open(&path).unwrap_or_else(|error| {
            panic!("{name}: the open goes on while the index is held: {error}")
        });
        let reader = Journal::open_read_only(&path).unwrap_or_else(|error| {
            panic!("{name}: the journal reads while the index is held: {error}")
        });
        let receipt = reader
            .read(actor(), kr_worker::journal::action_id_from([5; 16]))
            .unwrap_or_else(|error| panic!("{name}: the receipt reads: {error}"))
            .unwrap_or_else(|| {
                panic!("{name}: the receipt the previous holder committed is there")
            });
        assert_eq!(receipt.state, ReceiptState::Accepted, "{name}");
        drop(reader);
        drop(held);
    }
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

/// A previous holder that is slow to let go of its mapping does not keep the next one from
/// writing: a journal takes a write while the index is held, and reads it once the hold is let go
/// of, with what the previous holder committed.
#[cfg(windows)]
#[test]
fn a_journal_takes_a_write_while_the_previous_holders_mapping_of_its_index_stands() {
    let (path, index) = a_closed_journal("previous-holder-stays");
    let held = held_index::HeldIndex::on(&index);
    {
        let mut journal = Journal::open(&path).expect("the open goes on while the index is held");
        journal
            .accept(&submission(6, 6))
            .expect("accepts while the index is held");
    }
    drop(held);
    let reader = Journal::open_read_only(&path).expect("opens read-only");
    for action in [5, 6] {
        let receipt = reader
            .read(actor(), kr_worker::journal::action_id_from([action; 16]))
            .expect("reads")
            .unwrap_or_else(|| panic!("the receipt of action {action} is there"));
        assert_eq!(receipt.state, ReceiptState::Accepted, "action {action}");
    }
    drop(reader);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

/// A process that ends without closing its journal cleanly leaves what it committed in the
/// journal's write-ahead log, which no checkpoint has moved into the journal's own file, and
/// leaves the log's index behind. The next process opens the journal and reads every receipt from
/// that log, while the previous holder's mapping of the index stands where a system keeps it
/// beyond the holder's locks, and the journal is whole once the hold is let go of.
///
/// It runs on every platform. Where SQLite cannot truncate a mapped index it clears the index's
/// first bytes and recovers the log from its frames, and a recovery that lost a committed frame
/// fails the reads here. That path is met on Windows, where the held mapping is made by
/// `held_index` and so is run by the landing workflow's windows job with the rest of this suite;
/// elsewhere nothing maps an index without a lock, and the open takes the ordinary path: it finds
/// a log with no live holder and recovers it.
#[test]
fn a_journal_reads_every_receipt_its_previous_holder_left_in_its_log_while_the_index_is_held() {
    use rusqlite::config::DbConfig;

    let path = journal_path("previous-holder-leaves-its-log");
    let beside = |suffix: &str| {
        let mut name = path.clone().into_os_string();
        name.push(suffix);
        std::path::PathBuf::from(name)
    };
    let (log, index) = (beside("-wal"), beside("-shm"));
    let every_receipt = |journal: &Journal, when: &str| {
        for action in 1..=3_u8 {
            let receipt = journal
                .read(actor(), kr_worker::journal::action_id_from([action; 16]))
                .unwrap_or_else(|error| panic!("{when}: the receipt of action {action}: {error}"))
                .unwrap_or_else(|| panic!("{when}: the receipt of action {action} is there"));
            assert_eq!(
                receipt.state,
                ReceiptState::Accepted,
                "{when}: action {action}"
            );
        }
    };

    // The previous holder takes three receipts while a second connection, which has read once,
    // holds the store open, so that closing the journal checkpoints nothing. The second
    // connection then closes without a checkpoint, as a process that was ended would leave it.
    {
        let mut journal = Journal::open(&path).expect("opens");
        let holder = rusqlite::Connection::open(&path).expect("a second connection");
        holder
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .expect("reads once");
        for action in 1..=3_u8 {
            journal
                .accept(&submission(action, action))
                .expect("accepts");
        }
        drop(journal);
        holder
            .set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
            .expect("closes without a checkpoint");
        drop(holder);
    }
    assert!(
        std::fs::metadata(&log).expect("the log is left").len() > 32,
        "the log holds the committed frames, past its 32-byte header"
    );
    assert!(index.exists(), "the previous holder's index is left");
    // The journal's own file holds none of them: not even its tables, which were made in the log.
    let file_alone = beside("-file-alone");
    std::fs::copy(&path, &file_alone).expect("copies the journal's file alone");
    let objects: i64 = rusqlite::Connection::open(&file_alone)
        .expect("opens the copy")
        .query_row("SELECT COUNT(*) FROM sqlite_master", [], |row| row.get(0))
        .expect("reads the copy");
    assert_eq!(objects, 0, "every row the journal holds is in its log");

    #[cfg(windows)]
    let held = held_index::HeldIndex::on(&index);
    {
        let next = Journal::open(&path).expect("the next holder opens at once");
        every_receipt(&next, "the next holder");
        let reader = Journal::open_read_only(&path).expect("a reader opens at once");
        every_receipt(&reader, "a reader");
    }
    #[cfg(windows)]
    drop(held);

    let whole = Journal::open(&path).expect("opens once the hold is let go of");
    every_receipt(&whole, "after the hold");
    drop(whole);
    let check: String =
        rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("opens to check")
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .expect("checks");
    assert_eq!(check, "ok");
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-24.30: forward-only migration, one current schema, an explicit importer
// ---------------------------------------------------------------------------------------------

#[test]
fn a_version_one_journal_is_refused_in_place_and_names_the_importer() {
    // KR-REQ-24.30. Version 1 is older than the ladder, so no host brings it forward on its own:
    // it is refused by name, with the command that imports it, rather than read in its old shape
    // or migrated behind the person's back.
    let path = journal_path("version-one-refused");
    write_version_one_fixture(&path);
    let error = Journal::open(&path).expect_err("a version 1 journal is not opened in place");
    assert!(
        error.to_string().contains(migration::IMPORTER),
        "the refusal names the importer: {error}"
    );
    assert!(migration::IMPORTER.contains("kr host import-journals"));
    assert_eq!(
        Journal::recorded_schema_version(&path).expect("reads the version"),
        1,
        "the refusal changed nothing"
    );
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

#[test]
fn a_version_two_journal_is_brought_forward_in_place_and_keeps_its_rows() {
    // The control: version 2 is inside the ladder, so opening it brings it forward through every
    // later step, each one transaction, and keeps what it held.
    let path = journal_path("version-two-migrates");
    write_version_two_fixture(&path);
    let journal = Journal::open(&path).expect("migrates and opens");
    assert_eq!(
        journal.schema_version().expect("a version"),
        migration::CURRENT
    );
    let receipt = journal
        .read(actor(), kr_worker::journal::action_id_from([7; 16]))
        .expect("reads")
        .expect("the earlier build's receipt survived");
    assert_eq!(receipt.state, ReceiptState::Accepted);
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

/// The summary a worker of an earlier build wrote of a session whose root shell is `root`.
fn summary_with_root(
    session_id: SessionId,
    root: Option<kr_protocol::identity::ProcessStartIdentity>,
) -> kr_protocol::session::SessionSummary {
    kr_protocol::session::SessionSummary {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id: kr_protocol::ids::EnvironmentId::new(kr_ipc::new_uuid()),
        display_number: DisplayNumber::new(1),
        state: kr_protocol::session::SessionState::Live,
        shell_mode: ShellMode::NativeCompat,
        shell_path: "/bin/sh".to_owned(),
        cwd: "/".to_owned(),
        worker_profile: WorkerProfile::HeadlessUser,
        desktop: DesktopBinding::none(),
        created_at_ms: kr_ipc::now_ms(),
        dimensions: Dimensions::new(80, 24),
        attachment_count: U64::new(0),
        application_state: Nullable::null(),
        root_process: Nullable(root),
        closure: Nullable::null(),
        environment_sources: None,
        root: None,
        application: None,
    }
}

/// The journal of a session whose root is a command holds the session's summary in the form a
/// release that does not know the marker reads, and the marker in a row of its own, which this
/// build reads back into the summary.
#[test]
fn a_command_sessions_marker_is_kept_apart_from_the_summary_an_earlier_release_reads() {
    let path = journal_path("command-root");
    let session_id = fixture_session();
    let mut summary = summary_with_root(session_id, None);
    summary.root = Some(kr_protocol::session::SessionRoot::Command);
    {
        let mut journal = Journal::open(&path).expect("opens");
        journal.record_session(&summary).expect("records");
        assert_eq!(
            journal.read_session(session_id).expect("reads"),
            Some(summary.clone()),
            "this build reads the marker back"
        );
    }
    // What the row of the summary holds is the summary without the marker, which an earlier
    // release's reader, refusing a member it does not know, accepts.
    let connection = rusqlite::Connection::open(&path).expect("opens the journal");
    let stored: Vec<u8> = connection
        .query_row("SELECT summary FROM session", [], |row| row.get(0))
        .expect("the summary row");
    let mut without_marker = summary.clone();
    without_marker.root = None;
    assert_eq!(
        stored,
        kr_cbor::to_canonical_vec(&without_marker).expect("encodes the summary"),
        "the summary row is byte for byte the summary of a session whose root is a shell"
    );
    // The database stays open until the connection is closed, and a directory that holds an open
    // database cannot be removed on Windows, so the removal comes after it and says if it fails.
    connection.close().expect("closes the journal");
    std::fs::remove_dir_all(path.parent().expect("a parent"))
        .expect("removes the journal's directory");
}

/// The journal of a session with a foreground application holds the session's summary in the form
/// a release that does not know the application reads, and the application in a row of its own,
/// which this build reads back into the summary. The row goes when the application does.
#[test]
fn an_applications_name_is_kept_apart_from_the_summary_an_earlier_release_reads() {
    let path = journal_path("application");
    let session_id = fixture_session();
    let mut summary = summary_with_root(session_id, None);
    summary.application = Some("Claude Code".to_owned());
    let mut journal = Journal::open(&path).expect("opens");
    journal.record_session(&summary).expect("records");
    assert_eq!(
        journal.read_session(session_id).expect("reads"),
        Some(summary.clone()),
        "this build reads the application back"
    );

    // The summary row is byte for byte the summary of a session with no application.
    let connection = rusqlite::Connection::open(&path).expect("opens the journal");
    let stored = |connection: &rusqlite::Connection| -> Vec<u8> {
        connection
            .query_row("SELECT summary FROM session", [], |row| row.get(0))
            .expect("the summary row")
    };
    let mut without = summary.clone();
    without.application = None;
    assert_eq!(
        stored(&connection),
        kr_cbor::to_canonical_vec(&without).expect("encodes the summary"),
        "an earlier release's reader, refusing a member it does not know, reads the summary row"
    );

    // The foreground returns to the prompt: the application is cleared, and its row with it.
    journal.record_session(&without).expect("records again");
    assert_eq!(
        journal.read_session(session_id).expect("reads"),
        Some(without.clone()),
        "a session with no application is read as one"
    );
    let rows: i64 = connection
        .query_row("SELECT COUNT(*) FROM session_application", [], |row| {
            row.get(0)
        })
        .expect("counts");
    assert_eq!(rows, 0, "the application's row went with the application");

    // A journal an earlier build of this version wrote has no such table, and its session is read
    // as one with no application.
    connection
        .execute_batch("DROP TABLE session_application")
        .expect("drops the table");
    assert_eq!(
        journal.read_session(session_id).expect("reads"),
        Some(without),
        "a journal with no table reads its session as having no application"
    );
    drop(journal);
    connection.close().expect("closes the journal");
    std::fs::remove_dir_all(path.parent().expect("a parent"))
        .expect("removes the journal's directory");
}

/// Makes a current journal into the one a worker of the build before wrote: no record of what the
/// session owns, and the version before.
fn as_version_six(path: &std::path::Path) {
    let connection = rusqlite::Connection::open(path).expect("opens the journal");
    connection
        .execute_batch("DROP TABLE owned_processes; UPDATE schema_version SET version = 6;")
        .expect("steps it back");
}

#[test]
fn a_version_six_journal_gains_the_record_of_its_processes_seeded_with_its_root_shell() {
    // The step makes the table, and seeds it from the root shell the session's summary named. The
    // seeded row holds no boot, because a start value read by an earlier build cannot be tied to
    // one, and says so: a control daemon reads it for the receipt and signals nothing on its
    // strength. A journal whose summary names no root gets the table and no row.
    let root = kr_protocol::identity::ProcessStartIdentity::new(
        4242,
        kr_protocol::identity::ProcessStartSource::LinuxProcStat,
        7,
    );
    for (name, summary_root) in [("named", Some(root.clone())), ("unnamed", None)] {
        let path = journal_path(&format!("version-six-{name}"));
        let session_id = fixture_session();
        {
            let mut journal = Journal::open(&path).expect("opens");
            journal
                .record_session(&summary_with_root(session_id, summary_root.clone()))
                .expect("records the summary");
        }
        as_version_six(&path);
        let journal = Journal::open(&path).expect("steps it forward");
        assert_eq!(
            journal.schema_version().expect("a version"),
            migration::CURRENT
        );
        let read = journal.read_owned(session_id).expect("reads the record");
        match summary_root {
            Some(root) => {
                let record = read.expect("the step seeded the root shell");
                assert_eq!(record.root, root);
                assert_eq!(record.processes, vec![root]);
                assert_eq!(record.boot, None, "a seeded row is tied to no boot");
                assert!(!record.limits.is_empty(), "and says what it does not know");
            }
            None => assert_eq!(read, None, "no root was named, so none is invented"),
        }
        drop(journal);
        std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
    }
}

/// Makes a current journal into the one a worker of the build before wrote: the version before.
fn as_version_seven(path: &std::path::Path) {
    let connection = rusqlite::Connection::open(path).expect("opens the journal");
    connection
        .execute_batch("UPDATE schema_version SET version = 7;")
        .expect("steps it back");
}

#[test]
fn a_version_seven_journal_keeps_its_record_of_processes_and_names_no_server() {
    // The record a build wrote before servers were named reads as it did, with none.
    let path = journal_path("version-seven");
    let session_id = fixture_session();
    let identity = |pid: u64| {
        kr_protocol::identity::ProcessStartIdentity::new(
            pid,
            kr_protocol::identity::ProcessStartSource::MacosProcBsdInfo,
            pid * 3,
        )
    };
    let record = kr_worker::ownership::OwnedRecord {
        boot: kr_ipc::identity::boot_identity().ok(),
        root: identity(10),
        processes: vec![identity(10), identity(11)],
        cgroup: None,
        boundary: "the terminal's process group".to_owned(),
        limits: Vec::new(),
        backends: Vec::new(),
    };
    {
        let mut journal = Journal::open(&path).expect("opens");
        journal.record_owned(session_id, &record).expect("records");
    }
    as_version_seven(&path);
    let journal = Journal::open(&path).expect("steps it forward");
    assert_eq!(
        journal.schema_version().expect("a version"),
        migration::CURRENT
    );
    assert_eq!(
        journal.read_owned(session_id).expect("reads the record"),
        Some(record)
    );
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

#[test]
fn a_record_the_journal_refused_is_written_once_it_answers_without_another_observation() {
    // The record of what a session owns is what a crash's cleanup acts on, so a write the journal
    // refused is not left until the session is next observed, which for an idle session is the
    // sweep. Another connection holds the journal's write lock until the writer has been refused,
    // then lets go, and nothing is submitted after that.
    let path = journal_path("owned-refused");
    let session_id = fixture_session();
    let journal = Journal::open(&path).expect("opens");
    let writer = kr_worker::owned_writer::OwnedWriter::start(
        path.clone(),
        session_id,
        None,
        std::sync::Arc::clone(journal.health()),
    )
    .expect("starts the writer");
    let holder = rusqlite::Connection::open(&path).expect("opens a second connection");
    holder
        .execute_batch("BEGIN IMMEDIATE")
        .expect("takes the write lock");
    let identity = |pid: u64| {
        kr_protocol::identity::ProcessStartIdentity::new(
            pid,
            kr_protocol::identity::ProcessStartSource::MacosProcBsdInfo,
            pid * 3,
        )
    };
    let record = kr_worker::ownership::OwnedRecord {
        boot: None,
        root: identity(10),
        processes: vec![identity(10), identity(11)],
        cgroup: None,
        boundary: "the terminal's process group".to_owned(),
        limits: Vec::new(),
        backends: Vec::new(),
    };
    writer.submit(record.clone());
    let started = std::time::Instant::now();
    while !writer.last_write_failed() {
        assert!(
            started.elapsed() < LIVENESS_DEADLINE,
            "waited {LIVENESS_DEADLINE:?} for the journal to refuse the write"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(
        journal.health().is_healthy(),
        "a journal that is busy is not one that is lost"
    );
    holder.execute_batch("COMMIT").expect("lets go");
    let released = std::time::Instant::now();
    while journal.read_owned(session_id).expect("reads") != Some(record.clone()) {
        assert!(
            released.elapsed() < LIVENESS_DEADLINE,
            "waited {LIVENESS_DEADLINE:?} for the refused record to be written"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    drop(writer);
    drop(holder);
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

#[test]
fn what_a_worker_records_of_its_processes_is_read_back_whole() {
    let path = journal_path("owned-round-trip");
    let session_id = fixture_session();
    let mut journal = Journal::open(&path).expect("opens");
    let identity = |pid: u64| {
        kr_protocol::identity::ProcessStartIdentity::new(
            pid,
            kr_protocol::identity::ProcessStartSource::MacosProcBsdInfo,
            pid * 3,
        )
    };
    let record = kr_worker::ownership::OwnedRecord {
        boot: kr_ipc::identity::boot_identity().ok(),
        root: identity(10),
        processes: vec![identity(10), identity(11)],
        cgroup: Some("/user.slice/kr-worker-x.service".to_owned()),
        boundary: "the terminal's process group".to_owned(),
        limits: vec!["a limit".to_owned()],
        backends: vec![identity(11)],
    };
    journal.record_owned(session_id, &record).expect("records");
    let newer = kr_worker::ownership::OwnedRecord {
        processes: vec![identity(10)],
        backends: Vec::new(),
        ..record.clone()
    };
    journal.record_owned(session_id, &newer).expect("replaces");
    assert_eq!(
        journal.read_owned(session_id).expect("reads"),
        Some(newer),
        "the latest record replaces the one before it"
    );
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

#[test]
fn the_importer_brings_a_version_one_journal_to_the_current_version_once() {
    // KR-REQ-24.30's explicit importer, for both shapes a build recording version 1 wrote: the
    // receipt table alone, and the receipt table with results and a closure. One import, one
    // transaction, the current version at the end, every row kept; a second run finds nothing to
    // import.
    use kr_worker::persistence::import::{Imported, import_journal};
    for with_results in [false, true] {
        let path = journal_path("version-one-imported");
        write_version_one_fixture(&path);
        if with_results {
            add_version_one_results_and_closure(&path);
        }
        // An error this build names is kept, and read back as this build reads it.
        rusqlite::Connection::open(&path)
            .expect("opens the fixture")
            .execute(
                "UPDATE receipts SET error_code = ?1, error_message = 'it was refused'",
                [ErrorCode::PermissionDenied.as_str()],
            )
            .expect("records an error");
        assert_eq!(
            import_journal(&path).expect("imports"),
            Imported::Imported {
                from: 1,
                to: migration::CURRENT,
                receipts: 1,
            }
        );
        let journal = Journal::open_existing(&path).expect("a current journal");
        assert_eq!(
            journal.schema_version().expect("a version"),
            migration::CURRENT
        );
        let mut tables = journal.table_names().expect("reads the schema");
        tables.retain(|name| !name.starts_with("sqlite_"));
        tables.sort();
        let mut current: Vec<String> = migration::tables_at(migration::CURRENT)
            .iter()
            .map(|name| (*name).to_owned())
            .collect();
        // The tables the version's list leaves out because journals of the version are read with
        // or without them.
        current.push("session_root".to_owned());
        current.push("session_application".to_owned());
        current.sort();
        assert_eq!(
            tables, current,
            "the imported journal is the current schema"
        );
        let receipt = journal
            .read(actor(), kr_worker::journal::action_id_from([7; 16]))
            .expect("reads")
            .expect("the receipt survived");
        assert_eq!(receipt.state, ReceiptState::Accepted);
        assert_eq!(
            receipt.error.as_ref().map(|error| error.code),
            Some(ErrorCode::PermissionDenied),
            "its error came with it"
        );
        if with_results {
            assert_eq!(
                journal
                    .read_result(&actor(), kr_worker::journal::action_id_from([7; 16]))
                    .expect("reads")
                    .as_deref(),
                Some([0xf6_u8].as_slice()),
                "the result survived"
            );
            assert!(
                journal
                    .read_closure(fixture_session())
                    .expect("reads")
                    .is_some(),
                "the closure survived"
            );
        }
        drop(journal);
        assert_eq!(
            import_journal(&path).expect("answers"),
            Imported::NothingToImport {
                version: migration::CURRENT
            },
            "an imported journal is never read in its old shape again"
        );
        std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
    }
}

#[test]
fn a_journal_the_importer_cannot_read_is_refused_by_name_and_left_as_it_was() {
    // "Refuses what it cannot read by name": a version it does not read, an object no version 1
    // build made, and a row the current build cannot decode are each named, and the file is left
    // exactly as it was, because the refusal comes before anything is committed.
    use kr_worker::persistence::import::import_journal;
    let refused = |name: &str, spoil: &dyn Fn(&rusqlite::Connection), named: &str| {
        let path = journal_path(name);
        write_version_one_fixture(&path);
        add_version_one_results_and_closure(&path);
        spoil(&rusqlite::Connection::open(&path).expect("opens the fixture"));
        let before = std::fs::read(&path).expect("reads the fixture");
        let error = import_journal(&path).expect_err("refused");
        assert!(
            error.to_string().contains(named),
            "the refusal names {named}: {error}"
        );
        assert_eq!(
            std::fs::read(&path).expect("reads the store again"),
            before,
            "a refused import leaves the file as it was"
        );
        std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
    };
    refused(
        "import-version-zero",
        &|connection| {
            connection
                .execute("UPDATE schema_version SET version = 0", [])
                .expect("records version 0");
        },
        "version 0",
    );
    refused(
        "import-unknown-table",
        &|connection| {
            connection
                .execute_batch("CREATE TABLE notes (body TEXT);")
                .expect("adds a table no build made");
        },
        "notes",
    );
    refused(
        "import-unreadable-closure",
        &|connection| {
            connection
                .execute("UPDATE closure SET record = x'ff00'", [])
                .expect("spoils the closure record");
        },
        "closure",
    );
    // Every field a receipt keeps is read as the running host reads it, the error included. The
    // host refuses an error code that is not spelt as a code word at all (capital letters, digits
    // and underscores), so the importer does too.
    refused(
        "import-error-code-not-spelt-as-a-code",
        &|connection| {
            connection
                .execute(
                    "UPDATE receipts SET error_code = 'not a code', error_message = 'it failed'",
                    [],
                )
                .expect("records text that is not spelt as an error code");
        },
        "error code",
    );
}

#[test]
fn a_receipt_under_a_code_word_no_build_here_defines_is_imported_and_reads_as_not_known() {
    // The importer reads every receipt as the running host does, and the host reads a code word
    // that is spelt as a code but that no build here defines as an outcome that is not known,
    // never as a refusal. So the receipt is imported, it keeps its word and its message in the
    // journal, and it reads back as `OUTCOME_UNKNOWN` with the word named.
    use kr_worker::persistence::import::{Imported, import_journal};
    const WORD: &str = "A_CODE_FROM_A_LATER_BUILD";
    let path = journal_path("import-later-error-code");
    write_version_one_fixture(&path);
    rusqlite::Connection::open(&path)
        .expect("opens the fixture")
        .execute(
            "UPDATE receipts SET error_code = ?1, error_message = 'the worker restarted'",
            [WORD],
        )
        .expect("records a word no build here defines");
    assert_eq!(
        import_journal(&path).expect("imports"),
        Imported::Imported {
            from: 1,
            to: migration::CURRENT,
            receipts: 1,
        }
    );
    let kept: (Option<String>, Option<String>) = rusqlite::Connection::open(&path)
        .expect("opens the imported journal")
        .query_row(
            "SELECT error_code, error_message FROM receipts",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("reads the stored columns");
    assert_eq!(
        kept,
        (
            Some(WORD.to_owned()),
            Some("the worker restarted".to_owned())
        ),
        "the import keeps the word and the message as they were"
    );
    let journal = Journal::open_existing(&path).expect("a current journal");
    let error = journal
        .read(actor(), kr_worker::journal::action_id_from([7; 16]))
        .expect("reads")
        .expect("the receipt survived")
        .error
        .0
        .expect("its error came with it");
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    assert!(
        error.message.contains(WORD),
        "the message names the word: {}",
        error.message
    );
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

#[test]
fn an_import_that_fails_after_its_changes_leaves_the_journal_as_it_was() {
    // Every refusal above comes before the import changes anything. This one comes after all of
    // it - the columns added, the current objects made, the privacy record written, the version
    // set - and before the commit, and it goes back with the transaction: the file is the version 1
    // journal it was, byte for byte, and the next import brings it forward.
    use kr_worker::persistence::import::{
        Imported, import_journal, stop_the_next_import_before_its_commit,
    };
    for with_results in [false, true] {
        let path = journal_path("import-stopped");
        write_version_one_fixture(&path);
        if with_results {
            add_version_one_results_and_closure(&path);
        }
        let before = std::fs::read(&path).expect("reads the fixture");
        let statements = schema_statements(&path);
        stop_the_next_import_before_its_commit();
        import_journal(&path).expect_err("the import stops before its commit");
        assert_eq!(
            std::fs::read(&path).expect("reads the store again"),
            before,
            "the file is as it was"
        );
        assert_eq!(schema_statements(&path), statements);
        assert_eq!(
            Journal::recorded_schema_version(&path).expect("reads the version"),
            1
        );
        assert_eq!(
            import_journal(&path).expect("imports"),
            Imported::Imported {
                from: 1,
                to: migration::CURRENT,
                receipts: 1,
            }
        );
        std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
    }
}

/// Every object a store holds, with the statement that made it.
fn schema_statements(path: &std::path::Path) -> Vec<(String, String, Option<String>)> {
    let connection = rusqlite::Connection::open(path).expect("opens the store");
    let mut statement = connection
        .prepare("SELECT type, name, sql FROM sqlite_master ORDER BY type, name")
        .expect("reads the schema");
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("reads the schema")
        .collect::<rusqlite::Result<_>>()
        .expect("reads the schema")
}

#[test]
fn a_journal_whose_statements_no_version_one_build_ran_is_refused_and_left_as_it_was() {
    // The two shapes are the statements two builds ran, and a table with a constraint neither
    // made, or an index on another column, is not one of them: the constraint would come forward
    // into the current schema and refuse actions the host takes. Each is refused naming the
    // object, before anything is changed.
    use kr_worker::persistence::import::import_journal;
    let unique = VERSION_ONE_RECEIPTS.replace(
        "PRIMARY KEY (actor_id, action_id)",
        "PRIMARY KEY (actor_id, action_id), UNIQUE (payload_digest)",
    );
    let checked = VERSION_ONE_RECEIPTS.replace(
        "revision             INTEGER NOT NULL,",
        "revision             INTEGER NOT NULL CHECK (revision >= 0),",
    );
    let elsewhere = VERSION_ONE_INDEX.replace("(created_at_ms)", "(updated_at_ms)");
    for (name, receipts, index, named) in [
        (
            "import-unique-digest",
            unique.as_str(),
            VERSION_ONE_INDEX,
            "receipts",
        ),
        (
            "import-checked-revision",
            checked.as_str(),
            VERSION_ONE_INDEX,
            "receipts",
        ),
        (
            "import-index-elsewhere",
            VERSION_ONE_RECEIPTS,
            elsewhere.as_str(),
            "receipts_created_at",
        ),
    ] {
        let path = journal_path(name);
        write_version_one_fixture_as(&path, receipts, index);
        let before = std::fs::read(&path).expect("reads the fixture");
        let error = import_journal(&path).expect_err("refused");
        assert!(
            error.to_string().contains(named),
            "{name}: the refusal names {named}: {error}"
        );
        assert_eq!(
            std::fs::read(&path).expect("reads the store again"),
            before,
            "{name}: a refused import leaves the file as it was"
        );
        std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
    }
}

/// The session the version 1 fixture's closure belongs to.
fn fixture_session() -> SessionId {
    SessionId::new(Uuid::from_bytes([9; 16]))
}

/// Adds what the second build recording version 1 made beside the receipts: a result for the
/// fixture's receipt and a closure record.
fn add_version_one_results_and_closure(path: &std::path::Path) {
    let closure = kr_protocol::session::ClosureRecord {
        session_id: fixture_session(),
        session_epoch: SessionEpoch::V1,
        reason: kr_protocol::session::ClosureReason::CloseRequested,
        root_exit_code: Nullable::null(),
        root_signal: Nullable::null(),
        terminated: Vec::new(),
        surviving: Vec::new(),
        ownership_coverage: kr_protocol::session::OwnershipCoverage::Incomplete,
        durability: Durability::Durable,
        closed_at_ms: TimestampMs::new(2_000),
    };
    let connection = rusqlite::Connection::open(path).expect("opens the fixture");
    connection
        .execute_batch(
            "CREATE TABLE results (
                 actor_id  TEXT NOT NULL,
                 action_id BLOB NOT NULL,
                 result    BLOB NOT NULL,
                 PRIMARY KEY (actor_id, action_id)
             );
             CREATE TABLE closure (
                 session_id BLOB PRIMARY KEY,
                 record     BLOB NOT NULL
             );",
        )
        .expect("the second version 1 shape");
    connection
        .execute(
            "INSERT INTO results (actor_id, action_id, result) VALUES (?1, ?2, x'f6')",
            rusqlite::params![
                "test:persistence",
                Uuid::from_bytes([7; 16]).as_bytes().as_slice()
            ],
        )
        .expect("the earlier build's result");
    connection
        .execute(
            "INSERT INTO closure (session_id, record) VALUES (?1, ?2)",
            rusqlite::params![
                fixture_session().get().as_bytes().as_slice(),
                kr_cbor::to_canonical_vec(&closure).expect("encodes the closure"),
            ],
        )
        .expect("the earlier build's closure");
}

/// Writes the journal the first build recording version 2 wrote, with one receipt.
fn write_version_two_fixture(path: &std::path::Path) {
    let connection = rusqlite::Connection::open(path).expect("creates the fixture");
    connection
        .execute_batch(
            "CREATE TABLE schema_version (version INTEGER NOT NULL);
             CREATE TABLE receipts (
                 actor_id             TEXT    NOT NULL,
                 action_id            BLOB    NOT NULL,
                 method               TEXT    NOT NULL,
                 method_version       INTEGER NOT NULL,
                 revision             INTEGER NOT NULL,
                 state                TEXT    NOT NULL,
                 reason               TEXT,
                 payload_digest       BLOB    NOT NULL,
                 intent               BLOB    NOT NULL,
                 accepted_deadline_ms INTEGER,
                 error_code           TEXT,
                 error_message        TEXT,
                 created_at_ms        INTEGER NOT NULL,
                 updated_at_ms        INTEGER NOT NULL,
                 PRIMARY KEY (actor_id, action_id)
             );
             CREATE INDEX receipts_created_at ON receipts (created_at_ms);
             CREATE TABLE results (
                 actor_id  TEXT NOT NULL,
                 action_id BLOB NOT NULL,
                 result    BLOB NOT NULL,
                 PRIMARY KEY (actor_id, action_id),
                 FOREIGN KEY (actor_id, action_id)
                     REFERENCES receipts (actor_id, action_id) ON DELETE CASCADE
             );
             CREATE TABLE receipt_events (
                 sequence       INTEGER PRIMARY KEY AUTOINCREMENT,
                 actor_id       TEXT    NOT NULL,
                 action_id      BLOB    NOT NULL,
                 revision       INTEGER NOT NULL,
                 state          TEXT    NOT NULL,
                 recorded_at_ms INTEGER NOT NULL,
                 FOREIGN KEY (actor_id, action_id)
                     REFERENCES receipts (actor_id, action_id) ON DELETE CASCADE
             );
             CREATE TABLE closure (
                 session_id BLOB PRIMARY KEY,
                 record     BLOB NOT NULL
             );
             INSERT INTO schema_version (version) VALUES (2);",
        )
        .expect("the version 2 schema");
    connection
        .execute(
            "INSERT INTO receipts (
                 actor_id, action_id, method, method_version, revision, state,
                 payload_digest, intent, accepted_deadline_ms, created_at_ms, updated_at_ms
             ) VALUES (?1, ?2, ?3, 1, 1, 'accepted', ?4, x'a0', 10000, 1000, 1000)",
            rusqlite::params![
                "test:persistence",
                Uuid::from_bytes([7; 16]).as_bytes().as_slice(),
                Method::SessionClose.as_str(),
                [7_u8; 32].as_slice(),
            ],
        )
        .expect("the earlier build's receipt");
}

#[test]
fn a_database_a_newer_build_wrote_is_refused_rather_than_read() {
    let path = journal_path("migration-future");
    write_version_one_fixture(&path);
    let connection = rusqlite::Connection::open(&path).expect("opens");
    connection
        .execute(
            "UPDATE schema_version SET version = ?1",
            rusqlite::params![migration::CURRENT + 1],
        )
        .expect("records a newer version");
    drop(connection);
    let error = Journal::open(&path).expect_err("a newer store is refused");
    assert!(error.to_string().contains("newer store is not read"));
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

#[test]
fn a_store_that_has_lost_any_table_of_its_own_version_is_refused_rather_than_refilled() {
    // KR-REQ-24.30 and the incomplete archive of 24.21. Migration creates what is absent, so a
    // store that lost a table would come back with an empty one and the loss would never be
    // reported. Every table the current schema holds is checked, one at a time, because the one
    // that is missed is the one whose loss goes unseen: a lost `results` or `receipt_events`
    // loses outcomes and event history exactly as a lost `receipts` loses receipts.
    let path = journal_path("lost-table");
    {
        let journal = Journal::open(&path).expect("a current store");
        drop(journal);
    }
    let all = migration::tables_at(migration::CURRENT);
    assert!(
        all.contains(&"results") && all.contains(&"receipt_events") && all.contains(&"closure"),
        "the current version's list is the whole schema: {all:?}"
    );
    let original = std::fs::read(&path).expect("reads the store");
    for table in all {
        if *table == "schema_version" {
            // Its loss is a store with no version at all, which the version probe reports.
            continue;
        }
        std::fs::write(&path, &original).expect("puts the store back");
        let connection = rusqlite::Connection::open(&path).expect("opens");
        connection
            .execute_batch(&format!("DROP TABLE {table};"))
            .expect("drops one table");
        drop(connection);
        let error = Journal::open_existing(&path)
            .expect_err("a store missing one of its own tables is not opened");
        assert!(
            error.to_string().contains(table),
            "the refusal names what is lost: {error}"
        );
        let connection = rusqlite::Connection::open(&path).expect("reopens");
        let present: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                rusqlite::params![table],
                |row| row.get(0),
            )
            .expect("reads the schema");
        assert_eq!(present, 0, "{table} was not recreated empty");
    }
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

#[test]
fn a_database_older_than_the_ladder_names_the_importer_rather_than_restoring_in_part() {
    for older in [0, 1] {
        let error = migration::plan(older).expect_err("older than the ladder");
        assert_eq!(
            error,
            MigrationError::Unsupported {
                found: older,
                oldest: migration::OLDEST_MIGRATABLE,
                importer: migration::IMPORTER,
            }
        );
    }
    assert_eq!(migration::OLDEST_MIGRATABLE, 2);
}

#[test]
fn every_migration_path_ends_at_the_one_version_this_build_reads() {
    // KR-REQ-24.30's "code reads one current schema after migration". The ladder is contiguous
    // and every step ends at the one version `Journal::open` will then read, which is what leaves
    // no older shape for a second reader to be written against.
    assert_eq!(kr_worker::journal::SCHEMA_VERSION, migration::CURRENT);
    let steps = migration::plan(migration::OLDEST_MIGRATABLE).expect("a plan");
    assert_eq!(steps.last().expect("a last step").to, migration::CURRENT);
    assert!(
        migration::plan(migration::CURRENT)
            .expect("a plan")
            .is_empty()
    );
}

/// Writes the journal the first build of this schema wrote: version 1, with one receipt.
///
/// The shape is `927ecc84`'s exactly - the receipt table and its one index, and nothing else -
/// because a fixture that already had the later tables would not exercise what the ladder does.
fn write_version_one_fixture(path: &std::path::Path) {
    write_version_one_fixture_as(path, VERSION_ONE_RECEIPTS, VERSION_ONE_INDEX);
}

/// The receipt table the builds recording version 1 made, as their statement spelled it.
const VERSION_ONE_RECEIPTS: &str = "CREATE TABLE IF NOT EXISTS receipts (
                 actor_id             TEXT    NOT NULL,
                 action_id            BLOB    NOT NULL,
                 method               TEXT    NOT NULL,
                 method_version       INTEGER NOT NULL,
                 revision             INTEGER NOT NULL,
                 state                TEXT    NOT NULL,
                 reason               TEXT,
                 payload_digest       BLOB    NOT NULL,
                 accepted_deadline_ms INTEGER,
                 error_code           TEXT,
                 error_message        TEXT,
                 created_at_ms        INTEGER NOT NULL,
                 updated_at_ms        INTEGER NOT NULL,
                 PRIMARY KEY (actor_id, action_id)
             );";

/// The receipt index the builds recording version 1 made.
const VERSION_ONE_INDEX: &str =
    "CREATE INDEX IF NOT EXISTS receipts_created_at ON receipts (created_at_ms);";

/// Writes the version 1 fixture with the receipt table and index given, and one receipt.
fn write_version_one_fixture_as(path: &std::path::Path, receipts: &str, index: &str) {
    let connection = rusqlite::Connection::open(path).expect("creates the fixture");
    connection
        .execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS schema_version (version INTEGER NOT NULL);
             {receipts}
             {index}
             INSERT INTO schema_version (version) VALUES (1);"
        ))
        .expect("the version 1 schema");
    connection
        .execute(
            "INSERT INTO receipts (
                 actor_id, action_id, method, method_version, revision, state,
                 payload_digest, accepted_deadline_ms, created_at_ms, updated_at_ms
             ) VALUES (?1, ?2, ?3, 1, 1, 'accepted', ?4, 10000, 1000, 1000)",
            rusqlite::params![
                "test:persistence",
                Uuid::from_bytes([7; 16]).as_bytes().as_slice(),
                Method::SessionClose.as_str(),
                [7_u8; 32].as_slice(),
            ],
        )
        .expect("the earlier build's receipt");
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-20.20, 20.21: seven days, the two caps, and the gap cursors eviction leaves
// ---------------------------------------------------------------------------------------------

#[test]
fn the_retention_figures_are_the_ones_section_twenty_states() {
    // KR-REQ-20.20.
    let retention = OutputRetention::DEFAULT;
    assert_eq!(retention.max_age.as_secs(), 7 * 24 * 60 * 60);
    assert_eq!(retention.host_cap_bytes, 1024 * 1024 * 1024);
    assert_eq!(retention.session_cap_bytes, 128 * 1024 * 1024);
    // KR-REQ-20.21's separate budget: receipts are a period, not a byte cap.
    assert_eq!(RETENTION_MS, 30 * 24 * 60 * 60 * 1000);
    assert_eq!(stores::RECEIPT_RETENTION.as_millis() as u64, RETENTION_MS);
}

#[test]
fn the_stores_kept_for_a_period_name_the_archive_as_their_collector_once_the_session_closes() {
    // KR-REQ-20.21. A closed session has no maintenance tick of its own, so what it keeps for a
    // period - its output for seven days, its receipts and what goes with them for thirty - is
    // collected by the archive once it has closed, and each declaration says so.
    for name in [
        "receipts",
        "results",
        "receipt_events",
        "outbox",
        "observations",
        "output spool",
    ] {
        let store = stores::store(name).expect("a declaration");
        assert_eq!(store.cleanup, stores::Cleanup::WorkerThenArchive, "{name}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_live_session_applies_output_retention_and_leaves_a_gap_a_reader_is_told_about() {
    // KR-REQ-20.20 and 20.21 through the session, rather than through the history alone: the
    // maintenance path is what a running host uses, and the gap it leaves carries the bound.
    let host = host().await;
    let evicted = {
        let mut session = host.runtime.session();
        for _ in 0..32 {
            session.ingest_output(&[b'x'; 8192]).expect("ingest output");
        }
        let before = session.retained_output_bytes();
        assert!(before > 0);
        // A session cap this session is already over, with the host figure taken from the spool.
        session.apply_output_retention(
            OutputRetention::new(
                std::time::Duration::from_secs(7 * 24 * 60 * 60),
                1024 * 1024 * 1024,
                1024,
            ),
            before,
            kr_ipc::now_ms(),
            true,
        )
    };
    assert!(!evicted.is_empty(), "the session cap took something");
    assert_eq!(evicted[0].limit, RetentionLimit::SessionCap);
    let session = host.runtime.session();
    assert_eq!(
        session.history_gap_cause(0),
        Some(HistoryGapCause::SessionCapacity)
    );
    let page = session.history_page(0, 4096).expect("a page");
    let gap = page.gap.0.expect("the evicted range is reported");
    assert_eq!(gap.from_cursor.get(), 0);
    assert!(gap.to_cursor.get() > 0);
}

#[test]
fn a_spool_that_retention_emptied_still_says_where_its_output_got_to() {
    // KR-REQ-20.21. An eviction that took every segment leaves a directory with no segments in
    // it, and a session reopened over that must not start its cursor again at nought: a client
    // asking for what it missed would be served the new output as though it were the old, and
    // the archive would have nothing to report a gap from.
    let directory =
        std::env::temp_dir().join(format!("kr-persist-boundary-{}", kr_ipc::new_uuid()));
    // A cap of nothing, so the pass takes every segment and the directory is left empty.
    let retention = OutputRetention::new(std::time::Duration::from_secs(1), 1024 * 1024, 0);
    let before = {
        let mut history =
            kr_worker::history::OutputHistory::with_spool(4, &directory, SpoolLayout::new(8, 4096))
                .expect("a spool");
        for _ in 0..4 {
            history.append(&[b'x'; 8]).expect("append output");
        }
        let taken = history.apply_retention(retention, 32, kr_ipc::now_ms(), true);
        assert!(!taken.is_empty());
        history.next_cursor()
    };
    assert_eq!(before, 32);
    // The session restarts over the emptied directory.
    let reopened =
        kr_worker::history::OutputHistory::with_spool(4, &directory, SpoolLayout::new(8, 4096))
            .expect("reopens the spool");
    assert_eq!(
        reopened.next_cursor(),
        before,
        "the cursor continues rather than starting again"
    );
    assert_eq!(reopened.oldest_retained_cursor(), before);
    let page = reopened.page(0, 64).expect("a page");
    let gap = page.gap.0.expect("everything before the boundary is a gap");
    assert_eq!(gap.from_cursor.get(), 0);
    assert_eq!(gap.to_cursor.get(), before);
    std::fs::remove_dir_all(&directory).ok();
}

/// The file one spool segment is kept in, named by the cursor it starts at.
fn segment_file(directory: &std::path::Path, start: u64) -> std::path::PathBuf {
    directory.join(format!("{start:020}.out"))
}

/// Writes four eight-byte segments, `a` to `d`, covering cursors 0 to 32.
fn four_segments(directory: &std::path::Path) -> kr_worker::history::OutputHistory {
    let mut history =
        kr_worker::history::OutputHistory::with_spool(4, directory, SpoolLayout::new(8, 1 << 20))
            .expect("a spool");
    for byte in *b"abcd" {
        history.append(&[byte; 8]).expect("append output");
    }
    history
}

#[test]
fn a_missing_middle_segment_reads_as_a_gap_and_the_page_goes_on_to_the_next() {
    // KR-REQ-24.19 and 20.21. A segment inside the retained range that has gone is a range this
    // host cannot account for. A reader asking for it is told so, with a cause, and is given what
    // comes after it, rather than an empty page at the same cursor that it would ask for again.
    let directory = std::env::temp_dir().join(format!("kr-persist-hole-{}", kr_ipc::new_uuid()));
    drop(four_segments(&directory));
    std::fs::remove_file(segment_file(&directory, 8)).expect("removes the middle segment");

    let reopened = kr_worker::history::OutputHistory::read_spool(&directory, SpoolLayout::DEFAULT)
        .expect("reads what is left");
    // A page that starts before the hole stops at it.
    let before = reopened.page(0, 64).expect("a page");
    assert_eq!(before.bytes.as_slice(), &[b'a'; 8]);
    assert_eq!(before.next_cursor.get(), 8);
    assert!(!before.gap.is_present());
    // A page at the hole reports it and goes on to the next segment this host holds.
    let at = reopened.page(8, 64).expect("a page");
    let gap = at
        .gap
        .0
        .unwrap_or_else(|| panic!("the missing range is a gap: {at:?}"));
    assert_eq!((gap.from_cursor.get(), gap.to_cursor.get()), (8, 16));
    assert_eq!(gap.cause, Some(HistoryGapCause::ArchiveIncomplete));
    assert_eq!(at.from_cursor.get(), 16);
    assert_eq!(
        at.bytes.as_slice(),
        [[b'c'; 8], [b'd'; 8]].concat().as_slice()
    );
    assert_eq!(at.next_cursor.get(), 32);
    // What this host retains is what it holds, not the distance from the oldest cursor.
    assert_eq!(reopened.retained_bytes(), 24);
    assert_eq!(reopened.holes(), vec![(8, 16)]);
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn a_segment_that_goes_under_an_open_index_reads_as_a_gap_rather_than_an_error() {
    // The same hole, made while the session still has its spool open: the index names the
    // segment, and the file behind it has gone.
    let directory =
        std::env::temp_dir().join(format!("kr-persist-hole-open-{}", kr_ipc::new_uuid()));
    let mut history = four_segments(&directory);
    std::fs::remove_file(segment_file(&directory, 8)).expect("removes the middle segment");
    let at = history.page(8, 64).expect("a page rather than an error");
    let gap = at
        .gap
        .0
        .unwrap_or_else(|| panic!("the missing range is a gap: {at:?}"));
    assert_eq!((gap.from_cursor.get(), gap.to_cursor.get()), (8, 16));
    assert_eq!(gap.cause, Some(HistoryGapCause::ArchiveIncomplete));
    assert_eq!(at.from_cursor.get(), 16);
    assert_eq!(&at.bytes.as_slice()[..8], &[b'c'; 8]);
    // The next retention pass forgets the segment, so the session is no longer counted as holding
    // it and the account names the range.
    assert_eq!(history.retained_bytes(), 32, "the index still names it");
    let taken = history.apply_retention(OutputRetention::DEFAULT, 32, kr_ipc::now_ms(), true);
    assert!(taken.is_empty(), "nothing was over any bound");
    assert_eq!(history.retained_bytes(), 24);
    assert_eq!(history.holes(), vec![(8, 16)]);
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn a_missing_newest_segment_reads_as_a_gap_up_to_the_recorded_boundary() {
    // A hole at the end is visible only against the boundary the spool recorded, which an
    // eviction writes before it deletes anything.
    let directory =
        std::env::temp_dir().join(format!("kr-persist-hole-end-{}", kr_ipc::new_uuid()));
    {
        let mut history = four_segments(&directory);
        let taken = history.apply_retention(
            OutputRetention::new(
                std::time::Duration::from_secs(7 * 24 * 60 * 60),
                1 << 30,
                24,
            ),
            32,
            kr_ipc::now_ms(),
            true,
        );
        assert_eq!(
            taken.len(),
            1,
            "the oldest segment went and the boundary was written"
        );
    }
    std::fs::remove_file(segment_file(&directory, 24)).expect("removes the newest segment");
    let reopened = kr_worker::history::OutputHistory::read_spool(&directory, SpoolLayout::DEFAULT)
        .expect("reads what is left");
    assert_eq!(
        reopened.next_cursor(),
        32,
        "the boundary says where the output reached"
    );
    let page = reopened.page(24, 64).expect("a page");
    let gap = page
        .gap
        .0
        .unwrap_or_else(|| panic!("the missing range is a gap: {page:?}"));
    assert_eq!((gap.from_cursor.get(), gap.to_cursor.get()), (24, 32));
    assert!(page.bytes.is_empty());
    assert_eq!(page.next_cursor.get(), 32);
    assert_eq!(reopened.holes(), vec![(24, 32)]);
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn a_contiguous_spool_pages_from_end_to_end_with_no_gap() {
    // The control for the three above: nothing is missing, so nothing is reported missing.
    let directory =
        std::env::temp_dir().join(format!("kr-persist-contiguous-{}", kr_ipc::new_uuid()));
    drop(four_segments(&directory));
    let reopened = kr_worker::history::OutputHistory::read_spool(&directory, SpoolLayout::DEFAULT)
        .expect("reads the spool");
    let mut cursor = 0;
    let mut read = Vec::new();
    while cursor < reopened.next_cursor() {
        let page = reopened.page(cursor, 12).expect("a page");
        assert!(!page.gap.is_present(), "no gap at {cursor}");
        assert_eq!(page.from_cursor.get(), cursor);
        read.extend_from_slice(page.bytes.as_slice());
        cursor = page.next_cursor.get();
    }
    assert_eq!(read.len(), 32);
    assert_eq!(reopened.retained_bytes(), 32);
    assert!(reopened.holes().is_empty());
    std::fs::remove_dir_all(&directory).ok();
}

/// What the spool's segment files hold on the disk, counted from the directory itself.
fn segment_bytes_on_disk(directory: &std::path::Path) -> u64 {
    // Each size is read through the file, not from `DirEntry::metadata`: NTFS keeps a size in the
    // directory entry that it does not bring up to date while the spool holds the file open.
    std::fs::read_dir(directory)
        .expect("reads the spool")
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "out"))
        .filter_map(|entry| std::fs::metadata(entry.path()).ok())
        .filter(std::fs::Metadata::is_file)
        .map(|metadata| metadata.len())
        .sum()
}

/// Pages a history from `from` to its end, and returns the first gap it is told about and every
/// byte it is given. A page stops where the resident window starts, so a whole read takes more
/// than one.
fn read_to_end(
    history: &kr_worker::history::OutputHistory,
    from: u64,
) -> (Option<kr_protocol::recovery::HistoryGap>, Vec<u8>) {
    let mut cursor = from;
    let mut first_gap = None;
    let mut bytes = Vec::new();
    for _ in 0..64 {
        let page = history.page(cursor, 64).expect("a page");
        if first_gap.is_none() {
            first_gap = page.gap.0;
        }
        bytes.extend_from_slice(page.bytes.as_slice());
        if page.next_cursor.get() >= history.next_cursor() {
            return (first_gap, bytes);
        }
        cursor = page.next_cursor.get();
    }
    panic!("paging from {from} never reached the end");
}

#[test]
fn an_append_larger_than_the_room_left_makes_room_first_and_names_the_session_cap() {
    // KR-REQ-20.20, the session cap held before the write. An append that would take the session
    // past its cap gives up the oldest output first, so no append stands over the bound, and the
    // range it gave up is a gap that names the bound that took it.
    let directory = std::env::temp_dir().join(format!("kr-persist-cap-{}", kr_ipc::new_uuid()));
    let mut history =
        kr_worker::history::OutputHistory::with_spool(4, &directory, SpoolLayout::new(8, 32))
            .expect("a spool");
    history.append(&[b'a'; 24]).expect("append output");
    // Eight bytes of room are left, and one append asks for sixteen.
    history.append(&[b'b'; 16]).expect("append output");
    assert_eq!(
        history.retained_bytes(),
        32,
        "at the cap rather than over it"
    );
    assert!(
        history.spool_peak_bytes() <= 32,
        "the room was made before the write, not after it: {}",
        history.spool_peak_bytes()
    );
    assert!(segment_bytes_on_disk(&directory) <= 32);
    assert_eq!(history.oldest_retained_cursor(), 8);
    let (gap, bytes) = read_to_end(&history, 0);
    let gap = gap.expect("the range the append made room with is a gap");
    assert_eq!((gap.from_cursor.get(), gap.to_cursor.get()), (0, 8));
    assert_eq!(
        gap.cause,
        Some(HistoryGapCause::SessionCapacity),
        "the reader is told which bound took it"
    );
    assert_eq!(bytes, [[b'a'; 16], [b'b'; 16]].concat());

    // One append larger than the whole cap keeps its newest bytes, and never more than the cap.
    // Room is made a segment at a time, so what is kept is within one segment of the cap.
    history.append(&[b'c'; 100]).expect("append output");
    let retained = history.retained_bytes();
    assert!(retained <= 32 && retained > 32 - 8, "{retained}");
    assert!(
        history.spool_peak_bytes() <= 32,
        "no piece of it was written before its room was made: {}",
        history.spool_peak_bytes()
    );
    assert!(segment_bytes_on_disk(&directory) <= 32);
    assert_eq!(history.oldest_retained_cursor(), 140 - retained);
    let (gap, bytes) = read_to_end(&history, 0);
    assert_eq!(
        gap.and_then(|gap| gap.cause),
        Some(HistoryGapCause::SessionCapacity)
    );
    assert_eq!(bytes, vec![b'c'; usize::try_from(retained).expect("small")]);
    assert!(history.suspended().is_none(), "nothing stopped the spool");
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn appends_under_the_session_cap_keep_everything_and_leave_no_gap() {
    // The control for the test above: with room to spare nothing is given up.
    let directory =
        std::env::temp_dir().join(format!("kr-persist-under-cap-{}", kr_ipc::new_uuid()));
    let mut history =
        kr_worker::history::OutputHistory::with_spool(4, &directory, SpoolLayout::new(8, 64))
            .expect("a spool");
    history.append(&[b'a'; 24]).expect("append output");
    history.append(&[b'b'; 16]).expect("append output");
    assert_eq!(history.retained_bytes(), 40);
    assert_eq!(segment_bytes_on_disk(&directory), 40);
    let (gap, bytes) = read_to_end(&history, 0);
    assert!(gap.is_none());
    assert_eq!(
        bytes,
        [[b'a'; 24].as_slice(), [b'b'; 16].as_slice()].concat()
    );
    assert!(history.evictions().is_empty());
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn a_segment_that_cannot_be_removed_stops_the_spool_rather_than_standing_over_the_cap() {
    // KR-REQ-20.20. Making room can fail: the oldest segment is there and cannot be removed. The
    // write that needed the room is not made, so the cap still holds; the segment that did not go
    // is still counted, still served and still tried by every later pass; and a reader past the
    // point the spool stopped is told why.
    let directory = std::env::temp_dir().join(format!("kr-persist-stuck-{}", kr_ipc::new_uuid()));
    let mut history =
        kr_worker::history::OutputHistory::with_spool(4, &directory, SpoolLayout::new(8, 32))
            .expect("a spool");
    history.append(&[b'a'; 24]).expect("append output");
    // A directory stands where the oldest segment's file was, so no platform removes it as one.
    let oldest = segment_file(&directory, 0);
    std::fs::remove_file(&oldest).expect("removes the oldest segment's file");
    std::fs::create_dir(&oldest).expect("puts a directory in its place");
    std::fs::write(oldest.join("in-the-way"), b"x").expect("and something in it");

    history.append(&[b'b'; 16]).expect("append output");
    assert_eq!(
        history.retained_bytes(),
        32,
        "nothing was written past the cap, and the segment that could not go is still counted"
    );
    let (stopped_at, why) = history
        .suspended()
        .expect("the spool stopped taking output");
    assert_eq!(stopped_at, 32);
    assert!(why.contains("could not be removed"), "{why}");
    // What the spool still holds is still served.
    let held = history.page(8, 64).expect("a page");
    assert!(!held.gap.is_present());
    assert_eq!(
        held.bytes.as_slice(),
        [&[b'a'; 16][..], &[b'b'; 8][..]].concat().as_slice()
    );
    // A reader past the point the spool stopped is told why the range is not there.
    let past = history.page(32, 64).expect("a page");
    let gap = past
        .gap
        .0
        .unwrap_or_else(|| panic!("the range past the stop is a gap: {past:?}"));
    assert_eq!(gap.from_cursor.get(), 32);
    assert_eq!(gap.cause, Some(HistoryGapCause::SpoolUnavailable));

    // The next pass tries again and says what it could not remove.
    let over = OutputRetention::new(
        std::time::Duration::from_secs(7 * 24 * 60 * 60),
        1 << 30,
        24,
    );
    assert!(
        history
            .apply_retention(over, 32, kr_ipc::now_ms(), true)
            .is_empty()
    );
    assert!(
        history
            .left_behind()
            .is_some_and(|why| why.contains("could not be removed")),
        "{:?}",
        history.left_behind()
    );
    assert_eq!(
        history.suspended().map(|(at, _)| at),
        Some(32),
        "a spool that still cannot make room stays stopped where it stopped"
    );
    // Once the obstacle is gone the next pass no longer counts the segment, leaves nothing behind
    // and lets the spool take output again. The range it could not take stays a gap that says why.
    std::fs::remove_dir_all(&oldest).expect("clears the way");
    history.apply_retention(over, 32, kr_ipc::now_ms(), true);
    assert!(
        history.left_behind().is_none(),
        "{:?}",
        history.left_behind()
    );
    assert!(
        history.suspended().is_none(),
        "the spool takes output again"
    );
    history.append(&[b'c'; 8]).expect("append output");
    assert!(history.retained_bytes() <= 32);
    let (gap, bytes) = read_to_end(&history, 32);
    let gap = gap.expect("the range the spool could not take is a gap");
    assert_eq!((gap.from_cursor.get(), gap.to_cursor.get()), (32, 40));
    assert_eq!(gap.cause, Some(HistoryGapCause::SpoolUnavailable));
    assert_eq!(bytes, [b'c'; 8]);
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
#[cfg(unix)]
fn a_stopped_spool_writes_what_the_window_kept_when_it_takes_output_again() {
    // A spool that stopped because it could not open a segment still has room, so the resident
    // window keeps what arrives meanwhile. The next pass that finds the spool can write again
    // writes that first, so a reader of the directory alone finds nothing missing.
    use std::os::unix::fs::PermissionsExt as _;
    let directory = std::env::temp_dir().join(format!("kr-persist-resume-{}", kr_ipc::new_uuid()));
    let mut history =
        kr_worker::history::OutputHistory::with_spool(16, &directory, SpoolLayout::new(8, 1 << 20))
            .expect("a spool");
    history.append(&[b'a'; 8]).expect("append output");
    let mode = std::fs::metadata(&directory).expect("reads").permissions();
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o500))
        .expect("makes the directory unwritable");
    history.append(&[b'b'; 8]).expect("append output");
    std::fs::set_permissions(&directory, mode).expect("puts the permissions back");
    assert_eq!(history.suspended().map(|(at, _)| at), Some(8));

    history.apply_retention(OutputRetention::DEFAULT, 16, kr_ipc::now_ms(), true);
    assert!(
        history.suspended().is_none(),
        "the spool takes output again"
    );
    let reopened = kr_worker::history::OutputHistory::read_spool(&directory, SpoolLayout::DEFAULT)
        .expect("reads the directory alone");
    let (gap, bytes) = read_to_end(&reopened, 0);
    assert!(gap.is_none(), "nothing is missing: {gap:?}");
    assert_eq!(bytes, [[b'a'; 8], [b'b'; 8]].concat());
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
#[cfg(unix)]
fn a_resume_that_stops_again_part_way_keeps_what_it_wrote_and_writes_nothing_twice() {
    // A resume writes from the point the spool stopped. If it stops again part way, what it wrote
    // stays written and the next attempt starts after it: a file is never given the same cursors
    // twice.
    use std::os::unix::fs::PermissionsExt as _;
    let directory =
        std::env::temp_dir().join(format!("kr-persist-resume-part-{}", kr_ipc::new_uuid()));
    let mut history =
        kr_worker::history::OutputHistory::with_spool(32, &directory, SpoolLayout::new(8, 1 << 20))
            .expect("a spool");
    history.append(&[b'a'; 8]).expect("append output");
    let mode = std::fs::metadata(&directory).expect("reads").permissions();
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o500))
        .expect("makes the directory unwritable");
    history.append(&[b'b'; 16]).expect("append output");
    std::fs::set_permissions(&directory, mode).expect("puts the permissions back");
    assert_eq!(history.suspended().map(|(at, _)| at), Some(8));
    // Something stands where the second resumed segment's file would go.
    let obstacle = segment_file(&directory, 16);
    std::fs::create_dir(&obstacle).expect("puts a directory in its place");
    std::fs::write(obstacle.join("in-the-way"), b"x").expect("and something in it");

    history.apply_retention(OutputRetention::DEFAULT, 24, kr_ipc::now_ms(), true);
    assert_eq!(
        history.suspended().map(|(at, _)| at),
        Some(16),
        "it wrote one segment and stopped again past it"
    );
    history.apply_retention(OutputRetention::DEFAULT, 24, kr_ipc::now_ms(), true);
    assert_eq!(
        history.suspended().map(|(at, _)| at),
        Some(16),
        "a second attempt starts where the first stopped, not before it"
    );
    std::fs::remove_dir_all(&obstacle).expect("clears the way");
    history.apply_retention(OutputRetention::DEFAULT, 24, kr_ipc::now_ms(), true);
    assert!(history.suspended().is_none());

    for start in [0, 8, 16] {
        assert_eq!(
            std::fs::metadata(segment_file(&directory, start))
                .expect("the segment is there")
                .len(),
            8,
            "the segment at {start} holds its eight bytes once"
        );
    }
    let reopened = kr_worker::history::OutputHistory::read_spool(&directory, SpoolLayout::DEFAULT)
        .expect("reads the directory alone");
    let (gap, bytes) = read_to_end(&reopened, 0);
    assert!(gap.is_none(), "{gap:?}");
    assert_eq!(bytes, [[b'a'; 8], [b'b'; 8], [b'b'; 8]].concat());
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn what_an_append_removed_before_an_unlink_failed_still_names_the_session_cap() {
    // Making room can remove one segment and fail on the next. The range that did go is the
    // session cap's and is recorded as that; the range past the stop is the spool's.
    let directory =
        std::env::temp_dir().join(format!("kr-persist-part-evict-{}", kr_ipc::new_uuid()));
    let mut history =
        kr_worker::history::OutputHistory::with_spool(4, &directory, SpoolLayout::new(8, 16))
            .expect("a spool");
    // Segments of four, four and eight bytes: output that is not retained between them starts a
    // new segment each time.
    history.append(&[b'a'; 4]).expect("append output");
    history.stop_retaining();
    history.append(&[b'-'; 4]).expect("append output");
    history.resume_retaining();
    history.append(&[b'b'; 4]).expect("append output");
    history.stop_retaining();
    history.append(&[b'-'; 4]).expect("append output");
    history.resume_retaining();
    history.append(&[b'c'; 8]).expect("append output");
    assert_eq!(history.retained_bytes(), 16);
    // The second segment cannot be removed.
    let second = segment_file(&directory, 8);
    std::fs::remove_file(&second).expect("removes the second segment's file");
    std::fs::create_dir(&second).expect("puts a directory in its place");
    std::fs::write(second.join("in-the-way"), b"x").expect("and something in it");

    // Eight more bytes need both four-byte segments to go.
    history.append(&[b'd'; 8]).expect("append output");
    assert_eq!(history.suspended().map(|(at, _)| at), Some(24));
    let evictions = history.evictions();
    assert!(
        evictions
            .iter()
            .any(|eviction| eviction.limit == RetentionLimit::SessionCap
                && eviction.from_cursor == 0
                && eviction.bytes == 4),
        "the segment that went is recorded as the session cap's: {evictions:?}"
    );
    let past = history.page(24, 64).expect("a page");
    assert_eq!(
        past.gap.0.and_then(|gap| gap.cause),
        Some(HistoryGapCause::SpoolUnavailable)
    );
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn a_newest_segment_that_goes_under_an_open_index_is_forgotten_and_the_next_byte_starts_a_new_one()
{
    // A handle open on a file that has gone writes to nothing any reader can reach. The next pass
    // forgets the segment and drops the handle, so the session is counted as what it holds and
    // the next output goes to a new file.
    let directory =
        std::env::temp_dir().join(format!("kr-persist-newest-gone-{}", kr_ipc::new_uuid()));
    let mut history = four_segments(&directory);
    std::fs::remove_file(segment_file(&directory, 24)).expect("removes the newest segment");
    history.apply_retention(OutputRetention::DEFAULT, 32, kr_ipc::now_ms(), true);
    assert_eq!(
        history.retained_bytes(),
        28,
        "the surviving files and the resident window hold 28 bytes"
    );
    assert_eq!(history.holes(), vec![(24, 28)]);
    history.append(&[b'e'; 8]).expect("append output");
    assert!(
        segment_file(&directory, 32).exists(),
        "the next output went to a new file"
    );
    let reopened = kr_worker::history::OutputHistory::read_spool(&directory, SpoolLayout::DEFAULT)
        .expect("reads the directory alone");
    let page = reopened.page(24, 64).expect("a page");
    let gap = page.gap.0.expect("the range that went is a gap");
    assert_eq!((gap.from_cursor.get(), gap.to_cursor.get()), (24, 32));
    assert_eq!(page.bytes.as_slice(), &[b'e'; 8]);
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn a_segment_that_goes_between_two_writes_is_not_made_again_and_what_followed_it_is_kept() {
    // A pass lets go of the handle the newest segment is written through, so the next write opens
    // the segment again. One whose file has gone in between is not made again: an empty file at
    // its name would put the next bytes where the index says earlier ones are. The spool stops at
    // that cursor instead, and the next pass forgets the segment and writes what the resident
    // window kept into a new one.
    let directory =
        std::env::temp_dir().join(format!("kr-persist-reopened-{}", kr_ipc::new_uuid()));
    let mut history = kr_worker::history::OutputHistory::with_spool(
        64,
        &directory,
        SpoolLayout::new(64, 1 << 20),
    )
    .expect("a spool");
    history.append(b"aaaa").expect("append output");
    history.apply_retention(
        OutputRetention::DEFAULT,
        history.retained_bytes(),
        kr_ipc::now_ms(),
        true,
    );
    std::fs::remove_file(segment_file(&directory, 0)).expect("removes the segment");
    history.append(b"bbbb").expect("append output");
    assert!(
        !segment_file(&directory, 0).exists(),
        "the segment that went was not made again"
    );
    let (at, reason) = history
        .suspended()
        .expect("the spool stopped where the segment went");
    assert_eq!(at, 4);
    assert!(reason.contains("could not be opened"), "{reason}");

    history.apply_retention(
        OutputRetention::DEFAULT,
        history.retained_bytes(),
        kr_ipc::now_ms(),
        true,
    );
    assert!(
        history.suspended().is_none(),
        "the next pass took output again"
    );
    let reopened = kr_worker::history::OutputHistory::read_spool(&directory, SpoolLayout::DEFAULT)
        .expect("reads the directory alone");
    assert_eq!(
        reopened.page(4, 64).expect("a page").bytes.as_slice(),
        b"bbbb",
        "what followed the segment that went is kept"
    );
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn a_position_past_output_the_spool_did_not_take_is_written_down_by_the_next_pass() {
    // Privacy mode's output is not retained, and the cursor still moves past it. A spool reopened
    // over the directory has to continue from there rather than reuse those cursors, so the next
    // pass writes the position down.
    let directory = std::env::temp_dir().join(format!(
        "kr-persist-privacy-boundary-{}",
        kr_ipc::new_uuid()
    ));
    let mut history =
        kr_worker::history::OutputHistory::with_spool(4, &directory, SpoolLayout::new(8, 1 << 20))
            .expect("a spool");
    history.append(&[b'a'; 8]).expect("append output");
    history.stop_retaining();
    assert!(history.discard_retained().left_behind.is_none());
    history.append(&[b'p'; 8]).expect("append output");
    history.apply_retention(OutputRetention::DEFAULT, 0, kr_ipc::now_ms(), true);
    let reopened = kr_worker::history::OutputHistory::read_spool(&directory, SpoolLayout::DEFAULT)
        .expect("reads the directory alone");
    assert_eq!(
        reopened.next_cursor(),
        16,
        "the cursor continues past the output that was not kept"
    );
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn a_clock_this_host_cannot_prove_stops_the_age_bound_and_not_the_caps() {
    // KR-REQ-20.20 against section 9's collection rule: removing output because it is seven days
    // old is expiry-based collection, and a host that cannot prove its wall clock does not do
    // that. The caps are about bytes rather than about time, so they still apply.
    let directory =
        std::env::temp_dir().join(format!("kr-persist-unproved-{}", kr_ipc::new_uuid()));
    let mut history =
        kr_worker::history::OutputHistory::with_spool(4, &directory, SpoolLayout::new(8, 1 << 20))
            .expect("a spool");
    for _ in 0..4 {
        history.append(&[b'x'; 8]).expect("append output");
    }
    let expired = TimestampMs::new(kr_ipc::now_ms().get() + 8 * 24 * 60 * 60 * 1000);
    let age_only = OutputRetention::new(
        std::time::Duration::from_secs(7 * 24 * 60 * 60),
        1024 * 1024 * 1024,
        1024 * 1024,
    );
    assert!(
        history
            .apply_retention(age_only, 32, expired, false)
            .is_empty(),
        "a clock this host cannot prove collects nothing by age"
    );
    let capped = OutputRetention::new(
        std::time::Duration::from_secs(7 * 24 * 60 * 60),
        1024 * 1024 * 1024,
        8,
    );
    let taken = history.apply_retention(capped, 32, expired, false);
    assert_eq!(taken.len(), 1, "the cap does not depend on a clock");
    assert_eq!(taken[0].limit, RetentionLimit::SessionCap);
    // And with the clock proved, the age bound applies as well.
    let taken = history.apply_retention(age_only, 32, expired, true);
    assert_eq!(taken.len(), 1);
    assert_eq!(taken[0].limit, RetentionLimit::Age);
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn the_resident_window_is_collected_by_age_as_well_as_the_spool() {
    // KR-REQ-20.20. The window is what a session serves when its spool has nothing left, so
    // output past the retention period is not something a host may keep serving because it
    // happens to be the newest it has.
    let mut history = kr_worker::history::OutputHistory::in_memory(4096);
    history.append(&[b'x'; 64]).expect("append output");
    let expired = TimestampMs::new(kr_ipc::now_ms().get() + 8 * 24 * 60 * 60 * 1000);
    let taken = history.apply_retention(OutputRetention::DEFAULT, 64, expired, true);
    assert_eq!(taken.len(), 1, "the window's own output expired");
    assert_eq!(taken[0].limit, RetentionLimit::Age);
    assert_eq!(taken[0].bytes, 64);
    assert_eq!(history.oldest_retained_cursor(), history.next_cursor());
    let page = history.page(0, 64).expect("a page");
    assert!(page.bytes.is_empty());
    assert_eq!(
        page.gap.0.expect("a gap").cause,
        Some(HistoryGapCause::Retention)
    );
}

#[test]
fn a_window_whose_newest_byte_is_not_expired_keeps_the_whole_interval() {
    // The marks say when the *newest* byte in each interval arrived, so a range goes only when
    // this host can say every byte in it had expired. Output written a moment ago is kept even
    // when the interval it belongs to began before the deadline.
    let mut history = kr_worker::history::OutputHistory::in_memory(4096);
    // The reading is taken *before* the output arrives, so the deadline it produces is at or
    // before the instant the interval's newest byte was stamped with. Taking it afterwards would
    // make the test a race: a clock tick between the append and the reading is enough to put the
    // byte on the wrong side of a one-millisecond window, and a loaded machine ticks.
    let before_the_output = kr_ipc::now_ms();
    history.append(&[b'x'; 32]).expect("append output");
    let taken = history.apply_retention(
        OutputRetention::new(std::time::Duration::from_millis(1), 1 << 30, 1 << 30),
        32,
        before_the_output,
        true,
    );
    assert!(
        taken.is_empty(),
        "the interval's newest byte is younger than the deadline"
    );
    assert_eq!(history.oldest_retained_cursor(), 0);
}

#[test]
fn the_spool_writes_its_boundary_before_it_deletes_what_supports_it() {
    // A crash between the delete and the write would put the spool back in the condition the
    // boundary exists to prevent, so the file is on disk first. A reader of the directory after
    // an eviction therefore finds a boundary that already covers what went.
    let directory = std::env::temp_dir().join(format!("kr-persist-order-{}", kr_ipc::new_uuid()));
    let mut history =
        kr_worker::history::OutputHistory::with_spool(4, &directory, SpoolLayout::new(8, 1 << 20))
            .expect("a spool");
    for _ in 0..4 {
        history.append(&[b'x'; 8]).expect("append output");
    }
    let retention =
        OutputRetention::new(std::time::Duration::from_secs(7 * 24 * 60 * 60), 1 << 30, 0);
    let taken = history.apply_retention(retention, 32, kr_ipc::now_ms(), true);
    assert!(!taken.is_empty());
    let recorded: u64 = std::fs::read_to_string(directory.join("boundary"))
        .expect("the boundary is on disk")
        .trim()
        .parse()
        .expect("a number");
    assert_eq!(recorded, 32, "it covers everything the spool was given");
    assert!(
        !directory.join("boundary.writing").exists(),
        "the staging file does not survive the rename"
    );
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
#[cfg(unix)]
fn a_spool_that_stops_taking_output_keeps_what_it_wrote_counted_served_and_purgeable() {
    // A spool that cannot open a segment stops taking output rather than being dropped, so what it
    // wrote before that stays in its account: counted against the cap, served to a reader,
    // collected by retention and removed by a purge. A privacy purge that answered "nothing to
    // remove" because the spool had gone would be reporting a removal it never made, and the
    // archive could still be served those segments afterwards.
    use std::os::unix::fs::PermissionsExt as _;
    let directory = std::env::temp_dir().join(format!("kr-persist-lost-{}", kr_ipc::new_uuid()));
    let mut history =
        kr_worker::history::OutputHistory::with_spool(4, &directory, SpoolLayout::new(64, 1 << 20))
            .expect("a spool");
    for _ in 0..8 {
        history.append(&[b'x'; 64]).expect("append output");
    }
    let before = std::fs::read_dir(&directory)
        .expect("reads the spool")
        .count();
    assert!(before > 1, "the spool wrote segments: {before}");

    // The directory stops taking new files, which is what a rotation needs.
    let mode = std::fs::metadata(&directory).expect("reads").permissions();
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o500))
        .expect("makes the directory unwritable");
    for _ in 0..8 {
        history.append(&[b'y'; 64]).expect("append output");
    }
    std::fs::set_permissions(&directory, mode).expect("puts the permissions back");
    let (stopped_at, why) = history
        .suspended()
        .expect("the spool stopped taking output");
    assert_eq!(stopped_at, 8 * 64);
    assert!(why.contains("could not be opened"), "{why}");
    assert_eq!(
        history.retained_bytes(),
        8 * 64 + 4,
        "what it wrote is still counted, beside the resident window"
    );
    let held = history.page(0, 1024).expect("a page");
    assert!(!held.gap.is_present(), "what it wrote is still served");
    assert_eq!(held.bytes.as_slice(), &[b'x'; 8 * 64]);
    let past = history.page(8 * 64, 1024).expect("a page");
    assert_eq!(
        past.gap.as_ref().and_then(|gap| gap.cause),
        Some(HistoryGapCause::SpoolUnavailable),
        "the range the spool could not take is its storage's rather than a bound's"
    );

    let discarded = history.discard_retained();
    assert!(
        discarded.left_behind.is_none(),
        "the purge finished: {:?}",
        discarded.left_behind
    );
    assert!(discarded.segments > 0, "it removed the segments it found");
    let left: Vec<_> = std::fs::read_dir(&directory)
        .expect("reads the spool")
        .flatten()
        .map(|entry| entry.file_name())
        .filter(|name| name != "boundary")
        .collect();
    assert!(
        left.is_empty(),
        "a stopped spool's segments are gone after the purge: {left:?}"
    );
    // The boundary stays on the disk, because it is where this session's output got to rather
    // than content. A reader that comes to the directory afterwards - the archive does exactly
    // this - is told the range that went rather than that the session started at nought, and only
    // the file can tell it that: the history that did the purge still has the cursor in memory.
    let reopened = kr_worker::history::OutputHistory::read_spool(&directory, SpoolLayout::DEFAULT)
        .expect("the archive reads what is left");
    assert_eq!(
        reopened.oldest_retained_cursor(),
        history.next_cursor(),
        "the boundary the purge wrote is where the output got to"
    );
    assert!(reopened.next_cursor() > 0, "and it is not nought");
    let page = reopened.page(0, 1024).expect("a page");
    let gap = page
        .gap
        .as_ref()
        .expect("the range that went reads as a gap");
    assert_eq!(gap.to_cursor.get(), history.next_cursor());
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn a_boundary_this_host_cannot_read_is_reported_rather_than_guessed_at() {
    let directory =
        std::env::temp_dir().join(format!("kr-persist-unreadable-{}", kr_ipc::new_uuid()));
    std::fs::create_dir_all(&directory).expect("the directory");
    std::fs::write(directory.join("boundary"), "not a cursor").expect("an unreadable boundary");
    let mut history =
        kr_worker::history::OutputHistory::with_spool(4, &directory, SpoolLayout::new(8, 1 << 20))
            .expect("a spool");
    history.append(&[b'x'; 16]).expect("append output");
    // A host that recorded where its output got to and cannot read it back does not know what it
    // is missing, so every page says so rather than reporting the silence as completeness.
    let page = history.page(0, 64).expect("a page");
    assert_eq!(
        page.gap.0.and_then(|gap| gap.cause),
        Some(HistoryGapCause::SpoolUnavailable),
        "this host cannot say what came before what it holds"
    );
    assert!(
        !page.bytes.is_empty(),
        "what it does hold is still served, a page at a time"
    );
    // And after an eviction the answer is the same one, for the same reason.
    let taken = history.apply_retention(
        OutputRetention::new(std::time::Duration::from_secs(7 * 24 * 60 * 60), 1 << 30, 0),
        16,
        kr_ipc::now_ms(),
        true,
    );
    assert!(!taken.is_empty());
    assert_eq!(
        history
            .page(0, 64)
            .expect("a page")
            .gap
            .0
            .and_then(|gap| gap.cause),
        Some(HistoryGapCause::SpoolUnavailable)
    );
    std::fs::remove_dir_all(&directory).ok();
}

#[cfg(unix)]
#[tokio::test]
async fn the_output_spool_is_owner_only_like_every_other_state_directory() {
    // KR-REQ-24.26. The spool holds the terminal's own output, so its mode is not a decision this
    // host leaves to the process umask.
    use std::os::unix::fs::PermissionsExt as _;

    let host = host().await;
    {
        let mut session = host.runtime.session();
        session.ingest_output(b"hello\r\n").expect("ingest output");
    }
    let spool = host
        .journal_path
        .parent()
        .and_then(std::path::Path::parent)
        .expect("the environment state directory")
        .join("spool");
    let entries: Vec<std::path::PathBuf> = std::fs::read_dir(&spool)
        .expect("the spool directory exists")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    assert!(!entries.is_empty(), "this session has a spool of its own");
    for entry in entries {
        let mode = std::fs::metadata(&entry)
            .expect("the directory exists")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700, "{} is {mode:o}", entry.display());
    }
}

// ---------------------------------------------------------------------------------------------
// The wire shape of a history gap
// ---------------------------------------------------------------------------------------------

#[test]
fn a_gap_with_no_recorded_cause_is_byte_for_byte_what_an_earlier_build_wrote() {
    // The cause is absent from the wire when the host has no reason recorded, so a gap this build
    // reports to a client built before causes existed decodes there unchanged.
    let gap = kr_protocol::recovery::HistoryGap {
        from_cursor: kr_protocol::scalars::U64::new(0),
        to_cursor: kr_protocol::scalars::U64::new(4096),
        cause: None,
    };
    let encoded = kr_cbor::to_canonical_vec(&gap).expect("encodes");
    let older: EarlierHistoryGap =
        kr_cbor::from_canonical_slice(&encoded, &kr_cbor::Limits::default())
            .expect("an earlier build decodes");
    assert_eq!(older.from_cursor.get(), 0);
    assert_eq!(older.to_cursor.get(), 4096);
    // And a gap an earlier build wrote decodes here, with no cause.
    let round: kr_protocol::recovery::HistoryGap = kr_cbor::from_canonical_slice(
        &kr_cbor::to_canonical_vec(&older).expect("encodes"),
        &kr_cbor::Limits::default(),
    )
    .expect("decodes");
    assert_eq!(round.cause, None);
}

#[test]
fn a_gap_that_carries_a_cause_is_refused_by_a_decoder_built_before_it() {
    // The boundary, stated rather than hidden: `HistoryGap` denies unknown fields, so a client
    // built before this field refuses a gap that carries one. This host only ever sends a cause
    // it has recorded, so the case arises for a gap eviction produced and not for any other.
    let gap = kr_protocol::recovery::HistoryGap {
        from_cursor: kr_protocol::scalars::U64::new(0),
        to_cursor: kr_protocol::scalars::U64::new(4096),
        cause: Some(HistoryGapCause::HostCapacity),
    };
    let encoded = kr_cbor::to_canonical_vec(&gap).expect("encodes");
    assert!(
        kr_cbor::from_canonical_slice::<EarlierHistoryGap>(&encoded, &kr_cbor::Limits::default())
            .is_err(),
        "a decoder built before the field refuses it"
    );
}

/// `HistoryGap` as a build before the cause existed declares it.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct EarlierHistoryGap {
    from_cursor: kr_protocol::scalars::U64,
    to_cursor: kr_protocol::scalars::U64,
}

// ---------------------------------------------------------------------------------------------
// KR-ACC-028: a full journal during native traffic
// ---------------------------------------------------------------------------------------------

/// The application these tests drive: it answers each line it reads with `kr-got:` and the line,
/// and says `kr-interrupted.` when the interrupt reaches it.
///
/// It empties its field separator once, for the whole script, and not for each `read` with
/// `IFS= read`. macOS's `/bin/sh` is bash 3.2, which runs the trap for a signal that reaches it
/// while `read` waits inside that `read`, and frees the `read`'s temporary assignment when the
/// trap's command ends. The `read` then splits the next line it is given on memory it no longer
/// owns, and drops the line's last character when that memory holds it and holds no character
/// before it in the line. An assignment for the whole script is not freed by the trap.
#[cfg(unix)]
const READING_APPLICATION: &str = "stty -echo; IFS=; trap 'printf \"kr-interrupted.\\n\"' INT; \
     printf 'kr-ready.\\n'; \
     while :; do if read -r line; then printf 'kr-got:%s\\n' \"$line\"; fi; done";

/// KR-REQ-07.57: with the journal full, raw input and the interrupt under the live lease keep
/// working, while a typed mutation and an approval are refused with `STORAGE_UNAVAILABLE` before
/// anything is dispatched, leaving nothing behind to be retried.
///
/// Unix only: its root program is a POSIX script that turns off echo, traps the interrupt signal and
/// reads a line at a time, none of which PowerShell expresses the same way, and the interrupt it
/// drives is a POSIX signal to a process group. The store-side halves of this contract - a full
/// store refusing a rich mutation and still taking the interrupt and the close - are covered on
/// Windows by [`a_full_durable_store_refuses_a_new_mutation_before_anything_is_dispatched`] and
/// [`a_store_that_cannot_be_read_still_takes_the_interrupt_and_the_close`], whose root shell is only
/// a keep-alive; the worker's own `tests/windows.rs` drives a real console and PowerShell.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_journal_fences_a_rich_mutation_while_raw_input_keeps_flowing() {
    // KR-ACC-028: the journal is filled while the input lease is live and an application is
    // reading from the terminal and answering it; the bytes the person types still reach it and
    // the interrupt still interrupts it, while a rich mutation and the answer to a pending
    // decision are refused before anything is dispatched, and nothing is left behind for a replay
    // to find. Then the store is given room again and recovers, and nothing the fence refused is
    // dispatched afterwards: what was refused stays refused until it is asked for again.
    let host = host_running(READING_APPLICATION).await;
    produced(&host.runtime, b"kr-ready.").await;
    let mut client = cli(&host).await;
    // A decision is pending, asked by an agent in this session while the store was working.
    let asker = kr_worker::questions::binding::VerifiedSource {
        process: kr_ipc::identity::current_process_start_identity().expect("a process identity"),
        executable: Some("kr-test-agent".to_owned()),
        session_member: true,
        ancestry: true,
        launch_channel: true,
        connection_id: kr_protocol::ids::ConnectionId::new(kr_ipc::new_uuid()),
    };
    let now = || kr_worker::questions::Now {
        utc_ms: kr_ipc::now_ms(),
        boot_ms: kr_ipc::clock::boot_elapsed_ms(),
    };
    let (asked, _) = host
        .service
        .questions()
        .create(
            &asker,
            &kr_protocol::question::QuestionCreateParams {
                session_id: host.session_id,
                request_id: "push-anyway".to_owned(),
                kind: kr_protocol::question::QuestionKind::Confirm,
                context: "Two tests are failing.".to_owned(),
                question: "Push the branch anyway?".to_owned(),
                choices: Vec::new(),
                agent_name: Nullable::some("kr-test-agent".to_owned()),
                requested_expiry_ms: Nullable::some(kr_protocol::scalars::DurationMs::new(600_000)),
                wait_ms: Nullable::null(),
            },
            now(),
            kr_worker::testing::order_stamp(0),
        )
        .expect("the agent asks while the store is working");

    // An attachment and the input lease, taken while the store is still working.
    let attachment: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &attach_params(host.session_id),
        )
        .await
        .expect("reaches the worker")
        .map(|value| value.to_typed().expect("decodes"))
        .expect("attaches");
    let lease: kr_protocol::input::InputAcquireResult = client
        .mutate(
            Method::InputAcquire,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &kr_protocol::input::InputAcquireParams {
                session_id: host.session_id,
                attachment_id: attachment.attachment.attachment_id,
                expected_epoch: Nullable::null(),
            },
        )
        .await
        .expect("reaches the worker")
        .map(|value| value.to_typed().expect("decodes"))
        .expect("acquires the lease");

    {
        let mut session = host.runtime.session();
        let refusal = fill_the_store(session.journal_mut().expect("a journal"));
        assert!(refusal.to_string().contains("full"), "{refusal}");
    }

    // The terminal keeps working. Raw input under the live lease is section 11's exception, and a
    // keystroke never waited for a durable write in the first place.
    for sequence in 0..4 {
        let written: kr_protocol::input::InputWriteResult = client
            .request(
                Method::InputWrite,
                &kr_protocol::input::InputWriteParams {
                    session_id: host.session_id,
                    attachment_id: attachment.attachment.attachment_id,
                    epoch: lease.lease.epoch,
                    sequence: kr_protocol::ids::InputSequence::new(sequence),
                    input: kr_protocol::input::InputContent::Bytes {
                        bytes: kr_protocol::scalars::Bytes::new(
                            format!("kr-typed-{sequence}\n").into_bytes(),
                        ),
                    },
                },
            )
            .await
            .expect("reaches the worker")
            .map(|value| value.to_typed().expect("decodes"))
            .expect("the terminal still takes input with a full store");
        assert_eq!(written.sequence.get(), sequence);
    }
    // And the application reads every line of it.
    produced(&host.runtime, b"kr-got:kr-typed-3").await;
    let seen = retained(&host.runtime);
    for sequence in 0..4 {
        assert!(
            carries(&seen, format!("kr-got:kr-typed-{sequence}").as_bytes()),
            "line {sequence} reached the application"
        );
    }

    // Rich work is fenced, and the refusal is a refusal rather than an uncertain outcome.
    let action_id = ActionId::new(kr_ipc::new_uuid());
    let refused = client
        .mutate(
            Method::SessionAttach,
            action_id,
            target(&host),
            &attach_params(host.session_id),
        )
        .await
        .expect("reaches the worker")
        .expect_err("a full store fences rich work");
    assert_eq!(refused.code, ErrorCode::StorageUnavailable);
    // An approval is rich work too. Answering the pending decision is refused at the same point,
    // before anything is dispatched, and the decision is still waiting afterwards: nothing was
    // decided that this host could not record.
    let approval = client
        .mutate(
            Method::QuestionAnswer,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &kr_protocol::question::QuestionAnswerParams {
                session_id: host.session_id,
                question_id: asked.question.question_id,
                expected_revision: asked.question.revision,
                answer: kr_protocol::question::QuestionAnswer::Decision { decided: true },
            },
        )
        .await
        .expect("reaches the worker")
        .expect_err("a full store fences an approval");
    assert_eq!(approval.code, ErrorCode::StorageUnavailable);
    let (still, _) = host
        .service
        .questions()
        .read_own(
            &asker,
            &kr_protocol::question::QuestionReadOwnParams {
                session_id: host.session_id,
                question_id: asked.question.question_id,
                caller_token: asked.caller_token.clone(),
                wait_ms: Nullable::null(),
            },
            now(),
        )
        .expect("the agent reads its question");
    assert_eq!(
        still.question.state,
        kr_protocol::question::QuestionState::Pending,
        "the refused answer decided nothing"
    );

    // Section 7's other exception, through the same admission path the refusal above took: the
    // interrupt is the one way a person has of stopping a running command on a host whose store
    // has failed, so a full journal must not take it away. This is a mutation, so it passes the
    // posture check, the duplicate-suppression read and the outstanding read, each of which the
    // full store can refuse.
    // Each interrupt the application has not said it took is sent again, and each one is accepted
    // by the full store: an interrupt that reaches a shell just before it waits is taken late.
    let interrupted = interrupt_until_said(&host, &mut client, &attachment, &lease).await;
    assert_eq!(interrupted.lease.epoch, lease.lease.epoch);

    // And nothing can replay it: the store holds no record of the action at all, so there is no
    // dispatch marker for a recovery to turn into an uncertain outcome.
    {
        let mut session = host.runtime.session();
        let journal = session.journal_mut().expect("a journal");
        let caller = ActorId::new(format!("local:{}", kr_ipc::paths::current_uid()))
            .expect("the local caller");
        assert!(
            journal.read(caller, action_id).expect("reads").is_none(),
            "a fenced mutation leaves nothing to replay"
        );
        assert!(!session.durability_posture().admits(WorkClass::RichMutation));
        assert!(
            session
                .durability_posture()
                .admits(WorkClass::NativeTerminal)
        );
    }

    // The store is given room again, as a disk that was cleared is, and the next maintenance pass
    // recovers it: the interval durable writing was lost is written down first, and rich work is
    // admitted again.
    {
        let mut session = host.runtime.session();
        session
            .journal_mut()
            .expect("a journal")
            .release_size_cap()
            .expect("the store can grow again");
    }
    host.service.recover_storage_now();
    {
        let session = host.runtime.session();
        assert!(
            session.durability_posture().admits(WorkClass::RichMutation),
            "the store recovered"
        );
        assert!(
            !session
                .journal()
                .expect("a journal")
                .recovery_gaps()
                .expect("reads the gaps")
                .is_empty(),
            "the interval durable writing was lost is written down"
        );
    }

    // Nothing the fence refused is dispatched now that the store could take it. The refused
    // attach has no receipt and made no attachment, and the refused answer decided nothing:
    // KR-ACC-028's "never replay volatile requests" holds across the recovery, not only during
    // the fault.
    {
        let mut session = host.runtime.session();
        assert_eq!(
            session.attachments().len(),
            1,
            "the refused attach made no attachment"
        );
        let caller = ActorId::new(format!("local:{}", kr_ipc::paths::current_uid()))
            .expect("the local caller");
        assert!(
            session
                .journal_mut()
                .expect("a journal")
                .read(caller, action_id)
                .expect("reads")
                .is_none(),
            "the refused mutation was not replayed into the recovered store"
        );
    }
    let (after, _) = host
        .service
        .questions()
        .read_own(
            &asker,
            &kr_protocol::question::QuestionReadOwnParams {
                session_id: host.session_id,
                question_id: asked.question.question_id,
                caller_token: asked.caller_token.clone(),
                wait_ms: Nullable::null(),
            },
            now(),
        )
        .expect("the agent reads its question");
    assert_eq!(
        after.question.state,
        kr_protocol::question::QuestionState::Pending,
        "the refused answer was not replayed either"
    );

    // Work asked for again is admitted as new work, which is the only way it reaches the host.
    let admitted: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &attach_params(host.session_id),
        )
        .await
        .expect("reaches the worker")
        .map(|value| value.to_typed().expect("decodes"))
        .expect("the recovered store takes rich work again");
    assert_ne!(
        admitted.attachment.attachment_id,
        attachment.attachment.attachment_id
    );
    // And the application still answers what is typed.
    let written: kr_protocol::input::InputWriteResult = client
        .request(
            Method::InputWrite,
            &kr_protocol::input::InputWriteParams {
                session_id: host.session_id,
                attachment_id: attachment.attachment.attachment_id,
                epoch: lease.lease.epoch,
                sequence: kr_protocol::ids::InputSequence::new(4),
                input: kr_protocol::input::InputContent::Bytes {
                    bytes: kr_protocol::scalars::Bytes::new(b"kr-typed-4\n".to_vec()),
                },
            },
        )
        .await
        .expect("reaches the worker")
        .map(|value| value.to_typed().expect("decodes"))
        .expect("the terminal takes input after the recovery");
    assert_eq!(written.sequence.get(), 4);
    produced(&host.runtime, b"kr-got:kr-typed-4").await;
}

/// The application the test above drives, which KR-REQ-07.57's raw input and interrupt are shown
/// on, answers a line typed right after an interrupt whole, whatever printable character ends it.
///
/// Each printable ASCII character but the space ends one such line. The last character of a line is
/// the one an application that splits its input on the wrong set of characters drops, so the one
/// line the test above types finds a lost character only now and then, and these look for it at the
/// end of ninety-four lines.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_character_typed_after_an_interrupt_reaches_the_application() {
    let host = host_running(READING_APPLICATION).await;
    produced(&host.runtime, b"kr-ready.").await;
    let mut client = cli(&host).await;
    let attachment: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &attach_params(host.session_id),
        )
        .await
        .expect("reaches the worker")
        .map(|value| value.to_typed().expect("decodes"))
        .expect("attaches");
    let lease: kr_protocol::input::InputAcquireResult = client
        .mutate(
            Method::InputAcquire,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &kr_protocol::input::InputAcquireParams {
                session_id: host.session_id,
                attachment_id: attachment.attachment.attachment_id,
                expected_epoch: Nullable::null(),
            },
        )
        .await
        .expect("reaches the worker")
        .map(|value| value.to_typed().expect("decodes"))
        .expect("acquires the lease");

    for (index, character) in (b'!'..=b'~').enumerate() {
        // The interrupt has reached the application, which is what the next line is typed after.
        interrupt_until_said(&host, &mut client, &attachment, &lease).await;
        let line = format!("L{index:02}{}", char::from(character));
        let _: kr_protocol::input::InputWriteResult = client
            .request(
                Method::InputWrite,
                &kr_protocol::input::InputWriteParams {
                    session_id: host.session_id,
                    attachment_id: attachment.attachment.attachment_id,
                    epoch: lease.lease.epoch,
                    sequence: kr_protocol::ids::InputSequence::new(index as u64),
                    input: kr_protocol::input::InputContent::Bytes {
                        bytes: kr_protocol::scalars::Bytes::new(format!("{line}\n").into_bytes()),
                    },
                },
            )
            .await
            .expect("reaches the worker")
            .map(|value| value.to_typed().expect("decodes"))
            .expect("the terminal takes input after an interrupt");
        assert_eq!(
            answer_beginning(&host.runtime, &format!("kr-got:L{index:02}")).await,
            format!("kr-got:{line}"),
            "the application got the line typed after interrupt {index} whole"
        );
    }
}

/// Interrupts the application until it has said it took the interrupt, and returns the lease the
/// last interrupt was accepted under.
///
/// A shell runs a trap for a signal that reaches it while it waits for input. A signal that reaches
/// it just before it starts to wait is held until something wakes the wait: the next line, or
/// another signal. So an interrupt the application has not said it took within half a second is
/// sent again. What the application had said before the first interrupt is counted first, so only
/// what it says after that counts: the count only has to rise by one. The caller has waited for the
/// answer to the line it typed after the previous interrupt, and a shell runs a trap for a signal
/// sent before a line arrives before it answers that line, so no reply to an earlier interrupt is
/// counted here.
#[cfg(unix)]
async fn interrupt_until_said(
    host: &Host,
    client: &mut LocalClient,
    attachment: &kr_protocol::attachment::SessionAttachResult,
    lease: &kr_protocol::input::InputAcquireResult,
) -> kr_protocol::input::InputLeaseResult {
    let said = carried_times(&retained(&host.runtime), b"kr-interrupted.") + 1;
    let started = tokio::time::Instant::now();
    loop {
        let sent: kr_protocol::input::InputLeaseResult = client
            .mutate(
                Method::InputInterrupt,
                ActionId::new(kr_ipc::new_uuid()),
                target(host),
                &kr_protocol::input::InputInterruptParams {
                    session_id: host.session_id,
                    attachment_id: attachment.attachment.attachment_id,
                    epoch: lease.lease.epoch,
                    action: kr_protocol::input::InterruptAction::NativeInterrupt,
                },
            )
            .await
            .expect("reaches the worker")
            .map(|value| value.to_typed().expect("decodes"))
            .expect("the worker takes the interrupt");
        for _ in 0..25 {
            if carried_times(&retained(&host.runtime), b"kr-interrupted.") >= said {
                return sent;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            started.elapsed() < LIVENESS_DEADLINE,
            "waited {:?} for the application to say it took an interrupt",
            started.elapsed()
        );
    }
}

/// Waits until the session's retained output carries a whole line that begins with `prefix`, and
/// returns that line without its ending.
#[cfg(unix)]
async fn answer_beginning(runtime: &SessionRuntime, prefix: &str) -> String {
    let started = tokio::time::Instant::now();
    loop {
        let seen = retained(runtime);
        let text = String::from_utf8_lossy(&seen);
        if let Some(start) = text.find(prefix)
            && let Some(length) = text[start..].find("\r\n")
        {
            return text[start..start + length].to_owned();
        }
        assert!(
            started.elapsed() < LIVENESS_DEADLINE,
            "waited {:?} for a line beginning {prefix:?} in the session's retained output",
            started.elapsed()
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// The word the answer names as `provenance` on the wire, when it names one.
fn provenance_on_the_wire(answer: &kr_protocol::envelope::ParamsValue) -> Option<String> {
    answer
        .as_value()
        .as_map()
        .expect("an answer is a map")
        .get("provenance")
        .map(|member| member.as_text().expect("a word").to_owned())
}

/// Sends the interrupt `action_id` names and returns the answer.
async fn interrupt_as(
    client: &mut LocalClient,
    host: &Host,
    action_id: ActionId,
    attachment_id: kr_protocol::ids::AttachmentId,
    epoch: kr_protocol::ids::InputLeaseEpoch,
) -> kr_protocol::envelope::ParamsValue {
    client
        .mutate(
            Method::InputInterrupt,
            action_id,
            target(host),
            &kr_protocol::input::InputInterruptParams {
                session_id: host.session_id,
                attachment_id,
                epoch,
                action: kr_protocol::input::InterruptAction::NativeInterrupt,
            },
        )
        .await
        .expect("reaches the worker")
        .expect("the worker takes the interrupt")
}

/// The result `action.read` returns for `action_id`.
async fn result_of(
    client: &mut LocalClient,
    action_id: ActionId,
) -> kr_protocol::envelope::ParamsValue {
    let read: kr_protocol::receipt::ActionReadResult = client
        .request(
            Method::ActionRead,
            &kr_protocol::receipt::ActionReadParams {
                action_id,
                session_id: None,
            },
        )
        .await
        .expect("reaches the worker")
        .expect("the receipt is readable")
        .to_typed()
        .expect("decodes");
    read.result.0.expect("the interrupt's result is kept")
}

/// Writes every kept result that names a provenance back as an earlier package kept it, without
/// the member, and returns how many it rewrote.
fn kept_as_the_earlier_package_kept_it(path: &std::path::Path) -> usize {
    let connection = rusqlite::Connection::open(path).expect("opens the store");
    let kept: Vec<(String, Vec<u8>, Vec<u8>)> = {
        let mut statement = connection
            .prepare("SELECT actor_id, action_id, result FROM results")
            .expect("prepares the read");
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .expect("reads the results")
            .map(|row| row.expect("a row"))
            .collect()
    };
    let mut rewritten = 0;
    for (actor, action, bytes) in kept {
        let kr_cbor::CanonicalValue::Map(map) =
            kr_cbor::decode(&bytes, &kr_cbor::Limits::DEFAULT).expect("a kept result decodes")
        else {
            continue;
        };
        if map.get("provenance").is_none() {
            continue;
        }
        let without: Vec<(String, kr_cbor::CanonicalValue)> = map
            .into_entries()
            .into_iter()
            .filter(|(name, _)| name != "provenance")
            .collect();
        let earlier = kr_cbor::encode(&kr_cbor::CanonicalValue::Map(
            kr_cbor::CanonicalMap::from_entries(without).expect("distinct members"),
        ));
        connection
            .execute(
                "UPDATE results SET result = ?1 WHERE actor_id = ?2 AND action_id = ?3",
                rusqlite::params![earlier, actor, action],
            )
            .expect("rewrites the kept result");
        rewritten += 1;
    }
    rewritten
}

/// KR-REQ-12.09: an interrupt is a keyed mutation, so the worker keeps its result and sends the
/// kept result again on a repeat and on `action.read`. The provenance is part of what is kept: both
/// return what the first answer named, and a result kept without it (by a worker of an earlier
/// package) is returned as kept, never rewritten to name one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeated_interrupt_and_a_read_of_it_return_the_provenance_the_first_answer_named() {
    let host = host().await;
    let mut client = cli(&host).await;
    let attachment: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &attach_params(host.session_id),
        )
        .await
        .expect("reaches the worker")
        .map(|value| value.to_typed().expect("decodes"))
        .expect("attaches");
    let attachment_id = attachment.attachment.attachment_id;
    let lease: kr_protocol::input::InputAcquireResult = client
        .mutate(
            Method::InputAcquire,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &kr_protocol::input::InputAcquireParams {
                session_id: host.session_id,
                attachment_id,
                expected_epoch: Nullable::null(),
            },
        )
        .await
        .expect("reaches the worker")
        .map(|value| value.to_typed().expect("decodes"))
        .expect("acquires the lease");
    let epoch = lease.lease.epoch;

    let action_id = ActionId::new(kr_ipc::new_uuid());
    let first = interrupt_as(&mut client, &host, action_id, attachment_id, epoch).await;
    assert_eq!(
        provenance_on_the_wire(&first).as_deref(),
        Some("terminal_input")
    );
    let first_bytes = kr_cbor::encode(first.as_value());

    let repeated = interrupt_as(&mut client, &host, action_id, attachment_id, epoch).await;
    assert_eq!(
        kr_cbor::encode(repeated.as_value()),
        first_bytes,
        "a repeat of the action is answered with the kept result, provenance included"
    );
    let read = result_of(&mut client, action_id).await;
    assert_eq!(
        kr_cbor::encode(read.as_value()),
        first_bytes,
        "action.read returns the kept result, provenance included"
    );

    assert_eq!(
        kept_as_the_earlier_package_kept_it(&host.journal_path),
        1,
        "the interrupt's result is the one kept result that names a provenance"
    );
    let repeated = interrupt_as(&mut client, &host, action_id, attachment_id, epoch).await;
    assert_eq!(
        provenance_on_the_wire(&repeated),
        None,
        "a result kept without the member is repeated without it"
    );
    let read = result_of(&mut client, action_id).await;
    assert_eq!(
        provenance_on_the_wire(&read),
        None,
        "and is read without it"
    );
    assert_eq!(
        kr_cbor::encode(repeated.as_value()),
        kr_cbor::encode(read.as_value())
    );
    close(&mut client, &host).await;
}

/// KR-REQ-07.57: with the journal unreadable, the interrupt and the close still work, the close
/// says its durability is volatile, and a second close is answered against the session itself
/// rather than against a receipt the store could not keep.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_store_that_cannot_be_read_still_takes_the_interrupt_and_the_close() {
    // KR-ACC-028 and section 7's two exceptions, against a store that fails its *reads* rather
    // than its writes. Admission asks the journal twice before anything is dispatched, for the
    // action that may supersede this one and for how many the caller already has outstanding.
    // Those reads protect a new rich action. An authorised stop and a native interrupt are
    // neither, so a store that cannot answer them must not take away the one way a person has of
    // stopping a running command, nor the way they end the session.
    let host = host().await;
    let mut client = cli(&host).await;
    let attachment: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &attach_params(host.session_id),
        )
        .await
        .expect("reaches the worker")
        .map(|value| value.to_typed().expect("decodes"))
        .expect("attaches");
    let lease: kr_protocol::input::InputAcquireResult = client
        .mutate(
            Method::InputAcquire,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &kr_protocol::input::InputAcquireParams {
                session_id: host.session_id,
                attachment_id: attachment.attachment.attachment_id,
                expected_epoch: Nullable::null(),
            },
        )
        .await
        .expect("reaches the worker")
        .map(|value| value.to_typed().expect("decodes"))
        .expect("acquires the lease");

    // The receipt table goes, which is what both admission reads read. This is the shape of a
    // store whose file a person or another program has damaged under a running host.
    {
        let connection = rusqlite::Connection::open(&host.journal_path).expect("opens the store");
        connection
            .execute_batch("DROP TABLE receipts;")
            .expect("takes the receipt table away");
    }

    // Rich work is refused, because the reads that protect it cannot answer.
    let refused = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &attach_params(host.session_id),
        )
        .await
        .expect("reaches the worker")
        .expect_err("a store that cannot be read fences rich work");
    assert_eq!(refused.code, ErrorCode::StorageUnavailable);

    // The interrupt passes the same gates.
    let interrupted: kr_protocol::input::InputLeaseResult = client
        .mutate(
            Method::InputInterrupt,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &kr_protocol::input::InputInterruptParams {
                session_id: host.session_id,
                attachment_id: attachment.attachment.attachment_id,
                epoch: lease.lease.epoch,
                action: kr_protocol::input::InterruptAction::NativeInterrupt,
            },
        )
        .await
        .expect("reaches the worker")
        .map(|value| value.to_typed().expect("decodes"))
        .expect("an unreadable store does not take the interrupt away");
    assert_eq!(interrupted.lease.epoch, lease.lease.epoch);

    // And so does the authorised stop, whose receipt is what it loses rather than its effect.
    let closed: kr_protocol::session::SessionCloseResult = client
        .mutate(
            Method::SessionClose,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &kr_protocol::session::SessionCloseParams {
                session_id: host.session_id,
            },
        )
        .await
        .expect("reaches the worker")
        .map(|value| value.to_typed().expect("decodes"))
        .expect("an unreadable store does not take the stop away");
    assert_eq!(
        closed.durability,
        kr_protocol::session::Durability::Volatile,
        "the close says what it lost rather than claiming a receipt it could not write"
    );
    assert_eq!(closed.session_id, host.session_id);
    // The same stop asked for again, under a new action identifier. There is no receipt to
    // de-duplicate it against, so it is answered from the session: the closure already under way,
    // not a second one.
    let again: kr_protocol::session::SessionCloseResult = client
        .mutate(
            Method::SessionClose,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &kr_protocol::session::SessionCloseParams {
                session_id: host.session_id,
            },
        )
        .await
        .expect("reaches the worker")
        .map(|value| value.to_typed().expect("decodes"))
        .expect("a repeated stop is answered rather than refused");
    assert_eq!(again.session_id, host.session_id);
    assert_ne!(
        again.state,
        kr_protocol::session::SessionState::Live,
        "the repeat joins the closure rather than finding a live session"
    );
    assert_eq!(again.durability, kr_protocol::session::Durability::Volatile);
    // The close was asked for above: its own steps, the drain among them, end before the
    // fixture's directory is removed.
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        host.runtime.wait_closed(),
    )
    .await
    .expect("the session's closure finishes after the stops were answered");
}

/// KR-REQ-07.57: a condition the store has already reported fences typed mutations before the
/// next write, and the authorised stop still goes through with volatile durability.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_condition_the_store_already_reported_fences_rich_work_before_the_next_write() {
    // KR-REQ-24.23 and the seam together. A store that has told this host it cannot be trusted
    // does not have to refuse the *next* statement for the work that statement is part of to be
    // work this host must not start: a value nothing can decode leaves the rows around it
    // perfectly writable, and a mutation admitted over that would be a mutation this host had
    // already said it could not account for.
    let host = host().await;
    {
        // A stored value this build cannot read, which is the condition that does not repeat
        // itself on the next write.
        let mut session = host.runtime.session();
        let journal = session.journal_mut().expect("a journal");
        journal.accept(&submission(7, 7)).expect("accepts");
        journal.checkpoint().expect("checkpoints");
    }
    let path = host.journal_path.clone();
    rusqlite::Connection::open(&path)
        .expect("the same database")
        .execute(
            "UPDATE outbox SET stream = 'a stream no build writes' WHERE cursor = 1",
            [],
        )
        .expect("writes an undecodable row");
    {
        let session = host.runtime.session();
        let journal = session.journal().expect("a journal");
        assert!(
            journal.outbox_after(0, 64).is_err(),
            "the row is unreadable"
        );
    }
    assert_eq!(
        host.runtime
            .session()
            .health()
            .condition()
            .fault()
            .map(|fault| fault.kind),
        Some(FaultKind::Corrupt)
    );

    // The next write would succeed on its own, and the mutation is refused anyway.
    let mut client = cli(&host).await;
    let outcome = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &attach_params(host.session_id),
        )
        .await
        .expect("the call reaches the worker");
    let failure = outcome.expect_err("rich work is fenced by the condition already reported");
    assert_eq!(failure.code, ErrorCode::StorageUnavailable);
    assert!(failure.message.contains("read back"), "{}", failure.message);

    // And the authorised stop is not: section 7's exception survives the condition.
    let result = closed(&mut client, &host).await;
    assert_eq!(result.durability, Durability::Volatile);
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-23.48: state-recovery reads bounded by cursor, range and authority
// ---------------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_history_page_is_bounded_by_the_cursor_and_the_range_it_names() {
    // KR-REQ-23.48 for `history.page`'s cursor and range. The row's other reads -
    // `events.subscribe`, `events.snapshot` and `action.read` - and present view authority over
    // their subject are proved in `tests/recovery_reads.rs`.
    let host = host().await;
    let mut client = cli(&host).await;
    {
        let mut session = host.runtime.session();
        for _ in 0..8 {
            session.ingest_output(&[b'x'; 1024]).expect("ingest output");
        }
    }
    // The cursor bounds where it starts.
    let page: kr_protocol::recovery::HistoryPageResult = client
        .request(
            Method::HistoryPage,
            &kr_protocol::recovery::HistoryPageParams {
                session_id: host.session_id,
                from_cursor: U64::new(2048),
                max_bytes: U64::new(512),
            },
        )
        .await
        .expect("reaches the worker")
        .map(|value| value.to_typed().expect("decodes"))
        .expect("a page");
    assert_eq!(page.from_cursor.get(), 2048);
    // And the range bounds how much it carries.
    assert_eq!(page.bytes.len(), 512);
    assert_eq!(page.next_cursor.get(), 2048 + 512);
    // A page asked for beyond every bound is still bounded.
    let bounded: kr_protocol::recovery::HistoryPageResult = client
        .request(
            Method::HistoryPage,
            &kr_protocol::recovery::HistoryPageParams {
                session_id: host.session_id,
                from_cursor: U64::new(0),
                max_bytes: U64::new(u64::MAX),
            },
        )
        .await
        .expect("reaches the worker")
        .map(|value| value.to_typed().expect("decodes"))
        .expect("a page");
    assert!(
        bounded.bytes.len() as u64 <= kr_protocol::recovery::MAX_HISTORY_PAGE_BYTES,
        "a page never carries more than the protocol's bound"
    );
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-07.68: what the persistence contract covers
// ---------------------------------------------------------------------------------------------

#[test]
fn the_store_declarations_say_what_survives_a_daemon_restart_and_what_a_crash_ends() {
    // Section 7: *the persistence contract covers network loss and control-daemon restart. A
    // worker crash or host reboot ends the affected live process execution.* The store
    // declarations are where that is decidable: what survives a daemon restart is what the
    // worker's own journal holds, and what a worker crash ends is the live execution, which is
    // why a crash's closure is recorded by the controller rather than resumed.
    use kr_worker::persistence::stores;

    for name in ["receipts", "results", "closure", "session", "journal_gaps"] {
        let store = stores::store(name).expect("a declaration");
        assert_eq!(
            store.durability,
            stores::Durability::CrashDurable,
            "{name} survives a daemon restart"
        );
    }
    // The live parser and the session's own memory do not survive the process that holds them,
    // which is what "a worker crash ends the live execution" means in this host.
    let resident = stores::store("resident history").expect("a declaration");
    assert_eq!(resident.durability, stores::Durability::ProcessMemory);
    assert_eq!(resident.reconciliation, stores::Reconciliation::NotRestored);
    // And a crashed session's record is the archive's to serve rather than a worker's to resume.
    let closure = stores::store("closure").expect("a declaration");
    assert!(closure.served_by_archive);
    assert_eq!(closure.cleanup, stores::Cleanup::ArchiveService);
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-24.26: owner-only local state
// ---------------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn the_state_directories_this_host_creates_are_owner_only() {
    // KR-REQ-24.26 on this machine. The headless Linux limitation is documented in
    // docs/host/README.md and is about key storage rather than about these directories.
    let host = host().await;
    let mut directory = host.journal_path.parent().expect("a parent").to_path_buf();
    // Every directory from the journal up to the environment's state root is owner-only.
    for _ in 0..3 {
        assert_owner_only(&directory);
        let Some(parent) = directory.parent() else {
            break;
        };
        directory = parent.to_path_buf();
    }
}

#[cfg(unix)]
fn assert_owner_only(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt as _;

    let mode = std::fs::metadata(path)
        .expect("the directory exists")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o700, "{} is {mode:o}", path.display());
}

/// Reads a directory's access-control list, and returns why it is not owner-only, or `None`.
///
/// Windows has no mode bits, so the question the Unix check asks of `0700` is asked of the list,
/// read from a handle on the directory: it belongs to this account and grants no account the machine
/// does not already trust.
#[cfg(windows)]
fn not_owner_only(path: &std::path::Path) -> Option<String> {
    use std::os::windows::fs::OpenOptionsExt as _;
    use std::os::windows::io::AsHandle as _;

    // The flag that lets a program open a directory at all.
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

    let handle = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
    {
        Ok(handle) => handle,
        Err(error) => return Some(format!("{} could not be opened: {error}", path.display())),
    };
    match kr_ipc::paths::check_access_list(handle.as_handle(), &path.display().to_string(), false) {
        Ok(()) => None,
        Err(refusal) => Some(format!("{refusal:?}")),
    }
}

#[cfg(windows)]
fn assert_owner_only(path: &std::path::Path) {
    if let Some(reason) = not_owner_only(path) {
        panic!("{} is not owner-only: {reason}", path.display());
    }
}

/// KR-REQ-24.26: the owner-only check reads the access-control list, so a directory whose list has
/// been widened is refused. Today's check, that the directory merely exists, passes a widened one;
/// this is the case that fails against it.
#[cfg(windows)]
#[test]
fn a_widened_state_directory_is_not_owner_only() {
    let root = tempfile::tempdir().expect("a directory");
    let owned = root.path().join("owned");
    kr_ipc::paths::create_private_directory(&owned).expect("an owner-only directory");
    // The negative control: as created, it is owner-only.
    assert!(
        not_owner_only(&owned).is_none(),
        "a directory this host created is owner-only"
    );

    // Widened to grant Everyone, which the check must refuse.
    let output = std::process::Command::new("icacls.exe")
        .args([owned.as_os_str(), "/grant".as_ref(), "*S-1-1-0:F".as_ref()])
        .output()
        .expect("icacls runs");
    assert!(
        output.status.success(),
        "icacls: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        not_owner_only(&owned).is_some(),
        "a directory that grants Everyone is not owner-only"
    );
}

/// A record handed to the writer with a request to be told is answered after it is on disk, a write
/// that cannot be made is answered `false`, and two requests merged into one write are both
/// answered. The lifecycle of a server waits for this answer before the server is used.
#[tokio::test]
async fn kr_req_07_60_the_writer_of_the_owned_record_says_whether_a_record_was_written() {
    let path = journal_path("owned-acknowledged");
    let session_id = fixture_session();
    let identity = |pid: u64| {
        kr_protocol::identity::ProcessStartIdentity::new(
            pid,
            kr_protocol::identity::ProcessStartSource::MacosProcBsdInfo,
            pid * 3,
        )
    };
    let record = |processes: Vec<u64>| kr_worker::ownership::OwnedRecord {
        boot: kr_ipc::identity::boot_identity().ok(),
        root: identity(10),
        processes: processes.into_iter().map(identity).collect(),
        cgroup: None,
        boundary: "the terminal's process group".to_owned(),
        limits: Vec::new(),
        backends: vec![identity(11)],
    };
    let journal = Journal::open(&path).expect("opens");

    // The record is on disk when the answer comes.
    let writer = kr_worker::owned_writer::OwnedWriter::start(
        path.clone(),
        session_id,
        None,
        std::sync::Arc::clone(journal.health()),
    )
    .expect("the thread starts");
    let first = record(vec![10, 11]);
    let answer = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        writer.submit_acknowledged(first.clone()),
    )
    .await
    .expect("an answer comes")
    .expect("the thread answers");
    assert!(answer, "the write was made");
    assert_eq!(
        journal.read_owned(session_id).expect("reads"),
        Some(first),
        "and the record is the one that was handed over"
    );

    // Requests that merge into one write are all answered, and the latest record is the one on
    // disk. The journal is held by a transaction of this test from before the first of three
    // requests until after the last, so the thread cannot finish a write until all three are
    // queued: at least two of them are one batch whatever the scheduler does.
    let holder = rusqlite::Connection::open(&path).expect("a second connection");
    holder
        .execute_batch("BEGIN IMMEDIATE")
        .expect("holds the journal's write lock");
    let (third, fourth) = (record(vec![10, 11, 12]), record(vec![10, 11, 12, 13]));
    let blocked = writer.submit_acknowledged(record(vec![10]));
    let (third_answer, fourth_answer) = (
        writer.submit_acknowledged(third),
        writer.submit_acknowledged(fourth.clone()),
    );
    holder.execute_batch("COMMIT").expect("lets the journal go");
    drop(holder);
    for answer in [blocked, third_answer, fourth_answer] {
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(60), answer)
                .await
                .expect("an answer comes")
                .expect("the thread answers"),
            "every request is told its write was made"
        );
    }
    assert_eq!(
        journal.read_owned(session_id).expect("reads"),
        Some(fourth),
        "and the latest record is the one on disk"
    );

    // An answer follows the write it reports: while another connection holds the journal's write
    // lock past the writer's own wait, the write fails, and a writer that answered before it wrote
    // would have said it was made.
    let holder = rusqlite::Connection::open(&path).expect("a second connection");
    holder
        .execute_batch("BEGIN IMMEDIATE")
        .expect("holds the journal's write lock");
    let refused = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        writer.submit_acknowledged(record(vec![10, 11, 12, 13, 14])),
    )
    .await
    .expect("an answer comes")
    .expect("the thread answers");
    assert!(
        !refused,
        "a write the journal's lock prevented is not reported as made"
    );
    holder
        .execute_batch("ROLLBACK")
        .expect("lets the journal go");
    drop(holder);
    drop(writer);
    drop(journal);

    // A write that cannot be made is answered false.
    let unwritable = kr_worker::owned_writer::OwnedWriter::start(
        path.parent().expect("a parent").to_path_buf(),
        session_id,
        None,
        kr_worker::persistence::JournalHealth::shared(),
    )
    .expect("the thread starts");
    let answer = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        unwritable.submit_acknowledged(record(vec![10, 11])),
    )
    .await
    .expect("an answer comes")
    .expect("the thread answers");
    assert!(
        !answer,
        "a directory is not a journal, and the answer says so"
    );
    drop(unwritable);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

/// A caller that hands over a newer record and asks to be told while a refused record waits to be
/// tried again is told what became of the newer one, which is written; the refused record is not
/// written over it.
#[tokio::test]
async fn kr_req_07_60_a_request_to_be_told_that_comes_while_a_refused_record_waits_is_answered() {
    let path = journal_path("owned-refused-then-asked");
    let session_id = fixture_session();
    let journal = Journal::open(&path).expect("opens");
    let writer = kr_worker::owned_writer::OwnedWriter::start(
        path.clone(),
        session_id,
        None,
        std::sync::Arc::clone(journal.health()),
    )
    .expect("starts the writer");
    let holder = rusqlite::Connection::open(&path).expect("opens a second connection");
    holder
        .execute_batch("BEGIN IMMEDIATE")
        .expect("takes the write lock");
    let identity = |pid: u64| {
        kr_protocol::identity::ProcessStartIdentity::new(
            pid,
            kr_protocol::identity::ProcessStartSource::MacosProcBsdInfo,
            pid * 3,
        )
    };
    let refused = kr_worker::ownership::OwnedRecord {
        boot: None,
        root: identity(10),
        processes: vec![identity(10), identity(11)],
        cgroup: None,
        boundary: "the terminal's process group".to_owned(),
        limits: Vec::new(),
        backends: Vec::new(),
    };
    let newer = kr_worker::ownership::OwnedRecord {
        processes: vec![identity(10)],
        ..refused.clone()
    };
    writer.submit(refused);
    let started = std::time::Instant::now();
    while !writer.last_write_failed() {
        assert!(
            started.elapsed() < LIVENESS_DEADLINE,
            "waited {LIVENESS_DEADLINE:?} for the journal to refuse the write"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    holder.execute_batch("COMMIT").expect("lets go");
    let answer = tokio::time::timeout(LIVENESS_DEADLINE, writer.submit_acknowledged(newer.clone()))
        .await
        .expect("an answer comes")
        .expect("the thread answers");
    assert!(answer, "the newer record was written");
    assert_eq!(
        journal.read_owned(session_id).expect("reads"),
        Some(newer),
        "and it is the record on disk"
    );
    drop(writer);
    drop(holder);
    drop(journal);
    std::fs::remove_dir_all(path.parent().expect("a parent")).ok();
}

/// Section 9, KR-REQ-20.20: a host that looks again at the host's output cap applies the byte caps
/// and removes no output by age. The pass that comes before it looked at the clocks; the look does
/// not, so it cannot know that the platform's time service stopped keeping the clock in between,
/// and output that only a clock it cannot prove calls expired is output it keeps.
///
/// The first pass finds the host over its cap while another host holds the lock, and cannot write
/// the boundary, so it removes nothing, though the session's one segment is a week old. Then the
/// time service loses its qualification and the boundary can be written again. The lock stays held
/// across two looks: nothing is removed, by age or for the cap. Once the lock is let go the look
/// that takes it gives up the output for the cap. The looks are the host's own maintenance loop's,
/// started with the worker, and not a copy of its calls.
#[cfg(unix)]
#[tokio::test]
async fn a_host_looking_again_at_the_output_cap_removes_no_output_by_age() {
    use std::time::Duration;

    use kr_worker::action::adapter::RecordedTimeAdapter;

    let adapter = RecordedTimeAdapter::new(unix_reading(true));
    let host = host_started(
        0,
        a_spool_that_puts_the_host_over_its_cap(8),
        time_sources_over(&adapter),
        "sleep 30",
    )
    .await;
    let environment = host._temp.environment();
    let spools = environment.spool_dir();
    let cap = OutputRetention::DEFAULT.host_cap_bytes;
    assert_eq!(
        kr_worker::history::retained_bytes_under(&spools).expect("host total"),
        cap + 4096,
        "this session's segment puts the host over its cap"
    );

    // Another host is giving up output for the cap. The boundary cannot be written. Everything
    // above is set before the host's own maintenance, which runs once this test first waits, makes
    // its first pass.
    let held = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(spools.join("host-cap.lock"))
        .expect("the lock file");
    kr_flush::lock::try_exclusive(&held).expect("nobody holds the lock");
    let boundary = environment.session_spool(host.session_id).join("boundary");
    std::fs::create_dir(&boundary).expect("a directory where the boundary goes");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while !host.runtime.session().output_awaits_the_host_cap_lock() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the first pass found the host over its cap and the lock held"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // The time service stops keeping the clock, and the boundary can be written again.
    adapter.set(unix_reading(false));
    std::fs::remove_dir(&boundary).expect("the place is free again");

    // Two looks with the lock held.
    let looked = host.service.host_cap_looks();
    while host.service.host_cap_looks() < looked + 2 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the host looked again twice"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        kr_worker::history::retained_bytes_under(&spools).expect("host total"),
        cap + 4096,
        "and removed nothing, by age or for the cap"
    );

    drop(held);
    while host.runtime.session().output_awaits_the_host_cap_lock() {
        assert!(
            tokio::time::Instant::now() < deadline + Duration::from_secs(30),
            "a look took the lock"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        kr_worker::history::retained_bytes_under(&spools).expect("host total"),
        cap,
        "and gave up the output for the cap"
    );
    let session = host.runtime.session();
    assert_eq!(session.output_cursor(), 4096);
    assert_eq!(
        session.history_gap_cause(0),
        Some(HistoryGapCause::HostCapacity)
    );
}

#[cfg(unix)]
fn assert_segment(session: &Session, start: u64, byte: u8) {
    let page = session.history_page(start, 4096).expect("read live output");
    assert!(page.gap.0.is_none());
    assert_eq!(page.from_cursor.get(), start);
    assert_eq!(page.next_cursor.get(), start + 4096);
    assert_eq!(page.bytes.as_slice(), &[byte; 4096]);
}

#[cfg(unix)]
fn a_segment_written(days_ago: u64) -> impl FnOnce(&mut Session, &std::path::Path) {
    move |session, _| {
        assert_eq!(session.output_cursor(), 0);
        session.ingest_output(&[b'x'; 4096]).expect("first segment");
        assert_eq!(session.output_cursor(), 4096);
        assert_segment(session, 0, b'x');
        if days_ago != 0 {
            let at = kr_ipc::now_ms().get() - days_ago * 86_400_000;
            session.set_segment_time(TimestampMs::new(at));
        }
    }
}

/// Another session holds the whole cap before maintenance starts.
#[cfg(unix)]
fn a_spool_that_puts_the_host_over_its_cap(
    days_ago: u64,
) -> impl FnOnce(&mut Session, &std::path::Path) {
    move |session, spool| {
        a_segment_written(days_ago)(session, spool);
        let other = spool
            .parent()
            .expect("the spools' directory")
            .join("other.log");
        std::fs::create_dir_all(&other).expect("another session's spool directory");
        std::fs::File::create(other.join("0.out"))
            .and_then(|segment| segment.set_len(OutputRetention::DEFAULT.host_cap_bytes))
            .expect("a segment that holds the cap");
    }
}

/// Puts a directory where the lock file on the host's cap is, and moves the file to `aside`. The
/// descriptor that holds the lock keeps it: the lock goes with the file.
///
/// The directory and the file trade names in one call of the system's own, so the name of the lock
/// is never free. The host makes the lock file again whenever a look at the cap finds the name
/// free, and takes the lock on the new file; a file moved aside and a directory made after it leave
/// the moment between the two for a look to fall in. A look that comes before the call finds the
/// file, and one that comes after finds the directory.
#[cfg(unix)]
fn put_a_directory_where_the_lock_file_is(lock: &std::path::Path, aside: &std::path::Path) {
    use rustix::fs::{CWD, RenameFlags, renameat_with};

    std::fs::create_dir(aside).expect("a directory to put where the lock goes");
    renameat_with(CWD, aside, CWD, lock, RenameFlags::EXCHANGE)
        .expect("the lock file and the directory trade names");
}

/// A host over its output cap whose pass cannot take the lock on the cap, because a directory
/// stands where the lock file goes: the pass leaves output it was asked to remove, and the reason
/// is that the lock could not be taken. The directory is there before the host starts, so the
/// host's own first pass already finds it.
#[cfg(unix)]
async fn host_that_cannot_take_the_cap_lock() -> Host {
    host_started(
        0,
        |session, spool| {
            a_spool_that_puts_the_host_over_its_cap(0)(session, spool);
            std::fs::create_dir(
                spool
                    .parent()
                    .expect("the spools' directory")
                    .join("host-cap.lock"),
            )
            .expect("a directory where the lock goes");
        },
        unix_time_service(true),
        "sleep 30",
    )
    .await
}

/// Set in the environment of a process that runs one of these cases again as the worker.
#[cfg(unix)]
const WORKER_PROCESS: &str = "KR_TEST_WORKER_PROCESS";

/// How long a worker process these cases start is given to end.
#[cfg(unix)]
const WORKER_PROCESS_DEADLINE: std::time::Duration = std::time::Duration::from_secs(90);

/// Whether this is the process a case started to run as the worker.
#[cfg(unix)]
fn in_the_worker_process() -> bool {
    std::env::var_os(WORKER_PROCESS).is_some()
}

/// How the standard error of a worker process is kept.
#[cfg(unix)]
#[derive(Clone, Copy)]
enum StandardError {
    /// A pipe that the case reads when the process has ended.
    Read,
    /// A pipe whose reading end is closed: every write to it is refused.
    ReaderGone,
    /// A pipe that nothing reads.
    NotRead,
}

/// What a worker process wrote, and whether it ended.
#[cfg(unix)]
struct WorkerProcess {
    /// Whether the process ended with success, and within the deadline.
    ended_well: bool,
    standard_output: String,
    standard_error: String,
}

/// Runs the case named `name` again as a process of its own, as the worker, with the standard error
/// `standard_error`, and returns what it wrote. A process that has not ended by the deadline is
/// ended by its pid.
#[cfg(unix)]
fn run_in_a_worker_process(name: &str, standard_error: StandardError) -> WorkerProcess {
    use std::io::Read as _;
    use std::process::{Command, Stdio};

    let mut worker = Command::new(std::env::current_exe().expect("this test's program"))
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(WORKER_PROCESS, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("starts the worker");
    let mut pipe = worker.stderr.take();
    if matches!(standard_error, StandardError::ReaderGone) {
        pipe = None;
    }
    let started = std::time::Instant::now();
    let status = loop {
        if let Some(status) = worker.try_wait().expect("polls the worker") {
            break Some(status);
        }
        if started.elapsed() > WORKER_PROCESS_DEADLINE {
            worker.kill().expect("ends the worker by its pid");
            worker.wait().expect("the worker ends");
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    let mut standard_output = String::new();
    worker
        .stdout
        .take()
        .expect("its standard output")
        .read_to_string(&mut standard_output)
        .expect("reads its standard output");
    let mut written = String::new();
    if let (StandardError::Read, Some(pipe)) = (standard_error, pipe.as_mut()) {
        pipe.read_to_string(&mut written)
            .expect("reads its standard error");
    }
    WorkerProcess {
        ended_well: status.is_some_and(|status| status.success()),
        standard_output,
        standard_error: written,
    }
}

/// Fills this process's standard error, a pipe, to the last byte, so that the next write to it
/// waits for a reader.
#[cfg(unix)]
#[allow(
    clippy::disallowed_methods,
    reason = "the case needs the descriptor itself, to fill it without a write that waits"
)]
fn fill_standard_error() {
    use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};

    let standard_error = std::io::stderr();
    let flags = fcntl_getfl(&standard_error).expect("the flags of the standard error");
    fcntl_setfl(&standard_error, flags | OFlags::NONBLOCK).expect("a write that does not wait");
    for chunk in [1024_usize, 1] {
        let bytes = vec![b'.'; chunk];
        loop {
            match rustix::io::write(&standard_error, &bytes) {
                Ok(_) => {}
                Err(rustix::io::Errno::AGAIN) => break,
                Err(error) => panic!("filling the standard error: {error}"),
            }
        }
    }
    fcntl_setfl(&standard_error, flags).expect("a write that waits again");
}

/// Waits until the line for the reason a pass left output behind has been written to this
/// process's standard error, or refused by it. The pass hands the line to a thread of its own and
/// does not wait for it.
#[cfg(unix)]
async fn wait_for_the_reason_to_be_written(host: &Host) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
    while host.service.output_reason_being_written() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the line for the reason was written or refused"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// Section 24 and section 20, KR-REQ-20.20: a worker says why a pass left output behind to its
/// standard error, once while the reason stands, and a standard error that refuses the write
/// costs the session nothing. A volume that is full is a cause of output left behind, and it
/// refuses the diagnostic too; the stop of a session must not wait on it.
///
/// The worker is this test's own program, started twice with the standard error the case needs:
/// one that a person reads, and one whose reading end is closed. In each, the host makes two
/// passes that cannot take the lock on the host's cap, one that finds the host under its cap, and
/// one that cannot take the lock again, and the session is stopped through the endpoint. A reason that stands is said once; one that goes and comes back is said again.
#[cfg(unix)]
#[tokio::test]
async fn a_worker_says_why_it_left_output_behind_once_and_is_not_stopped_by_a_refused_write() {
    const NAME: &str =
        "a_worker_says_why_it_left_output_behind_once_and_is_not_stopped_by_a_refused_write";

    if in_the_worker_process() {
        // A failure is told on the standard output, which the starter reads, since the standard
        // error may be the one that refuses.
        std::panic::set_hook(Box::new(|failure| {
            println!("the worker panicked: {failure}")
        }));
        let cap = OutputRetention::DEFAULT.host_cap_bytes;
        // A session of two segments, over a host that holds 4,096 bytes over its cap, with a
        // directory where the lock on the cap goes.
        let host = host_started(
            0,
            |session, spool| {
                // One day rotates the first segment without expiring it.
                a_spool_that_puts_the_host_over_its_cap(1)(session, spool);
                session
                    .ingest_output(&[b'y'; 4096])
                    .expect("second segment");
                assert_eq!(session.output_cursor(), 8192);
                assert_segment(session, 0, b'x');
                assert_segment(session, 4096, b'y');
                let spools = spool.parent().expect("the spools' directory");
                std::fs::File::options()
                    .write(true)
                    .open(spools.join("other.log").join("0.out"))
                    .and_then(|segment| segment.set_len(cap - 4096))
                    .expect("the other session's segment");
                std::fs::create_dir(spools.join("host-cap.lock"))
                    .expect("a directory where the lock goes");
            },
            unix_time_service(true),
            "sleep 30",
        )
        .await;
        let spools = host._temp.environment().spool_dir();
        let lock = spools.join("host-cap.lock");
        // Two passes find the host over its cap and the lock unavailable.
        host.service.maintain_now();
        host.service.maintain_now();
        wait_for_the_reason_to_be_written(&host).await;
        // The lock can be taken: the pass gives up the first segment, and no reason stands.
        std::fs::remove_dir(&lock).expect("the place is free again");
        host.service.maintain_now();
        assert_eq!(
            kr_worker::history::retained_bytes_under(&spools).expect("host total"),
            cap,
            "the pass gave up output for the cap"
        );
        {
            let session = host.runtime.session();
            assert_eq!(session.output_cursor(), 8192);
            assert_eq!(session.oldest_retained_cursor(), 4096);
            assert_eq!(
                session.history_gap_cause(0),
                Some(HistoryGapCause::HostCapacity)
            );
            assert_segment(&session, 4096, b'y');
        }
        // The host is over its cap again, with output of this session's to give up, and the lock
        // is unavailable again: the reason is back.
        std::fs::File::options()
            .write(true)
            .open(spools.join("other.log").join("0.out"))
            .and_then(|segment| segment.set_len(cap))
            .expect("the other session's segment");
        put_a_directory_where_the_lock_file_is(&lock, &spools.join("lock-made-by-the-pass"));
        host.service.maintain_now();
        wait_for_the_reason_to_be_written(&host).await;
        let mut client = cli(&host).await;
        close(&mut client, &host).await;
        println!("said {}", host.service.output_reason_said().is_some());
        return;
    }

    let read = run_in_a_worker_process(NAME, StandardError::Read);
    assert!(
        read.ended_well && read.standard_output.contains("1 passed"),
        "the worker ended badly: {}",
        read.standard_output
    );
    let reasons: Vec<&str> = read
        .standard_error
        .lines()
        .filter(|line| line.contains("output retention left output it was asked to remove"))
        .collect();
    assert_eq!(
        reasons.len(),
        2,
        "one reason, said once while it stood, and again when it came back: {}",
        read.standard_error
    );
    assert!(
        reasons.iter().all(|line| line.contains("host-cap.lock")),
        "and it names the lock: {reasons:?}"
    );
    assert!(read.standard_output.contains("said true"));

    let refused = run_in_a_worker_process(NAME, StandardError::ReaderGone);
    assert!(
        refused.ended_well && refused.standard_output.contains("1 passed"),
        "a refused write stopped the worker: {}",
        refused.standard_output
    );
    assert!(
        refused.standard_output.contains("said false"),
        "and a reason that was not written is not taken as said: {}",
        refused.standard_output
    );
}

/// With the standard error of this process full and read by no one, and a reason waiting for its
/// write: runs a later pass, which has to do its work, and then stops the session through the
/// endpoint, which has to be answered. Says what it found on the standard output.
///
/// The lock on the host's cap is a directory where the lock file goes, so the reason is that the
/// lock cannot be taken. The later pass finds it a file again and gives the host's excess up.
#[cfg(unix)]
async fn pass_and_stop_while_the_standard_error_is_stalled(host: &Host) {
    // The line for the reason is handed to the thread that writes it, and that thread is in its
    // write: it waits for a reader that never comes.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
    while !host.service.output_reason_being_written() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "a pass left output behind and handed its reason on"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let spools = host._temp.environment().spool_dir();
    let cap = OutputRetention::DEFAULT.host_cap_bytes;
    std::fs::remove_dir(spools.join("host-cap.lock")).expect("the place is free again");
    host.service.maintain_now();
    println!(
        "{}",
        if kr_worker::history::retained_bytes_under(&spools).expect("host total") == cap {
            "a later pass ran"
        } else {
            "a later pass did not give up the excess"
        }
    );

    let stopped = tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let mut client = cli(host).await;
        close(&mut client, host).await
    })
    .await;
    println!(
        "{}",
        if stopped.is_ok() {
            "the stop was answered"
        } else {
            "the stop was not answered"
        }
    );
}

/// What a worker process that stalled on its standard error has to have done, and that it ended.
#[cfg(unix)]
fn assert_the_stalled_worker_went_on_and_ended(worker: &WorkerProcess) {
    assert!(
        worker.standard_output.contains("a later pass ran"),
        "a pass after the stalled write did its work: {}",
        worker.standard_output
    );
    assert!(
        worker.standard_output.contains("the stop was answered"),
        "the stop of the session was answered: {}",
        worker.standard_output
    );
    assert!(
        worker.ended_well && worker.standard_output.contains("1 passed"),
        "the process ended after the stop, the standard error still full (ended well: {}): {}",
        worker.ended_well,
        worker.standard_output
    );
}

/// Section 24 and section 20, KR-REQ-20.20: a standard error that has stopped draining, a pipe
/// nobody reads, holds the thread that writes the worker's diagnostics and nothing else. The
/// passes that follow do their work, the person's stop of the session is answered, and the process
/// ends. A write made while the session's lock or the dispatch barrier is held would hold the
/// stop; one made by a task of the runtime would hold the passes, or the end of the process, for as
/// long as the pipe stands full.
///
/// The worker is this test's own program with its standard error filled to the last byte and read
/// by no one. Its host's first pass finds the lock on the host's cap unavailable and has a reason
/// to write. The test then runs a pass, stops the session through the endpoint, and returns, which
/// ends the process.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_standard_error_that_stops_draining_does_not_hold_up_the_stop_of_a_session() {
    const NAME: &str =
        "a_standard_error_that_stops_draining_does_not_hold_up_the_stop_of_a_session";

    if in_the_worker_process() {
        std::panic::set_hook(Box::new(|failure| {
            println!("the worker panicked: {failure}")
        }));
        fill_standard_error();
        let host = host_that_cannot_take_the_cap_lock().await;
        pass_and_stop_while_the_standard_error_is_stalled(&host).await;
        return;
    }

    assert_the_stalled_worker_went_on_and_ended(&run_in_a_worker_process(
        NAME,
        StandardError::NotRead,
    ));
}

/// As the case above, for the reason a look at the host's cap finds: the host's first pass has
/// nothing to say because another host holds the lock on the cap, and the look that follows finds
/// the lock unavailable. The look's write waits for the pipe; the passes that follow do their work,
/// the stop of the session is answered, and the process ends.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_standard_error_that_stops_draining_does_not_hold_up_the_stop_of_a_session_during_a_look()
{
    const NAME: &str =
        "a_standard_error_that_stops_draining_does_not_hold_up_the_stop_of_a_session_during_a_look";

    if in_the_worker_process() {
        std::panic::set_hook(Box::new(|failure| {
            println!("the worker panicked: {failure}")
        }));
        fill_standard_error();
        // Another host is giving up output for the cap before this host's first pass.
        let held = Arc::new(std::sync::Mutex::new(None));
        let host = host_started(
            0,
            {
                let held = Arc::clone(&held);
                move |session, spool| {
                    a_spool_that_puts_the_host_over_its_cap(0)(session, spool);
                    let file = std::fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .create(true)
                        .truncate(false)
                        .open(
                            spool
                                .parent()
                                .expect("the spools' directory")
                                .join("host-cap.lock"),
                        )
                        .expect("the lock file");
                    kr_flush::lock::try_exclusive(&file).expect("nobody holds the lock");
                    *held.lock().expect("not poisoned") = Some(file);
                }
            },
            unix_time_service(true),
            "sleep 30",
        )
        .await;
        let spools = host._temp.environment().spool_dir();
        // The first pass has ended when the host first looks again.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
        while host.service.host_cap_looks() < 1 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the host looked at the cap again"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        put_a_directory_where_the_lock_file_is(
            &spools.join("host-cap.lock"),
            &spools.join("lock-held"),
        );
        pass_and_stop_while_the_standard_error_is_stalled(&host).await;
        return;
    }

    assert_the_stalled_worker_went_on_and_ended(&run_in_a_worker_process(
        NAME,
        StandardError::NotRead,
    ));
}

/// What the platform's time service reports: keeping the wall clock, or not.
#[cfg(unix)]
fn unix_reading(keeping_the_clock: bool) -> kr_protocol::action::TimeAdapterReading {
    use kr_worker::action::adapter::{UnixTimex, classify_unix, unix_model};

    let (status, time_state) = if keeping_the_clock {
        (unix_model::STA_PLL, unix_model::TIME_OK)
    } else {
        (unix_model::STA_UNSYNC, unix_model::TIME_ERROR)
    };
    classify_unix(
        "linux",
        "ntp_adjtime(2)",
        UnixTimex {
            time_state,
            status,
            maxerror_us: 62_192,
            esterror_us: 500,
        },
        TimestampMs::new(1_700_000_000_000),
    )
}

/// The clocks of a host that reads the time service through `adapter`.
#[cfg(unix)]
fn time_sources_over(
    adapter: &kr_worker::action::adapter::RecordedTimeAdapter,
) -> kr_worker::action::time::TimeSources {
    use kr_worker::action::time::{ManualActiveClock, ManualWallClock, TimeSources};

    TimeSources {
        continuous: Arc::new(kr_ipc::clock::ManualSharedClock::new()),
        active: Arc::new(ManualActiveClock::new()),
        wall: Arc::new(ManualWallClock::new(1_700_000_000_000)),
        adapter: Arc::new(adapter.clone()),
        floor: None,
    }
}

/// The clocks of a host whose time service keeps the wall clock, or does not.
#[cfg(unix)]
fn unix_time_service(keeping_the_clock: bool) -> kr_worker::action::time::TimeSources {
    time_sources_over(&kr_worker::action::adapter::RecordedTimeAdapter::new(
        unix_reading(keeping_the_clock),
    ))
}

/// Section 9, KR-REQ-20.20: the pass a host makes on its tick looks at the clocks before it acts,
/// and removes output for its age only while the host can prove its wall clock. Both hosts hold a
/// segment a week and a day old. The first pass of the second cannot write the spool's boundary, so
/// it removes nothing though the clock is proved; then the platform's time service stops keeping
/// the clock and the boundary can be written, and the second pass removes nothing again. The first
/// host's time service goes on keeping its clock, and its pass removes the segment.
#[cfg(unix)]
#[tokio::test]
async fn a_pass_removes_output_by_age_only_while_the_hosts_wall_clock_can_be_proved() {
    use kr_worker::action::adapter::RecordedTimeAdapter;

    let kept = RecordedTimeAdapter::new(unix_reading(true));
    let lost = RecordedTimeAdapter::new(unix_reading(true));
    let keeping = host_started(
        0,
        a_segment_written(8),
        time_sources_over(&kept),
        "sleep 30",
    )
    .await;
    let losing = host_started(
        0,
        a_segment_written(8),
        time_sources_over(&lost),
        "sleep 30",
    )
    .await;
    let retained = |host: &Host| {
        kr_worker::history::retained_bytes_under(&host._temp.environment().spool_dir())
            .expect("host total")
    };

    let boundary = losing
        ._temp
        .environment()
        .session_spool(losing.session_id)
        .join("boundary");
    std::fs::create_dir(&boundary).expect("a directory where the boundary goes");
    losing.service.maintain_now();
    assert_eq!(
        retained(&losing),
        4096,
        "a pass that cannot write the boundary removes nothing"
    );

    lost.set(unix_reading(false));
    std::fs::remove_dir(&boundary).expect("the place is free again");
    losing.service.maintain_now();
    assert_eq!(
        retained(&losing),
        4096,
        "and one that finds the time service has stopped keeping the clock removes nothing by age"
    );

    assert_segment(&losing.runtime.session(), 0, b'x');
    keeping.service.maintain_now();
    assert_eq!(
        retained(&keeping),
        0,
        "where the clock can be proved the segment is expired"
    );
    let session = keeping.runtime.session();
    assert_eq!(session.output_cursor(), 4096);
    assert_eq!(session.oldest_retained_cursor(), 4096);
    let page = session.history_page(0, 4096).expect("expired range");
    let gap = page.gap.0.expect("expired output leaves a gap");
    assert_eq!(gap.cause, Some(HistoryGapCause::Retention));
    assert_eq!(gap.from_cursor.get(), 0);
    assert_eq!(gap.to_cursor.get(), 4096);
    assert!(page.bytes.as_slice().is_empty());
}

/// Section 9 and section 20, KR-REQ-20.20: a look at the host's cap says what it finds, and does
/// not say again what the pass before it said. The host's output is a week and a day old, over the
/// host's cap, and the lock on the cap is held by another host. The host's first pass cannot write
/// the spool's boundary, so it says why it left the old output; the looks that follow apply no age
/// bound and find no reason, which does not make the next pass say it again. Then the lock file is
/// replaced by a directory, and the look that cannot take the lock says so.
///
/// The worker is this test's own program, with a standard error a person reads.
#[cfg(unix)]
#[tokio::test]
async fn a_look_at_the_host_cap_says_what_it_finds_and_does_not_say_again_what_a_pass_said() {
    const NAME: &str =
        "a_look_at_the_host_cap_says_what_it_finds_and_does_not_say_again_what_a_pass_said";

    if in_the_worker_process() {
        std::panic::set_hook(Box::new(|failure| {
            println!("the worker panicked: {failure}")
        }));
        let host = host_started(
            0,
            a_spool_that_puts_the_host_over_its_cap(8),
            unix_time_service(true),
            "sleep 30",
        )
        .await;
        let spools = host._temp.environment().spool_dir();
        // Another host is giving up output for the cap, and the boundary cannot be written. Both
        // are set before the host's own maintenance, which runs once this case first waits.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(spools.join("host-cap.lock"))
            .expect("the lock file");
        kr_flush::lock::try_exclusive(&held).expect("nobody holds the lock");
        std::fs::create_dir(
            host._temp
                .environment()
                .session_spool(host.session_id)
                .join("boundary"),
        )
        .expect("a directory where the boundary goes");

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
        // The first look has ended when the second begins.
        while host.service.host_cap_looks() < 2 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the host looked at the cap twice"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        // A pass that finds the same reason after those looks.
        host.service.maintain_now();

        put_a_directory_where_the_lock_file_is(
            &spools.join("host-cap.lock"),
            &spools.join("lock-held"),
        );
        while !host
            .service
            .output_reason_said()
            .is_some_and(|reason| reason.contains("host-cap.lock"))
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "a look found the lock unavailable and said so"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let mut client = cli(&host).await;
        close(&mut client, &host).await;
        drop(held);
        return;
    }

    let read = run_in_a_worker_process(NAME, StandardError::Read);
    assert!(
        read.ended_well && read.standard_output.contains("1 passed"),
        "the worker ended badly: {}",
        read.standard_output
    );
    let reasons: Vec<&str> = read
        .standard_error
        .lines()
        .filter(|line| line.contains("output retention left output it was asked to remove"))
        .collect();
    assert_eq!(
        reasons.len(),
        2,
        "the pass said why it left the old output once, and the look said the lock: {}",
        read.standard_error
    );
    assert!(
        reasons[0].contains("boundary"),
        "the pass says the boundary: {reasons:?}"
    );
    assert!(
        reasons[1].contains("host-cap.lock"),
        "and the look the lock: {reasons:?}"
    );
}
