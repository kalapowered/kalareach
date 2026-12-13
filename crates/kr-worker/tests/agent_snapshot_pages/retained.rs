use super::*;
use kr_protocol::receipt::{ActionReadParams, ActionReadResult, ReceiptState};
use kr_protocol::recovery::{HistoryGap, HistoryPageParams, HistoryPageResult};
use kr_protocol::scalars::Digest256;

const LENGTH: usize = 48 * 1024;

// Wait for the terminal itself. ConPTY can write a prefix before the shell
// starts. Capture the exact cursor of the test bytes under the session lock.
async fn ready_host() -> Host {
    let host = serving_shell(Some(2048), "printf 'kr-retained-ready.'; exec cat", false).await;
    common::produced(host.service.runtime(), b"kr-retained-ready.").await;
    assert!(host.service.attention_reader_for_tests().is_some());
    {
        let session = host.service.runtime().session();
        assert!(session.journal_failure().is_none());
        let record = session
            .journal()
            .expect("journal")
            .read_privacy()
            .expect("privacy")
            .expect("record");
        assert!(!record.enabled);
        assert_eq!(record.generation, 0);
    }
    host
}

fn page(host: &Host) -> ParamsValue {
    let mut session = host.service.runtime().session();
    let start = session.output_cursor();
    let bytes = vec![b'h'; LENGTH];
    session.ingest_output(&bytes).expect("output");
    let held = session
        .history_page(start, LENGTH as u64)
        .expect("stored page");
    assert!(
        held.bytes.as_slice() == bytes,
        "the session did not keep the original page"
    );
    assert_eq!(held.from_cursor.get(), start);
    assert_eq!(held.next_cursor.get(), start + LENGTH as u64);
    ParamsValue::from_typed(&HistoryPageParams {
        session_id: host.session_id,
        from_cursor: U64::new(start),
        max_bytes: U64::new(LENGTH as u64),
    })
    .expect("page request")
}

fn action(host: &Host) -> ParamsValue {
    let caller = ActorId::new(format!("local:{}", kr_ipc::paths::current_uid())).expect("owner");
    let action_id = kr_worker::journal::action_id_from([6; 16]);
    let result = kr_cbor::to_canonical_vec(&"r".repeat(LENGTH)).expect("result");
    let mut session = host.service.runtime().session();
    let journal = session.journal_mut().expect("journal");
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
        .expect("admitted");
    journal
        .mark_dispatching(caller.clone(), action_id, kr_ipc::now_ms())
        .expect("dispatched");
    journal
        .settle(
            caller.clone(),
            action_id,
            ReceiptState::Applied,
            Some(&result),
            None,
            kr_ipc::now_ms(),
        )
        .expect("settled");
    let held = journal
        .read_result(&caller, action_id)
        .expect("read original result");
    assert!(
        held.as_deref() == Some(result.as_slice()),
        "the journal did not keep the original result"
    );
    ParamsValue::from_typed(&ActionReadParams {
        action_id,
        session_id: Some(host.session_id),
    })
    .expect("receipt request")
}

async fn send(client: &mut LocalClient, id: u64, method: Method, params: &ParamsValue) {
    let request = ControlFrame::Request(Request {
        request_id: RequestId::new(id),
        method: method.into(),
        method_version: MethodVersion::V1,
        params: params.clone(),
    });
    within("request", client.send(&request))
        .await
        .expect("send");
}

fn success(frame: kr_ipc::Result<ControlFrame>, id: u64) -> ParamsValue {
    let ControlFrame::Response(Response {
        request_id,
        outcome: Outcome::Ok(value),
    }) = frame.expect("complete frame")
    else {
        panic!("expected a successful response");
    };
    assert_eq!(request_id, RequestId::new(id));
    value
}

#[derive(Clone, Copy)]
enum Pause {
    BeforeRead,
    Prepared,
    #[cfg(unix)]
    Partial,
}

#[derive(Clone, Copy)]
enum Change {
    None,
    Enable,
    Cycle,
    Busy,
    Stuck,
}

async fn hold(host: &Host) -> std::sync::mpsc::Sender<()> {
    let (held, release) = host.service.runtime().hold_the_session();
    within("session held", held).await.expect("held");
    release
}

// The writer must actually meet the hold. A sleep could miss it on a loaded host.
async fn after_check(host: &Host, previous: u64) {
    tokio::time::timeout(std::time::Duration::from_secs(4), async {
        while host.service.read_checks() == previous {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("read missed the hold");
}

fn verify_content(method: Method, reply: kr_ipc::Result<ControlFrame>, original: &ParamsValue) {
    let Ok(ControlFrame::Response(Response {
        request_id,
        outcome: Outcome::Ok(value),
    })) = reply
    else {
        panic!("contention refused or truncated the reply");
    };
    assert_eq!(request_id, RequestId::new(8));
    if method == Method::SessionRead {
        let before: kr_protocol::session::SessionReadResult =
            original.to_typed().expect("original");
        let after: kr_protocol::session::SessionReadResult = value.to_typed().expect("response");
        assert!(
            after.session.application == before.session.application
                && after.last_command_block == before.last_command_block,
            "contention changed the reply"
        );
    } else {
        assert!(value == *original, "contention changed the reply");
    }
}

async fn initial_read(
    host: &Host,
    client: &mut LocalClient,
    method: Method,
) -> (ParamsValue, ParamsValue) {
    let params = match method {
        Method::HistoryPage => page(host),
        Method::ActionRead => action(host),
        Method::SessionRead => {
            name_and_command(host, &"s".repeat(LENGTH));
            ParamsValue::from_typed(&kr_protocol::session::SessionReadParams {
                session_id: host.session_id,
            })
            .expect("session request")
        }
        Method::AgentSnapshot => {
            let _entries = converse_big(host, 1);
            ParamsValue::from_typed(&super::params(host, None)).expect("snapshot request")
        }
        _ => unreachable!(),
    };
    send(client, 7, method, &params).await;
    let original = success(within("original", client.recv()).await, 7);
    if method == Method::HistoryPage {
        let page: HistoryPageResult = original.to_typed().expect("page");
        let request: HistoryPageParams = params.to_typed().expect("request");
        assert!(!page.gap.is_present(), "the socket returned an initial gap");
        assert_eq!(page.from_cursor, request.from_cursor);
        assert_eq!(
            page.next_cursor.get(),
            page.from_cursor.get() + LENGTH as u64
        );
        assert!(page.bytes.as_slice() == vec![b'h'; LENGTH]);
    } else if method == Method::SessionRead {
        let read: kr_protocol::session::SessionReadResult = original.to_typed().expect("session");
        assert_eq!(
            read.session.application.as_deref(),
            Some("private-script.py")
        );
        assert!(read.last_command_block.as_ref().expect("command").command == "s".repeat(LENGTH));
    } else if method == Method::AgentSnapshot {
        let snapshot: AgentSnapshotResult = original.to_typed().expect("snapshot");
        assert_eq!(snapshot.entries.len(), 1);
        assert!(snapshot.entries[0].text == big(1));
    } else {
        let read: ActionReadResult = original.to_typed().expect("receipt");
        assert!(
            read.result.is_present(),
            "the socket withheld the original result"
        );
        assert_eq!(
            read.result.0,
            Some(ParamsValue::from_typed(&"r".repeat(LENGTH)).expect("result"))
        );
    }

    (params, original)
}

async fn exercise(method: Method, pause: Pause, change: Change) {
    let host = ready_host().await;
    let mut client = owner(&host, ReceiveLimits::default()).await;
    let (params, original) = initial_read(&host, &mut client, method).await;
    let release = match pause {
        Pause::BeforeRead => {
            let held = hold(&host).await;
            let previous = host.service.read_checks();
            send(&mut client, 8, method, &params).await;
            after_check(&host, previous).await;
            held.send(()).expect("release session");
            let reply = within("reply", client.recv()).await;
            finish(host, client).await;
            verify_content(method, reply, &original);
            return;
        }
        Pause::Prepared => {
            let (arrived, go) = host.service.stall_read_reply();
            send(&mut client, 8, method, &params).await;
            within("prepared", arrived).await.expect("armed");
            Some(go)
        }
        #[cfg(unix)]
        Pause::Partial => {
            send(&mut client, 8, method, &params).await;
            within("partial frame", async {
                while !host.service.partial_local_frame() {
                    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                }
            })
            .await;
            None
        }
    };
    if matches!(change, Change::Busy | Change::Stuck) {
        let held = hold(&host).await;
        let previous = host.service.read_checks();
        if let Some(go) = release {
            go.send(()).expect("resume");
        }
        if matches!(change, Change::Stuck) {
            let reply = within("busy refusal", client.recv()).await;
            held.send(()).expect("release session");
            finish(host, client).await;
            assert!(
                matches!(reply, Ok(ControlFrame::Response(Response { request_id, outcome: Outcome::Error(error) }))
                 if request_id == RequestId::new(8) && error.code == kr_protocol::error::ErrorCode::ResourceUnavailable),
                "a busy session did not give a retryable refusal"
            );
            return;
        }
        let (reply, ()) = tokio::join!(within("resumed reply", client.recv()), async {
            after_check(&host, previous).await;
            held.send(()).expect("release session");
        });
        finish(host, client).await;
        verify_content(method, reply, &original);
        return;
    }
    if !matches!(change, Change::None) {
        change_privacy(&host, matches!(change, Change::Cycle));
    }
    // Keep the session busy at write time even after the privacy cycle has finished.
    let busy = if method == Method::SessionRead && matches!(change, Change::Cycle | Change::Enable)
    {
        Some(hold(&host).await)
    } else {
        None
    };
    if let Some(go) = release {
        go.send(()).expect("resume");
    }
    let reply = within("remainder", client.recv()).await;
    if let Some(held) = busy {
        held.send(()).expect("release session");
    }
    finish(host, client).await;
    if matches!(change, Change::None) {
        assert_eq!(success(reply, 8), original);
        return;
    }
    #[cfg(unix)]
    if matches!(pause, Pause::Partial) {
        assert!(
            matches!(reply, Err(kr_ipc::IpcError::TruncatedFrame { .. })),
            "the stale retained frame continued"
        );
        return;
    }
    let value = success(reply, 8);
    if method == Method::HistoryPage {
        let before: HistoryPageResult = original.to_typed().expect("original page");
        let after: HistoryPageResult = value.to_typed().expect("withheld page");
        assert!(
            after.bytes.is_empty(),
            "stale history bytes reached the local caller"
        );
        assert_eq!(
            after.from_cursor, before.next_cursor,
            "the withheld page starts inside its gap"
        );
        assert_eq!(after.next_cursor, before.next_cursor);
        assert_eq!(after.oldest_retained_cursor, before.next_cursor);
        assert_eq!(
            after.gap.0,
            Some(HistoryGap {
                from_cursor: before.from_cursor,
                to_cursor: before.next_cursor,
                cause: None,
            })
        );
    } else if method == Method::SessionRead {
        use kr_protocol::session::SessionReadResult;
        let before: SessionReadResult = original.to_typed().expect("original status");
        let after: SessionReadResult = value.to_typed().expect("redacted status");
        assert!(!before.held && !after.held);
        assert!(before.endpoint.is_present());
        assert_eq!(after.endpoint, before.endpoint);
        assert_eq!(after.session.session_id, before.session.session_id);
        assert_eq!(after.session.state, before.session.state);
        assert!(after.session.application.is_none());
        assert!(!after.last_command_block.is_present());
    } else {
        let before: ActionReadResult = original.to_typed().expect("original receipt");
        let after: ActionReadResult = value.to_typed().expect("withheld receipt");
        assert!(
            !after.result.is_present(),
            "stale action result reached the local caller"
        );
        assert_eq!(after.receipt, before.receipt);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prepared_page_on_activation() {
    exercise(Method::HistoryPage, Pause::Prepared, Change::Enable).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prepared_page_after_a_cycle() {
    exercise(Method::HistoryPage, Pause::Prepared, Change::Cycle).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prepared_page_without_a_change() {
    exercise(Method::HistoryPage, Pause::Prepared, Change::None).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn partial_page_on_activation() {
    exercise(Method::HistoryPage, Pause::Partial, Change::Enable).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn partial_page_after_a_cycle() {
    exercise(Method::HistoryPage, Pause::Partial, Change::Cycle).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn partial_page_without_a_change() {
    exercise(Method::HistoryPage, Pause::Partial, Change::None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prepared_receipt_on_activation() {
    exercise(Method::ActionRead, Pause::Prepared, Change::Enable).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prepared_receipt_after_a_cycle() {
    exercise(Method::ActionRead, Pause::Prepared, Change::Cycle).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prepared_receipt_without_a_change() {
    exercise(Method::ActionRead, Pause::Prepared, Change::None).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn partial_receipt_on_activation() {
    exercise(Method::ActionRead, Pause::Partial, Change::Enable).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn partial_receipt_after_a_cycle() {
    exercise(Method::ActionRead, Pause::Partial, Change::Cycle).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn partial_receipt_without_a_change() {
    exercise(Method::ActionRead, Pause::Partial, Change::None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_withheld_page_extends_the_existing_gap_and_keeps_its_cause() {
    use kr_protocol::recovery::HistoryGapCause;
    use kr_worker::persistence::retention::OutputRetention;
    let host = ready_host().await;
    {
        let mut session = host.service.runtime().session();
        for _ in 0..16 {
            session.ingest_output(&[b'x'; 8192]).expect("output");
        }
        let held = session.retained_output_bytes();
        let evicted = session.apply_output_retention(
            OutputRetention {
                session_cap_bytes: 1024,
                ..OutputRetention::DEFAULT
            },
            held,
            kr_ipc::now_ms(),
            false,
        );
        assert!(!evicted.is_empty());
    }
    let params = HistoryPageParams {
        session_id: host.session_id,
        from_cursor: U64::new(7),
        max_bytes: U64::new(1024),
    };
    let mut client = owner(&host, ReceiveLimits::default()).await;
    let before: HistoryPageResult =
        within("original", client.request(Method::HistoryPage, &params))
            .await
            .expect("connected")
            .expect("page")
            .to_typed()
            .expect("typed");
    assert!(!before.bytes.is_empty());
    let mut gap = before.gap.0.expect("evicted prefix");
    assert_eq!(gap.from_cursor, params.from_cursor);
    assert_eq!(gap.cause, Some(HistoryGapCause::SessionCapacity));
    assert_eq!(gap.to_cursor, before.from_cursor);
    let (arrived, go) = host.service.stall_read_reply();
    let (reply, ()) = tokio::join!(
        within("withheld", client.request(Method::HistoryPage, &params)),
        async {
            within("prepared", arrived).await.expect("armed");
            change_privacy(&host, true);
            go.send(()).expect("resume");
        }
    );
    finish(host, client).await;
    let after: HistoryPageResult = reply
        .expect("connected")
        .expect("page")
        .to_typed()
        .expect("typed");
    gap.to_cursor = before.next_cursor;
    assert!(after.bytes.is_empty());
    assert_eq!(after.gap.0, Some(gap), "lost the prior gap or its cause");
    assert_eq!(
        after.from_cursor, before.next_cursor,
        "the withheld page starts inside its gap"
    );
    assert_eq!(after.next_cursor, before.next_cursor);
    assert_eq!(after.oldest_retained_cursor, before.next_cursor);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_before_read_page() {
    exercise(Method::HistoryPage, Pause::BeforeRead, Change::Busy).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_prepared_page() {
    exercise(Method::HistoryPage, Pause::Prepared, Change::Busy).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_partial_page() {
    exercise(Method::HistoryPage, Pause::Partial, Change::Busy).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_before_read_receipt() {
    exercise(Method::ActionRead, Pause::BeforeRead, Change::Busy).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_prepared_receipt() {
    exercise(Method::ActionRead, Pause::Prepared, Change::Busy).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_partial_receipt() {
    exercise(Method::ActionRead, Pause::Partial, Change::Busy).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_before_read_snapshot() {
    exercise(Method::AgentSnapshot, Pause::BeforeRead, Change::Busy).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_prepared_snapshot() {
    exercise(Method::AgentSnapshot, Pause::Prepared, Change::Busy).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_partial_snapshot() {
    exercise(Method::AgentSnapshot, Pause::Partial, Change::Busy).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_before_read_session() {
    use kr_protocol::session::{SessionReadParams, SessionReadResult};

    // Hold the session through the reply. Releasing it after the stamp
    // races the bounded take and can yield either form of the answer.
    let host = ready_host().await;
    let mut client = owner(&host, ReceiveLimits::default()).await;
    name_and_command(&host, "private command");
    let request = SessionReadParams {
        session_id: host.session_id,
    };
    let endpoint = host.endpoint.as_text();
    let held = hold(&host).await;
    let previous = host.service.read_checks();
    let reply = tokio::time::timeout(
        kr_worker::published::TAKE_BOUND + std::time::Duration::from_secs(2),
        client.request(Method::SessionRead, &request),
    )
    .await;
    let stamped = host.service.read_checks() > previous;
    held.send(()).expect("release session");
    finish(host, client).await;
    assert!(stamped);
    let answer: SessionReadResult = reply
        .expect("bounded read")
        .expect("connected")
        .expect("held summary")
        .to_typed()
        .expect("typed");
    assert!(answer.held);
    assert_eq!(answer.session.session_id, request.session_id);
    assert_eq!(answer.endpoint.0, Some(endpoint));
    assert_eq!(
        answer.session.application.as_deref(),
        Some("private-script.py"),
        "contention stripped the published name"
    );
    assert!(!answer.last_command_block.is_present());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_prepared_session() {
    exercise(Method::SessionRead, Pause::Prepared, Change::Busy).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_partial_session() {
    exercise(Method::SessionRead, Pause::Partial, Change::Busy).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_page_times_out_with_a_retryable_refusal() {
    exercise(Method::HistoryPage, Pause::Prepared, Change::Stuck).await;
}

// A hung store leaves session.read with its published metadata. The name
// needs the same protection even though the session itself is unavailable.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_summary_keeps_its_name_only_in_the_original_generation() {
    use kr_protocol::session::{SessionReadParams, SessionReadResult};
    for resume in [false, true] {
        let host = ready_host().await;
        let mut client = owner(&host, ReceiveLimits::default()).await;
        name_and_command(&host, "unpublished command");
        let request = SessionReadParams {
            session_id: host.session_id,
        };
        let held = hold(&host).await;
        let original: SessionReadResult = within(
            "held control",
            client.request(Method::SessionRead, &request),
        )
        .await
        .expect("connected")
        .expect("summary")
        .to_typed()
        .expect("typed");
        assert!(original.held);
        assert_eq!(
            original.session.application.as_deref(),
            Some("private-script.py")
        );
        assert!(!original.last_command_block.is_present());

        let (arrived, go) = host.service.stall_read_reply();
        let (reply, ()) = tokio::join!(
            within(
                "held summary",
                client.request(Method::SessionRead, &request)
            ),
            async {
                within("prepared summary", arrived).await.expect("armed");
                held.send(()).expect("release session");
                change_privacy(&host, resume);
                go.send(()).expect("resume writer");
            }
        );
        let session_id = host.session_id;
        finish(host, client).await;
        let after: SessionReadResult = reply
            .expect("connected")
            .expect("summary")
            .to_typed()
            .expect("typed");
        assert!(after.held);
        assert_eq!(after.session.session_id, session_id);
        assert_eq!(after.endpoint, original.endpoint);
        assert!(!after.last_command_block.is_present());
        assert!(
            after.session.application.is_none(),
            "stale published application reached the local caller"
        );
    }
}

// Close before checking the saved reply. A failed assertion can otherwise
// tear down Tokio while the session still needs its timers.
async fn finish(host: Host, client: LocalClient) {
    drop(client);
    within("connection cleanup", async {
        while host.service.served_connections() != 0 {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    })
    .await;
    host.serving.abort();
    match within("listener stopped", host.serving).await {
        Err(error) if error.is_cancelled() => {}
        other => panic!("unexpected listener exit: {other:?}"),
    }
    let runtime = host.service.runtime();
    drop(kr_worker::testing::ClosedOnDrop::of(runtime));
    if cfg!(unix) {
        within("session closed", runtime.wait_closed()).await;
    }
}

// The second connection owns a real SQLite writer lock. Wait until the
// session's privacy write reaches that lock before the read or its prepared reply proceeds.
async fn blocked_privacy_write(
    host: &Host,
    fail: bool,
) -> (rusqlite::Connection, tokio::task::JoinHandle<()>) {
    use kr_worker::privacy::PrivacyGeneration;
    let runtime = Arc::clone(host.service.runtime());
    let (armed, wait) = tokio::sync::oneshot::channel();
    let writer = tokio::task::spawn_blocking(move || {
        let mut session = runtime.session();
        let db = session.config().journal_path.as_ref().expect("file");
        let block = rusqlite::Connection::open(db).expect("second writer");
        if fail {
            block
                .execute_batch(
                    "CREATE TRIGGER refuse_privacy BEFORE UPDATE ON privacy
                BEGIN SELECT RAISE(ABORT, 'refuse privacy'); END;",
                )
                .expect("refusal");
        }
        block.execute_batch("BEGIN IMMEDIATE").expect("writer lock");
        let waiting = session
            .journal_mut()
            .expect("journal")
            .signal_next_writer_lock_wait();
        assert!(armed.send((block, waiting)).is_ok());
        let result = session.enable_privacy(PrivacyGeneration::new(1), &mut []);
        if fail {
            assert!(matches!(
                result,
                Err(kr_worker::WorkerError::JournalUnavailable { .. })
            ));
        } else {
            result.expect("committed");
        }
        assert_eq!(session.privacy().is_enabled(), !fail);
    });
    let (block, waiting) = within("ready", wait).await.expect("armed");
    within("waiting for the writer lock", waiting)
        .await
        .expect("waiting");
    (block, writer)
}

async fn status_during_commit(named: bool, fail: bool, prepared: bool) {
    use kr_protocol::session::{SessionReadParams, SessionReadResult, SessionState};

    let host = ready_host().await;
    let mut client = owner(&host, ReceiveLimits::default()).await;
    let request = SessionReadParams {
        session_id: host.session_id,
    };
    name_and_command(&host, "private command");
    if !named {
        host.service.runtime().session().set_application(None);
    }
    let before: SessionReadResult = within(
        "initial status",
        client.request(Method::SessionRead, &request),
    )
    .await
    .expect("connected")
    .expect("initial status")
    .to_typed()
    .expect("typed");
    assert!(!before.held && before.endpoint.is_present());
    assert_eq!(
        before.session.application.as_deref(),
        named.then_some("private-script.py")
    );
    assert_eq!(
        before.last_command_block.as_ref().expect("command").command,
        "private command"
    );

    let mut status = Box::pin(client.request(Method::SessionRead, &request));
    let resume = if prepared {
        let (arrived, go) = host.service.stall_read_reply();
        tokio::select! {
            ready = within("prepared status", arrived) => ready.expect("armed"),
            _ = &mut status => panic!("status bypassed the reply gate"),
        }
        Some(go)
    } else {
        None
    };

    let (block, writer) = blocked_privacy_write(&host, fail).await;
    if let Some(go) = resume {
        go.send(()).expect("resume prepared status");
    }
    let reply = tokio::time::timeout(
        kr_worker::published::TAKE_BOUND + std::time::Duration::from_secs(2),
        status,
    )
    .await;
    assert!(!writer.is_finished());
    block.execute_batch("COMMIT").expect("release writer");
    within("privacy result", writer).await.expect("writer");
    let row: (i64, bool) = block
        .query_row(
            "SELECT generation, enabled FROM privacy WHERE id=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("stored privacy");
    drop(block);
    let after = within(
        "settled status",
        client.request(Method::SessionRead, &request),
    )
    .await;
    finish(host, client).await;
    assert_eq!(row, (i64::from(!fail), !fail));
    let settled: SessionReadResult = after
        .expect("connected")
        .expect("settled status")
        .to_typed()
        .expect("typed");
    assert_eq!(
        settled.session.application.as_deref(),
        (named && fail).then_some("private-script.py")
    );
    assert_eq!(settled.last_command_block.is_present(), fail);

    let held: SessionReadResult = reply
        .expect("status waited for storage")
        .expect("connected")
        .expect("privacy write refused local status")
        .to_typed()
        .expect("typed");
    assert_eq!(held.held, !prepared);
    assert_eq!(held.session.session_id, before.session.session_id);
    assert_eq!(held.session.state, SessionState::Live);
    assert_eq!(held.endpoint, before.endpoint);
    assert_eq!(held.outstanding_launches, before.outstanding_launches);
    assert!(held.session.application.is_none(), "uncertain application");
    assert!(!held.last_command_block.is_present(), "uncertain command");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn status_during_a_slow_privacy_commit() {
    status_during_commit(true, false, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn status_during_a_failed_privacy_commit() {
    status_during_commit(true, true, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn status_without_a_name_during_privacy_writes() {
    for fail in [false, true] {
        status_during_commit(false, fail, false).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prepared_status_times_out_with_a_retryable_refusal() {
    exercise(Method::SessionRead, Pause::Prepared, Change::Stuck).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prepared_status_during_a_slow_privacy_commit() {
    status_during_commit(true, false, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prepared_status_during_a_failed_privacy_commit() {
    status_during_commit(true, true, true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prepared_status_without_a_name_during_privacy_writes() {
    for fail in [false, true] {
        status_during_commit(false, fail, true).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_busy_prepared_status_after_a_privacy_cycle() {
    exercise(Method::SessionRead, Pause::Prepared, Change::Cycle).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_busy_prepared_status_after_privacy_activation() {
    exercise(Method::SessionRead, Pause::Prepared, Change::Enable).await;
}

// Start the request while the generation is absent. A rollback leaves all
// the original content available, so the retry distinguishes the two reads.
async fn arriving_read(method: Method, fail: bool) {
    use kr_protocol::error::ErrorCode;

    let host = ready_host().await;
    let mut client = owner(&host, ReceiveLimits::default()).await;
    let (params, before) = initial_read(&host, &mut client, method).await;
    // Keep journal recovery out until the snapshot retry has reported the fence.
    let (release, held) = std::sync::mpsc::channel::<()>();
    let (taken, ready) = tokio::sync::oneshot::channel();
    let service = Arc::clone(&host.service);
    let gate = tokio::task::spawn_blocking(move || {
        let _maintenance = service.hold_maintenance();
        let _ = taken.send(());
        let _ = held.recv();
    });
    within("maintenance gated", ready)
        .await
        .expect("maintenance");
    let (block, writer) = blocked_privacy_write(&host, fail).await;
    let recovery = if fail && method == Method::AgentSnapshot {
        let service = Arc::clone(&host.service);
        let previous = service.maintenance_passes_begun();
        let pass = tokio::task::spawn_blocking(move || service.maintain_now());
        within("recovery waiting", async {
            while host.service.maintenance_passes_begun() == previous {
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
        })
        .await;
        Some(pass)
    } else {
        None
    };
    let (stamped, resume) = host.service.stall_stamped_read();
    send(&mut client, 8, method, &params).await;
    within("stamped read", stamped).await.expect("stamped");
    assert!(!writer.is_finished());
    if method == Method::ActionRead {
        // Even a delay longer than the receipt take bound must not consume
        // any of the handler's budget before it actually starts.
        tokio::time::sleep(kr_worker::published::TAKE_BOUND + std::time::Duration::from_millis(50))
            .await;
    }
    block.execute_batch("COMMIT").expect("release writer");
    within("settled privacy", writer).await.expect("writer");
    drop(block);
    resume.send(()).expect("start read");
    let reply = within("read across privacy write", client.recv()).await;
    let retry = if fail {
        send(&mut client, 9, method, &params).await;
        Some(within("retry", client.recv()).await)
    } else {
        None
    };
    drop(release);
    within("maintenance released", gate).await.expect("gate");
    if let Some(pass) = recovery {
        within("journal recovery", pass)
            .await
            .expect("recovery pass");
        assert_eq!(
            host.service.broker().mode(),
            kr_protocol::gateway::GatewayMode::Normal
        );
    }
    finish(host, client).await;
    if let Some(retry) = retry {
        // The refused SQLite write fences rich work. A new snapshot must
        // report that fence while retaining exactly the original entries.
        let expected = if method == Method::AgentSnapshot {
            let mut snapshot: AgentSnapshotResult = before.to_typed().expect("original snapshot");
            assert!(!snapshot.binding.rich_mutations_suspended);
            snapshot.binding.rich_mutations_suspended = true;
            snapshot.binding.suspension_reason =
                Nullable::some(kr_worker::broker::volatile::GATEWAY_FENCED.to_owned());
            ParamsValue::from_typed(&snapshot).expect("fenced snapshot")
        } else {
            before
        };
        assert_eq!(
            success(retry, 9),
            expected,
            "rollback changed the retained read"
        );
        assert!(
            matches!(reply, Ok(ControlFrame::Response(Response {
                request_id, outcome: Outcome::Error(error)
            })) if request_id == RequestId::new(8) && error.code == ErrorCode::ResourceUnavailable),
            "the unverified read was not refused for retry"
        );
        return;
    }
    let ControlFrame::Response(response) = reply.expect("complete reply") else {
        panic!("missing response");
    };
    assert_eq!(response.request_id, RequestId::new(8));
    match response.outcome {
        Outcome::Error(error) => assert_eq!(error.code, ErrorCode::ResourceUnavailable),
        Outcome::Ok(value) => match method {
            Method::HistoryPage => assert!(
                value
                    .to_typed::<HistoryPageResult>()
                    .unwrap()
                    .bytes
                    .is_empty()
            ),
            Method::ActionRead => assert!(
                !value
                    .to_typed::<ActionReadResult>()
                    .unwrap()
                    .result
                    .is_present()
            ),
            _ => panic!("a snapshot started during a privacy write was served"),
        },
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn history_arriving_during_a_privacy_write() {
    for fail in [true, false] {
        arriving_read(Method::HistoryPage, fail).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receipt_arriving_during_a_privacy_write() {
    for fail in [true, false] {
        arriving_read(Method::ActionRead, fail).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn snapshot_arriving_during_a_privacy_write() {
    for fail in [true, false] {
        arriving_read(Method::AgentSnapshot, fail).await;
    }
}

// Retry the same node after a refusal on a later part of one local snapshot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_busy_snapshot_retry_keeps_the_delivered_total() {
    let host = host().await;
    let said = converse_big(&host, 300);
    let total = kr_protocol::semantic::MAX_SEMANTIC_SNAPSHOT_BYTES;
    let mut reader = owner(&host, ReceiveLimits::default()).await;
    let mut returned = Vec::new();
    let mut from = None;
    for _ in 0..3 {
        let part = usual_part(&mut reader, &host, from).await;
        returned.extend(part.entries.into_iter().map(|entry| entry.text));
        let next = part.continuation.0.expect("more parts");
        assert!(next.limit_value.get() < total);
        from = Some(next.from_node.get());
    }
    assert!(!returned.is_empty());
    let (arrived, go) = host.service.stall_read_reply();
    let request = params(&host, from);
    let (reply, held) = tokio::join!(
        within("refusal", reader.request(Method::AgentSnapshot, &request)),
        async {
            within("prepared", arrived).await.expect("prepared");
            let held = hold(&host).await;
            go.send(()).expect("continue");
            held
        }
    );
    held.send(()).expect("release session");
    assert!(
        matches!(reply, Ok(Err(error)) if error.code == kr_protocol::error::ErrorCode::ResourceUnavailable)
    );
    within("release", async {
        while host.service.runtime().try_session().is_none() {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    })
    .await;
    let mut limit_at = None;
    for _ in 0..300 {
        let part = usual_part(&mut reader, &host, from).await;
        returned.extend(part.entries.into_iter().map(|entry| entry.text));
        let Some(next) = part.continuation.0 else {
            break;
        };
        if next.limit_value.get() == total {
            limit_at = Some(returned.len());
            break;
        }
        let node = next.from_node.get();
        assert!(from.is_none_or(|last| node > last));
        from = Some(node);
    }
    finish(host, reader).await;
    assert!(
        returned == said[..returned.len()],
        "repeated or lost entries"
    );
    let bytes: usize = returned.iter().map(String::len).sum();
    assert!(
        u64::try_from(bytes).expect("length") <= total,
        "busy retry reset the delivered snapshot total: {bytes} bytes exceed {total}"
    );
    assert!(FIRST_SNAPSHOT_HOLDS.contains(&limit_at.expect("total continuation")));
}

// Let the first lease check pass. Hold the next one at the floor's path,
// where it can wait on storage immediately before the transport write.
async fn read_during_floor_lookup(held_summary: bool, pass: usize) {
    use kr_ipc::clock::SharedClock as _;
    use kr_protocol::session::{SessionReadParams, SessionReadResult};
    use kr_protocol::worker::{LocalAccess, LocalBound};
    use kr_worker::privacy::PrivacyGeneration;

    let host = serving_shell(None, "exec cat", true).await;
    let mut authority = daemon(&host, ReceiveLimits::default()).await;
    let lease = LocalAccess {
        sequence: U64::new(1),
        bound: LocalBound::Until {
            boot_deadline_ms: U64::new(
                kr_ipc::clock::SystemSharedClock.boot_elapsed_ms() + 3_600_000,
            ),
            utc_deadline_ms: U64::new(kr_ipc::now_ms().get() + 3_600_000),
        },
    };
    let accepted = within("announce lease", authority.announce_local_access(lease))
        .await
        .expect("lease");
    assert_eq!(accepted.sequence.get(), 1);
    let mut client = owner(&host, ReceiveLimits::default()).await;
    name_and_command(&host, "private command");
    let time = Arc::clone(host.service.runtime().session().time());
    let args = ParamsValue::from_typed(&SessionReadParams {
        session_id: host.session_id,
    })
    .expect("params");
    let held = if held_summary {
        Some(hold(&host).await)
    } else {
        None
    };
    let (arrived, go) = host.service.stall_read_reply();
    send(&mut client, 7, Method::SessionRead, &args).await;
    within("prepared", arrived).await.expect("stall");
    if let Some(held) = held {
        held.send(()).expect("release session");
    }
    let (looking, release) = time.arm_floor_look_stall(pass);
    go.send(()).expect("release reply");
    within("lease lookup", looking).await.expect("lookup");

    let runtime = Arc::clone(host.service.runtime());
    let (armed, ready) = tokio::sync::oneshot::channel();
    let writer = tokio::task::spawn_blocking(move || {
        let mut session = runtime.session();
        let block =
            rusqlite::Connection::open(session.config().journal_path.as_ref().expect("file"))
                .expect("journal");
        block.execute_batch("BEGIN IMMEDIATE").expect("writer lock");
        let waiting = session
            .journal_mut()
            .expect("journal")
            .signal_next_writer_lock_wait();
        assert!(armed.send((block, waiting)).is_ok());
        session
            .enable_privacy(PrivacyGeneration::new(1), &mut [])
            .expect("privacy");
    });
    let wait = std::time::Duration::from_secs(1);
    let mut ready = ready;
    let mut release = Some(release);
    let (block, waiting) = match tokio::time::timeout(wait, &mut ready).await {
        Ok(answer) => answer.expect("writer armed"),
        Err(_) => {
            drop(release.take());
            within("writer after lookup", ready)
                .await
                .expect("armed late")
        }
    };
    let reached =
        matches!(tokio::time::timeout(wait, waiting).await, Ok(Ok(()))) && release.is_some();
    drop(block);
    if !reached {
        drop(release.take());
    }
    within("write", writer).await.expect("writer");
    drop(release);
    let reply = within("answer", client.recv()).await;
    drop(authority);
    finish(host, client).await;
    assert!(reached, "lease lookup blocked the privacy write");
    let read: SessionReadResult = success(reply, 7).to_typed().expect("status");
    assert_eq!(read.held, held_summary);
    assert!(
        read.session.application.is_none() && !read.last_command_block.is_present(),
        "lease lookup allowed stale data"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn the_lease_lookup_before_a_held_status_write_does_not_block_privacy() {
    read_during_floor_lookup(true, 1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn the_lease_lookup_before_a_session_write_does_not_block_privacy() {
    read_during_floor_lookup(false, 1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn the_first_lease_check_leaves_the_session_and_publication_free() {
    for held in [true, false] {
        read_during_floor_lookup(held, 0).await;
    }
}

#[derive(Clone, Copy)]
enum WriteChange {
    Close,
    LateRefusal,
    #[cfg(unix)]
    Partial,
}

// Stall a real floor lookup under the writer. The daemon's second statement
// has taken effect but its withdrawal cannot yet close the socket for us.
async fn change_during_write(change: WriteChange) {
    use kr_ipc::clock::SharedClock as _;
    use kr_protocol::worker::{LocalAccess, LocalBound};
    let (buffer, pass) = match change {
        WriteChange::Close => (None, 1),
        WriteChange::LateRefusal => (None, 0),
        #[cfg(unix)]
        WriteChange::Partial => (Some(2048), 2),
    };
    let host = serving_shell(buffer, "exec cat", true).await;
    let mut authority = daemon(&host, ReceiveLimits::default()).await;
    let boot = kr_ipc::clock::SystemSharedClock.boot_elapsed_ms() + 3_600_000;
    let bound = |deadline| LocalBound::Until {
        boot_deadline_ms: U64::new(boot),
        utc_deadline_ms: U64::new(deadline),
    };
    within(
        "announce lease",
        authority.announce_local_access(LocalAccess {
            sequence: U64::new(1),
            bound: bound(kr_ipc::now_ms().get() + 3_600_000),
        }),
    )
    .await
    .expect("valid lease");
    let mut client = owner(&host, ReceiveLimits::default()).await;
    name_and_command(
        &host,
        &"s".repeat(if buffer.is_some() { LENGTH } else { 8 }),
    );
    let time = Arc::clone(host.service.runtime().session().time());
    let args = ParamsValue::from_typed(&kr_protocol::session::SessionReadParams {
        session_id: host.session_id,
    })
    .expect("status");
    let (prepared, go) = host.service.stall_read_reply();
    send(&mut client, 7, Method::SessionRead, &args).await;
    within("prepared status", prepared).await.expect("ready");
    let late = matches!(change, WriteChange::LateRefusal);
    let (looking, release) = time.arm_floor_look_stall(pass);
    let mut start = Some((go, looking));
    if !late {
        let (go, looking) = start.take().unwrap();
        go.send(()).expect("start write");
        within("final check", looking).await.expect("lookup");
    }
    let (changed, continue_statement) = host.service.stall_a_statement_after_the_gate_changes();
    let mut update = Box::pin(authority.announce_local_access(LocalAccess {
        sequence: U64::new(2),
        bound: if late { bound(1) } else { LocalBound::Closed },
    }));
    tokio::select! {
        ready = within("new bound", changed) => ready.expect("applied"),
        _ = &mut update => panic!("the new bound bypassed the gate"),
    }
    if let Some((go, mut looking)) = start {
        // The stalled writer can hold Tokio's timer driver. The thread that
        // releases it must use an independent clock even to wait for entry.
        let elapsed = tokio::task::spawn_blocking(move || {
            let _release = release;
            let waiting = std::time::Instant::now();
            go.send(()).expect("start refusal");
            loop {
                match looking.try_recv() {
                    Ok(()) => break,
                    Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                        panic!("lookup dropped")
                    }
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
                }
                assert!(
                    waiting.elapsed() < LIVENESS_DEADLINE,
                    "first lookup timed out"
                );
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let stalled = std::time::Instant::now();
            std::thread::sleep(
                kr_worker::runtime::ACCEPTANCE_WRITE_TIMEOUT
                    + std::time::Duration::from_millis(100),
            );
            stalled.elapsed()
        })
        .await
        .expect("release clock lookup");
        assert!(elapsed > kr_worker::runtime::ACCEPTANCE_WRITE_TIMEOUT);
    } else {
        drop(release);
    }
    let reply = within("writer reaction", client.recv()).await;
    drop(continue_statement);
    within("statement completed", update)
        .await
        .expect("authority acknowledgement");
    drop(authority);
    finish(host, client).await;
    match change {
        WriteChange::Close => assert!(
            matches!(reply, Ok(ControlFrame::Response(Response {
                request_id, outcome: Outcome::Error(error)
            })) if request_id == RequestId::new(7) && error.code == kr_protocol::error::ErrorCode::PermissionDenied),
            "a closed lease still delivered status"
        ),
        WriteChange::LateRefusal => assert!(
            matches!(reply, Err(kr_ipc::IpcError::PeerClosed)),
            "a replacement crossed the write deadline"
        ),
        #[cfg(unix)]
        WriteChange::Partial => assert!(
            matches!(reply, Err(kr_ipc::IpcError::TruncatedFrame { .. })),
            "a restricted partial frame continued"
        ),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_restriction_during_the_final_lookup_withholds_status() {
    change_during_write(WriteChange::Close).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_refusal_cannot_leave_after_the_write_deadline() {
    change_during_write(WriteChange::LateRefusal).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn a_restriction_during_the_lookup_cuts_a_partial_status() {
    change_during_write(WriteChange::Partial).await;
}
