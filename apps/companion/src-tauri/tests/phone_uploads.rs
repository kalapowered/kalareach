//! A phone sends files to a paired host: from the command to the handle, across a connection that
//! ends, and across a restart of the application.
//!
//! The host is kr-controller's in-process daemon. The phone is this crate's backend on the mock
//! runtime, paired with the host, and a call below is made the way the page makes it, through the
//! invoke path, except where a case drives the desk that owns the uploads with a content of its own.

#![cfg(unix)]

#[path = "../../../../crates/kr-controller/tests/net_support/mod.rs"]
mod net_support;
mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use companion_tauri::open_transfers::{Desk, Keeping, Paired, Request, Who, kept_in, testing};
use kr_client::uploads::{Content, Held};
use kr_protocol::limits::UPLOAD_CHUNK_LEN;
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{Nullable, TimestampMs, Uuid};
use net_support::proposal;
use net_support::worker::Adopted;
use serde_json::{Value, json};
use support::{
    Companion, LinkControl, Phone, WATCHDOG, connected, pair_under, unpaired_phone_controlled,
};
use tauri::Manager as _;

fn pairing_with(rights: &[ActionRight]) -> kr_protocol::pairing::ProposedGrant {
    let mut grant = proposal(rights);
    grant.history.lower_bound_ms = Nullable::some(TimestampMs::new(0));
    grant
}

fn pairing() -> kr_protocol::pairing::ProposedGrant {
    pairing_with(&[
        ActionRight::SessionView,
        ActionRight::FilesUpload,
        ActionRight::AgentPrompt,
    ])
}

/// A phone paired with the host, in contact with it, whose dials `control` can hold.
async fn phone_for(adopted: &Adopted) -> (Phone, Arc<LinkControl>) {
    let control = LinkControl::new();
    let phone = unpaired_phone_controlled(&adopted.host, &control);
    pair_under(&phone, &adopted.host, &adopted.owner, pairing()).await;
    connected(&phone.companion).await;
    (phone, control)
}

/// How long a case waits for a connection that is being taken up again.
const CONNECTION_WAIT: Duration = Duration::from_secs(20);

/// The paired host of `companion`, as soon as its connection is held, and the words of the last
/// refusal when `wait` ends first. Each look that found no connection is counted in `missed`.
async fn paired_within(
    companion: &Companion,
    wait: Duration,
    missed: &AtomicUsize,
) -> Result<Paired, String> {
    let mut last = String::new();
    let found = tokio::time::timeout(wait, async {
        loop {
            match companion
                .app
                .state::<companion_tauri::AppState>()
                .paired_snapshot()
            {
                Ok(held) => return held,
                Err(error) => {
                    missed.fetch_add(1, Ordering::SeqCst);
                    last = error.message;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    })
    .await;
    match found {
        Ok((device_id, environment_id, session, link)) => Ok(Paired {
            device_id,
            environment_id,
            account: None,
            session,
            link,
        }),
        Err(_) => Err(last),
    }
}

/// The paired host of `companion`. A connection that is being taken up again is waited for, so a
/// case does not fail for a moment in which none is held.
async fn paired_of(companion: &Companion) -> Paired {
    match paired_within(companion, CONNECTION_WAIT, &AtomicUsize::new(0)).await {
        Ok(paired) => paired,
        Err(last) => panic!("no held connection within 20 s: {last}"),
    }
}

fn folder(phone: &Phone) -> PathBuf {
    kept_in(phone.data.path())
}

/// The sweep's question for a case that has no other pairing: the pairing is the one in force.
fn pairing_in_force() -> bool {
    true
}

fn copies_in(folder: &Path) -> usize {
    std::fs::read_dir(folder)
        .map(|listing| {
            listing
                .flatten()
                .filter(|item| item.path().extension().is_some_and(|ext| ext == "bytes"))
                .count()
        })
        .unwrap_or(0)
}

/// The files that a copy is written to before it is given its name.
fn staged_copies_in(folder: &Path) -> usize {
    std::fs::read_dir(folder)
        .map(|listing| {
            listing
                .flatten()
                .filter(|item| {
                    item.file_name()
                        .to_string_lossy()
                        .contains(".bytes.staged-")
                })
                .count()
        })
        .unwrap_or(0)
}

fn entries_in(folder: &Path) -> usize {
    std::fs::read_dir(folder)
        .map(|listing| {
            listing
                .flatten()
                .filter(|item| item.path().extension().is_some_and(|ext| ext == "upload"))
                .count()
        })
        .unwrap_or(0)
}

fn pattern(extra: usize) -> Vec<u8> {
    (0..2 * UPLOAD_CHUNK_LEN + extra)
        .map(|index| u8::try_from(index % 251).unwrap_or(0))
        .collect()
}

fn request(adopted: &Adopted, bytes: &[u8], content: Arc<dyn Content>, key: Uuid) -> Request {
    Request {
        key,
        target: net_support::on_the_host(&adopted.host),
        session_id: None,
        content,
        name: "kept.bin".to_owned(),
        media_type: "application/octet-stream".to_owned(),
        keeping: Keeping::Copy(bytes.to_vec()),
    }
}

/// What the page reads of the open uploads, or the refusal while the phone is not connected.
fn try_open(companion: &Companion) -> Result<Vec<Value>, Value> {
    companion
        .call("uploads_open", json!({}))
        .map(|listed| listed.as_array().expect("a list").clone())
}

/// What the page reads of the open uploads.
fn open(companion: &Companion) -> Vec<Value> {
    try_open(companion).expect("the open uploads are read")
}

async fn open_where(companion: &Companion, wanted: impl Fn(&[Value]) -> bool) -> Vec<Value> {
    tokio::time::timeout(WATCHDOG, async {
        loop {
            if let Ok(now) = try_open(companion)
                && wanted(&now)
            {
                return now;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the open uploads reach the state the case waits for")
}

/// What an upload's content waits for before it gives any chunk after the first.
#[derive(Debug, Default)]
struct ChunkGate {
    reached: std::sync::atomic::AtomicBool,
    released: std::sync::Mutex<bool>,
    letting_go: std::sync::Condvar,
}

impl ChunkGate {
    fn release(&self) {
        *self
            .released
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        self.letting_go.notify_all();
    }

    async fn reached(&self) {
        tokio::time::timeout(WATCHDOG, async {
            while !self.reached.load(std::sync::atomic::Ordering::Acquire) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the upload reaches its second chunk");
    }
}

/// Lets the content go when the case ends, so that a case that fails first leaves no thread waiting.
struct Releasing(Arc<ChunkGate>);

impl Drop for Releasing {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// Content that reads like [`Held`] and holds at the second chunk.
#[derive(Debug)]
struct HeldAtTheSecondChunk {
    held: Held,
    gate: Arc<ChunkGate>,
}

impl Content for HeldAtTheSecondChunk {
    fn byte_len(&self) -> u64 {
        self.held.byte_len()
    }

    fn digest(&self) -> kr_protocol::scalars::Digest256 {
        self.held.digest()
    }

    fn read_at(&self, offset: u64, len: u64) -> kr_client::Result<Vec<u8>> {
        if offset > 0 {
            self.gate
                .reached
                .store(true, std::sync::atomic::Ordering::Release);
            // The sender reads on a worker of the application's runtime. The worker's queue goes to
            // another thread while this one waits, so the tasks that make the case's next step, and
            // the one that lets the content go, are not held behind it.
            tokio::task::block_in_place(|| {
                let released = self
                    .gate
                    .released
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let (_released, wait) = self
                    .gate
                    .letting_go
                    .wait_timeout_while(released, WATCHDOG, |released| !*released)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                assert!(!wait.timed_out(), "the case never let the content go");
            });
        }
        self.held.read_at(offset, len)
    }
}

fn gated(bytes: &[u8]) -> (Arc<dyn Content>, Arc<ChunkGate>, Releasing) {
    let gate = Arc::new(ChunkGate::default());
    let content: Arc<dyn Content> = Arc::new(HeldAtTheSecondChunk {
        held: Held::new(bytes.to_vec()),
        gate: Arc::clone(&gate),
    });
    let releasing = Releasing(Arc::clone(&gate));
    (content, gate, releasing)
}

/// KR-REQ-13.12: a file the page hands over as bytes, over one chunk, reaches a handle on a paired
/// host, and the copy kept for a restart is gone when the upload is published.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_handed_file_over_one_chunk_reaches_a_handle_on_a_paired_host() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let bytes = pattern(1_000);
    let key = kr_ipc::new_uuid().to_string();

    let handle = companion
        .call_bytes(
            "attachment_upload_bytes",
            bytes.clone(),
            &[("kr-file-name", "three.bin"), ("kr-transfer-key", &key)],
        )
        .expect("the file reaches a handle");
    assert_eq!(handle["byte_len"], bytes.len().to_string(), "{handle}");

    let listed = open(companion);
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["state"], "published", "{listed:?}");
    assert_eq!(listed[0]["key"], key);
    assert_eq!(listed[0]["handle"], handle);
    assert_eq!(
        copies_in(&folder(&phone)),
        0,
        "the copy ends with the upload"
    );
    adopted.stop().await;
}

/// KR-REQ-13.17: an Android phone hands a file over as base64 text, since its web view gives a
/// scheme handler no raw body. The text reaches the handle the raw bytes of the same file reach,
/// and the handle is bound to the draft with the bind the page composes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_17_a_file_handed_as_base64_text_reaches_the_same_handle_and_is_bound() {
    use base64::Engine as _;
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let session = adopted.workers[0].session_id;
    let bytes = pattern(1_000);
    let text = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let key = kr_ipc::new_uuid().to_string();
    let other = kr_ipc::new_uuid().to_string();

    let from_text = companion
        .call_text(
            "attachment_upload_bytes",
            &text,
            &[("kr-file-name", "text.bin"), ("kr-transfer-key", &key)],
        )
        .expect("the text reaches a handle");
    let from_bytes = companion
        .call_bytes(
            "attachment_upload_bytes",
            bytes.clone(),
            &[("kr-file-name", "bytes.bin"), ("kr-transfer-key", &other)],
        )
        .expect("the bytes reach a handle");
    assert_eq!(
        from_text["byte_len"],
        bytes.len().to_string(),
        "{from_text}"
    );
    assert_eq!(
        from_text["content_digest"], from_bytes["content_digest"],
        "the same bytes, whole"
    );
    let bound = bind(companion, session, &from_text).expect("the page's bind is accepted");
    assert_eq!(bound["value"]["revision"], "2", "{bound}");
    adopted.stop().await;
}

/// KR-REQ-13.12: a file dropped on the window goes the same way, from its path.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_dropped_file_reaches_a_handle_on_a_paired_host() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let bytes = pattern(77);
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join("dropped.bin");
    std::fs::write(&path, &bytes).expect("the file");
    companion
        .app
        .state::<companion_tauri::AppState>()
        .dropped([path.clone()]);

    let handle = companion
        .call(
            "attachment_upload",
            json!({ "subject": {}, "path": path.to_str(), "sessionId": null }),
        )
        .expect("the dropped file reaches a handle");
    assert_eq!(handle["byte_len"], bytes.len().to_string(), "{handle}");
    assert_eq!(open(companion)[0]["state"], "published");
    adopted.stop().await;
}

/// KR-REQ-13.12: a third open upload is refused in words before a reservation is asked for, and the
/// two that are open finish.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_third_open_upload_is_refused_in_words() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = companion
        .app
        .state::<companion_tauri::AppState>()
        .transfers();
    let bytes = pattern(5);
    let (first, first_gate, _release_first) = gated(&bytes);
    let (second, second_gate, _release_second) = gated(&bytes);
    let mut sending = Vec::new();
    for content in [first, second] {
        let desk = Arc::clone(&desk);
        let sent = request(&adopted, &bytes, content, kr_ipc::new_uuid());
        let paired = paired_of(companion).await;
        sending.push(tokio::spawn(async move { desk.send(paired, sent).await }));
    }
    first_gate.reached().await;
    second_gate.reached().await;

    let refused = companion
        .call_bytes("attachment_upload_bytes", bytes.clone(), &[])
        .expect_err("a third is refused");
    assert_eq!(
        refused["message"],
        companion_tauri::open_transfers::TOO_MANY_OPEN,
        "{refused}"
    );
    assert_eq!(open(companion).len(), 2, "the refusal reserved nothing");

    first_gate.release();
    second_gate.release();
    for upload in sending {
        upload
            .await
            .expect("the task ran")
            .expect("the upload is published");
    }
    adopted.stop().await;
}

/// KR-REQ-13.12: a cancel is read against the host first and shows the released bytes from the
/// host's answer; the waiting call is told it was cancelled, and the entry and its copy go.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_cancel_shows_the_released_bytes_from_the_answer() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = companion
        .app
        .state::<companion_tauri::AppState>()
        .transfers();
    let bytes = pattern(5);
    let (content, gate, _release) = gated(&bytes);
    let key = kr_ipc::new_uuid();
    let sending = {
        let sent = request(&adopted, &bytes, content, key);
        let (desk, paired) = (Arc::clone(&desk), paired_of(companion).await);
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    gate.reached().await;

    // The cancel stops the sender first: the content is let go only once the cancel is under way
    // (it has stopped the sender and is waiting for it), so that the upload cannot publish before it.
    let waiting = testing::hold_at(key, testing::Point::CancelWaiting);
    let cancelling = {
        let (desk, paired) = (Arc::clone(&desk), paired_of(companion).await);
        tokio::spawn(async move { desk.cancel(paired.who(), Some(paired), key).await })
    };
    waiting.until_passed(1).await;
    gate.release();
    let answer = cancelling
        .await
        .expect("the cancel ran")
        .expect("the cancel is answered");
    assert_eq!(answer.state, "cancelled", "{answer:?}");
    assert_eq!(
        answer.released_byte_len,
        Some(bytes.len().to_string()),
        "the bytes are the host's answer: {answer:?}"
    );
    let told = sending.await.expect("the task ran").expect_err("cancelled");
    assert_eq!(told.message, companion_tauri::open_transfers::CANCELLED);
    assert!(open(companion).is_empty());
    assert_eq!(copies_in(&folder(&phone)), 0);
    assert_eq!(entries_in(&folder(&phone)), 0);
    adopted.stop().await;
}

/// KR-REQ-13.12: the open view names the session an upload is for, so that a restart can show a
/// kept upload on its own session's composer, and says so with no session for one that has none.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_the_open_view_names_the_session_the_file_is_for() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let session = adopted.workers[0].session_id;
    let desk = companion
        .app
        .state::<companion_tauri::AppState>()
        .transfers();
    let bytes = pattern(5);
    let (content, gate, _release) = gated(&bytes);
    let key = kr_ipc::new_uuid();
    let sent = Request {
        session_id: Some(session),
        target: net_support::on_the_session(&adopted.host, session),
        ..request(&adopted, &bytes, content, key)
    };
    let paired = paired_of(companion).await;
    let sending = tokio::spawn(async move { desk.send(paired, sent).await });
    gate.reached().await;

    let listed = open(companion);
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["key"], key.to_string());
    assert_eq!(
        listed[0]["sessionId"],
        session.to_string(),
        "the view names the session: {}",
        listed[0]
    );
    gate.release();
    let _ = companion.call("upload_cancel", json!({ "transferKey": key.to_string() }));
    let _ = sending.await;
    adopted.stop().await;
}

/// KR-REQ-13.12: a connection that ends pauses the upload, and the next one resumes it under the
/// same transfer with the content the process holds: the call that began it gets the handle.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_reconnect_resumes_the_upload_the_connection_interrupted() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = companion
        .app
        .state::<companion_tauri::AppState>()
        .transfers();
    let bytes = pattern(5);
    let (content, gate, _release) = gated(&bytes);
    let paired = paired_of(companion).await;
    let session = Arc::clone(&paired.session);
    let sending = {
        let sent = request(&adopted, &bytes, content, kr_ipc::new_uuid());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    gate.reached().await;
    session.transport().close();
    gate.release();

    let handle = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the upload ends after the reconnect")
        .expect("the task ran")
        .expect("the resumed upload is published");
    assert_eq!(handle.byte_len.get(), bytes.len() as u64);
    adopted.stop().await;
}

/// An upload that a first process began and left, with the connection ended before it finished: its
/// entry and its copy are in the folder, and a second process, the phone's own desk, reads them.
async fn left_by_a_first_process(
    adopted: &Adopted,
    phone: &Phone,
    control: &LinkControl,
    bytes: &[u8],
    keeping: Keeping,
    before_the_host_is_reached: impl FnOnce(Uuid),
) -> Uuid {
    let companion = &phone.companion;
    let first = Arc::new(Desk::default());
    first.keep_at(folder(phone));
    let (content, gate, release) = gated(bytes);
    let key = kr_ipc::new_uuid();
    let mut sent = request(adopted, bytes, content, key);
    sent.keeping = keeping;
    let paired = paired_of(companion).await;
    let session = Arc::clone(&paired.session);
    // The task is the first process: nothing ever resumes it, and it ends with the case.
    let first_process = tokio::spawn(async move { first.send(paired, sent).await });
    gate.reached().await;
    control.hold();
    session.transport().close();
    gate.release();
    drop(release);
    before_the_host_is_reached(key);
    control.stop_holding();
    control.release_all();
    assert!(
        !first_process.is_finished(),
        "the first process is not told an outcome"
    );
    first_process.abort();
    key
}

/// KR-REQ-13.12: after a restart an upload the host still receives, whose content is kept, resumes
/// with the rest and ends published, and the copy is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_restart_resumes_an_upload_whose_content_is_kept() {
    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let bytes = pattern(5);
    let key = left_by_a_first_process(
        &adopted,
        &phone,
        &control,
        &bytes,
        Keeping::Copy(bytes.clone()),
        |_| {
            assert_eq!(
                copies_in(&folder(&phone)),
                1,
                "the copy is kept while the upload is open"
            );
        },
    )
    .await;

    let listed = open_where(&phone.companion, |now| {
        now.iter().any(|view| view["state"] == "published")
    })
    .await;
    assert_eq!(listed[0]["key"], key.to_string());
    assert_eq!(listed[0]["handle"]["byte_len"], bytes.len().to_string());
    assert_eq!(copies_in(&folder(&phone)), 0);
    adopted.stop().await;
}

/// KR-REQ-13.12: an entry whose copy is gone says it cannot resume and offers a cancel, which reads
/// the host first and releases the reservation from the host's answer; the entry goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_restart_says_that_an_upload_with_no_content_cannot_resume() {
    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let bytes = pattern(5);
    let key = left_by_a_first_process(
        &adopted,
        &phone,
        &control,
        &bytes,
        Keeping::Copy(bytes.clone()),
        |_| {
            let copy = folder(&phone).join(format!("{}.bytes", {
                let mut name = String::new();
                for item in std::fs::read_dir(folder(&phone))
                    .expect("the folder")
                    .flatten()
                {
                    if item.path().extension().is_some_and(|ext| ext == "bytes") {
                        name = item
                            .path()
                            .file_stem()
                            .expect("a stem")
                            .to_string_lossy()
                            .into_owned();
                    }
                }
                name
            }));
            std::fs::remove_file(&copy).expect("the copy goes");
        },
    )
    .await;

    let listed = open_where(&phone.companion, |now| {
        now.iter().any(|view| view["state"] == "cannotResume")
    })
    .await;
    assert_eq!(
        listed[0]["said"],
        companion_tauri::open_transfers::CANNOT_RESUME
    );
    let answer = phone
        .companion
        .call("upload_cancel", json!({ "transferKey": key.to_string() }))
        .expect("the cancel is offered and answered");
    assert_eq!(answer["state"], "cancelled", "{answer}");
    assert_eq!(answer["releasedByteLen"], bytes.len().to_string());
    assert!(open(&phone.companion).is_empty());
    adopted.stop().await;
}

/// KR-REQ-13.12: a file kept by its path whose content changed is not sent on: the digest is checked
/// before the first resumed chunk.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_restart_does_not_send_a_file_whose_digest_changed() {
    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let bytes = pattern(5);
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join("kept.bin");
    std::fs::write(&path, &bytes).expect("the file");
    let _key = left_by_a_first_process(
        &adopted,
        &phone,
        &control,
        &bytes,
        Keeping::Path(path.clone()),
        |_| {
            let mut changed = bytes.clone();
            changed[3] ^= 0xff;
            std::fs::write(&path, changed).expect("the file changes");
        },
    )
    .await;

    let listed = open_where(&phone.companion, |now| {
        now.iter().any(|view| view["state"] == "cannotResume")
    })
    .await;
    assert_eq!(
        listed[0]["said"],
        companion_tauri::open_transfers::CANNOT_RESUME
    );
    adopted.stop().await;
}

/// The entry of an upload the host published whose finish answer never came, kept with the transfer
/// identifier and no handle.
async fn published_with_a_lost_answer(adopted: &Adopted, phone: &Phone) -> (Uuid, Vec<u8>) {
    use kr_client::chunks::ChunkRoute;
    use kr_client::uploads::{self, Progress, Subject, Upload};

    let paired = paired_of(&phone.companion).await;
    let bytes = pattern(9);
    let route = ChunkRoute::network(&paired.session, adopted.host.environment_id)
        .await
        .expect("a route");
    let mut upload = Upload::new(
        Subject {
            environment_id: adopted.host.environment_id,
            session_id: None,
            device_id: None,
            declared_media_type: "application/octet-stream".to_owned(),
            original_file_name: "kept.bin".to_owned(),
        },
        Box::new(Held::new(bytes.clone())),
    );
    let (progress, _watching) = tokio::sync::watch::channel(Progress::default());
    uploads::send(
        &paired.session,
        &route,
        &net_support::on_the_host(&adopted.host),
        &mut upload,
        kr_protocol::scalars::DurationMs::new(60_000),
        &progress,
        &kr_client::uploads::NoJournal,
    )
    .await
    .expect("published");
    let key = kr_ipc::new_uuid();
    testing::keep(
        &folder(phone),
        key,
        paired.environment_id,
        paired.device_id,
        None,
        net_support::on_the_host(&adopted.host),
        upload.transfer_id().copied(),
        testing::Got::Finishing,
        bytes.len() as u64,
        Held::new(bytes.clone()).digest(),
        testing::Where::Copy,
    );
    (key, bytes)
}

/// KR-REQ-13.12: a finish whose answer was lost leaves the handle: the restart reads the host first
/// and keeps the published handle, and a cancel of it reads the host first and cancels nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_restart_keeps_the_handle_of_a_published_upload_and_never_cancels_it() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let (key, bytes) = published_with_a_lost_answer(&adopted, &phone).await;
    let desk = phone
        .companion
        .app
        .state::<companion_tauri::AppState>()
        .transfers();
    desk.restart(paired_of(&phone.companion).await).await;

    let listed = open(&phone.companion);
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["state"], "published", "{listed:?}");
    assert_eq!(listed[0]["handle"]["byte_len"], bytes.len().to_string());

    let answer = phone
        .companion
        .call("upload_cancel", json!({ "transferKey": key.to_string() }))
        .expect("the cancel is answered");
    assert_eq!(answer["state"], "published", "{answer}");
    assert!(answer["releasedByteLen"].is_null(), "{answer}");
    assert_eq!(
        open(&phone.companion)[0]["state"],
        "published",
        "the entry stands"
    );
    adopted.stop().await;
}

/// KR-REQ-13.12: a reservation whose answer never came cannot be found again: the entry says so and
/// a cancel forgets it without a call to the host.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_reservation_whose_answer_never_came_is_said_to_be_unrecoverable() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let paired = paired_of(&phone.companion).await;
    let key = kr_ipc::new_uuid();
    testing::keep(
        &folder(&phone),
        key,
        paired.environment_id,
        paired.device_id,
        None,
        net_support::on_the_host(&adopted.host),
        None,
        testing::Got::Beginning,
        10,
        Held::new(vec![0; 10]).digest(),
        testing::Where::Copy,
    );
    let listed = open(&phone.companion);
    assert_eq!(listed[0]["state"], "unrecoverable", "{listed:?}");
    assert_eq!(
        listed[0]["said"],
        companion_tauri::open_transfers::UNRECOVERABLE
    );
    let answer = phone
        .companion
        .call("upload_cancel", json!({ "transferKey": key.to_string() }))
        .expect("the cancel is answered");
    assert_eq!(answer["state"], "forgotten", "{answer}");
    assert!(open(&phone.companion).is_empty());
    adopted.stop().await;
}

/// KR-REQ-13.12: an entry the host does not know is dropped with its copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_restart_drops_an_entry_the_host_does_not_know_and_its_copy() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let paired = paired_of(&phone.companion).await;
    let key = kr_ipc::new_uuid();
    let bytes = vec![1_u8; 32];
    testing::keep(
        &folder(&phone),
        key,
        paired.environment_id,
        paired.device_id,
        None,
        net_support::on_the_host(&adopted.host),
        Some(kr_protocol::ids::TransferId::new(kr_ipc::new_uuid())),
        testing::Got::Begun,
        32,
        Held::new(bytes.clone()).digest(),
        testing::Where::Copy,
    );
    testing::keep_copy(&folder(&phone), key, &bytes);
    let desk = phone
        .companion
        .app
        .state::<companion_tauri::AppState>()
        .transfers();
    desk.restart(paired).await;
    assert!(open(&phone.companion).is_empty());
    assert_eq!(copies_in(&folder(&phone)), 0);
    assert_eq!(entries_in(&folder(&phone)), 0);
    adopted.stop().await;
}

/// KR-REQ-13.12 (FU2): a status reply answers for the transfer it was asked about. A restart reads
/// the status of a transfer, the entry under its key is replaced by another upload's meanwhile, and
/// the reply says the host knows nothing of the first transfer: the new record and its copy stay.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_an_old_status_reply_removes_nothing_of_the_upload_that_took_the_key() {
    use kr_protocol::method::Method;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let paired = paired_of(&phone.companion).await;
    let key = kr_ipc::new_uuid();
    let keep = |transfer: kr_protocol::ids::TransferId, bytes: &[u8]| {
        testing::keep(
            &folder(&phone),
            key,
            paired.environment_id,
            paired.device_id,
            None,
            net_support::on_the_host(&adopted.host),
            Some(transfer),
            testing::Got::Begun,
            32,
            Held::new(bytes.to_vec()).digest(),
            testing::Where::Copy,
        );
        testing::keep_copy(&folder(&phone), key, bytes);
    };
    let first = vec![1_u8; 32];
    let second = vec![2_u8; 32];
    keep(
        kr_protocol::ids::TransferId::new(kr_ipc::new_uuid()),
        &first,
    );
    control.hold_next_request(Method::UploadStatus);
    let restarting = {
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.restart(paired).await })
    };
    control.until_request_held().await;
    // The key's first record was removed and another upload took the key.
    keep(
        kr_protocol::ids::TransferId::new(kr_ipc::new_uuid()),
        &second,
    );
    control.release_request();
    tokio::time::timeout(WATCHDOG, restarting)
        .await
        .expect("the restart ends")
        .expect("the task ran");
    assert_eq!(
        entries_in(&folder(&phone)),
        1,
        "the reply for the first transfer left the new record"
    );
    assert_eq!(
        testing::read_copy(&folder(&phone), key),
        Some(second),
        "and its copy"
    );
    adopted.stop().await;
}

// ---- the draft a device keeps on a paired host -------------------------------------------------

/// The page's subject for a session.
fn on_session(session: kr_protocol::ids::SessionId) -> Value {
    json!({ "sessionId": session.to_string(), "sessionEpoch": "1" })
}

fn contribution() -> Value {
    serde_json::to_value(kr_protocol::transfer::AttachmentContribution {
        operation_id: "attach".to_owned(),
        accepted_media_types: vec!["application/octet-stream".to_owned()],
        max_byte_len: kr_protocol::scalars::U64::new(1 << 20),
        max_count: kr_protocol::scalars::U64::new(4),
        insertion_method: kr_protocol::transfer::InsertionMethod::ManualTerminalWorkflow,
        external_destination: Nullable::null(),
        model_media_capability: false,
    })
    .expect("encodes")
}

/// Sends a small file as the page does and answers its handle.
fn handed(companion: &Companion) -> Value {
    companion
        .call_bytes(
            "attachment_upload_bytes",
            vec![7_u8; 64],
            &[("kr-file-name", "note.bin")],
        )
        .expect("the file reaches a handle")
}

/// Binds the published `handle` to the draft kept for `session`, as the page does.
/// The parameters the page's own bind sends: a recording of what the page composes for a file it
/// sent, which the page's case compares with what it produces. The session and the file are the
/// ones the case has; the contribution is named by the file as the page names it.
const PAGE_BIND: &str = include_str!("fixtures/paired-bind-params.json");

fn page_bind(session: kr_protocol::ids::SessionId, handle: &Value) -> Value {
    let mut params: Value = serde_json::from_str(PAGE_BIND).expect("the page's bind is JSON");
    params["session_id"] = json!(session.to_string());
    params["transfer_id"] = handle["transfer_id"].clone();
    params["contribution"]["accepted_media_types"] = json!([handle["declared_media_type"]]);
    params["contribution"]["max_byte_len"] = handle["byte_len"].clone();
    params
}

fn bind(
    companion: &Companion,
    session: kr_protocol::ids::SessionId,
    handle: &Value,
) -> Result<Value, Value> {
    bind_params(companion, session, page_bind(session, handle))
}

/// Binds with `params` as given: the page's own, or the page's with a part a case sets for itself.
fn bind_params(
    companion: &Companion,
    session: kr_protocol::ids::SessionId,
    params: Value,
) -> Result<Value, Value> {
    companion.call(
        "draft_add_attachment",
        json!({
            "subject": on_session(session),
            "params": params,
        }),
    )
}

async fn kept(companion: &Companion, session: kr_protocol::ids::SessionId) -> Value {
    let answer = try_kept(companion, session)
        .await
        .expect("the kept draft is read");
    answer["value"].clone()
}

/// The page's read of the draft kept for the session, or the refusal it gets.
async fn try_kept(
    companion: &Companion,
    session: kr_protocol::ids::SessionId,
) -> Result<Value, Value> {
    companion.call(
        "draft_create",
        json!({
            "subject": on_session(session),
            "params": {
                "environment_id": paired_of(companion).await.environment_id.to_string(),
                "device_id": null,
                "session_id": session.to_string(),
                "application_instance_id": null,
                "text": "",
            },
        }),
    )
}

/// KR-REQ-23.41: a draft entry this device cannot read is a failed read the page receives, never no
/// draft: a draft that may exist is not made again over, and an entry that is not there is no draft.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_a_stored_draft_that_cannot_be_read_is_a_failed_read_and_an_absent_one_is_no_draft()
 {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let drafts = companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_drafts();
    let paired = paired_of(companion).await;
    let session = adopted.workers[0].session_id;

    let none = try_kept(companion, session).await;
    assert_eq!(
        none.as_ref()
            .ok()
            .map(|answer| answer["value"]["made"].clone()),
        Some(json!(false)),
        "an entry that is not there is no draft: {none:?}"
    );

    drafts.keep_for_test(
        &paired,
        session,
        &net_support::on_the_session(&adopted.host, session),
        Some(kr_protocol::ids::DraftId::new(kr_ipc::new_uuid())),
        Some(kr_protocol::ids::DraftRevision::new(1)),
    );
    let made = try_kept(companion, session).await;
    assert_eq!(
        made.as_ref()
            .ok()
            .map(|answer| answer["value"]["made"].clone()),
        Some(json!(true)),
        "the draft is read: {made:?}"
    );

    // The entry is damaged, as a write that was cut short leaves it.
    let entries: Vec<_> = std::fs::read_dir(folder(&phone))
        .expect("the folder")
        .flatten()
        .map(|item| item.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "draft"))
        .collect();
    assert_eq!(entries.len(), 1);
    std::fs::write(&entries[0], b"{ not a draft").expect("the entry is damaged");
    let failed = try_kept(companion, session).await;
    assert_eq!(
        failed
            .as_ref()
            .err()
            .map(|refusal| refusal["message"].clone()),
        Some(json!(companion_tauri::paired_drafts::NEWER_DRAFT)),
        "an entry that cannot be read is a failed read: {failed:?}"
    );
    assert!(
        drafts.kept(&paired, session).is_err(),
        "the same for the native read"
    );
    adopted.stop().await;
}

/// KR-REQ-23.41: a device makes its draft at the first bind and never before, one for each session,
/// and a later bind and a new window use it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_the_draft_is_made_at_the_first_bind_and_used_again() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let session = adopted.workers[0].session_id;

    assert_eq!(
        kept(companion, session).await["made"],
        false,
        "no draft before a bind"
    );
    let first = bind(companion, session, &handed(companion)).expect("the first bind");
    let made = &first["value"];
    assert_eq!(made["revision"], "2", "{first}");
    let again = bind(companion, session, &handed(companion)).expect("the second bind");
    assert_eq!(
        again["value"]["draftId"], made["draftId"],
        "the draft is used again"
    );
    assert_eq!(again["value"]["revision"], "3");

    // A new window reads the same draft, with the files this device bound.
    let reread = kept(companion, session).await;
    assert_eq!(reread["made"], true);
    assert_eq!(reread["draftId"], made["draftId"]);
    assert_eq!(
        reread["attachments"].as_array().map(Vec::len),
        Some(2),
        "{reread}"
    );
    assert!(open(companion).is_empty(), "a bound upload's entry ends");
    adopted.stop().await;
}

/// Rebind the first file after the second one. A rebind can change the disclosed destination.
async fn rebound_draft() -> (Adopted, Phone, Value, Value) {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let session = adopted.workers[0].session_id;
    let companion = &phone.companion;
    let first = handed(companion);
    let second = handed(companion);
    let a = bind(companion, session, &first).expect("first binding");
    let b = bind(companion, session, &second).expect("second binding");
    let mut request = page_bind(session, &first);
    request["contribution"]["external_destination"] = json!("Project archive");
    let again = bind_params(companion, session, request).expect("explicit rebind");
    let actor = kr_transport::listener::device_principal(&paired_of(companion).await.device_id);
    let host = adopted
        .host
        .controller()
        .transfer()
        .service()
        .draft(&actor, made_draft(&a))
        .expect("host record");
    assert_eq!(host.device_id.0, None);
    assert_eq!(host.session_id.0, Some(session));
    assert_eq!(host.application_instance_id.0, None);
    assert_eq!(host.revision.get(), 4);
    assert_eq!(host.attachments.len(), 2);
    let previous = a["value"]["attachment"].clone();
    let current = json!([b["value"]["attachment"], again["value"]["attachment"]]);
    assert_eq!(previous["handle"], current[1]["handle"]);
    assert!(previous["external_destination"].is_null());
    assert_eq!(current[1]["external_destination"], "Project archive");
    for (i, row) in host.attachments.iter().enumerate() {
        assert_eq!(
            current[i]["handle"]["transfer_id"],
            json!(row.handle.transfer_id)
        );
    }
    (adopted, phone, previous, current)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_a_rebind_moves_one_file_to_the_end_once() {
    let (adopted, phone, _, expected) = rebound_draft().await;
    let session = adopted.workers[0].session_id;
    let shown = kept(&phone.companion, session).await;
    let (_, bytes) = draft_file(&phone);
    let saved: Value = serde_json::from_slice(&bytes).expect("stored binding");
    adopted.stop().await;
    assert_eq!(
        shown["attachments"].as_array().unwrap().len(),
        2,
        "rebind duplicated the file"
    );
    assert_eq!(shown["attachments"], expected);
    assert_eq!(saved["attachments"], expected);
    assert_eq!(saved["revision"], "4");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_an_older_rebind_is_read_once_and_rewritten_only_on_confirmation() {
    let (adopted, phone, previous, expected) = rebound_draft().await;
    let session = adopted.workers[0].session_id;
    let (path, bytes) = draft_file(&phone);
    let mut old: Value = serde_json::from_slice(&bytes).expect("draft");
    old["attachments"] = json!([previous, expected[0], expected[1]]);
    let legacy = serde_json::to_vec(&old).unwrap();
    std::fs::write(&path, &legacy).expect("the earlier phone's entry");
    let view = kept(&phone.companion, session).await;
    assert_eq!(std::fs::read(&path).unwrap(), legacy);
    let updated = set_text(&phone.companion, session, "review").expect("edit");
    let confirmed: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    adopted.stop().await;
    assert_eq!(
        view["attachments"].as_array().unwrap().len(),
        2,
        "duplicate on first read"
    );
    assert_eq!(view["attachments"], expected);
    assert_eq!(updated["revision"], "5");
    assert_eq!(confirmed["revision"], "5");
    assert_eq!(confirmed["attachments"], expected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_a_conflicting_earlier_copy_does_not_establish_ownership() {
    let (adopted, phone, previous, expected) = rebound_draft().await;
    let session = adopted.workers[0].session_id;
    let paired = paired_of(&phone.companion).await;
    let drafts = phone
        .companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_drafts();
    let id = serde_json::from_value(previous["handle"]["transfer_id"].clone()).unwrap();
    assert!(drafts.holds(&paired.who(), id));
    let (path, bytes) = draft_file(&phone);
    let mut old: Value = serde_json::from_slice(&bytes).unwrap();
    let mut wrong = previous.clone();
    wrong["handle"]["content_digest"] =
        json!(kr_protocol::scalars::Digest256::from_bytes([37; 32]));
    old["attachments"] = json!([wrong, previous, expected[0], expected[1]]);
    let legacy = serde_json::to_vec(&old).unwrap();
    std::fs::write(&path, &legacy).unwrap();
    let read = try_kept(&phone.companion, session).await;
    let held = drafts.holds(&paired.who(), id);
    let shown = json!({"draftId":old["draftId"], "revision":old["revision"], "transferIds":[expected[0]["handle"]["transfer_id"], expected[1]["handle"]["transfer_id"]]});
    let edit = set_shown_text(&phone.companion, session, "review", &shown);
    let after = std::fs::read(&path).unwrap();
    adopted.stop().await;
    assert!(read.is_err(), "accepted a contradictory rebind");
    assert!(!held);
    assert!(edit.is_err());
    assert_eq!(after, legacy);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_an_edit_does_not_adopt_an_unrecognised_host_binding() {
    use kr_protocol::method::Method;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let session = adopted.workers[0].session_id;
    let first = bind(companion, session, &handed(companion)).expect("known binding");
    let original = kept(companion, session).await;
    assert_eq!(original["revision"], "2");
    assert_eq!(kept_transfer_order(&original).len(), 1);
    let (path, before) = draft_file(&phone);
    let other = handed(companion);
    let request = page_bind(session, &other);
    let actor = kr_transport::listener::device_principal(&paired_of(companion).await.device_id);
    adopted
        .host
        .controller()
        .transfer()
        .service()
        .draft_add_attachment(
            &actor,
            &kr_protocol::transfer::AgentDraftAddAttachmentParams {
                draft_id: made_draft(&first),
                expected_revision: kr_protocol::ids::DraftRevision::new(2),
                transfer_id: serde_json::from_value(other["transfer_id"].clone()).unwrap(),
                contribution: serde_json::from_value(request["contribution"].clone()).unwrap(),
            },
            None,
            None,
        )
        .expect("another writer binds a second file");
    let updates = control.sent(Method::DraftUpdate);
    let refusal = set_text(companion, session, "review").expect_err("the binding changed");
    assert_eq!(refusal["code"], "DRAFT_CONFLICT");
    assert_eq!(control.sent(Method::DraftUpdate), updates + 1);

    // Only the revision loses confirmation. Keep every other byte of the original record.
    let raw = std::str::from_utf8(&before).unwrap();
    let expected = raw.replacen(r#""revision":"2""#, r#""revision":null"#, 1);
    assert_ne!(expected, raw);
    assert_eq!(std::fs::read(&path).unwrap(), expected.as_bytes());
    let interrupted = kept(companion, session).await;
    assert_eq!(interrupted["draftId"], original["draftId"]);
    assert!(interrupted["revision"].is_null());
    assert_eq!(interrupted["attachments"], original["attachments"]);
    let stale = set_text(companion, session, "again").unwrap_err();
    assert_eq!(stale["code"], "DRAFT_CONFLICT");
    assert_eq!(control.sent(Method::DraftUpdate), updates + 1);
    assert_eq!(control.sent(Method::DraftRead), 0);
    assert_eq!(control.sent(Method::DraftDiscard), 0);
    assert_eq!(std::fs::read(&path).unwrap(), expected.as_bytes());

    clear_screen(companion, session);
    let review = companion
        .call("draft_read", remove_shown(session, &interrupted))
        .expect("explicit review");
    let mut ids = kept_transfer_order(&original);
    ids.push(serde_json::from_value(other["transfer_id"].clone()).unwrap());
    assert_eq!(review["revision"], "3");
    assert_eq!(kept_transfer_order(&review), ids);
    assert_eq!(control.sent(Method::DraftRead), 1);
    assert_eq!(control.sent(Method::DraftDiscard), 0);
    assert_eq!(control.sent(Method::DraftUpdate), updates + 1);
    assert_eq!(kept(companion, session).await, interrupted);
    assert_eq!(std::fs::read(&path).unwrap(), expected.as_bytes());
    adopted.stop().await;
}

/// The message the host's refusal of a draft update carries.
fn said(error: &kr_client::ClientError) -> String {
    match error {
        kr_client::ClientError::Host(refused) => refused.message.clone(),
        kr_client::ClientError::Refused { error, .. } => error.message.clone(),
        other => panic!("not a refusal of the host: {other}"),
    }
}

/// KR-REQ-23.41: the reader takes the revision from the host's own words, which a golden file
/// records from the real exchange of a stale `draft.update`, and gives nothing for words that do not
/// carry it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_the_reader_takes_the_revision_from_the_real_conflict_message() {
    use kr_protocol::ids::DraftRevision;
    use kr_protocol::method::Method;
    use kr_protocol::transfer::{
        DraftCreateParams, DraftCreateResult, DraftUpdateParams, DraftUpdateResult,
    };

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let paired = paired_of(&phone.companion).await;
    let session_id = adopted.workers[0].session_id;
    let target = net_support::on_the_session(&adopted.host, session_id);
    let created: DraftCreateResult = paired
        .session
        .mutate(
            Method::DraftCreate,
            target.clone(),
            None,
            &json!({}),
            &DraftCreateParams {
                environment_id: adopted.host.environment_id,
                device_id: Nullable::null(),
                session_id: Nullable::some(session_id),
                application_instance_id: Nullable::null(),
                text: "first".to_owned(),
            },
            kr_protocol::scalars::DurationMs::new(60_000),
        )
        .await
        .expect("the draft is made")
        .to_typed()
        .expect("a result");
    let update = |expected: u64| DraftUpdateParams {
        draft_id: created.draft.draft_id,
        expected_revision: DraftRevision::new(expected),
        text: "later".to_owned(),
    };
    let _: DraftUpdateResult = paired
        .session
        .mutate(
            Method::DraftUpdate,
            target.clone(),
            None,
            &json!({}),
            &update(1),
            kr_protocol::scalars::DurationMs::new(60_000),
        )
        .await
        .expect("the update at the current revision is served")
        .to_typed()
        .expect("a result");
    let stale = paired
        .session
        .mutate(
            Method::DraftUpdate,
            target,
            None,
            &json!({}),
            &update(1),
            kr_protocol::scalars::DurationMs::new(60_000),
        )
        .await
        .expect_err("the revision moved");
    let message = said(&stale);
    assert_eq!(
        message,
        include_str!("fixtures/draft-conflict-message.txt").trim_end(),
        "the host's words are the recorded ones: record them again if the host changed them"
    );
    let read = companion_tauri::paired_drafts::revision_in;
    assert_eq!(read(&message), Some(DraftRevision::new(2)));
    // The sentence the host gives a bind, recorded from the exchange of the stale-revision case.
    assert_eq!(
        read("this draft is at revision 3 and the binding expects 2"),
        Some(DraftRevision::new(3))
    );
    assert_eq!(read("this draft moved on"), None);
    assert_eq!(
        read("this draft is at revision x and the update expects 1"),
        None
    );
    assert_eq!(read("this draft is at revision 2"), None);
    adopted.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_a_revision_alone_cannot_confirm_the_files_of_a_later_bind() {
    use kr_protocol::ids::{DraftId, DraftRevision};
    use kr_protocol::method::Method;
    use kr_protocol::transfer::{DraftUpdateParams, DraftUpdateResult};

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let session = adopted.workers[0].session_id;
    let first = bind(companion, session, &handed(companion)).expect("the first bind");
    let draft_id: DraftId = first["value"]["draftId"]
        .as_str()
        .expect("a draft")
        .parse()
        .expect("an identifier");
    // Another writer moves the draft on, from 2 to 3.
    let paired = paired_of(companion).await;
    let _: DraftUpdateResult = paired
        .session
        .mutate(
            Method::DraftUpdate,
            net_support::on_the_session(&adopted.host, session),
            None,
            &json!({}),
            &DraftUpdateParams {
                draft_id,
                expected_revision: DraftRevision::new(2),
                text: "moved".to_owned(),
            },
            kr_protocol::scalars::DurationMs::new(60_000),
        )
        .await
        .expect("the draft moves")
        .to_typed()
        .expect("a result");

    let refusal =
        bind(companion, session, &handed(companion)).expect_err("a later revision needs review");
    assert_eq!(
        refusal["message"],
        companion_tauri::paired_drafts::REMOVE_FIRST
    );
    let shown = kept(companion, session).await;
    assert_eq!(shown["draftId"], first["value"]["draftId"]);
    assert!(shown["revision"].is_null());
    assert_eq!(shown["attachments"].as_array().unwrap().len(), 1);
    assert_eq!(control.sent(Method::AgentDraftAddAttachment), 2);
    assert_eq!(control.sent(Method::DraftDiscard), 0);
    adopted.stop().await;
}

/// A `draft.create` whose answer was lost is not made again: the host's record of the
/// action answers it, and the draft it made is the one that is kept.
/// KR-REQ-23.41: the composer that drops its files ends the draft with `draft.discard`: the entry
/// goes, and the next bind makes a new draft.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_a_draft_the_composer_drops_is_ended_on_the_host() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let session = adopted.workers[0].session_id;
    clear_screen(companion, session);
    let first = bind(companion, session, &handed(companion)).expect("the first bind");

    companion
        .call(
            "draft_end",
            remove_shown(session, &kept(companion, session).await),
        )
        .expect("the draft is ended");
    assert_eq!(kept(companion, session).await["made"], false);
    let next = bind(companion, session, &handed(companion)).expect("a new draft is made");
    assert_ne!(
        next["value"]["draftId"], first["value"]["draftId"],
        "{next}"
    );
    adopted.stop().await;
}

/// KR-REQ-23.41: the sweep can release an unused empty draft, and a
/// draft the host has already ended is harmless to end again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_a_start_ends_the_drafts_of_sessions_the_host_no_longer_lists() {
    use kr_protocol::ids::{DraftId, DraftRevision, SessionId};

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let paired = paired_of(companion).await;
    // The sweep that the reach started reads the real folder: it ends before the draft is made.
    first_sweep_ended(&paired).await;
    let gone = SessionId::new(kr_ipc::new_uuid());
    let drafts = companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_drafts();
    drafts.keep_for_test(
        &paired,
        gone,
        &net_support::on_the_host(&adopted.host),
        Some(DraftId::new(kr_ipc::new_uuid())),
        Some(DraftRevision::new(1)),
    );
    assert_eq!(kept(companion, gone).await["made"], true);
    drafts.sweep_after_reach(paired, &pairing_in_force).await;
    assert_eq!(kept(companion, gone).await["made"], false);
    adopted.stop().await;
}

/// Sets the text of the draft kept for `session`, as the page does before it sends the prompt that
/// names the draft.
fn set_text(
    companion: &Companion,
    session: kr_protocol::ids::SessionId,
    text: &str,
) -> Result<Value, Value> {
    let expected = current_shown(companion, session)?;
    set_shown_text(companion, session, text, &expected)
}

fn current_shown(
    companion: &Companion,
    session: kr_protocol::ids::SessionId,
) -> Result<Value, Value> {
    let environment = companion
        .app
        .state::<companion_tauri::AppState>()
        .environment_id()
        .unwrap();
    let read = companion.call(
        "draft_create",
        json!({
            "subject":on_session(session),
            "params":{"environment_id":environment, "device_id":null, "session_id":session,
                      "application_instance_id":null, "text":""}
        }),
    )?;
    Ok(remove_shown(session, &read["value"])["expected"].clone())
}

fn set_shown_text(
    companion: &Companion,
    session: kr_protocol::ids::SessionId,
    text: &str,
    expected: &Value,
) -> Result<Value, Value> {
    companion.call(
        "draft_set_text",
        json!({
            "subject":on_session(session), "sessionId":session.to_string(),
            "text":text, "expected":expected,
        }),
    )
}

/// KR-REQ-23.41: the text the person typed reaches the draft the files are bound to, at the
/// revision this device keeps, and each answer moves the kept revision on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_the_text_reaches_the_draft_at_the_kept_revision() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let session = adopted.workers[0].session_id;
    let first = bind(companion, session, &handed(companion)).expect("the first bind");
    assert_eq!(first["value"]["revision"], "2", "{first}");

    let one = set_text(companion, session, "first words").expect("the text is set");
    assert_eq!(one["text"], "first words", "the host holds it: {one}");
    assert_eq!(one["revision"], "3", "{one}");
    assert_eq!(one["draftId"], first["value"]["draftId"], "{one}");
    let two = set_text(companion, session, "other words").expect("the text is set again");
    assert_eq!(two["text"], "other words", "{two}");
    assert_eq!(two["revision"], "4", "{two}");
    assert_eq!(kept(companion, session).await["revision"], "4");
    adopted.stop().await;
}

/// KR-REQ-23.41: the press cannot adopt a revision from the host's conflict message.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_a_stale_text_update_does_not_rebase_the_press() {
    use kr_protocol::ids::{DraftId, DraftRevision};
    use kr_protocol::method::Method;
    use kr_protocol::transfer::{DraftUpdateParams, DraftUpdateResult};

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let session = adopted.workers[0].session_id;
    let first = bind(companion, session, &handed(companion)).expect("the first bind");
    let draft_id: DraftId = first["value"]["draftId"]
        .as_str()
        .expect("a draft")
        .parse()
        .expect("an identifier");
    let paired = paired_of(companion).await;
    let _: DraftUpdateResult = paired
        .session
        .mutate(
            Method::DraftUpdate,
            net_support::on_the_session(&adopted.host, session),
            None,
            &json!({}),
            &DraftUpdateParams {
                draft_id,
                expected_revision: DraftRevision::new(2),
                text: "moved".to_owned(),
            },
            kr_protocol::scalars::DurationMs::new(60_000),
        )
        .await
        .expect("the draft moves")
        .to_typed()
        .expect("a result");

    let before = draft_file(&phone);
    let updates = control.sent(Method::DraftUpdate);
    let refusal = set_text(companion, session, "mine").expect_err("the press was stale");
    assert_eq!(refusal["code"], "DRAFT_CONFLICT");
    assert_eq!(control.sent(Method::DraftUpdate), updates + 1);
    assert_eq!(control.sent(Method::DraftDiscard), 0);
    let mut unknown: Value = serde_json::from_slice(&before.1).unwrap();
    unknown["revision"] = Value::Null;
    assert_eq!(
        serde_json::from_slice::<Value>(&draft_file(&phone).1).unwrap(),
        unknown,
        "a refused text revision stayed confirmed"
    );
    let interrupted = kept(companion, session).await;
    assert!(interrupted["revision"].is_null());
    assert!(set_text(companion, session, "again").is_err());
    assert_eq!(control.sent(Method::DraftUpdate), updates + 1);
    clear_screen(companion, session);
    let review = companion
        .call("draft_read", remove_shown(session, &interrupted))
        .expect("explicit review");
    assert_eq!(review["revision"], "3");
    assert_eq!(
        kept_transfer_order(&review),
        kept_transfer_order(&interrupted)
    );
    assert_eq!(control.sent(Method::DraftDiscard), 0);
    assert!(kept(companion, session).await["revision"].is_null());
    let actor = kr_transport::listener::device_principal(&paired.device_id);
    let current = adopted
        .host
        .controller()
        .transfer()
        .service()
        .draft(&actor, draft_id)
        .unwrap();
    assert_eq!(current.revision.get(), 3);
    assert_eq!(current.text, "moved");
    adopted.stop().await;
}

/// KR-REQ-23.41: a text for a session this device keeps no draft for is refused in words, and
/// makes no draft.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_a_text_with_no_kept_draft_is_refused_in_words() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let session = adopted.workers[0].session_id;

    let removed = json!({"draftId":kr_ipc::new_uuid(),"revision":"1","transferIds":[]});
    let refused = set_shown_text(companion, session, "words", &removed)
        .expect_err("there is no draft to set");
    assert_eq!(refused["code"], "DRAFT_CONFLICT");
    assert_eq!(
        refused["message"],
        companion_tauri::paired_drafts::NO_DRAFT,
        "{refused}"
    );
    assert_eq!(kept(companion, session).await["made"], false);
    adopted.stop().await;
}

// ---- the fix round: what a read of the first build found ------------------------------------------

/// KR-REQ-13.12: the connection state the page reads says that a host this device is paired with
/// under a grant that answers to no organisation is not one that does, so the page leaves the
/// device's uploads and drafts alone when the account changes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_connection_to_a_host_with_no_organisation_says_so_to_the_page() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    connected(&phone.companion).await;
    let state = phone
        .companion
        .call("connection_state", json!({}))
        .expect("the connection's state");
    assert_eq!(state["paired"], true, "{state}");
    assert_eq!(state["organisation"], false, "{state}");
    adopted.stop().await;
}

/// The host on a connection other than `old`, once the phone has made one.
async fn on_another_connection(companion: &Companion, old: &Arc<kr_client::Session>) -> Paired {
    tokio::time::timeout(WATCHDOG, async {
        loop {
            if let Ok((device_id, environment_id, session, link)) = companion
                .app
                .state::<companion_tauri::AppState>()
                .paired_snapshot()
                && !Arc::ptr_eq(&session, old)
            {
                return Paired {
                    device_id,
                    environment_id,
                    account: None,
                    session,
                    link,
                };
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the phone makes a new connection")
}

fn desk_of(companion: &Companion) -> Arc<Desk> {
    companion
        .app
        .state::<companion_tauri::AppState>()
        .transfers()
}

/// KR-REQ-13.12: a key an open upload holds is refused in words, and the first upload goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_transfer_key_in_use_is_refused_and_the_first_upload_is_undisturbed() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let (content, gate, _release) = gated(&bytes);
    let key = kr_ipc::new_uuid();
    let first = {
        let sent = request(&adopted, &bytes, content, key);
        let (desk, paired) = (Arc::clone(&desk), paired_of(companion).await);
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    gate.reached().await;

    let refused = desk
        .send(
            paired_of(companion).await,
            request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key),
        )
        .await
        .expect_err("the key is in use");
    assert_eq!(refused.message, companion_tauri::open_transfers::KEY_IN_USE);
    assert_eq!(open(companion).len(), 1);
    assert_eq!(copies_in(&folder(&phone)), 1);

    gate.release();
    first
        .await
        .expect("the task ran")
        .expect("the first upload is published");
    adopted.stop().await;
}

/// KR-REQ-13.12: three sends at once admit two: the count and the key are taken before any send.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_three_sends_at_once_admit_two() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let held: Vec<_> = (0..3).map(|_| gated(&bytes)).collect();
    let mut sending = Vec::new();
    for (content, _, _) in &held {
        let sent = request(&adopted, &bytes, Arc::clone(content), kr_ipc::new_uuid());
        let (desk, paired) = (Arc::clone(&desk), paired_of(companion).await);
        sending.push(tokio::spawn(async move { desk.send(paired, sent).await }));
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        sending.iter().filter(|task| task.is_finished()).count(),
        1,
        "one send is refused at once"
    );
    assert_eq!(open(companion).len(), 2, "two are open");
    for (_, gate, _) in &held {
        gate.release();
    }
    let mut refused = 0;
    for task in sending {
        match task.await.expect("the task ran") {
            Ok(_) => {}
            Err(error) => {
                assert_eq!(
                    error.message,
                    companion_tauri::open_transfers::TOO_MANY_OPEN
                );
                refused += 1;
            }
        }
    }
    assert_eq!(refused, 1);
    adopted.stop().await;
}

/// KR-REQ-13.12: a cancel the host cannot be asked for leaves nothing stuck: it is finished when the
/// host is reached again, the upload is never sent on, and the waiting call is told it was cancelled.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_cancel_the_host_cannot_be_asked_is_finished_when_it_is_reached() {
    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let (content, gate, _release) = gated(&bytes);
    let key = kr_ipc::new_uuid();
    let paired = paired_of(companion).await;
    let session = Arc::clone(&paired.session);
    let who = paired.who();
    let waiting = testing::hold_at(key, testing::Point::CancelWaiting);
    let reached = testing::hold_at(who.device_id.get(), testing::Point::HostReached);
    let sending = {
        let sent = request(&adopted, &bytes, content, key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    gate.reached().await;
    control.hold();
    session.transport().close();
    let cancelling = {
        let desk = Arc::clone(&desk);
        tokio::spawn(async move { desk.cancel(paired.who(), Some(paired), key).await })
    };
    // The cancel has stopped the sender and waits for it; the content is let go only then.
    waiting.until_passed(1).await;
    gate.release();
    let answer = cancelling
        .await
        .expect("the task ran")
        .expect("the cancel is answered");
    assert_eq!(
        answer.state, "asked",
        "the host cannot be asked, so the cancel is kept"
    );

    control.stop_holding();
    control.release_all();
    // The host is reached: the reach has registered what it starts, and what it started is over
    // before anything is read.
    tokio::time::timeout(WATCHDOG, reached.until_passed(1))
        .await
        .expect("the host is reached");
    desk.idle().await;
    assert!(
        desk.open(&who).is_empty(),
        "the cancel was finished at the reach: no upload is open"
    );
    assert_eq!(entries_in(&folder(&phone)), 0);
    assert_eq!(copies_in(&folder(&phone)), 0);
    let told = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the upload is ended once the host is reached")
        .expect("the task ran")
        .expect_err("cancelled");
    assert_eq!(told.message, companion_tauri::open_transfers::CANCELLED);
    adopted.stop().await;
}

/// KR-REQ-13.12: a file read from where it is, and changed while the upload was paused, is not sent
/// on: the entry says it cannot resume.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_dropped_file_changed_during_a_pause_is_not_sent_on() {
    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let directory = tempfile::tempdir().expect("a directory");
    let path = directory.path().join("dropped.bin");
    std::fs::write(&path, &bytes).expect("the file");
    let (content, gate, _release) = gated(&bytes);
    let paired = paired_of(companion).await;
    let session = Arc::clone(&paired.session);
    let sending = {
        let mut sent = request(&adopted, &bytes, content, kr_ipc::new_uuid());
        sent.keeping = Keeping::Path(path.clone());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    gate.reached().await;
    control.hold();
    session.transport().close();
    let changed: Vec<u8> = bytes.iter().map(|byte| byte.wrapping_add(1)).collect();
    std::fs::write(&path, &changed).expect("the file changes");
    gate.release();
    control.stop_holding();
    control.release_all();

    let told = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the upload ends")
        .expect("the task ran")
        .expect_err("a changed file is not sent on");
    assert_eq!(told.message, companion_tauri::open_transfers::CANNOT_RESUME);
    let listed = open_where(companion, |now| {
        now.iter().any(|view| view["state"] == "cannotResume")
    })
    .await;
    assert_eq!(
        listed[0]["said"],
        companion_tauri::open_transfers::CANNOT_RESUME
    );
    adopted.stop().await;
}

/// KR-REQ-13.12: an entry of another version is left alone with its copy, and its key is not given
/// to a new upload.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_an_entry_of_another_version_is_left_with_its_copy() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let key = kr_ipc::new_uuid();
    let root = folder(&phone);
    std::fs::create_dir_all(&root).expect("the folder");
    let entry = root.join(format!("{key}.upload"));
    let copy = root.join(format!("{key}.bytes"));
    std::fs::write(&entry, br#"{"version":2,"kept":"by a later release"}"#).expect("the entry");
    std::fs::write(&copy, b"the person's file").expect("the copy");

    let desk = desk_of(&phone.companion);
    desk.restart(paired_of(&phone.companion).await).await;
    assert_eq!(
        std::fs::read(&entry).ok().as_deref(),
        Some(&br#"{"version":2,"kept":"by a later release"}"#[..]),
        "the entry stands"
    );
    assert_eq!(
        std::fs::read(&copy).ok().as_deref(),
        Some(&b"the person's file"[..]),
        "the copy stands"
    );

    let bytes = pattern(5);
    let refused = desk
        .send(
            paired_of(&phone.companion).await,
            request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key),
        )
        .await
        .expect_err("the key is held by the later entry");
    assert_eq!(refused.message, companion_tauri::open_transfers::KEY_IN_USE);
    assert_eq!(
        std::fs::read(&copy).ok().as_deref(),
        Some(&b"the person's file"[..]),
        "the copy stands"
    );
    adopted.stop().await;
}

/// KR-REQ-13.12: a copy ends with its entry: after a published upload, for a copy a stopped process
/// left half written, and for one no entry names. The copy of an upload found unrecoverable stays
/// with its entry: its bytes may be the only copy the person has.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_copy_that_no_upload_needs_is_removed_at_the_next_reach() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let paired = paired_of(&phone.companion).await;
    let desk = desk_of(&phone.companion);
    let root = folder(&phone);

    // Published, and the copy outlived it (a stop between the two writes).
    let (published, bytes) = published_with_a_lost_answer(&adopted, &phone).await;
    desk.restart(paired.clone()).await;
    testing::keep_copy(&root, published, &bytes);
    assert_eq!(copies_in(&root), 1, "the stray copy is there");
    desk.restart(paired.clone()).await;
    assert_eq!(copies_in(&root), 0, "a published upload keeps no copy");

    // Found unrecoverable: it cannot resume, and its copy stays with its entry.
    let lost = kr_ipc::new_uuid();
    testing::keep(
        &root,
        lost,
        paired.environment_id,
        paired.device_id,
        None,
        net_support::on_the_host(&adopted.host),
        None,
        testing::Got::Beginning,
        10,
        Held::new(vec![0; 10]).digest(),
        testing::Where::Copy,
    );
    testing::keep_copy(&root, lost, &[0; 10]);
    // One a stopped process left half written, and one no entry names.
    let staged = root.join(format!("{}.bytes.staged-1-0", kr_ipc::new_uuid()));
    std::fs::write(&staged, b"half").expect("the staged file");
    testing::keep_copy(&root, kr_ipc::new_uuid(), b"no entry");
    desk.restart(paired).await;
    assert_eq!(
        testing::read_copy(&root, lost),
        Some(vec![0; 10]),
        "the unrecoverable entry keeps its copy, and no other copy stands"
    );
    assert_eq!(copies_in(&root), 1, "no other copy stands");
    assert!(!staged.exists(), "the half-written file is removed");
    assert_eq!(
        open(&phone.companion)
            .iter()
            .filter(|view| view["state"] == "unrecoverable")
            .count(),
        1,
        "the entry stays and says so"
    );
    adopted.stop().await;
}

/// KR-REQ-13.12: an entry of another principal on the host belongs to a sign-in that is not the one
/// in force: it is dropped with its copy, and so is its draft.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_an_entry_of_another_principal_is_dropped_with_its_copy_and_its_draft() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let paired = paired_of(companion).await;
    // The sweep that the reach started reads the real folder: it ends before the fixtures are made.
    first_sweep_ended(&paired).await;
    let other = Paired {
        device_id: kr_protocol::ids::DeviceId::new(kr_ipc::new_uuid()),
        ..paired.clone()
    };
    let key = kr_ipc::new_uuid();
    let bytes = vec![5_u8; 16];
    testing::keep(
        &folder(&phone),
        key,
        other.environment_id,
        other.device_id,
        None,
        net_support::on_the_host(&adopted.host),
        Some(kr_protocol::ids::TransferId::new(kr_ipc::new_uuid())),
        testing::Got::Begun,
        16,
        Held::new(bytes.clone()).digest(),
        testing::Where::Copy,
    );
    testing::keep_copy(&folder(&phone), key, &bytes);
    let session = adopted.workers[0].session_id;
    let drafts = companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_drafts();
    drafts.keep_for_test(
        &other,
        session,
        &net_support::on_the_session(&adopted.host, session),
        Some(kr_protocol::ids::DraftId::new(kr_ipc::new_uuid())),
        Some(kr_protocol::ids::DraftRevision::new(1)),
    );
    let drafts_in = || {
        std::fs::read_dir(folder(&phone))
            .map(|listing| {
                listing
                    .flatten()
                    .filter(|item| item.path().extension().is_some_and(|ext| ext == "draft"))
                    .count()
            })
            .unwrap_or(0)
    };
    assert_eq!(drafts_in(), 1);

    desk_of(companion).restart(paired.clone()).await;
    drafts.sweep(paired, &[session], &pairing_in_force).await;
    assert_eq!(entries_in(&folder(&phone)), 0);
    assert_eq!(copies_in(&folder(&phone)), 0);
    assert_eq!(drafts_in(), 0);
    adopted.stop().await;
}

/// KR-REQ-13.12 (S2): the draft sweep of an old pairing has begun and not yet read the folder when a
/// newer pairing saves a draft: the draft is another device's, but the sweeping pairing is no longer
/// the one in force, so the sweep leaves it. While the pairing is the one in force the same sweep
/// removes a draft of another device.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_an_old_pairings_draft_sweep_pending_across_a_new_pairing_keeps_its_draft() {
    use std::sync::atomic::AtomicBool;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let old = paired_of(companion).await;
    // The sweep that the reach started reads the real pairing record, which still names `old`, and
    // is the one in force: it ends before the hold, so that it cannot remove the newer draft.
    first_sweep_ended(&old).await;
    let newer = newer_pairing(&old);
    let session = adopted.workers[0].session_id;
    let drafts = companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_drafts();
    let in_force = Arc::new(AtomicBool::new(true));
    let sweeping = testing::hold_awaited(old.device_id.get(), testing::Awaited::Sweeping);
    let sweep = {
        let (drafts, old, in_force) = (Arc::clone(&drafts), old.clone(), Arc::clone(&in_force));
        tokio::spawn(async move {
            drafts
                .sweep(old, &[session], &|| in_force.load(Ordering::SeqCst))
                .await;
        })
    };
    arrived(&sweeping, 1).await;
    // The newer pairing saves a draft after the sweep began and before it reads the folder, and the
    // old pairing stops being the one in force.
    drafts.keep_for_test(
        &newer,
        session,
        &net_support::on_the_session(&adopted.host, session),
        Some(kr_protocol::ids::DraftId::new(kr_ipc::new_uuid())),
        Some(kr_protocol::ids::DraftRevision::new(1)),
    );
    assert_eq!(drafts_in(&folder(&phone)), 1);
    in_force.store(false, Ordering::SeqCst);
    sweeping.release();
    tokio::time::timeout(WATCHDOG, sweep)
        .await
        .expect("the sweep ends")
        .expect("the task ran");
    assert_eq!(
        drafts_in(&folder(&phone)),
        1,
        "the newer pairing's draft is still kept: the sweeping pairing was not the one in force"
    );
    // The same sweep while its pairing is the one in force drops the draft of another device.
    in_force.store(true, Ordering::SeqCst);
    drafts
        .sweep(old, &[session], &|| in_force.load(Ordering::SeqCst))
        .await;
    assert_eq!(
        drafts_in(&folder(&phone)),
        0,
        "a draft of another device is dropped while the pairing is the one in force"
    );
    adopted.stop().await;
}

/// KR-REQ-13.12: forgetting a host ends what is sent to it and removes every entry, copy and draft
/// kept for the pairing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_forgetting_a_host_removes_its_uploads_copies_and_drafts() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let session = adopted.workers[0].session_id;
    bind(companion, session, &handed(companion)).expect("a draft is kept");
    let bytes = pattern(5);
    let (content, gate, _release) = gated(&bytes);
    let desk = desk_of(companion);
    let sending = {
        let sent = request(&adopted, &bytes, content, kr_ipc::new_uuid());
        let paired = paired_of(companion).await;
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    gate.reached().await;
    let everything = || {
        std::fs::read_dir(folder(&phone))
            .map(|listing| listing.flatten().count())
            .unwrap_or(0)
    };
    assert!(everything() >= 3, "an entry, a copy and a draft are kept");

    let view = companion
        .call("pairing_view", json!({}))
        .expect("the pairing screen");
    let reference = view["hosts"][0]["reference"]
        .as_str()
        .expect("a reference to the host")
        .to_owned();
    companion
        .call_within("hosts_forget", json!({"reference":reference}), WATCHDOG)
        .await
        .expect("the host is forgotten");
    gate.release();
    // The removal waits for the sender it stopped; it is over before the folder is read.
    tokio::time::timeout(WATCHDOG, desk_of(companion).idle())
        .await
        .expect("cleanup finished");

    assert_eq!(everything(), 0, "nothing is kept for the forgotten host");
    let told = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the upload ends")
        .expect("the task ran")
        .expect_err("a forgotten host is not sent to");
    assert_eq!(told.message, companion_tauri::open_transfers::CANCELLED);
    adopted.stop().await;
}

/// The id of the one draft file the phone keeps, and the bytes in it.
fn draft_file(phone: &Phone) -> (PathBuf, Vec<u8>) {
    let path = std::fs::read_dir(folder(phone))
        .expect("the folder")
        .flatten()
        .map(|item| item.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "draft"))
        .expect("a draft is kept");
    let bytes = std::fs::read(&path).expect("the draft");
    (path, bytes)
}

/// KR-REQ-23.41: a bind the host refuses for a reason other than a missing draft keeps the draft, and
/// the refusal is the host's own words, not the sentence for a draft that is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_a_bind_refused_for_another_reason_than_gone_keeps_the_draft() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let session = adopted.workers[0].session_id;
    // The contribution of this case holds four files, so its fifth bind is the host's refusal for the
    // count; the page's own contribution holds more.
    let counted = |handle: &Value| {
        let mut params = page_bind(session, handle);
        params["contribution"] = contribution();
        bind_params(companion, session, params)
    };
    let mut last = Value::Null;
    for _ in 0..4 {
        last = counted(&handed(companion)).expect("a bind within the count");
    }
    let refused = counted(&handed(companion)).expect_err("a fifth is refused");
    assert_ne!(
        refused["message"],
        companion_tauri::paired_drafts::GONE,
        "the draft is not gone: {refused}"
    );
    let reread = kept(companion, session).await;
    assert_eq!(reread["made"], true, "the draft stands: {reread}");
    assert_eq!(reread["draftId"], last["value"]["draftId"]);
    assert_eq!(reread["attachments"].as_array().map(Vec::len), Some(4));
    adopted.stop().await;
}

/// KR-REQ-23.41: a bind whose request never left, because the connection had ended, keeps the draft
/// and the files already on it: the next bind uses the same draft.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_a_bind_that_never_left_keeps_the_draft_and_its_files() {
    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let session = adopted.workers[0].session_id;
    let first = bind(companion, session, &handed(companion)).expect("the first bind");
    let second = handed(companion);
    let old = paired_of(companion).await.session;
    control.hold();
    old.transport().close();
    bind(companion, session, &second).expect_err("the connection has ended");
    control.stop_holding();
    control.release_all();
    on_another_connection(companion, &old).await;
    connected(companion).await;

    let again = bind(companion, session, &second).expect("the bind goes on");
    assert_eq!(
        again["value"]["draftId"], first["value"]["draftId"],
        "the files stay on one draft: {again}"
    );
    assert_eq!(
        kept(companion, session).await["attachments"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    adopted.stop().await;
}

/// KR-REQ-23.41: a draft kept by a later release is never read or overwritten, and the bind says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_a_draft_of_a_later_version_is_not_overwritten() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let session = adopted.workers[0].session_id;
    bind(companion, session, &handed(companion)).expect("the first bind");
    let (path, bytes) = draft_file(&phone);
    let later =
        String::from_utf8(bytes)
            .expect("json")
            .replacen("\"version\":1", "\"version\":2", 1);
    std::fs::write(&path, &later).expect("a later release writes it");

    let refused = bind(companion, session, &handed(companion)).expect_err("the bind is refused");
    assert_eq!(
        refused["message"],
        companion_tauri::paired_drafts::NEWER_DRAFT
    );
    assert_eq!(std::fs::read_to_string(&path).expect("the draft"), later);
    adopted.stop().await;
}

/// KR-REQ-23.41: two binds at once make one draft and lose no attachment record.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_two_binds_at_once_make_one_draft_and_keep_both_files() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let session = adopted.workers[0].session_id;
    let (one, two) = (handed(companion), handed(companion));
    let drafts = companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_drafts();
    let binding = |handle: &Value, paired: Paired| {
        let bind = companion_tauri::paired_drafts::Bind {
            session_id: session,
            text: "see the file".to_owned(),
            transfer_id: serde_json::from_value(handle["transfer_id"].clone()).expect("an id"),
            contribution: serde_json::from_value(contribution()).expect("a contribution"),
        };
        let drafts = Arc::clone(&drafts);
        let target = net_support::on_the_session(&adopted.host, session);
        tokio::spawn(async move { drafts.bind(paired, target, bind).await })
    };
    let (first, second) = (
        binding(&one, paired_of(companion).await),
        binding(&two, paired_of(companion).await),
    );
    let first = first.await.expect("ran").expect("one bind");
    let second = second.await.expect("ran").expect("the other bind");
    assert_eq!(first.draft_id, second.draft_id);
    let reread = kept(companion, session).await;
    assert_eq!(
        reread["attachments"].as_array().map(Vec::len),
        Some(2),
        "{reread}"
    );
    adopted.stop().await;
}

/// KR-REQ-23.41: a sweep keeps the bound file and the host draft. An explicit Clear
/// on the original target removes the draft.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_the_sweep_preserves_files_until_an_explicit_clear_on_its_own_target() {
    use kr_protocol::transfer::DraftDiscardParams;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let session = adopted.workers[0].session_id;
    clear_screen(companion, session);
    let first = bind(companion, session, &handed(companion)).expect("the first bind");
    let draft_id: kr_protocol::ids::DraftId =
        serde_json::from_value(first["value"]["draftId"].clone()).expect("a draft id");
    let paired = paired_of(companion).await;
    let drafts = companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_drafts();

    let shown = kept(companion, session).await;
    let original = draft_file(&phone);
    let actor = kr_transport::listener::device_principal(&paired.device_id);
    let service = adopted.host.controller().transfer().service();
    let before = service.draft(&actor, draft_id).unwrap();
    drafts.sweep(paired.clone(), &[], &pairing_in_force).await;
    assert_eq!(kept(companion, session).await, shown);
    assert_eq!(draft_file(&phone), original);
    assert_eq!(service.draft(&actor, draft_id).unwrap(), before);
    assert_eq!(_control.sent(kr_protocol::method::Method::DraftDiscard), 0);
    companion
        .call("draft_end", remove_shown(session, &shown))
        .unwrap();
    assert_eq!(kept(companion, session).await["made"], false);
    let again = paired
        .session
        .mutate(
            kr_protocol::method::Method::DraftDiscard,
            net_support::on_the_session(&adopted.host, session),
            None,
            &json!({}),
            &DraftDiscardParams {
                draft_id,
                expected_transfer_ids: Some(kept_transfer_order(&shown)),
                expected_revision: Some(before.revision),
            },
            kr_protocol::scalars::DurationMs::new(60_000),
        )
        .await
        .expect_err("the host holds no such draft any more");
    assert!(said(&again).starts_with("no draft "), "{again}");
    adopted.stop().await;
}

/// KR-REQ-23.41: a `draft.create` whose answer was lost is sent again exactly, on a new connection,
/// and the host's record answers it: the draft the host made is the one kept, and none is made again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_a_lost_create_is_answered_by_the_hosts_record_and_not_made_again() {
    use kr_protocol::ids::ActionId;
    use kr_protocol::method::Method;
    use kr_protocol::transfer::{DraftCreateParams, DraftCreateResult};

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let session = adopted.workers[0].session_id;
    let paired = paired_of(companion).await;
    let target = net_support::on_the_session(&adopted.host, session);
    let composed = paired
        .session
        .compose(
            Method::DraftCreate,
            ActionId::new(kr_ipc::new_uuid()),
            target.clone(),
            None,
            &json!({}),
            &DraftCreateParams {
                environment_id: adopted.host.environment_id,
                device_id: Nullable::null(),
                session_id: Nullable::some(session),
                application_instance_id: Nullable::null(),
                text: "made before the answer was lost".to_owned(),
            },
            kr_protocol::scalars::DurationMs::new(60_000),
        )
        .await
        .expect("composed");
    let made: DraftCreateResult = paired
        .session
        .send(&composed)
        .await
        .expect("the host made the draft")
        .to_typed()
        .expect("a result");
    // The process that sent it never saw the answer: it kept the request, and no draft.
    let drafts = companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_drafts();
    drafts.keep_create_for_test(&paired, session, &target, &composed);
    let old = Arc::clone(&paired.session);
    old.transport().close();
    on_another_connection(companion, &old).await;

    let bound = bind(companion, session, &handed(companion)).expect("the bind goes on");
    assert_eq!(
        bound["value"]["draftId"],
        made.draft.draft_id.to_string(),
        "the draft the host made is the one kept: {bound}"
    );
    adopted.stop().await;
}

/// KR-REQ-23.41: a `draft.create` the host never got is not made again at once, and does not block the
/// session's binds for good: the bind says the answer has not been received, and the entry is kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_a_create_not_known_to_have_failed_is_kept_and_said() {
    use kr_protocol::ids::ActionId;
    use kr_protocol::method::Method;
    use kr_protocol::transfer::DraftCreateParams;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let session = adopted.workers[0].session_id;
    let paired = paired_of(companion).await;
    let target = net_support::on_the_session(&adopted.host, session);
    let composed = paired
        .session
        .compose(
            Method::DraftCreate,
            ActionId::new(kr_ipc::new_uuid()),
            target.clone(),
            None,
            &json!({}),
            &DraftCreateParams {
                environment_id: adopted.host.environment_id,
                device_id: Nullable::null(),
                session_id: Nullable::some(session),
                application_instance_id: Nullable::null(),
                text: String::new(),
            },
            kr_protocol::scalars::DurationMs::new(60_000),
        )
        .await
        .expect("composed");
    companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_drafts()
        .keep_create_for_test(&paired, session, &target, &composed);
    let old = Arc::clone(&paired.session);
    old.transport().close();
    on_another_connection(companion, &old).await;

    let refused =
        bind(companion, session, &handed(companion)).expect_err("not known to have failed");
    assert_eq!(
        refused["message"],
        companion_tauri::paired_drafts::CREATE_PENDING,
        "{refused}"
    );
    assert_eq!(kept(companion, session).await["made"], false);
    let (_, bytes) = draft_file(&phone);
    assert!(
        String::from_utf8_lossy(&bytes).contains("\"create\":{"),
        "the request stays kept"
    );
    adopted.stop().await;
}

/// KR-REQ-23.41: a `draft.discard` whose answer was lost is sent again exactly on a new connection and
/// answered from the host's record: the entry ends, and the next bind makes a new draft.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_a_lost_discard_is_answered_by_the_hosts_record() {
    use kr_protocol::ids::ActionId;
    use kr_protocol::method::Method;
    use kr_protocol::transfer::DraftDiscardParams;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let session = adopted.workers[0].session_id;
    let first = bind(companion, session, &handed(companion)).expect("the first bind");
    let draft_id: kr_protocol::ids::DraftId =
        serde_json::from_value(first["value"]["draftId"].clone()).expect("a draft id");
    let revision: kr_protocol::ids::DraftRevision =
        serde_json::from_value(first["value"]["revision"].clone()).expect("a revision");
    let paired = paired_of(companion).await;
    let target = net_support::on_the_session(&adopted.host, session);
    let composed = paired
        .session
        .compose(
            Method::DraftDiscard,
            ActionId::new(kr_ipc::new_uuid()),
            target.clone(),
            None,
            &json!({}),
            &DraftDiscardParams {
                draft_id,
                expected_transfer_ids: Some(kept_transfer_order(&kept(companion, session).await)),
                expected_revision: Some(revision),
            },
            kr_protocol::scalars::DurationMs::new(60_000),
        )
        .await
        .expect("composed");
    paired
        .session
        .send(&composed)
        .await
        .expect("the host ended the draft");
    companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_drafts()
        .keep_discard_for_test(&paired, session, &target, draft_id, revision, &composed);
    let old = Arc::clone(&paired.session);
    old.transport().close();
    on_another_connection(companion, &old).await;
    clear_screen(companion, session);

    let ended = companion.call(
        "draft_end",
        remove_shown(session, &kept(companion, session).await),
    );
    assert!(ended.is_ok(), "the host's record ends it: {ended:?}");
    assert_eq!(kept(companion, session).await["made"], false);
    let next = bind(companion, session, &handed(companion)).expect("a new draft is made");
    assert_ne!(
        next["value"]["draftId"], first["value"]["draftId"],
        "{next}"
    );
    adopted.stop().await;
}

/// KR-REQ-23.41: a stop in the middle of a bind leaves no falsely known revision. The entry says the
/// revision is unknown while the call is out. A new bind cannot silently clear the earlier files
/// or add to a draft at a revision the host may have moved past.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_a_stop_during_a_bind_leaves_no_falsely_known_revision() {
    use kr_protocol::method::Method;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let session = adopted.workers[0].session_id;
    clear_screen(companion, session);
    let first = bind(companion, session, &handed(companion)).expect("the first bind");
    assert_eq!(
        kept(companion, session).await["revision"],
        first["value"]["revision"],
        "the revision is known between binds"
    );
    let second = handed(companion);
    let drafts = companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_drafts();
    let bind_of = companion_tauri::paired_drafts::Bind {
        session_id: session,
        text: "see the file".to_owned(),
        transfer_id: serde_json::from_value(second["transfer_id"].clone()).expect("an id"),
        contribution: serde_json::from_value(contribution()).expect("a contribution"),
    };

    control.hold_next_request(Method::AgentDraftAddAttachment);
    let binding = {
        let (drafts, paired) = (Arc::clone(&drafts), paired_of(companion).await);
        let target = net_support::on_the_session(&adopted.host, session);
        tokio::spawn(async move { drafts.bind(paired, target, bind_of).await })
    };
    control.until_request_held().await;
    // The process stops here: the call is out and its answer is never read.
    binding.abort();
    assert!(binding.await.is_err(), "the bind was stopped");
    let (path, bytes) = draft_file(&phone);
    let entry: Value = serde_json::from_slice(&bytes).expect("the entry reads");
    assert_eq!(
        entry["draftId"], first["value"]["draftId"],
        "the draft is the one that was made: {entry}"
    );
    assert!(
        entry["revision"].is_null(),
        "the revision is not known while the call is out: {entry}"
    );
    let shown = kept(companion, session).await;
    assert_eq!(shown["made"], true, "{shown}");
    assert!(shown["revision"].is_null(), "{shown}");

    // The stopped process may or may not have moved the draft. Clear it explicitly.
    control.release_request();
    assert!(bind(companion, session, &second).is_err());
    assert_eq!(kept(companion, session).await, shown);
    companion
        .call("draft_end", remove_shown(session, &shown))
        .expect("explicit clear");
    let next = bind(companion, session, &second).expect("the next bind makes a new draft");
    assert_ne!(
        next["value"]["draftId"], first["value"]["draftId"],
        "a draft of an unknown revision is ended and not added to: {next}"
    );
    let reread = kept(companion, session).await;
    assert_eq!(
        reread["attachments"].as_array().map(Vec::len),
        Some(1),
        "{reread}"
    );
    assert!(path.exists(), "the new draft is kept");
    adopted.stop().await;
}

/// KR-REQ-23.41: the wait for a `draft.create` the host may never have got runs to its end. Inside
/// the window and its margin the bind says the answer has not been received and the request stays
/// kept; once they have passed the request is known not to have taken effect, it is dropped from the
/// entry, and the bind makes the draft.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_the_wait_for_a_lost_create_runs_out_and_the_draft_is_made_anew() {
    use kr_protocol::ids::ActionId;
    use kr_protocol::method::Method;
    use kr_protocol::transfer::DraftCreateParams;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let session = adopted.workers[0].session_id;
    let paired = paired_of(companion).await;
    let target = net_support::on_the_session(&adopted.host, session);
    // The request was composed and kept, and the host never got it.
    let composed = paired
        .session
        .compose(
            Method::DraftCreate,
            ActionId::new(kr_ipc::new_uuid()),
            target.clone(),
            None,
            &json!({}),
            &DraftCreateParams {
                environment_id: adopted.host.environment_id,
                device_id: Nullable::null(),
                session_id: Nullable::some(session),
                application_instance_id: Nullable::null(),
                text: String::new(),
            },
            kr_protocol::scalars::DurationMs::new(60_000),
        )
        .await
        .expect("composed");
    let drafts = companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_drafts();
    drafts.keep_create_for_test(&paired, session, &target, &composed);
    let old = Arc::clone(&paired.session);
    old.transport().close();
    on_another_connection(companion, &old).await;
    connected(companion).await;
    let window = Duration::from_millis(composed.window_valid_for_ms());

    // Inside the wait: the window and the margin of 30 seconds have not passed.
    drafts.armed_ago_for_test(composed.action_id(), window + Duration::from_secs(20));
    let refused = bind(companion, session, &handed(companion)).expect_err("inside the wait");
    assert_eq!(
        refused["message"],
        companion_tauri::paired_drafts::CREATE_PENDING,
        "{refused}"
    );
    let (_, kept_bytes) = draft_file(&phone);
    assert!(
        String::from_utf8_lossy(&kept_bytes).contains("\"create\":{"),
        "the request stays kept inside the wait"
    );

    // Past the wait: nothing was made, and the bind goes on to make the draft.
    drafts.armed_ago_for_test(composed.action_id(), window + Duration::from_secs(31));
    let made = bind(companion, session, &handed(companion));
    assert!(made.is_ok(), "the wait ran out: {made:?}");
    let made = made.unwrap_or_default();
    assert!(made["value"]["draftId"].is_string(), "{made}");
    let shown = kept(companion, session).await;
    assert_eq!(shown["made"], true, "{shown}");
    assert_eq!(shown["draftId"], made["value"]["draftId"]);
    let (_, bytes) = draft_file(&phone);
    assert!(
        !String::from_utf8_lossy(&bytes).contains("\"create\":{"),
        "the settled request is not kept"
    );
    adopted.stop().await;
}

/// A prompt that names `draft_id`, for the agent `instance` of `session`, as the page sends it.
fn draft_prompt(
    session: kr_protocol::ids::SessionId,
    instance: kr_protocol::ids::ApplicationInstanceId,
    draft_id: kr_protocol::ids::DraftId,
) -> Value {
    serde_json::to_value(kr_protocol::agent::AgentPromptParams {
        target: kr_protocol::agent::AgentMutationTarget {
            subject: kr_worker::broker::subject(session, instance),
            binding_revision: kr_protocol::ids::AgentBindingRevision::new(1),
        },
        draft_id: Nullable::some(draft_id),
        text: Nullable::null(),
    })
    .expect("encodes")
}

fn made_draft(bound: &Value) -> kr_protocol::ids::DraftId {
    serde_json::from_value(bound["value"]["draftId"].clone()).expect("a draft id")
}

/// KR-REQ-23.41: a prompt that names the draft, sent to a live agent over the paired door, ends what
/// this device kept of the draft only when the host applied it and only for the draft the entry is
/// for. An outcome nobody can establish leaves the draft where it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_a_draft_prompt_to_a_live_agent_ends_the_kept_draft_only_when_applied_for_that_draft()
 {
    let adopted = Adopted::start(3).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let held = Arc::new(net_support::worker::HeldUpstream::default());
    let taken = [
        Arc::new(net_support::worker::Upstream::default()),
        Arc::new(net_support::worker::Upstream::default()),
    ];
    let instances = [
        adopted.workers[0].register_agent_on(Arc::clone(&held) as _),
        adopted.workers[1].register_agent_on(Arc::clone(&taken[0]) as _),
        adopted.workers[2].register_agent_on(Arc::clone(&taken[1]) as _),
    ];
    let sessions = [
        adopted.workers[0].session_id,
        adopted.workers[1].session_id,
        adopted.workers[2].session_id,
    ];
    // The page opens each session's screen first, and sends the prompt under that opening.
    for session in sessions {
        companion
            .call(
                "session_open",
                json!({ "sessionId": session.to_string(), "grantId": null, "opening": "screen" }),
            )
            .expect("the session opens");
    }
    let prompt_for = |at: usize, draft_id, expected: Value| {
        companion.call(
            "agent_prompt_submit",
            json!({
                "params": draft_prompt(sessions[at], instances[at], draft_id), "expected":expected,
                "opening": "screen",
            }),
        )
    };

    // An outcome nobody can establish: the agent has the prompt and nothing says it was applied.
    let unknown = made_draft(&bind(companion, sessions[0], &handed(companion)).expect("a bind"));
    let answer = prompt_for(0, unknown, current_shown(companion, sessions[0]).unwrap());
    assert!(
        answer.is_ok(),
        "an outcome nobody can establish is an answer: {answer:?}"
    );
    let answer = answer.unwrap_or_default();
    assert!(answer["value"].is_null(), "{answer}");
    let stays = kept(companion, sessions[0]).await;
    assert_eq!(stays["made"], true, "the draft stays: {stays}");
    assert_eq!(stays["draftId"], unknown.to_string());

    // A prompt the host applied for the kept draft ends what is kept of it.
    let used = made_draft(&bind(companion, sessions[1], &handed(companion)).expect("a bind"));
    prompt_for(1, used, current_shown(companion, sessions[1]).unwrap())
        .expect("the prompt is applied");
    assert_eq!(taken[0].prompts().len(), 1, "the agent has the prompt");
    assert_eq!(
        kept(companion, sessions[1]).await["made"],
        false,
        "the entry of a draft that was sent ends"
    );

    // A prompt for another draft than the one kept leaves the entry: the host applies it for the
    // draft it names, and the entry is for a later draft.
    let named = made_draft(&bind(companion, sessions[2], &handed(companion)).expect("a bind"));
    let pressed = current_shown(companion, sessions[2]).unwrap();
    let later = kr_protocol::ids::DraftId::new(kr_ipc::new_uuid());
    companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_drafts()
        .keep_for_test(
            &paired_of(companion).await,
            sessions[2],
            &net_support::on_the_session(&adopted.host, sessions[2]),
            Some(later),
            Some(kr_protocol::ids::DraftRevision::new(1)),
        );
    let refusal = prompt_for(2, named, pressed).expect_err("replacement draft");
    assert_eq!(refusal["code"], "DRAFT_CONFLICT");
    assert!(taken[1].prompts().is_empty());
    let entry = kept(companion, sessions[2]).await;
    assert_eq!(entry["draftId"], later.to_string(), "{entry}");
    held.release();
    adopted.stop().await;
}

/// KR-REQ-13.12: a connection that comes up before the driver of an upload has failed on its own is
/// the one the upload goes on, at once. The host was reached while the upload still ran, so nothing
/// else would resume it when its connection's failure is told.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_reconnect_before_the_driver_fails_resumes_the_upload_on_the_new_connection()
{
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let (content, gate, _release) = gated(&bytes);
    let paired = paired_of(companion).await;
    let old = Arc::clone(&paired.session);
    let key = kr_ipc::new_uuid();
    let settled = testing::hold_at(key, testing::Point::SenderSettled);
    let sending = {
        let sent = request(&adopted, &bytes, content, key);
        let desk = Arc::clone(&desk);
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    gate.reached().await;
    // The connection ends and the phone makes another while the content still holds the driver.
    old.transport().close();
    let newer = on_another_connection(companion, &old).await;
    tokio::time::timeout(WATCHDOG, async {
        while !desk.holds_newest_for_test(&newer) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the desk is told the host was reached on the new connection");
    assert!(!sending.is_finished(), "the upload has not ended");

    // The driver fails only now, on the connection that has ended. The sender settles, and only
    // then is the desk's record of the resume read.
    gate.release();
    tokio::time::timeout(WATCHDOG, settled.until_passed(1))
        .await
        .expect("the sender on the ended connection settles");
    assert_eq!(
        desk.resumed_on_for_test(key),
        Some(newer.link),
        "the upload went on at once on the new connection"
    );
    let handle = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the upload goes on at once on the new connection")
        .expect("the task ran")
        .expect("the upload is published");
    assert_eq!(handle.byte_len.get(), bytes.len() as u64);
    assert_eq!(
        copies_in(&folder(&phone)),
        0,
        "the copy ends with the upload"
    );
    adopted.stop().await;
}

/// KR-REQ-13.12 (D2): a send that carries the connection its caller read before the phone made
/// another goes on that connection and does not make it the newest again, whatever the desk was told
/// of before: the order of connections is the order the contact owner installed them in. The desk was
/// told the host was reached on the newer one, so the upload that fails on the ended connection goes
/// on the newer one at once; it would otherwise pause and wait for a connection that is already up.
/// The case reads where the resume went from the desk's own record, after the sender settled.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_send_on_a_connection_the_desk_has_moved_past_does_not_make_it_the_newest() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let after_copy = desk.hold_after_copy_for_test();
    let bytes = pattern(5);
    let paired = paired_of(companion).await;
    let old = Arc::clone(&paired.session);
    let key = kr_ipc::new_uuid();
    let settled = testing::hold_at(key, testing::Point::SenderSettled);
    // The send has read its connection and written its copy, and has not started.
    let sending = {
        let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        let desk = Arc::clone(&desk);
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    // The connection ends, the phone makes another, and the desk is told the host was reached on it.
    old.transport().close();
    let newer = on_another_connection(companion, &old).await;
    until("the desk is told of the new connection", || {
        desk.holds_newest_for_test(&newer)
    })
    .await;

    after_copy.add_permits(1);
    // The sender on the ended connection settles; only then is the record read.
    tokio::time::timeout(WATCHDOG, settled.until_passed(1))
        .await
        .expect("the sender on the ended connection settles");
    assert_eq!(
        desk.resumed_on_for_test(key),
        Some(newer.link),
        "the upload went on the newer connection, not on the one the send carried"
    );
    assert!(
        desk.holds_newest_for_test(&newer),
        "the connection the send carried did not become the newest again"
    );
    let handle = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the upload ends on the newer connection")
        .expect("the task ran")
        .expect("the upload is published");
    assert_eq!(handle.byte_len.get(), bytes.len() as u64);
    adopted.stop().await;
}

/// KR-REQ-13.12 (D3): a report with the number the desk holds already is the same connection and
/// stores nothing, and a report with a lower number is about a connection the owner has replaced and
/// does nothing at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_report_with_an_equal_or_a_lower_number_keeps_the_stored_connection() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let paired = paired_of(companion).await;
    until("the desk is told of the connection", || {
        desk.holds_newest_for_test(&paired)
    })
    .await;
    let stored = desk.newest_for_test(&paired);
    assert_eq!(stored, Some((paired.link, None)));
    let account = Some(kr_client::services::AccountMark::from_bytes([7; 32]));
    desk.host_reached(Paired {
        account,
        ..paired.clone()
    });
    desk.idle().await;
    assert_eq!(
        desk.newest_for_test(&paired),
        stored,
        "the same number is the same connection: the first record stays"
    );
    desk.host_reached(Paired {
        account,
        link: paired.link - 1,
        ..paired.clone()
    });
    desk.idle().await;
    assert_eq!(
        desk.newest_for_test(&paired),
        stored,
        "a lower number stores nothing"
    );
    adopted.stop().await;
}

/// KR-REQ-13.12 (A1): a cancel that lands after the sender wrote the published record, and before
/// the sender settled, ends the upload: the held upload is gone and not stopping, the entry stays,
/// and the send answers with the handle. The case reads the desk before the send is awaited.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_cancel_that_lands_after_the_published_write_ends_the_upload_and_the_send_answers()
 {
    use testing::{Point, Step};

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let key = kr_ipc::new_uuid();
    let written = testing::hold_at(key, Point::Writing(Step::Published));
    let waiting = testing::hold_at(key, Point::CancelWaiting);
    let paired = paired_of(companion).await;
    let who = paired.who();
    let sending = {
        let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    written.until_passed(1).await;
    let cancelling = {
        let desk = Arc::clone(&desk);
        tokio::spawn(async move { desk.cancel(who, Some(paired), key).await })
    };
    // The cancel is inside its wait for the sender, which is held after the published record.
    waiting.until_passed(1).await;
    written.release();
    let answer = tokio::time::timeout(WATCHDOG, cancelling)
        .await
        .expect("the cancel is answered")
        .expect("the task ran")
        .expect("the cancel finds the upload");
    assert_eq!(answer.state, "published");
    // Before the send is awaited: nothing is held, nothing is stopping, the entry stays.
    assert_eq!(desk.held_count_for_test(), 0, "the upload is ended");
    assert_eq!(desk.phase_for_test(key), None);
    assert_eq!(entries_in(&folder(&phone)), 1, "the entry stays");
    assert_eq!(copies_in(&folder(&phone)), 0, "the copy is gone");
    let handle = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the send answers")
        .expect("the task ran")
        .expect("the send answers with the handle");
    assert_eq!(handle.byte_len.get(), bytes.len() as u64);
    adopted.stop().await;
}

/// The cancel of `key` is started with no connection, polled to its wait for the sender that is held
/// at the journal step that keeps the host's identifier, and dropped. It answers once the stopped
/// sender has ended, and the hold that counts the barriers' ends: a case settles on whichever of
/// that and the desk's idle state its red cannot remove.
async fn dropped_cancel_with_a_held_sender(
    adopted: &Adopted,
    phone: &Phone,
    control: &LinkControl,
    close_the_connection: bool,
) -> (Arc<Desk>, Uuid, Who, Arc<testing::Hold>) {
    use testing::{Point, Step};

    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let key = kr_ipc::new_uuid();
    let held = testing::hold_at(key, Point::Writing(Step::Begun));
    let waiting = testing::hold_at(key, Point::CancelWaiting);
    let exited = testing::hold_at(key, Point::SenderExit);
    let decided = testing::hold_at(key, Point::DecisionDone);
    let paired = paired_of(companion).await;
    let (session, who) = (Arc::clone(&paired.session), paired.who());
    let sent = request(adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
    let sending = {
        let desk = Arc::clone(&desk);
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    held.until_passed(1).await;
    if close_the_connection {
        // The connection the send recorded ends, so the attempt cannot reach the host.
        control.hold();
        session.transport().close();
        until("the connection ends", || {
            companion
                .call("connection_state", json!({}))
                .is_ok_and(|state| state["connected"] != true)
        })
        .await;
    }
    let cancelling = {
        let (desk, who) = (Arc::clone(&desk), who.clone());
        tokio::spawn(async move { desk.cancel(who, None, key).await })
    };
    waiting.until_passed(1).await;
    // The caller goes, and the sender is let go: only the desk's own task is left to finish.
    cancelling.abort();
    held.release();
    exited.until_passed(1).await;
    sending.abort();
    (desk, key, who, decided)
}

/// KR-REQ-13.12 (A4a): a caller that is dropped while its cancel waits for the sender abandons
/// nothing: the upload is not left stopping, and the cancel stays recorded for the next reach.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_dropped_caller_abandons_nothing() {
    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let (desk, key, who, _) =
        dropped_cancel_with_a_held_sender(&adopted, &phone, &control, true).await;
    // The sender is over; the desk's own task finishes the stop. With the barrier in the caller's
    // future nothing is counted and the desk is idle at once, so the assertion below is the red.
    tokio::time::timeout(WATCHDOG, desk.idle())
        .await
        .expect("the desk's own tasks end: no decision hands the key on for ever");
    assert_eq!(
        desk.phase_for_test(key),
        Some("paused"),
        "the stopped upload is paused, not left stopping"
    );
    assert!(
        desk.open(&who)
            .iter()
            .any(|view| view.state == companion_tauri::open_transfers::OpenState::CancelAsked),
        "the cancel is kept for the next reach"
    );
    control.stop_holding();
    control.release_all();
    adopted.stop().await;
}

/// KR-REQ-13.12 (A4b): a cancel whose caller was dropped is finished by the desk's own task on the
/// newest connection: the host is asked once and the upload and its entry are gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_cancel_whose_caller_was_dropped_is_finished_by_the_attempt() {
    use kr_protocol::method::Method;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let (desk, key, _, decided) =
        dropped_cancel_with_a_held_sender(&adopted, &phone, &control, false).await;
    // The barrier's end is the settlement: a barrier without the attempt ends too, and hands the key
    // on, so the assertions below fail by what they read and not by a wait.
    tokio::time::timeout(WATCHDOG, decided.until_passed(1))
        .await
        .expect("the barrier of the dropped cancel ends");
    assert_eq!(desk.held_count_for_test(), 0, "the upload is gone");
    assert_eq!(desk.phase_for_test(key), None);
    assert_eq!(
        control.sent(Method::UploadStatus),
        1,
        "the host's record is read once"
    );
    assert_eq!(
        control.sent(Method::UploadCancel),
        1,
        "the host is told once"
    );
    assert_eq!(entries_in(&folder(&phone)), 0);
    adopted.stop().await;
}

/// KR-REQ-13.12 (C1): a finish for a connection that is not the upload's owner's changes nothing: the
/// sender of the upload is not stopped and the upload still ends as published. A finish that was
/// not refused first stops the sender and waits for it, and the sender is held in its content read:
/// the case selects the finish's answer against the stop's own note, so that a missing refusal is
/// seen at the note and not at a time limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_finish_asked_for_another_owner_changes_nothing() {
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let (content, gate, _release) = gated(&bytes);
    let key = kr_ipc::new_uuid();
    let waiting = testing::hold_at(key, Point::CancelWaiting);
    let paired = paired_of(companion).await;
    let sending = {
        let sent = request(&adopted, &bytes, content, key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    gate.reached().await;
    let before = desk.generation_for_test(key);
    let other = Paired {
        device_id: kr_protocol::ids::DeviceId::new(kr_ipc::new_uuid()),
        ..paired
    };
    let mut finishing = {
        let desk = Arc::clone(&desk);
        tokio::spawn(async move { desk.finish_asked(&other, key).await })
    };
    let answered = tokio::select! {
        answer = &mut finishing => Some(answer),
        () = waiting.until_passed(1) => None,
    };
    assert!(
        answered.is_some(),
        "a stop began: the finish was not refused before the barrier"
    );
    assert!(
        answered
            .expect("the finish answered")
            .expect("the task ran")
            .is_err(),
        "another owner's connection is refused"
    );
    assert_eq!(
        desk.generation_for_test(key),
        before,
        "nothing was stopped: the sender is the one that was running"
    );
    assert_eq!(desk.phase_for_test(key), Some("sending"));
    gate.release();
    tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the send answers")
        .expect("the task ran")
        .expect("the sender that was not stopped publishes");
    adopted.stop().await;
}

/// KR-REQ-13.12 (C3): an early return after the stop leaves nothing stopping. With the owner check
/// switched off for the case, a finish for another owner stops the sender and refuses; the upload is
/// resolved all the same, and goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_an_early_return_after_the_stop_is_resolved() {
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let (content, gate, _release) = gated(&bytes);
    let key = kr_ipc::new_uuid();
    let waiting = testing::hold_at(key, Point::CancelWaiting);
    let _armed = testing::arm(key, testing::Fault::SkipPrecheck);
    let paired = paired_of(companion).await;
    let sending = {
        let sent = request(&adopted, &bytes, content, key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    gate.reached().await;
    let other = Paired {
        device_id: kr_protocol::ids::DeviceId::new(kr_ipc::new_uuid()),
        ..paired
    };
    let finishing = {
        let desk = Arc::clone(&desk);
        tokio::spawn(async move { desk.finish_asked(&other, key).await })
    };
    waiting.until_passed(1).await;
    gate.release();
    let answer = tokio::time::timeout(WATCHDOG, finishing)
        .await
        .expect("the finish is answered")
        .expect("the task ran");
    assert!(answer.is_err(), "the owner check refuses after the stop");
    assert_ne!(
        desk.phase_for_test(key),
        Some("stopping"),
        "the stopped upload is resolved, not left stopping"
    );
    // The upload is the connection's account's and the desk holds its connection: it goes on.
    tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the send answers")
        .expect("the task ran")
        .expect("the resolved upload goes on and publishes");
    adopted.stop().await;
}

/// KR-REQ-13.12 (A2, defensive): a `finish_asked` called at desk level meets a sender held at the
/// published write, as no production path does (the reach takes only paused uploads), and ends the
/// upload as a cancel does: the held upload is gone, the entry stays, and the send answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_finish_asked_meets_a_sender_held_at_the_published_write() {
    use testing::{Point, Step};

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let key = kr_ipc::new_uuid();
    let written = testing::hold_at(key, Point::Writing(Step::Published));
    let waiting = testing::hold_at(key, Point::CancelWaiting);
    let paired = paired_of(companion).await;
    let sending = {
        let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    written.until_passed(1).await;
    let finishing = {
        let desk = Arc::clone(&desk);
        tokio::spawn(async move { desk.finish_asked(&paired, key).await })
    };
    waiting.until_passed(1).await;
    written.release();
    let answer = tokio::time::timeout(WATCHDOG, finishing)
        .await
        .expect("the finish is answered")
        .expect("the task ran")
        .expect("the finish finds the upload");
    assert_eq!(answer.state, "published");
    // Before the send is awaited: nothing is held, nothing is stopping, the entry stays.
    assert_eq!(desk.held_count_for_test(), 0, "the upload is ended");
    assert_eq!(desk.phase_for_test(key), None);
    assert_eq!(entries_in(&folder(&phone)), 1, "the entry stays");
    assert_eq!(copies_in(&folder(&phone)), 0, "the copy is gone");
    let handle = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the send answers")
        .expect("the task ran")
        .expect("the send answers with the handle");
    assert_eq!(handle.byte_len.get(), bytes.len() as u64);
    adopted.stop().await;
}

/// KR-REQ-13.12 (A4c): a panic inside the work of a barrier is caught inside the owner task: the
/// attempt and the decision still run, the caller is answered only after them, and the answer is
/// `asked`. The case holds the barrier at the end of its attempt: the caller has no answer yet, and
/// the host has been told already.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_panic_in_the_work_of_a_barrier_is_recovered_before_the_caller_is_answered()
{
    use kr_protocol::method::Method;
    use testing::{Awaited, Fault, Point, Step};

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let key = kr_ipc::new_uuid();
    let held = testing::hold_at(key, Point::Writing(Step::Begun));
    let waiting = testing::hold_at(key, Point::CancelWaiting);
    let tail = testing::hold_awaited(key, Awaited::BeforeTail);
    let _armed = testing::arm(key, Fault::PanicInWork);
    let paired = paired_of(companion).await;
    let who = paired.who();
    let sending = {
        let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        let desk = Arc::clone(&desk);
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    held.until_passed(1).await;
    let cancelling = {
        let desk = Arc::clone(&desk);
        tokio::spawn(async move { desk.cancel(who, None, key).await })
    };
    waiting.until_passed(1).await;
    held.release();
    // A barrier has made its attempt and has not decided: the recovery ran, and the caller waits.
    tail.until_arrived(1).await;
    assert!(
        !cancelling.is_finished(),
        "the caller is answered after the recovery, not when the work panicked"
    );
    assert_eq!(
        control.sent(Method::UploadCancel),
        1,
        "the attempt told the host"
    );
    assert_eq!(entries_in(&folder(&phone)), 0, "the entry is gone");
    tail.release();
    let answer = tokio::time::timeout(WATCHDOG, cancelling)
        .await
        .expect("the cancel is answered")
        .expect("the task ran")
        .expect("a panicked barrier answers asked");
    assert_eq!(answer.state, "asked");
    tokio::time::timeout(WATCHDOG, desk.idle())
        .await
        .expect("the desk's own tasks end");
    assert_eq!(desk.held_count_for_test(), 0, "the upload is over");
    sending.abort();
    adopted.stop().await;
}

/// KR-REQ-13.12 (M1): two restarts that read the same asked cancel at once finish it once. The cancel
/// an earlier process recorded while the host was out of reach is finished by the first of them in
/// its key's turn, and the second finds nothing to cancel: the host is told once and no entry is left.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_two_quick_restarts_finish_an_asked_cancel_once_and_leave_nothing_stuck() {
    use kr_protocol::method::Method;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let bytes = pattern(5);
    let old = Arc::clone(&paired_of(companion).await.session);
    let (key, first, who) = left_paused(&adopted, &phone, &control, &bytes).await;
    let asked = first
        .cancel(who.clone(), None, key)
        .await
        .expect("the earlier process records the cancel");
    assert_eq!(asked.state, "asked");

    // The phone reaches the host: its own reach restarts the desk, and this is a second reach.
    control.stop_holding();
    control.release_all();
    let newer = on_another_connection(companion, &old).await;
    let desk = desk_of(companion);
    desk.restart(newer).await;
    desk.idle().await;
    assert_eq!(
        control.sent(Method::UploadCancel),
        1,
        "the host is told once"
    );
    assert_eq!(entries_in(&folder(&phone)), 0, "no entry is left");
    assert_eq!(host_open(&control), 0, "the host holds nothing");
    assert_eq!(desk.held_count_for_test(), 0);
    adopted.stop().await;
}

/// KR-REQ-13.12 (T1): a second replacement of the connection that comes during the attempt's call
/// to the host is served. The attempt's status read is held before it is sent and then fails; the
/// desk was told of a newer connection of the account meanwhile, so a fresh decision finishes the
/// cancel on it: the host is told once and the upload and its entry are gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_second_replacement_during_the_attempts_host_call_is_served() {
    use kr_protocol::method::Method;
    use testing::{Point, Step};

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let key = kr_ipc::new_uuid();
    let held = testing::hold_at(key, Point::Writing(Step::Begun));
    let waiting = testing::hold_at(key, Point::CancelWaiting);
    let paired = paired_of(companion).await;
    let who = paired.who();
    let sending = {
        let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    held.until_passed(1).await;
    // The attempt's status read is held before it is sent, and its answer is lost: the call fails.
    control.lose_only_the_answer_after(control.sent(Method::UploadStatus), Method::UploadStatus);
    control.hold_next_request(Method::UploadStatus);
    let cancelling = {
        let desk = Arc::clone(&desk);
        tokio::spawn(async move { desk.cancel(who, None, key).await })
    };
    waiting.until_passed(1).await;
    held.release();
    control.until_request_held().await;
    // During the hold the desk is told of a newer connection of the account.
    desk.host_reached(Paired {
        link: paired.link + 1_000,
        ..paired.clone()
    });
    control.release_request();
    let answer = tokio::time::timeout(WATCHDOG, cancelling)
        .await
        .expect("the cancel is answered")
        .expect("the task ran")
        .expect("the cancel finds the upload");
    assert_eq!(answer.state, "asked", "the first attempt failed");
    tokio::time::timeout(WATCHDOG, desk.idle())
        .await
        .expect("the desk's own tasks end");
    assert_eq!(
        desk.held_count_for_test(),
        0,
        "the fresh decision finished the cancel on the newer connection"
    );
    assert_eq!(desk.phase_for_test(key), None);
    assert_eq!(
        control.sent(Method::UploadCancel),
        1,
        "the host is told once"
    );
    assert_eq!(entries_in(&folder(&phone)), 0);
    let told = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the send ends")
        .expect("the task ran")
        .expect_err("cancelled");
    assert_eq!(told.message, companion_tauri::open_transfers::CANCELLED);
    adopted.stop().await;
}

/// KR-REQ-13.12 (T2): a reach between a barrier's attempt and its decision is served. A finish that
/// finds no cancel recorded stops the sender and refuses; held at the end of its attempt, the desk is
/// told of a newer connection of the account; the decision then starts the upload on that one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_reach_between_the_attempt_and_the_decision_is_served() {
    use testing::{Awaited, Point};

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let (content, gate, _release) = gated(&bytes);
    let key = kr_ipc::new_uuid();
    let waiting = testing::hold_at(key, Point::CancelWaiting);
    let tail = testing::hold_awaited(key, Awaited::BeforeTail);
    let paired = paired_of(companion).await;
    let sending = {
        let sent = request(&adopted, &bytes, content, key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    gate.reached().await;
    let finishing = {
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.finish_asked(&paired, key).await })
    };
    waiting.until_passed(1).await;
    gate.release();
    tail.until_arrived(1).await;
    let newer = Paired {
        link: paired.link + 1_000,
        ..paired
    };
    desk.host_reached(newer.clone());
    tail.release();
    let refused = tokio::time::timeout(WATCHDOG, finishing)
        .await
        .expect("the finish is answered")
        .expect("the task ran");
    assert!(refused.is_err(), "no cancel was recorded for the key");
    tokio::time::timeout(WATCHDOG, desk.idle())
        .await
        .expect("the desk's own tasks end");
    assert_eq!(
        desk.resumed_on_for_test(key),
        Some(newer.link),
        "the decision started the upload on the connection that came during the attempt"
    );
    tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the send answers")
        .expect("the task ran")
        .expect("the resumed upload publishes");
    adopted.stop().await;
}

/// KR-REQ-13.12 (C2): a connection of another account that reaches while a cancel waits for the
/// sender is not used for the cancel. The newest connection is another account's, so the attempt and
/// the decision leave the cancel asked and the upload paused; the account's own reach finishes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_connection_of_another_owner_reaching_during_the_cancel_is_not_used() {
    use kr_protocol::method::Method;
    use testing::{Point, Step};

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let key = kr_ipc::new_uuid();
    let held = testing::hold_at(key, Point::Writing(Step::Begun));
    let waiting = testing::hold_at(key, Point::CancelWaiting);
    let decided = testing::hold_at(key, Point::DecisionDone);
    let paired = paired_of(companion).await;
    let who = paired.who();
    let sending = {
        let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    held.until_passed(1).await;
    let cancelling = {
        let (desk, who) = (Arc::clone(&desk), who.clone());
        tokio::spawn(async move { desk.cancel(who, None, key).await })
    };
    waiting.until_passed(1).await;
    // During the join another account of the device reaches the host on a newer connection.
    desk.host_reached(Paired {
        account: Some(kr_client::services::AccountMark::from_bytes([7; 32])),
        link: paired.link + 1_000,
        ..paired.clone()
    });
    held.release();
    let answer = tokio::time::timeout(WATCHDOG, cancelling)
        .await
        .expect("the cancel is answered")
        .expect("the task ran")
        .expect("the cancel finds the upload");
    assert_eq!(
        answer.state, "asked",
        "no connection of the upload's account"
    );
    // A decision that handed the key over again would give a chain of them: the case waits for the
    // desk to be idle or for a third decision, and counts.
    tokio::select! {
        () = desk.idle() => {}
        () = decided.until_passed(3) => {}
    }
    assert_eq!(
        decided.passed(),
        1,
        "one decision: nothing of the other account's connection is a news or usable"
    );
    assert_eq!(desk.phase_for_test(key), Some("paused"));
    assert!(
        desk.open(&who)
            .iter()
            .any(|view| view.state == companion_tauri::open_transfers::OpenState::CancelAsked),
        "the cancel is kept"
    );
    assert_eq!(
        control.sent(Method::UploadCancel),
        0,
        "the other account's connection was not used"
    );
    // The upload's own account reaches the host: the paused loop finishes the cancel.
    desk.host_reached(Paired {
        link: paired.link + 2_000,
        ..paired
    });
    tokio::time::timeout(WATCHDOG, desk.idle())
        .await
        .expect("the desk's own tasks end");
    assert_eq!(
        control.sent(Method::UploadCancel),
        1,
        "the host is told once"
    );
    assert_eq!(desk.held_count_for_test(), 0);
    assert_eq!(entries_in(&folder(&phone)), 0);
    let told = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the send ends")
        .expect("the task ran")
        .expect_err("cancelled");
    assert_eq!(told.message, companion_tauri::open_transfers::CANCELLED);
    adopted.stop().await;
}

/// KR-REQ-13.12 (S1): a reach that comes between a sender's result and its decision leaves no idle
/// pause. The sender's connection fails; the sender is held just before its decision takes the gate;
/// the phone reaches the host on a newer connection meanwhile; the decision reads the newest
/// connection inside its gate section and starts the upload on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_reach_between_the_senders_result_and_its_decision_leaves_no_idle_pause() {
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let (content, gate, _release) = gated(&bytes);
    let key = kr_ipc::new_uuid();
    let before = testing::hold_at(key, Point::SettleBeforeGate);
    let settled = testing::hold_at(key, Point::SenderSettled);
    let decided = testing::hold_at(key, Point::DecisionDone);
    let paired = paired_of(companion).await;
    let old = Arc::clone(&paired.session);
    let sending = {
        let sent = request(&adopted, &bytes, content, key);
        let desk = Arc::clone(&desk);
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    gate.reached().await;
    control.hold();
    old.transport().close();
    gate.release();
    before.until_passed(1).await;
    // The phone makes another connection while the sender is held before its decision.
    control.stop_holding();
    control.release_all();
    let newer = on_another_connection(companion, &old).await;
    until("the desk is told of the new connection", || {
        desk.holds_newest_for_test(&newer)
    })
    .await;
    before.release();
    settled.until_passed(1).await;
    assert_eq!(
        desk.resumed_on_for_test(key),
        Some(newer.link),
        "the decision started the upload on the connection that came during the hold"
    );
    // The mark a reach leaves would hand a late decision to a fresh one that ends in the same state,
    // so the case also reads that no fresh decision was needed: the sender's own section started it.
    tokio::time::timeout(WATCHDOG, desk.idle())
        .await
        .expect("the desk's own tasks end");
    assert_eq!(
        decided.passed(),
        0,
        "the decision section saw the reach itself: no fresh decision was handed over"
    );
    tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the upload ends on the newer connection")
        .expect("the task ran")
        .expect("the upload is published");
    adopted.stop().await;
}

/// KR-REQ-13.12 (T3): a reach that skipped a sending upload and a connection of another account that
/// then replaced it as the newest give one fresh decision and no loop. The first decision hands the
/// key over once; the fresh one finds no usable connection and leaves the upload paused.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_reach_whose_connection_was_replaced_gives_one_fresh_decision_and_no_loop() {
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let (content, gate, _release) = gated(&bytes);
    let key = kr_ipc::new_uuid();
    let waiting = testing::hold_at(key, Point::CancelWaiting);
    let decided = testing::hold_at(key, Point::DecisionDone);
    let paired = paired_of(companion).await;
    let sending = {
        let sent = request(&adopted, &bytes, content, key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    gate.reached().await;
    // A reach of the upload's account skips the sending upload and marks it; then a connection of
    // another account becomes the newest.
    desk.host_reached(Paired {
        link: paired.link + 1_000,
        ..paired.clone()
    });
    desk.host_reached(Paired {
        account: Some(kr_client::services::AccountMark::from_bytes([7; 32])),
        link: paired.link + 2_000,
        ..paired.clone()
    });
    let finishing = {
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.finish_asked(&paired, key).await })
    };
    waiting.until_passed(1).await;
    gate.release();
    // Two decisions end the chain; a loop would end in no state, so the case waits for the second
    // or the third and counts.
    tokio::select! {
        () = desk.idle() => {}
        () = decided.until_passed(3) => {}
    }
    assert_eq!(
        decided.passed(),
        2,
        "one decision, and one fresh decision that ends the chain"
    );
    assert!(
        tokio::time::timeout(WATCHDOG, finishing).await.is_ok(),
        "the finish is answered"
    );
    assert_eq!(desk.phase_for_test(key), Some("paused"));
    assert_eq!(
        desk.resumed_on_for_test(key),
        None,
        "no connection of the account was usable"
    );
    sending.abort();
    adopted.stop().await;
}

/// KR-REQ-13.12: a fresh decision that finds its key sending leaves the sender alone.
/// A decision hands a key over and a newer reach of the account starts the key before the fresh
/// decision takes the turn: the fresh decision neither stops that sender nor starts another.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_fresh_decision_leaves_a_sender_that_a_later_reach_started() {
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let (content, gate, _release) = gated(&bytes);
    let key = kr_ipc::new_uuid();
    let settled = testing::hold_at(key, Point::SenderSettled);
    let paired = paired_of(companion).await;
    let session = Arc::clone(&paired.session);
    let sending = {
        let sent = request(&adopted, &bytes, content, key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    gate.reached().await;
    let started = testing::hold_at(key, Point::SenderStarting);
    desk.host_reached(Paired {
        link: paired.link + 1_000,
        ..paired.clone()
    });
    desk.host_reached(Paired {
        account: Some(kr_client::services::AccountMark::from_bytes([7; 32])),
        link: paired.link + 2_000,
        ..paired.clone()
    });
    control.hold();
    session.transport().close();
    // The key's turn is held, so that the fresh decision the sender's decision hands over waits.
    let turn = desk.hold_turn_for_test(key).await;
    gate.release();
    settled.until_passed(1).await;
    // A newer reach of the account starts the paused upload; its sender is held at its first line.
    desk.host_reached(Paired {
        link: paired.link + 4_000,
        ..paired.clone()
    });
    started.until_passed(1).await;
    let generation = desk.generation_for_test(key);
    let waiting = testing::hold_at(key, Point::CancelWaiting);
    drop(turn);
    // The fresh decision takes the turn: it ends at once (left alone), or it begins to stop the sender.
    tokio::select! {
        () = desk.idle() => {}
        () = waiting.until_passed(1) => {}
    }
    assert_eq!(
        waiting.passed(),
        0,
        "the fresh decision did not stop the sender"
    );
    assert_eq!(desk.generation_for_test(key), generation);
    assert_eq!(desk.phase_for_test(key), Some("sending"));
    started.release();
    sending.abort();
    adopted.stop().await;
}

/// KR-REQ-13.12 (Z1): a queued decision leaves a sender that started and paused since. A sender
/// fails and its decision hands the key over; the fresh decision waits for the key's turn. Meanwhile
/// a reach starts the paused key on a newer connection and that sender fails and pauses too. The
/// decision queued before is owed no more: it would start the key again on the connection that has
/// just failed it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_queued_decision_leaves_a_sender_that_started_and_paused_since() {
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let (content, gate, _release) = gated(&bytes);
    let key = kr_ipc::new_uuid();
    let settled = testing::hold_at(key, Point::SenderSettled);
    let paired = paired_of(companion).await;
    let session = Arc::clone(&paired.session);
    let sending = {
        let sent = request(&adopted, &bytes, content, key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    gate.reached().await;
    // A reach of the upload's account skips the sending upload and marks it; then a connection of
    // another account becomes the newest.
    desk.host_reached(Paired {
        link: paired.link + 1_000,
        ..paired.clone()
    });
    desk.host_reached(Paired {
        account: Some(kr_client::services::AccountMark::from_bytes([7; 32])),
        link: paired.link + 2_000,
        ..paired.clone()
    });
    control.hold();
    session.transport().close();
    // The key's turn is held, so that the fresh decision the sender's decision hands over waits.
    let turn = desk.hold_turn_for_test(key).await;
    gate.release();
    settled.until_passed(1).await;
    // A newer reach of the account starts the paused upload; its sender fails on the closed session
    // and pauses it again. The sender's own note says it is over.
    let started = testing::hold_at(key, Point::SenderStarting);
    desk.host_reached(Paired {
        link: paired.link + 4_000,
        ..paired.clone()
    });
    started.until_passed(1).await;
    started.release();
    settled.until_passed(2).await;
    let generation = desk.generation_for_test(key);
    drop(turn);
    // The queued decision takes the turn: it is a task of the desk's own, which `idle` waits for.
    desk.idle().await;
    assert_eq!(
        desk.generation_for_test(key),
        generation,
        "the queued decision neither stopped nor started a sender"
    );
    assert_eq!(desk.phase_for_test(key), Some("paused"));
    sending.abort();
    adopted.stop().await;
}

// ---- a pairing that is no longer the one in force ----------------------------------------------------

/// A later pairing of the same host: another device id on the rig's connection, numbered above it as
/// the contact owner numbers the next installation.
fn newer_pairing(paired: &Paired) -> Paired {
    Paired {
        device_id: kr_protocol::ids::DeviceId::new(kr_ipc::new_uuid()),
        link: paired.link + 1_000,
        ..paired.clone()
    }
}

/// Sends a small file as `paired` and waits for its handle, which it answers as a value.
async fn publishes_for(desk: &Arc<Desk>, adopted: &Adopted, paired: &Paired, key: Uuid) -> Value {
    let bytes = vec![5_u8; 16];
    let handle = desk
        .send(
            paired.clone(),
            request(adopted, &bytes, Arc::new(Held::new(bytes.clone())), key),
        )
        .await
        .expect("the upload publishes");
    serde_json::to_value(&handle).expect("a handle")
}

/// Whether `desk` lists the upload `key` of `paired` as published with `handle`.
fn keeps_published(desk: &Desk, paired: &Paired, key: Uuid, handle: &Value) -> bool {
    desk.open(&paired.who()).iter().any(|view| {
        view.key == key.to_string()
            && view.state == companion_tauri::open_transfers::OpenState::Published
            && serde_json::to_value(&view.handle).ok().as_ref() == Some(handle)
    })
}

/// KR-REQ-13.12 (R3a): a reach of an old pairing that comes after a newer pairing has published an
/// upload removes nothing of the newer pairing's: the record stays published with its handle and the
/// host is told nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_late_reach_of_an_old_pairing_keeps_the_newer_pairings_published_record() {
    use kr_protocol::method::Method;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let old = paired_of(&phone.companion).await;
    let newer = newer_pairing(&old);
    let key = kr_ipc::new_uuid();
    let handle = publishes_for(&desk, &adopted, &newer, key).await;
    let cancels = control.sent(Method::UploadCancel);
    desk.host_reached(old);
    settled(&desk).await;
    assert!(
        keeps_published(&desk, &newer, key, &handle),
        "the newer pairing's record is still published with its handle"
    );
    assert_eq!(entries_in(&folder(&phone)), 1);
    assert_eq!(
        control.sent(Method::UploadCancel),
        cancels,
        "nothing of the newer pairing's was cancelled on the host"
    );
    adopted.stop().await;
}

/// KR-REQ-13.12 (R3b): the old pairing's restart has begun and not yet read the folder when a newer
/// pairing publishes an upload: what the scan reads then is not the old pairing's to remove.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_an_old_pairings_scan_pending_across_a_new_pairing_keeps_its_published_record()
{
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let old = paired_of(&phone.companion).await;
    let newer = newer_pairing(&old);
    let key = kr_ipc::new_uuid();
    let scanning = testing::hold_awaited(old.device_id.get(), testing::Awaited::Scanning);
    desk.host_reached(old);
    arrived(&scanning, 1).await;
    let handle = publishes_for(&desk, &adopted, &newer, key).await;
    scanning.release();
    settled(&desk).await;
    assert!(
        keeps_published(&desk, &newer, key, &handle),
        "the newer pairing's record is still published with its handle"
    );
    assert_eq!(entries_in(&folder(&phone)), 1);
    adopted.stop().await;
}

/// KR-REQ-13.12 (R3c): a reach of an old pairing that comes while a newer pairing's upload is
/// sending does not stop the sender: no stop begins, and the upload publishes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_late_reach_of_an_old_pairing_does_not_stop_the_newer_pairings_sender() {
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let old = paired_of(&phone.companion).await;
    let newer = newer_pairing(&old);
    let bytes = pattern(5);
    let (content, gate, _release) = gated(&bytes);
    let key = kr_ipc::new_uuid();
    let waiting = testing::hold_at(key, Point::CancelWaiting);
    let sending = {
        let sent = request(&adopted, &bytes, content, key);
        let (desk, newer) = (Arc::clone(&desk), newer.clone());
        tokio::spawn(async move { desk.send(newer, sent).await })
    };
    gate.reached().await;
    let generation = desk.generation_for_test(key);
    desk.host_reached(old);
    // A stop would wait for the sender, which is held in its content: the case waits for the desk to
    // be idle or for the stop's own note.
    tokio::select! {
        () = desk.idle() => {}
        () = waiting.until_passed(1) => {}
    }
    assert_eq!(
        waiting.passed(),
        0,
        "a stop began: the reach of the old pairing stopped the newer pairing's sender"
    );
    assert_eq!(desk.generation_for_test(key), generation);
    assert_eq!(desk.phase_for_test(key), Some("sending"));
    gate.release();
    tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the send answers")
        .expect("the task ran")
        .expect("the sender that was not stopped publishes");
    adopted.stop().await;
}

/// KR-REQ-13.12 (R3d): a reach of an old pairing that comes between a newer pairing's admission and
/// its start does not forget the upload: the desk knows the newer pairing's connection from the
/// moment the send began.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_late_reach_between_a_newer_pairings_admission_and_its_start_does_not_forget_it()
 {
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let old = paired_of(&phone.companion).await;
    let newer = newer_pairing(&old);
    let key = kr_ipc::new_uuid();
    let bytes = vec![5_u8; 16];
    let after_copy = desk.hold_after_copy_for_test();
    let after = testing::hold_at(key, Point::AfterCopy);
    let sending = {
        let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        let (desk, newer) = (Arc::clone(&desk), newer.clone());
        tokio::spawn(async move { desk.send(newer, sent).await })
    };
    after.until_passed(1).await;
    let generation = desk.generation_for_test(key);
    desk.host_reached(old);
    settled(&desk).await;
    assert_eq!(
        desk.phase_for_test(key),
        Some("admitted"),
        "the upload is still held, admitted and not started"
    );
    assert_eq!(desk.generation_for_test(key), generation);
    after_copy.add_permits(1);
    tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the send answers")
        .expect("the task ran")
        .expect("the upload the old pairing's reach left alone publishes");
    adopted.stop().await;
}

/// What the queue cases read once the second cleanup has had its turn: how many stops began, the
/// upload's generation before and after, its phase, and the send's answer. The cases assert it.
struct QueueEnd {
    stops: usize,
    generation: (Option<u64>, Option<u64>),
    phase: Option<&'static str>,
    published: companion_tauri::Result<kr_protocol::transfer::AttachmentHandle>,
}

/// The state of the queue cases R3e and R3e2: an entry of the old pairing under `key` with no upload
/// held, and the turn of the key held by the case.
struct Queue {
    adopted: Adopted,
    /// Keeps the application, and so the desk, alive.
    _phone: Phone,
    desk: Arc<Desk>,
    old: Paired,
    newer: Paired,
    key: Uuid,
}

impl Queue {
    async fn start() -> Self {
        let adopted = Adopted::start(1).await;
        let (phone, _control) = phone_for(&adopted).await;
        let desk = desk_of(&phone.companion);
        let old = paired_of(&phone.companion).await;
        let newer = newer_pairing(&old);
        let key = kr_ipc::new_uuid();
        let bytes = vec![5_u8; 16];
        testing::keep(
            &folder(&phone),
            key,
            old.environment_id,
            old.device_id,
            None,
            net_support::on_the_host(&adopted.host),
            Some(kr_protocol::ids::TransferId::new(kr_ipc::new_uuid())),
            testing::Got::Begun,
            16,
            Held::new(bytes.clone()).digest(),
            testing::Where::Copy,
        );
        testing::keep_copy(&folder(&phone), key, &bytes);
        Self {
            adopted,
            _phone: phone,
            desk,
            old,
            newer,
            key,
        }
    }

    /// The newer pairing admits an upload under the key, held in its content, once the first of the
    /// two cleanups has removed the entry and stopped before its decision; then the second cleanup
    /// takes the turn and must leave the upload alone.
    async fn finish(self, first_removed: Arc<testing::Gate>, tail: Arc<testing::Gate>) -> QueueEnd {
        use testing::Point;

        let Self {
            adopted,
            desk,
            newer,
            key,
            ..
        } = self;
        let waiting = testing::hold_at(key, Point::CancelWaiting);
        arrived(&first_removed, 1).await;
        let bytes = pattern(5);
        let (content, gate, _release) = gated(&bytes);
        let sending = {
            let sent = request(&adopted, &bytes, content, key);
            let (desk, newer) = (Arc::clone(&desk), newer.clone());
            tokio::spawn(async move { desk.send(newer, sent).await })
        };
        gate.reached().await;
        let generation = desk.generation_for_test(key);
        tail.release();
        tokio::select! {
            () = desk.idle() => {}
            () = waiting.until_passed(1) => {}
        }
        let stops = waiting.passed();
        let generation_after = desk.generation_for_test(key);
        let phase = desk.phase_for_test(key);
        gate.release();
        let published = tokio::time::timeout(WATCHDOG, sending)
            .await
            .expect("the send answers")
            .expect("the task ran");
        adopted.stop().await;
        QueueEnd {
            stops,
            generation: (generation, generation_after),
            phase,
            published,
        }
    }
}

/// KR-REQ-13.12 (R3e): the forgetting of the old pairing's host and the newer pairing's cleanup
/// both wait for the turn of an entry of the old pairing. The forgetting is first: it removes the
/// entry, the newer pairing admits an upload under the same key, and the cleanup that was queued
/// behind finds an upload of its own pairing and does nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_cleanup_queued_for_a_foreign_key_leaves_the_upload_the_current_pairing_admitted_under_it()
 {
    use testing::{Awaited, Point};

    let queue = Queue::start().await;
    let (desk, key) = (Arc::clone(&queue.desk), queue.key);
    let turn = desk.hold_turn_for_test(key).await;
    let queued = testing::hold_at(key, Point::TurnQueued);
    let tail = testing::hold_awaited(key, Awaited::BeforeTail);
    desk.forgotten(queue.old.device_id);
    queued.until_passed(1).await;
    desk.host_reached(queue.newer.clone());
    queued.until_passed(2).await;
    drop(turn);
    // The forgetting removes the entry and stops before its decision.
    arrived(&tail, 1).await;
    let reached = Arc::clone(&tail);
    let end = queue.finish(reached.clone(), tail).await;
    assert_eq!(
        end.stops, 0,
        "a stop began: a cleanup queued for the entry stopped the upload the newer pairing admitted"
    );
    assert_eq!(end.generation.1, end.generation.0);
    assert_eq!(end.phase, Some("sending"));
    end.published
        .expect("the upload the cleanup left alone publishes");
}

/// KR-REQ-13.12 (R3e2): as R3e with the requests the other way round: the newer pairing's cleanup
/// is first and removes the entry, and the forgetting of the old pairing's host that was queued
/// behind it finds an upload of the newer pairing and does nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_forgotten_devices_cleanup_queued_behind_the_restarts_leaves_the_upload_the_current_pairing_admitted_under_it()
 {
    use testing::{Awaited, Point};

    let queue = Queue::start().await;
    let (desk, key) = (Arc::clone(&queue.desk), queue.key);
    let turn = desk.hold_turn_for_test(key).await;
    let queued = testing::hold_at(key, Point::TurnQueued);
    let tail = testing::hold_awaited(key, Awaited::BeforeTail);
    desk.host_reached(queue.newer.clone());
    queued.until_passed(1).await;
    desk.forgotten(queue.old.device_id);
    queued.until_passed(2).await;
    drop(turn);
    // The newer pairing's cleanup removes the entry and stops before its decision.
    arrived(&tail, 1).await;
    let reached = Arc::clone(&tail);
    let end = queue.finish(reached.clone(), tail).await;
    assert_eq!(
        end.stops, 0,
        "a stop began: a cleanup queued for the entry stopped the upload the newer pairing admitted"
    );
    assert_eq!(end.generation.1, end.generation.0);
    assert_eq!(end.phase, Some("sending"));
    end.published
        .expect("the upload the cleanup left alone publishes");
}

/// The host refuses the next begin for the size of the file, and `limit` says what it allows.
fn host_allows(adopted: &Adopted, limit: u64) {
    adopted
        .host
        .controller()
        .transfer()
        .service()
        .set_limits(kr_transfer::Limits {
            max_file_len: limit,
            ..kr_transfer::Limits::default()
        })
        .expect("the host's limits are set");
}

/// KR-REQ-13.12 (R3g): a cleanup decides on what the key holds when it has the gate, not on what it
/// saw before. The old pairing's upload is refused at its begin and held after the refusal; the
/// newer pairing's reach starts a cleanup that has the turn and waits before its decision; the
/// refused upload ends and removes its entry; the newer pairing publishes the same key. The cleanup
/// then finds a record of its own pairing and does nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_cleanup_is_decided_on_the_gate_snapshot_when_the_foreign_sender_ends_and_the_new_pairing_republishes_the_key()
 {
    use testing::{Awaited, Point};

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let old = paired_of(&phone.companion).await;
    let newer = newer_pairing(&old);
    let key = kr_ipc::new_uuid();
    let bytes = vec![5_u8; 16];
    host_allows(&adopted, 1);
    let refused = testing::hold_at(key, Point::Refused);
    let before = testing::hold_awaited(key, Awaited::BeforeOwed);
    // The newer pairing's restart is held for the whole case: no second cleanup can exist.
    let scanning = testing::hold_awaited(newer.device_id.get(), Awaited::Scanning);
    let skipped = testing::hold_at(key, Point::Skipped);
    let decided = testing::hold_at(key, Point::DecisionDone);
    let sending = {
        let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        let (desk, old) = (Arc::clone(&desk), old.clone());
        tokio::spawn(async move { desk.send(old, sent).await })
    };
    refused.until_passed(1).await;
    desk.host_reached(newer.clone());
    arrived(&before, 1).await;
    // The refused upload ends and removes its entry; the send's answer says so.
    refused.release();
    tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the send answers")
        .expect("the task ran")
        .expect_err("the host refused the begin");
    host_allows(&adopted, u64::MAX);
    let handle = publishes_for(&desk, &adopted, &newer, key).await;
    before.release();
    tokio::select! {
        () = skipped.until_passed(1) => {}
        () = decided.until_passed(1) => {}
    }
    assert_eq!(
        skipped.passed(),
        1,
        "the cleanup found the record of the newer pairing and left it: it answered a skip"
    );
    assert!(
        keeps_published(&desk, &newer, key, &handle),
        "the newer pairing's record is still published with its handle"
    );
    scanning.release();
    adopted.stop().await;
}

/// KR-REQ-13.12 (R3h): the mirror of R3g: the old pairing's upload has written nothing when the
/// cleanup is held before its decision, and publishes meanwhile. What the cleanup finds under the
/// gate is a published record of another pairing, which it removes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_cleanup_does_not_answer_skipped_for_a_foreign_upload_that_published_after_the_first_look()
 {
    use testing::{Awaited, Point};

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let old = paired_of(&phone.companion).await;
    let newer = newer_pairing(&old);
    let key = kr_ipc::new_uuid();
    let bytes = vec![5_u8; 16];
    let started = testing::hold_at(key, Point::SenderStarting);
    let before = testing::hold_awaited(key, Awaited::BeforeOwed);
    // The newer pairing's restart is held for the whole case: no second cleanup can remove the old
    // pairing's published entry and hide a wrong skip.
    let scanning = testing::hold_awaited(newer.device_id.get(), Awaited::Scanning);
    let skipped = testing::hold_at(key, Point::Skipped);
    let decided = testing::hold_at(key, Point::DecisionDone);
    let sending = {
        let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        let (desk, old) = (Arc::clone(&desk), old.clone());
        tokio::spawn(async move { desk.send(old, sent).await })
    };
    started.until_passed(1).await;
    desk.host_reached(newer.clone());
    arrived(&before, 1).await;
    // The old pairing's sender writes, publishes and ends.
    started.release();
    tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the send answers")
        .expect("the task ran")
        .expect("the old pairing's upload publishes");
    before.release();
    tokio::select! {
        () = skipped.until_passed(1) => {}
        () = decided.until_passed(1) => {}
    }
    assert_eq!(
        decided.passed(),
        1,
        "the cleanup found a published record of another pairing and removed it"
    );
    assert_eq!(skipped.passed(), 0);
    assert_eq!(
        entries_in(&folder(&phone)),
        0,
        "the old pairing's record is gone"
    );
    scanning.release();
    adopted.stop().await;
}

/// An upload of `old` that the closed connection paused, held by `desk`, with the newer pairing
/// known to the desk: the state of the cases R3i and R3j before a late reach of the old pairing.
async fn paused_while_a_newer_pairing_is_known(
    adopted: &Adopted,
    phone: &Phone,
    control: &LinkControl,
    desk: &Arc<Desk>,
    old: &Paired,
    key: Uuid,
) {
    let bytes = pattern(5);
    let (content, gate, release) = gated(&bytes);
    let settled_note = testing::hold_at(key, testing::Point::SenderSettled);
    let sent = request(adopted, &bytes, content, key);
    {
        let (desk, old) = (Arc::clone(desk), old.clone());
        tokio::spawn(async move { desk.send(old, sent).await });
    }
    gate.reached().await;
    control.hold();
    old.session.transport().close();
    gate.release();
    drop(release);
    settled_note.until_passed(1).await;
    assert_eq!(desk.phase_for_test(key), Some("paused"));
    // The newer pairing is known to the desk from the moment its send begins; its own upload fails
    // on the closed connection and stays.
    let newer = newer_pairing(old);
    let small = vec![5_u8; 16];
    let sent = request(
        adopted,
        &small,
        Arc::new(Held::new(small.clone())),
        kr_ipc::new_uuid(),
    );
    {
        let (desk, newer) = (Arc::clone(desk), newer.clone());
        tokio::spawn(async move { desk.send(newer, sent).await });
    }
    until("the desk is told of the newer pairing", || {
        desk.holds_newest_for_test(&newer)
    })
    .await;
    let _ = (phone, control);
}

/// KR-REQ-13.12 (R3i): a reach of an old pairing that comes after a newer pairing is known does not
/// start the old pairing's paused upload: it stays paused and is not resumed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_late_reach_of_an_old_pairing_does_not_start_its_own_paused_upload() {
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let old = paired_of(&phone.companion).await;
    let key = kr_ipc::new_uuid();
    paused_while_a_newer_pairing_is_known(&adopted, &phone, &control, &desk, &old, key).await;
    // A sender that is started stays at its first line, so that its phase is exact.
    let started = testing::hold_at(key, Point::SenderStarting);
    desk.host_reached(Paired {
        link: old.link + 1,
        ..old.clone()
    });
    assert_eq!(
        desk.phase_for_test(key),
        Some("paused"),
        "the old pairing's reach did not start its upload"
    );
    assert_eq!(desk.resumed_on_for_test(key), None);
    started.release();
    adopted.stop().await;
}

/// KR-REQ-13.12 (R3j): a reach of an old pairing that comes after a newer pairing is known does not
/// finish the old pairing's cancelled upload: the finish is skipped. The reach is made on the
/// connection that the case closed, so the host is told nothing and the entry stays whether or not
/// the finish runs; the skip is what the case kills.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_late_reach_of_an_old_pairing_does_not_finish_its_own_cancelled_upload() {
    use kr_protocol::method::Method;
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let old = paired_of(&phone.companion).await;
    let key = kr_ipc::new_uuid();
    // The cancel is asked while the old pairing's connection is closed: the host cannot be asked
    // and the cancel is kept.
    let cancelled = {
        let bytes = pattern(5);
        let (content, gate, release) = gated(&bytes);
        let settled_note = testing::hold_at(key, Point::SenderSettled);
        let sent = request(&adopted, &bytes, content, key);
        {
            let (desk, old) = (Arc::clone(&desk), old.clone());
            tokio::spawn(async move { desk.send(old, sent).await });
        }
        gate.reached().await;
        control.hold();
        old.session.transport().close();
        gate.release();
        drop(release);
        settled_note.until_passed(1).await;
        desk.cancel(old.who(), Some(old.clone()), key)
            .await
            .expect("the cancel is answered")
    };
    assert_eq!(cancelled.state, "asked", "the cancel is kept");
    let newer = newer_pairing(&old);
    let small = vec![5_u8; 16];
    {
        let sent = request(
            &adopted,
            &small,
            Arc::new(Held::new(small.clone())),
            kr_ipc::new_uuid(),
        );
        let (desk, newer) = (Arc::clone(&desk), newer.clone());
        tokio::spawn(async move { desk.send(newer, sent).await });
    }
    until("the desk is told of the newer pairing", || {
        desk.holds_newest_for_test(&newer)
    })
    .await;
    let cancels = control.sent(Method::UploadCancel);
    let skipped = testing::hold_at(key, Point::Skipped);
    desk.host_reached(Paired {
        link: old.link + 1,
        ..old.clone()
    });
    settled(&desk).await;
    assert_eq!(
        skipped.passed(),
        1,
        "the finish of the old pairing's cancel was skipped"
    );
    assert_eq!(control.sent(Method::UploadCancel), cancels);
    assert!(
        desk.open(&old.who())
            .iter()
            .any(|view| view.state == companion_tauri::open_transfers::OpenState::CancelAsked),
        "the cancel is kept"
    );
    adopted.stop().await;
}

/// How the first of two sends under one key is held while a cleanup comes.
#[derive(Clone, Copy, PartialEq)]
enum FirstSend {
    /// The copy is placed and the send waits before its start, which is then refused.
    AfterCopy,
    /// The copy is written beside its name and held there, and the send's start is then refused.
    Staged,
    /// The copy is written beside its name and held there, and its write then fails.
    StagedFails,
}

/// A cleanup that comes while the first send's copy is on its way holds the key until the send's
/// task is over: no second send is admitted under the key meanwhile, the cleanup's work begins after
/// the first send ended, and a send under the key after the cleanup has a pair of its own.
async fn a_cleanup_holds_the_key_of_a_send_whose_copy_is_on_its_way(first_send: FirstSend) {
    use testing::{Fault, Point};

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let paired = paired_of(&phone.companion).await;
    let root = folder(&phone);
    let key = kr_ipc::new_uuid();
    let (first_bytes, second_bytes, third_bytes) = (vec![5_u8; 16], vec![6_u8; 16], vec![7_u8; 16]);
    let gate = desk.hold_after_copy_for_test();
    let after = testing::hold_at(key, Point::AfterCopy);
    let staged = testing::hold_at(key, Point::CopyStaged);
    if first_send == FirstSend::AfterCopy {
        staged.release();
    } else {
        gate.add_permits(2);
    }
    let waiting = testing::hold_at(key, Point::PlacingWaited);
    let stopped = testing::hold_at(key, Point::Stopped);
    let _fails =
        (first_send == FirstSend::StagedFails).then(|| testing::arm(key, Fault::CopyFails));
    let first = {
        let sent = request(
            &adopted,
            &first_bytes,
            Arc::new(Held::new(first_bytes.clone())),
            key,
        );
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    if first_send == FirstSend::AfterCopy {
        passed(&after, 1).await;
    } else {
        passed(&staged, 1).await;
    }
    desk.forgotten(paired.device_id);
    passed(&waiting, 1).await;
    assert_eq!(
        stopped.passed(),
        0,
        "the cleanup's work does not begin while the first send's copy is on its way"
    );
    let second = request(
        &adopted,
        &second_bytes,
        Arc::new(Held::new(second_bytes.clone())),
        key,
    );
    let refused = within(
        "the answer to a second send under a key that a cleanup holds",
        desk.send(paired.clone(), second),
    )
    .await;
    assert_eq!(
        refused.err().map(|error| error.message),
        Some(companion_tauri::open_transfers::KEY_IN_USE.to_owned()),
        "no second send is admitted under the key while the cleanup holds it"
    );
    let placed = (first_send == FirstSend::AfterCopy).then_some(first_bytes.clone());
    assert_eq!(
        testing::read_copy(&root, key),
        placed,
        "the refused second send removed and wrote no file"
    );
    if first_send == FirstSend::AfterCopy {
        // One permit for the first send, and one for the send that comes after the cleanup.
        gate.add_permits(2);
    } else {
        staged.release();
    }
    let ended = within("the first send's answer", first)
        .await
        .expect("the task ran");
    assert!(ended.is_err(), "the first send is refused");
    passed(&stopped, 1).await;
    // The cleanup's work began after the first send's task was over, and it has removed nothing.
    desk.sends_idle().await;
    assert_eq!(
        testing::read_copy(&root, key),
        (first_send != FirstSend::StagedFails).then_some(first_bytes),
        "the first send's own end left what the cleanup keeps"
    );
    assert_eq!(
        staged_copies_in(&root),
        0,
        "no copy is left beside the name"
    );
    stopped.release();
    settled(&desk).await;
    assert_eq!(copies_in(&root), 0, "the cleanup removed the copy");
    assert_eq!(entries_in(&root), 0, "and the entry");
    assert!(
        desk.generation_for_test(key).is_none(),
        "and ended the upload"
    );
    let third = request(
        &adopted,
        &third_bytes,
        Arc::new(Held::new(third_bytes.clone())),
        key,
    );
    within(
        "the upload of a send under the freed key to publish",
        desk.send(paired, third),
    )
    .await
    .expect("a send under the key after the cleanup publishes");
    adopted.stop().await;
}

/// KR-REQ-13.12 (FU1): a send that the start section refuses removes no file of another upload. A
/// cleanup that comes while the first send waits after its copy holds the key until that send's task
/// is over, so no second upload takes the key and no file of one upload is read as the other's: the
/// second send is refused, the first send's start is refused when it goes on, the cleanup then
/// removes the pair, and a send after the cleanup publishes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_refused_send_leaves_the_copy_of_the_upload_that_took_its_key() {
    a_cleanup_holds_the_key_of_a_send_whose_copy_is_on_its_way(FirstSend::AfterCopy).await;
}

/// KR-REQ-13.12 (FU5): a copy is placed only while its own upload holds the key. A cleanup that comes
/// while the first send's copy is written beside the copy's name waits for that send's task, so the
/// copy is placed before the cleanup's work and no second upload can take the key meanwhile: the
/// second send is refused, the copy is the first send's until the cleanup removes it, and a send
/// after the cleanup publishes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_copy_written_for_an_ended_upload_is_not_placed_over_the_copy_of_the_upload_that_took_its_key()
 {
    a_cleanup_holds_the_key_of_a_send_whose_copy_is_on_its_way(FirstSend::Staged).await;
}

/// KR-REQ-13.12 (FU6): a send whose copy cannot be written leaves no file of another upload and takes
/// no place of one. A cleanup that comes while the first send's copy is written holds the key until
/// that send's task is over, so no second upload is admitted under it: the second send is refused,
/// the write of the first send's copy fails, the cleanup removes what is left, and a send after the
/// cleanup publishes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_send_whose_copy_fails_leaves_the_copy_and_the_place_of_the_upload_that_took_its_key()
 {
    a_cleanup_holds_the_key_of_a_send_whose_copy_is_on_its_way(FirstSend::StagedFails).await;
}

/// KR-REQ-13.12 (FU8): a send whose copy cannot be written, while its own upload still holds the key,
/// ends its admission: the caller is told, no copy, no staged file and no place is left, and the key
/// is free for a new send.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_send_whose_copy_fails_leaves_no_copy_and_no_place() {
    use testing::Fault;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let paired = paired_of(&phone.companion).await;
    let key = kr_ipc::new_uuid();
    let first_bytes = vec![5_u8; 16];
    let second_bytes = vec![6_u8; 16];
    let fails = testing::arm(key, Fault::CopyFails);
    let first = request(
        &adopted,
        &first_bytes,
        Arc::new(Held::new(first_bytes.clone())),
        key,
    );
    let answered = tokio::time::timeout(WATCHDOG, desk.send(paired.clone(), first))
        .await
        .expect("the send answers");
    assert!(answered.is_err(), "the copy could not be written");
    drop(fails);
    desk.sends_idle().await;
    assert_eq!(
        testing::read_copy(&folder(&phone), key),
        None,
        "the send left no copy"
    );
    assert_eq!(
        staged_copies_in(&folder(&phone)),
        0,
        "the send left no copy beside the name"
    );
    assert!(
        desk.generation_for_test(key).is_none(),
        "the send left no upload admitted"
    );
    let second = request(
        &adopted,
        &second_bytes,
        Arc::new(Held::new(second_bytes.clone())),
        key,
    );
    tokio::time::timeout(WATCHDOG, desk.send(paired, second))
        .await
        .expect("the second send answers")
        .expect("the key is free: the second upload publishes");
    adopted.stop().await;
}

/// KR-REQ-13.12 (FU9): a panic in the desk's task of a send after its upload started leaves that
/// upload its copy. The caller is answered with an error, the upload's sender starts, and the upload
/// stays held with its copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_panic_after_the_upload_started_leaves_its_copy() {
    use testing::{Fault, Point};

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let paired = paired_of(&phone.companion).await;
    let key = kr_ipc::new_uuid();
    let bytes = vec![5_u8; 16];
    let sender = testing::hold_at(key, Point::SenderStarting);
    let panics = testing::arm(key, Fault::PanicAfterStart);
    let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
    let answered = tokio::time::timeout(WATCHDOG, desk.send(paired, sent))
        .await
        .expect("the send answers");
    assert!(answered.is_err(), "the send that panicked has no outcome");
    drop(panics);
    sender.until_passed(1).await;
    desk.sends_idle().await;
    assert_eq!(
        testing::read_copy(&folder(&phone), key),
        Some(bytes),
        "the started upload keeps its copy"
    );
    assert!(
        desk.generation_for_test(key).is_some(),
        "the started upload is still held"
    );
    sender.release();
    settled(&desk).await;
    adopted.stop().await;
}

/// KR-REQ-13.12 (FU10): a send whose copy is placed, and whose directory flush then fails, leaves the
/// pair it made to the cleanup that holds its upload. The cleanup waits for the send's task and
/// removes the files after it, so the send's own end removes nothing; the cleanup then removes the
/// copy the send placed and ends the upload.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_send_whose_copy_flush_fails_after_a_cleanup_stopped_its_upload_leaves_no_copy()
 {
    use testing::{Fault, Point};

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let paired = paired_of(&phone.companion).await;
    let key = kr_ipc::new_uuid();
    let bytes = vec![5_u8; 16];
    let staged = testing::hold_at(key, Point::CopyStaged);
    let waiting = testing::hold_at(key, Point::PlacingWaited);
    let removed = testing::hold_at(key, Point::ForgetRemoved);
    let flush = testing::arm(key, Fault::CopyFlushFails);
    let send = {
        let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    passed(&staged, 1).await;
    desk.forgotten(paired.device_id);
    passed(&waiting, 1).await;
    assert_eq!(
        removed.passed(),
        0,
        "the cleanup removes no file while the copy is on its way"
    );
    staged.release();
    let answered = within("the send's answer", send)
        .await
        .expect("the task ran");
    assert!(
        answered.is_err(),
        "the flush of the copy's directory failed"
    );
    passed(&removed, 1).await;
    assert_eq!(
        testing::read_copy(&folder(&phone), key),
        None,
        "the cleanup removed the copy the send placed"
    );
    assert_eq!(
        desk.phase_for_test(key),
        Some("stopping"),
        "the cleanup holds the upload until it ends it"
    );
    drop(flush);
    removed.release();
    settled(&desk).await;
    desk.sends_idle().await;
    assert_eq!(
        staged_copies_in(&folder(&phone)),
        0,
        "no copy is left beside the name"
    );
    assert_eq!(entries_in(&folder(&phone)), 0, "no entry is left");
    assert!(
        desk.generation_for_test(key).is_none(),
        "the cleanup ended the upload"
    );
    adopted.stop().await;
}

/// KR-REQ-13.12 (FU11): a cleanup whose work panicked does not start an upload whose send's own end
/// was a failed flush. The cleanup waits for the send's task, so that end removes nothing; the
/// cleanup's work begins after it, panics, and its resolution starts no sender for the upload that
/// the cleanup kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_cleanup_that_panicked_does_not_start_an_upload_whose_copy_flush_failed() {
    a_cleanup_whose_work_panics_waits_for_the_send(PanickingCleanup {
        after_copy: false,
        fault: Some(testing::Fault::CopyFlushFails),
        other_account: false,
    })
    .await
    .finish()
    .await;
}

/// `paired` as account `mark` on the connection numbered `after` links above its own.
fn on_account(paired: &Paired, mark: u8, after: u64) -> Paired {
    use kr_client::services::AccountMark;

    Paired {
        account: Some(AccountMark::from_bytes([mark; 32])),
        link: paired.link + after,
        ..paired.clone()
    }
}

/// KR-REQ-13.12 (FU12): a cleanup whose work panicked resolves an upload whose send failed also when
/// no connection of the upload's account is there to start it on. The newest connection the desk knows
/// belongs to another account; the cleanup waits for the send's task and then resolves, and no sender
/// starts for the upload that the cleanup kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_cleanup_ends_the_upload_it_kept_when_it_has_no_connection() {
    let resolved = a_cleanup_whose_work_panics_waits_for_the_send(PanickingCleanup {
        after_copy: false,
        fault: Some(testing::Fault::CopyFlushFails),
        other_account: true,
    })
    .await;
    assert_eq!(resolved.phase, None, "the resolution ends the kept upload");
    resolved.finish().await;
}

/// KR-REQ-13.12 (FU13b): a reach that read a paused upload does not end it once a second cleanup
/// holds it. The upload is paused because its connection ended and the newest connection the desk
/// knows belongs to another account. A reach of the upload's account lists it paused and waits
/// before it starts it; a cleanup stops the upload and waits before its work. The reach then leaves
/// the upload to the cleanup, no send is admitted under the key meanwhile, and the cleanup removes
/// what the key holds and ends the upload.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_stale_reach_does_not_end_an_upload_that_a_cleanup_holds() {
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let paired = paired_of(&phone.companion).await;
    let first = on_account(&paired, 1, 0);
    let key = kr_ipc::new_uuid();
    let bytes = pattern(5);
    let (content, gate, release) = gated(&bytes);
    let sending = {
        let sent = request(&adopted, &bytes, content, key);
        let (desk, first) = (Arc::clone(&desk), first.clone());
        tokio::spawn(async move { desk.send(first, sent).await })
    };
    gate.reached().await;
    // The newest connection the desk knows belongs to another account, and the upload's own ends:
    // the upload is paused with nothing to start it on.
    desk.host_reached(on_account(&paired, 2, 1));
    settled(&desk).await;
    first.session.transport().close();
    gate.release();
    drop(release);
    until("the upload is paused", || {
        desk.phase_for_test(key) == Some("paused")
    })
    .await;
    let claiming = testing::hold_at(key, Point::Claiming);
    let sender = testing::hold_at(key, Point::SenderStarting);
    // A reach of the upload's account lists it paused and waits before it starts it.
    let reach = {
        let (desk, again) = (Arc::clone(&desk), on_account(&paired, 1, 2));
        tokio::task::spawn_blocking(move || desk.host_reached(again))
    };
    passed(&claiming, 1).await;
    // A cleanup stops the upload and waits before its work.
    let stopped = testing::hold_at(key, Point::Stopped);
    desk.forgotten(paired.device_id);
    passed(&stopped, 1).await;
    assert_eq!(
        desk.phase_for_test(key),
        Some("stopping"),
        "the cleanup holds the upload"
    );
    claiming.release();
    within("the reach's end", reach)
        .await
        .expect("the reach ran");
    assert_eq!(
        desk.phase_for_test(key),
        Some("stopping"),
        "the reach left the upload to the cleanup that holds it"
    );
    let again = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
    assert!(
        within(
            "the answer to a send under a key that a cleanup holds",
            desk.send(first, again)
        )
        .await
        .is_err(),
        "the key is not free while the cleanup holds the upload"
    );
    stopped.release();
    settled(&desk).await;
    desk.sends_idle().await;
    assert!(
        desk.generation_for_test(key).is_none(),
        "the cleanup ended the upload"
    );
    assert_eq!(sender.passed(), 0, "no sender reached its first line");
    assert_eq!(
        entries_in(&folder(&phone)),
        0,
        "the cleanup removed the entry"
    );
    assert_eq!(
        copies_in(&folder(&phone)),
        0,
        "the cleanup removed the copy"
    );
    let ended = within("the first send's answer", sending)
        .await
        .expect("the task ran");
    assert!(
        ended.is_err(),
        "the first send is not answered with a handle"
    );
    adopted.stop().await;
}

/// KR-REQ-13.12 (FU13): an upload whose copy was never placed is ended and a reach starts nothing for
/// it. A cleanup waits for the send's copy; the copy's write fails, so neither copy nor entry exists
/// when the work begins; the work panics. The newest connection the desk knows belongs to another
/// account, so the resolution has nothing to start the upload on, and it ends the upload that the
/// cleanup kept instead of leaving it paused. A reach of the upload's own account then finds no
/// upload and starts no sender.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_reach_starts_nothing_for_an_upload_whose_copy_was_never_placed() {
    let resolved = a_cleanup_whose_work_panics_waits_for_the_send(PanickingCleanup {
        after_copy: false,
        fault: Some(testing::Fault::CopyFails),
        other_account: true,
    })
    .await;
    // The send's own end removed nothing and set no `copy_gone`, because the cleanup kept the pair;
    // only the resolution ends this upload, and it does so for an upload that carries `kept`.
    assert_eq!(
        resolved.phase, None,
        "an upload whose copy was never placed stays held after the resolution"
    );
    let later = resolved
        .finish()
        .await
        .expect("a reach of the account was made");
    assert_eq!(later.senders, 0, "a reach started a sender with no copy");
    assert_eq!(later.copies, 0, "no copy is there");
    assert_eq!(later.entries, 0, "no entry is there");
}

/// KR-REQ-13.12 (FU11b): a cleanup whose work panicked does not start an upload whose send was refused.
/// The send's start is refused once the copy is placed and removes nothing, because the cleanup
/// keeps the pair; the cleanup's work begins only after that, and its resolution ends the upload and
/// starts no sender for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_cleanup_that_panicked_does_not_start_an_upload_whose_send_was_refused() {
    a_cleanup_whose_work_panics_waits_for_the_send(PanickingCleanup {
        after_copy: false,
        fault: None,
        other_account: false,
    })
    .await
    .finish()
    .await;
}

/// KR-REQ-13.12 (FU16): a send whose start is refused while a cleanup holds its upload leaves what
/// the cleanup keeps. The cleanup waits for the send, which waits after its copy, and starts no
/// sender while the copy is on its way; after the send's refusal its work begins, and its resolution
/// starts no sender for the upload that it kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_refused_send_leaves_the_copy_of_an_upload_that_a_cleanup_holds() {
    a_cleanup_whose_work_panics_waits_for_the_send(PanickingCleanup {
        after_copy: true,
        fault: None,
        other_account: false,
    })
    .await
    .finish()
    .await;
}

/// KR-REQ-13.12 (FU17): a send whose start is refused because the person cancelled its key while the
/// copy was written ends its admission at once: the upload leaves the desk and its copy goes while
/// the cancel's barrier still waits, held before it reads what the key holds. The cancel recorded
/// the key before its barrier took the turn. The barrier then finds nothing and answers
/// `forgotten`, and the send is told it was cancelled.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_send_refused_for_a_cancelled_key_leaves_the_desk_before_the_cancel_reads_it()
 {
    use kr_protocol::method::Method;
    use testing::{Awaited, Point};

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let paired = paired_of(&phone.companion).await;
    let key = kr_ipc::new_uuid();
    let bytes = vec![5_u8; 16];
    let gate = desk.hold_after_copy_for_test();
    let after = testing::hold_at(key, Point::AfterCopy);
    let before = testing::hold_awaited(key, Awaited::BeforeOwed);
    let send = {
        let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    after.until_passed(1).await;
    assert_eq!(
        desk.phase_for_test(key),
        Some("admitted"),
        "the send placed its copy and waits before its start"
    );
    let cancel = {
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.cancel(paired.who(), Some(paired), key).await })
    };
    before.until_arrived(1).await;
    gate.add_permits(1);
    let told = tokio::time::timeout(WATCHDOG, send)
        .await
        .expect("the send answers")
        .expect("the task ran")
        .expect_err("the start of a cancelled key is refused");
    assert_eq!(told.message, companion_tauri::open_transfers::CANCELLED);
    assert_eq!(
        desk.phase_for_test(key),
        None,
        "the refused send's upload left the desk while the cancel's barrier still waits"
    );
    assert_eq!(
        testing::read_copy(&folder(&phone), key),
        None,
        "the refused send removed its copy"
    );
    before.release();
    let answered = tokio::time::timeout(WATCHDOG, cancel)
        .await
        .expect("the cancel answers")
        .expect("the task ran")
        .expect("the cancel is answered");
    assert_eq!(answered.state, "forgotten");
    settled(&desk).await;
    assert_eq!(entries_in(&folder(&phone)), 0, "no entry is left");
    assert_eq!(copies_in(&folder(&phone)), 0, "no copy is left");
    assert_eq!(
        control.sent(Method::UploadBegin),
        0,
        "nothing reached the host"
    );
    adopted.stop().await;
}

/// KR-REQ-13.12 (FU18): a restart's sweep looks at a copy again before it removes it. A first
/// restart reads the folder while the upload's copy has no entry, so the copy is an orphan to it, and
/// is held before its sweep. The upload's entry is then written, and a second restart reads it and
/// the copy's content and is held before it admits the upload. The first restart's sweep goes on: the
/// key has an entry now, and the copy stays for the upload that the second restart resumes from it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_restarts_sweep_leaves_the_copy_of_a_key_whose_entry_came_after_its_scan() {
    use testing::{Awaited, Point};

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let (key, _first, _who) = left_paused(&adopted, &phone, &control, &bytes).await;
    // The entry is out of the folder while the first restart reads it: the copy has no entry.
    let entry = folder(&phone).join(format!("{key}.upload"));
    let aside = phone.data.path().join("set-aside.upload");
    std::fs::rename(&entry, &aside).expect("the entry is set aside");
    let sweeping = testing::hold_awaited(key, Awaited::BeforeSweep);
    let reading = testing::hold_at(key, Point::Reading);
    // The phone reaches the host: the first restart names the copy for its sweep and is held.
    control.stop_holding();
    control.release_all();
    tokio::time::timeout(WATCHDOG, sweeping.until_arrived(1))
        .await
        .expect("the first restart holds its candidate");
    // The upload's entry is there now, and a second restart reads it and the content of the copy.
    std::fs::rename(&aside, &entry).expect("the entry is back");
    let paired = paired_of(companion).await;
    let second = {
        let desk = Arc::clone(&desk);
        tokio::spawn(async move { desk.restart(paired).await })
    };
    tokio::time::timeout(WATCHDOG, reading.until_passed(1))
        .await
        .expect("the second restart reads the content");
    sweeping.release();
    settled(&desk).await;
    let left = testing::read_copy(&folder(&phone), key);
    reading.release();
    assert_eq!(
        left,
        Some(bytes.clone()),
        "the first restart's sweep left the copy of the upload that the second restart admits"
    );
    tokio::time::timeout(WATCHDOG, second)
        .await
        .expect("the second restart ends")
        .expect("the task ran");
    let listed = open_where(companion, |now| {
        now.iter().any(|view| view["state"] == "published")
    })
    .await;
    assert_eq!(listed[0]["key"], key.to_string());
    settled(&desk).await;
    adopted.stop().await;
}

/// KR-REQ-13.12 (FU19): a cleanup's resolution does not start an upload whose send is still
/// writing its copy, so that no journal entry names a copy that never came. The cleanup waits for the
/// send's task; the copy's write fails, so neither copy nor entry exists when the work begins; the
/// work panics and no sender starts for the upload.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_resolution_does_not_start_an_upload_whose_copy_is_not_placed_yet() {
    let resolved = a_cleanup_whose_work_panics_waits_for_the_send(PanickingCleanup {
        after_copy: false,
        fault: Some(testing::Fault::CopyFails),
        other_account: false,
    })
    .await;
    // The send's own end removed nothing and set no `copy_gone`, because the cleanup kept the pair;
    // only the resolution ends this upload, and it does so for an upload that carries `kept`.
    assert_eq!(
        resolved.phase, None,
        "an upload whose copy was never placed stays held after the resolution"
    );
    let later = resolved
        .finish()
        .await
        .expect("a reach of the account was made");
    assert_eq!(later.senders, 0, "a reach started a sender with no copy");
    assert_eq!(later.copies, 0, "no copy is there");
    assert_eq!(later.entries, 0, "no entry is there");
}

/// KR-REQ-13.12 (F7): an upload that a forget kept is ended by the forget's resolution when the
/// forget's work panics, whatever the upload keeps its content in. This one keeps its file by its
/// path: it has no copy, and no entry before its sender's first write, so nothing of it is found by
/// the forget's scan of the entries, and a sender that the resolution started would go on to the
/// forgotten host.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_cleanup_that_panicked_ends_the_upload_of_a_file_kept_by_its_path() {
    let resolved = a_cleanup_whose_work_panics_waits_for_a_send(
        PanickingCleanup {
            after_copy: true,
            fault: None,
            other_account: false,
        },
        true,
    )
    .await;
    assert_eq!(
        resolved.phase, None,
        "the upload that the forget kept is ended by the resolution"
    );
    let later = resolved
        .finish()
        .await
        .expect("a reach of the account was made");
    assert_eq!(later.senders, 0, "a reach started a sender");
    assert_eq!(later.copies, 0, "no copy is there");
    assert_eq!(later.entries, 0, "no entry is there");
}

/// KR-REQ-13.12 (F7): a barrier that keeps nothing ends an upload whose copy could not be written.
/// A finish of a cancel that nobody asked for takes the key's turn, stops the upload and waits for the
/// send's task; the write of the copy fails, so the send's own end removes what it wrote and marks the
/// upload (`copy_gone`), and the barrier's resolution ends it. Neither the kept mark nor a read of the
/// folder is needed for this path.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_barrier_that_kept_nothing_ends_an_upload_whose_copy_write_failed() {
    use testing::{Fault, Point};

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let paired = paired_of(&phone.companion).await;
    let root = folder(&phone);
    let key = kr_ipc::new_uuid();
    let bytes = vec![5_u8; 16];
    let staged = testing::hold_at(key, Point::CopyStaged);
    let waiting = testing::hold_at(key, Point::PlacingWaited);
    let _fails = testing::arm(key, Fault::CopyFails);
    let send = {
        let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await.is_err() })
    };
    passed(&staged, 1).await;
    let finishing = {
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.finish_asked(&paired, key).await })
    };
    passed(&waiting, 1).await;
    staged.release();
    assert!(
        within("the send's answer", send)
            .await
            .expect("the task ran"),
        "the send whose copy could not be written is refused"
    );
    let finished = within("the finish's answer", finishing)
        .await
        .expect("the task ran");
    assert!(
        finished.is_err(),
        "no cancel was asked, so there is nothing to finish"
    );
    settled(&desk).await;
    assert!(
        desk.generation_for_test(key).is_none(),
        "the resolution ended the upload whose copy was never placed"
    );
    assert_eq!(copies_in(&root), 0, "no copy is left");
    assert_eq!(entries_in(&root), 0, "no entry is left");
    adopted.stop().await;
}

/// An upload of the account `first` that is paused with nothing to start it on: the newest connection
/// the desk knows belongs to another account, and the upload's own has ended.
struct Paused {
    key: Uuid,
    first: Paired,
    root: PathBuf,
    desk: Arc<Desk>,
    adopted: Adopted,
    _phone: Phone,
    _control: Arc<LinkControl>,
}

/// Sends an upload as `first`, keeping a copy of its content or, with `path`, its file by the path,
/// and leaves it paused.
async fn a_paused_upload_with_nothing_to_start_it_on(path: bool) -> Paused {
    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let paired = paired_of(&phone.companion).await;
    let first = on_account(&paired, 1, 0);
    let key = kr_ipc::new_uuid();
    let bytes = pattern(5);
    let (content, gate, release) = gated(&bytes);
    {
        let mut sent = request(&adopted, &bytes, content, key);
        if path {
            sent.keeping = Keeping::Path(PathBuf::from("a-file-that-this-case-never-reads"));
        }
        let (desk, first) = (Arc::clone(&desk), first.clone());
        tokio::spawn(async move { desk.send(first, sent).await });
    }
    gate.reached().await;
    desk.host_reached(on_account(&paired, 2, 1));
    settled(&desk).await;
    first.session.transport().close();
    gate.release();
    drop(release);
    until("the upload is paused", || {
        desk.phase_for_test(key) == Some("paused")
    })
    .await;
    Paused {
        key,
        first,
        root: folder(&phone),
        desk,
        adopted,
        _phone: phone,
        _control: control,
    }
}

impl Paused {
    /// A barrier that keeps nothing (the finish of a cancel that nobody asked for) takes the key's
    /// turn, stops the upload, refuses, and resolves it. Returns whether the upload is still held.
    async fn held_after_a_resolution(self) -> bool {
        let finished = within(
            "the finish's answer",
            self.desk.finish_asked(&self.first, self.key),
        )
        .await;
        assert!(
            finished.is_err(),
            "no cancel was asked, so there is nothing to finish"
        );
        settled(&self.desk).await;
        let held = self.desk.generation_for_test(self.key).is_some();
        self.adopted.stop().await;
        held
    }
}

/// KR-REQ-13.12 (F7): the copy of a paused upload is gone, and a resolution ends the upload: no
/// sender is started for a copy that is not there.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_resolution_ends_a_paused_upload_whose_copy_file_is_gone() {
    let paused = a_paused_upload_with_nothing_to_start_it_on(false).await;
    std::fs::remove_file(paused.root.join(format!("{}.bytes", paused.key)))
        .expect("the copy was there");
    assert_eq!(entries_in(&paused.root), 1, "its entry is still there");
    assert!(
        !paused.held_after_a_resolution().await,
        "the resolution ended the upload whose copy is gone"
    );
}

/// KR-REQ-13.12 (F7): the entry of a paused upload is gone, and a resolution ends the upload.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_resolution_ends_a_paused_upload_whose_entry_file_is_gone() {
    let paused = a_paused_upload_with_nothing_to_start_it_on(false).await;
    std::fs::remove_file(paused.root.join(format!("{}.upload", paused.key)))
        .expect("the entry was there");
    assert_eq!(copies_in(&paused.root), 1, "its copy is still there");
    assert!(
        !paused.held_after_a_resolution().await,
        "the resolution ended the upload whose entry is gone"
    );
}

/// KR-REQ-13.12 (F7): an upload that keeps its file by its path has no copy, and a resolution does not
/// end it for that.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_resolution_leaves_a_paused_upload_of_a_file_kept_by_its_path() {
    let paused = a_paused_upload_with_nothing_to_start_it_on(true).await;
    assert_eq!(copies_in(&paused.root), 0, "it has no copy");
    assert!(
        paused.held_after_a_resolution().await,
        "the upload that keeps no copy stays held after the resolution"
    );
}

/// KR-REQ-13.12 (FU20): a sender that a stop took over removes no file of the upload. The host
/// refuses the begin for the size of the file, and the sender has read that result and has not yet
/// removed the entry and the copy when a cleanup stops the upload. The cleanup finds the entry and
/// the copy while it holds the upload `Stopping`; it then removes them itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_stopped_sender_removes_no_file_of_the_upload_a_cleanup_holds() {
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let paired = paired_of(&phone.companion).await;
    let key = kr_ipc::new_uuid();
    let bytes = vec![5_u8; 16];
    host_allows(&adopted, 1);
    let settling = testing::hold_at(key, Point::Settling);
    let waiting = testing::hold_at(key, Point::CancelWaiting);
    let stopped = testing::hold_at(key, Point::Stopped);
    let send = {
        let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    settling.until_passed(1).await;
    // The cleanup stops the upload, and waits for the sender, which is held with its result.
    desk.forgotten(paired.device_id);
    waiting.until_passed(1).await;
    settling.release();
    stopped.until_passed(1).await;
    let (entries, copies) = (entries_in(&folder(&phone)), copies_in(&folder(&phone)));
    let phase = desk.phase_for_test(key);
    stopped.release();
    assert_eq!(phase, Some("stopping"), "the cleanup holds the upload");
    assert_eq!(
        entries, 1,
        "the stopped sender left the entry to the cleanup"
    );
    assert_eq!(copies, 1, "the stopped sender left the copy to the cleanup");
    let answered = tokio::time::timeout(WATCHDOG, send)
        .await
        .expect("the send answers")
        .expect("the task ran");
    assert_eq!(
        answered.err().map(|error| error.message),
        Some(companion_tauri::open_transfers::CANCELLED.to_owned()),
        "the send of an upload that a cleanup ended is refused as cancelled, with no handle"
    );
    settled(&desk).await;
    assert_eq!(
        entries_in(&folder(&phone)),
        0,
        "the cleanup removed the entry"
    );
    assert_eq!(
        copies_in(&folder(&phone)),
        0,
        "the cleanup removed the copy"
    );
    adopted.stop().await;
}

/// KR-REQ-13.12 (FU21): a send whose upload a cleanup holds is answered after the cleanup's join, not
/// before: the send waits after its copy, the cleanup waits for it and starts nothing meanwhile, and
/// the send is refused when it goes on. The newest connection belongs to another account, so the
/// resolution that follows has nothing to start the upload on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_send_whose_upload_a_cleanup_holds_answers_its_own_refusal() {
    a_cleanup_whose_work_panics_waits_for_the_send(PanickingCleanup {
        after_copy: true,
        fault: None,
        other_account: true,
    })
    .await
    .finish()
    .await;
}

/// KR-REQ-13.12 (FU7): a panic in the desk's task of a send leaves no upload admitted with no
/// sender. The caller is answered, the copy is gone, and the key is free for a new send.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_panic_in_the_task_of_a_send_leaves_no_admitted_upload() {
    use testing::Fault;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let paired = paired_of(&phone.companion).await;
    let key = kr_ipc::new_uuid();
    let first_bytes = vec![5_u8; 16];
    let second_bytes = vec![6_u8; 16];
    let panics = testing::arm(key, Fault::PanicInSend);
    let first = request(
        &adopted,
        &first_bytes,
        Arc::new(Held::new(first_bytes.clone())),
        key,
    );
    let answered = tokio::time::timeout(WATCHDOG, desk.send(paired.clone(), first))
        .await
        .expect("the send answers");
    assert!(answered.is_err(), "the send that panicked has no outcome");
    drop(panics);
    desk.sends_idle().await;
    assert_eq!(
        testing::read_copy(&folder(&phone), key),
        None,
        "the panicked send left no copy"
    );
    assert!(
        desk.generation_for_test(key).is_none(),
        "the panicked send left no upload admitted"
    );
    let second = request(
        &adopted,
        &second_bytes,
        Arc::new(Held::new(second_bytes.clone())),
        key,
    );
    tokio::time::timeout(WATCHDOG, desk.send(paired, second))
        .await
        .expect("the second send answers")
        .expect("the key is free: the second upload publishes");
    adopted.stop().await;
}

/// KR-REQ-13.12 (FU1b): a send whose task panics after its copy is placed leaves the pair that the
/// cleanup holding its upload keeps: the cleanup waits for the task, the entry and the copy stand
/// until its work begins, and no sender starts for the upload that the cleanup kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_send_whose_task_panics_leaves_the_copy_a_kept_entry_names() {
    a_cleanup_whose_work_panics_waits_for_the_send(PanickingCleanup {
        after_copy: false,
        fault: Some(testing::Fault::PanicInSend),
        other_account: false,
    })
    .await
    .finish()
    .await;
}

/// KR-REQ-13.12 (FU3): an upload belongs to the desk from its admission. A send whose caller is
/// dropped while the copy of the content is kept still has its upload started.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_dropped_send_still_starts_the_upload_it_admitted() {
    use companion_tauri::open_transfers::OpenState;
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let paired = paired_of(&phone.companion).await;
    let who = paired.who();
    let key = kr_ipc::new_uuid();
    let bytes = vec![5_u8; 16];
    let after_copy = desk.hold_after_copy_for_test();
    let after = testing::hold_at(key, Point::AfterCopy);
    // The start is counted and never held.
    let started = testing::hold_at(key, Point::Started);
    started.release();
    let sending = {
        let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        let desk = Arc::clone(&desk);
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    after.until_passed(1).await;
    sending.abort();
    assert!(
        sending
            .await
            .expect_err("the call was dropped")
            .is_cancelled(),
        "the caller is gone"
    );
    after_copy.add_permits(1);
    tokio::time::timeout(WATCHDOG, desk.sends_idle())
        .await
        .expect("the desk's task of the send ends");
    assert_eq!(
        started.passed(),
        1,
        "the desk started the upload of the dropped send"
    );
    until("the upload is published", || {
        desk.open(&who)
            .iter()
            .any(|view| view.key == key.to_string() && view.state == OpenState::Published)
    })
    .await;
    adopted.stop().await;
}

/// KR-REQ-13.12 (R3k): a send on a connection that a newer pairing has passed is refused, and the
/// upload it admitted ends in the section that refused it: no upload is held and no copy is left.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_send_on_an_obsolete_connection_leaves_no_held_upload() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let old = paired_of(&phone.companion).await;
    let newer = newer_pairing(&old);
    publishes_for(&desk, &adopted, &newer, kr_ipc::new_uuid()).await;
    let key = kr_ipc::new_uuid();
    let bytes = vec![5_u8; 16];
    let told = desk
        .send(
            old,
            request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key),
        )
        .await
        .expect_err("a connection the newer pairing has passed is refused");
    assert_eq!(told.message, companion_tauri::open_transfers::CANCELLED);
    assert_eq!(desk.held_count_for_test(), 0, "no upload is held");
    assert_eq!(desk.phase_for_test(key), None);
    assert_eq!(copies_in(&folder(&phone)), 0, "no copy is left");
    adopted.stop().await;
}

/// KR-REQ-13.12 (R3f): the restart of an old pairing acts on none of its entries once a newer
/// pairing is known: an entry whose transfer the host does not know stays (the host's answer would
/// remove it).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_an_obsolete_pairings_restart_acts_on_none_of_its_entries() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let old = paired_of(&phone.companion).await;
    let newer = newer_pairing(&old);
    let key = kr_ipc::new_uuid();
    let bytes = vec![5_u8; 16];
    testing::keep(
        &folder(&phone),
        key,
        old.environment_id,
        old.device_id,
        None,
        net_support::on_the_host(&adopted.host),
        Some(kr_protocol::ids::TransferId::new(kr_ipc::new_uuid())),
        testing::Got::Begun,
        16,
        Held::new(bytes.clone()).digest(),
        testing::Where::Copy,
    );
    testing::keep_copy(&folder(&phone), key, &bytes);
    let scanning = testing::hold_awaited(old.device_id.get(), testing::Awaited::Scanning);
    desk.host_reached(old);
    arrived(&scanning, 1).await;
    // The newer pairing becomes known without a restart of its own, which would remove the entry.
    publishes_for(&desk, &adopted, &newer, kr_ipc::new_uuid()).await;
    scanning.release();
    settled(&desk).await;
    assert_eq!(
        entries_in(&folder(&phone)),
        2,
        "the old pairing's entry stays, with the newer pairing's published one"
    );
    adopted.stop().await;
}

/// KR-REQ-13.12 (R3f2): the restart of an old pairing has read an entry's content when a newer
/// pairing becomes known: the start is refused where it happens, the upload that was admitted
/// ends in that section, and nothing is resumed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_an_obsolete_pairings_restart_does_not_start_an_entry_after_its_content_read()
{
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let old_session = Arc::clone(&paired_of(companion).await.session);
    let (key, _first, _who) = left_paused(&adopted, &phone, &control, &bytes).await;
    let reading = testing::hold_at(key, Point::Reading);
    let started = testing::hold_at(key, Point::SenderStarting);
    // The phone reaches the host: the restart has read the entry's content and is held.
    control.stop_holding();
    control.release_all();
    let old = on_another_connection(companion, &old_session).await;
    reading.until_passed(1).await;
    let newer = newer_pairing(&old);
    publishes_for(&desk, &adopted, &newer, kr_ipc::new_uuid()).await;
    reading.release();
    settled(&desk).await;
    assert_eq!(
        desk.phase_for_test(key),
        None,
        "the start was refused and the admitted upload ended in the section that refused it"
    );
    assert_eq!(desk.resumed_on_for_test(key), None);
    started.release();
    adopted.stop().await;
}

/// KR-REQ-13.12 (X1): `forgotten` stops a sender that a restart started after its first look, before
/// its second loop removes the entry. The restart's `act_on` holds the key's turn and is held before
/// it starts the upload; `forgotten` takes its snapshot and waits for the turn; then the sender starts,
/// and the barrier stops and waits for it before the entry goes. The barrier is held, with the turn,
/// until the sender has run its first line: a sender that is stopped before it has run never ran, and
/// its entry may go at once (see X1b), so only a running sender shows that the barrier waits for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_forgotten_stops_a_sender_that_a_restart_started_before_its_second_loop() {
    use testing::{Awaited, Point};

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let bytes = pattern(5);
    let old = Arc::clone(&paired_of(companion).await.session);
    let (key, _first, _who) = left_paused(&adopted, &phone, &control, &bytes).await;
    let reading = testing::hold_at(key, Point::Reading);
    let started = testing::hold_at(key, Point::SenderStarting);
    let exited = testing::hold_at(key, Point::SenderExit);
    let before = testing::hold_awaited(key, Awaited::BeforeOwed);
    // The phone reaches the host: the restart reads the entry's content and is held with the turn.
    control.stop_holding();
    control.release_all();
    let newer = on_another_connection(companion, &old).await;
    reading.until_passed(1).await;
    let desk = desk_of(companion);
    let wanted = testing::hold_at(key, Point::TurnWanted);
    let waiting = testing::hold_at(key, Point::CancelWaiting);
    desk.forgotten(newer.device_id);
    wanted.until_passed(1).await;
    reading.release();
    // The restart starts the upload and lets the turn go. The barrier takes it and waits at the gate
    // until the sender is held at its first line, and then stops it.
    started.until_passed(1).await;
    before.release();
    // The barrier stops the sender and waits for it, or, with no barrier, `forgotten` has finished and
    // removed the entry.
    tokio::select! {
        () = waiting.until_passed(1) => {}
        () = desk.idle() => {}
    }
    assert_eq!(
        entries_in(&folder(&phone)),
        1,
        "the entry is not removed while its sender runs"
    );
    assert_eq!(desk.held_count_for_test(), 1);
    started.release();
    exited.until_passed(1).await;
    tokio::time::timeout(WATCHDOG, desk.idle())
        .await
        .expect("the desk's own tasks end");
    assert_eq!(desk.held_count_for_test(), 0, "no upload is held");
    assert_eq!(entries_in(&folder(&phone)), 0, "the entry is gone");
    adopted.stop().await;
}

/// KR-REQ-13.12 (X1b): `forgotten` removes the entry of a sender that was stopped before it ran its
/// first line. Such a sender never ran: it sends nothing (the upload had begun in the first process
/// and is only resumed here), no sender is left to wait for, and the entry goes in the barrier's
/// turn. The sender's task is held before its first line until the barrier has stopped it. The case
/// shows that the restart made the sender (the start is observed, with a hold released in advance)
/// and that the barrier found it and waited for it (the barrier's wait is observed, with a hold
/// that blocks nothing). Then the held task is let go: a barrier that did not stop it would let it
/// run its first line, and the case reads that.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_forgotten_removes_the_entry_of_a_sender_stopped_before_its_first_line() {
    use testing::{Awaited, Point};

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let bytes = pattern(5);
    let old = Arc::clone(&paired_of(companion).await.session);
    let (key, _first, _who) = left_paused(&adopted, &phone, &control, &bytes).await;
    let reading = testing::hold_at(key, Point::Reading);
    let started = testing::hold_at(key, Point::SenderStarting);
    let made = testing::hold_at(key, Point::Started);
    made.release();
    let waiting = testing::hold_at(key, Point::CancelWaiting);
    let unrun = testing::hold_awaited(key, Awaited::BeforeSender);
    control.stop_holding();
    control.release_all();
    let newer = on_another_connection(companion, &old).await;
    reading.until_passed(1).await;
    let desk = desk_of(companion);
    let wanted = testing::hold_at(key, Point::TurnWanted);
    desk.forgotten(newer.device_id);
    wanted.until_passed(1).await;
    // The restart starts the upload and lets the turn go; the barrier stops the sender that has not
    // run, and notes that it waits for it, or, with no sender found, `forgotten` has finished.
    reading.release();
    tokio::select! {
        () = waiting.until_passed(1) => {}
        () = desk.idle() => {}
    }
    // The barrier aborts the sender before it notes its wait, so a task it stopped is gone when the
    // hold is let go, and only a task it left alone goes on to its first line.
    unrun.release();
    tokio::time::timeout(WATCHDOG, async {
        tokio::select! {
            () = desk.idle() => {}
            () = started.until_passed(1) => {}
        }
    })
    .await
    .expect("the desk's own tasks end, or a sender runs its first line");
    assert_eq!(made.passed(), 1, "the restart started a sender");
    assert_eq!(
        waiting.passed(),
        1,
        "the barrier found the sender and waited for it"
    );
    assert_eq!(
        started.passed(),
        0,
        "the stopped sender never ran its first line"
    );
    assert_eq!(
        entries_in(&folder(&phone)),
        0,
        "the entry goes: its sender never ran"
    );
    assert_eq!(desk.held_count_for_test(), 0, "no upload is held");
    adopted.stop().await;
}

/// KR-REQ-13.12 (X2): a restart removes another principal's entry only in the entry's turn. A holder
/// keeps the turn; the restart asks for it and the entry stays; it goes once the turn is let go.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_restarts_removal_of_another_principals_entry_waits_for_the_turn() {
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let paired = paired_of(companion).await;
    let key = kr_ipc::new_uuid();
    let bytes = vec![5_u8; 16];
    testing::keep(
        &folder(&phone),
        key,
        paired.environment_id,
        kr_protocol::ids::DeviceId::new(kr_ipc::new_uuid()),
        None,
        net_support::on_the_host(&adopted.host),
        None,
        testing::Got::Beginning,
        16,
        Held::new(bytes.clone()).digest(),
        testing::Where::Copy,
    );
    testing::keep_copy(&folder(&phone), key, &bytes);
    let desk = desk_of(companion);
    let turn = desk.hold_turn_for_test(key).await;
    let wanted = testing::hold_at(key, Point::TurnWanted);
    let restarting = {
        let desk = Arc::clone(&desk);
        tokio::spawn(async move { desk.restart(paired).await })
    };
    // The restart asks for the turn, or, with no turn asked for, it finishes.
    tokio::select! {
        () = wanted.until_passed(1) => {}
        () = async {
            while !restarting.is_finished() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        } => {}
    }
    assert_eq!(
        entries_in(&folder(&phone)),
        1,
        "the entry stays while another operation holds its turn"
    );
    assert!(!restarting.is_finished());
    drop(turn);
    tokio::time::timeout(WATCHDOG, restarting)
        .await
        .expect("the restart ends once the turn is let go")
        .expect("the task ran");
    assert_eq!(entries_in(&folder(&phone)), 0, "the entry goes in its turn");
    adopted.stop().await;
}

/// How many draft creations and discards the client's book still holds as unresolved on `session`.
async fn draft_actions_in_the_book(session: &kr_client::Session) -> usize {
    use kr_protocol::method::Method;

    session
        .submitted_actions()
        .await
        .iter()
        .filter(|action| matches!(action.method, Method::DraftCreate | Method::DraftDiscard))
        .count()
}

/// KR-REQ-23.41: a draft creation or discard the host has answered leaves the client's book of
/// unresolved actions, whether it was answered at once or from the host's record after a lost answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_an_answered_draft_action_leaves_the_clients_book() {
    use kr_protocol::ids::ActionId;
    use kr_protocol::method::Method;
    use kr_protocol::transfer::{DraftCreateParams, DraftDiscardParams};

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let session = adopted.workers[0].session_id;
    clear_screen(companion, session);
    let target = net_support::on_the_session(&adopted.host, session);
    let drafts = companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_drafts();
    let end = |shown: Value| {
        companion
            .call("draft_end", remove_shown(session, &shown))
            .expect("the draft ends")
    };

    // A creation and a discard answered at once.
    bind(companion, session, &handed(companion)).expect("the draft is made");
    let connection = paired_of(companion).await.session;
    assert_eq!(draft_actions_in_the_book(&connection).await, 0, "creation");
    end(kept(companion, session).await);
    assert_eq!(draft_actions_in_the_book(&connection).await, 0, "discard");

    // A creation whose answer was lost, answered from the host's record on the next connection.
    let paired = paired_of(companion).await;
    let composed = paired
        .session
        .compose(
            Method::DraftCreate,
            ActionId::new(kr_ipc::new_uuid()),
            target.clone(),
            None,
            &json!({}),
            &DraftCreateParams {
                environment_id: adopted.host.environment_id,
                device_id: Nullable::null(),
                session_id: Nullable::some(session),
                application_instance_id: Nullable::null(),
                text: String::new(),
            },
            kr_protocol::scalars::DurationMs::new(60_000),
        )
        .await
        .expect("composed");
    paired
        .session
        .send(&composed)
        .await
        .expect("the host made the draft");
    drafts.keep_create_for_test(&paired, session, &target, &composed);
    let old = Arc::clone(&paired.session);
    old.transport().close();
    let next = on_another_connection(companion, &old).await;
    connected(companion).await;
    let made = bind(companion, session, &handed(companion)).expect("the host's record answers");
    assert_eq!(
        draft_actions_in_the_book(&next.session).await,
        0,
        "the repeated creation"
    );

    // A discard whose answer was lost, answered from the host's record on the next connection.
    let draft_id: kr_protocol::ids::DraftId =
        serde_json::from_value(made["value"]["draftId"].clone()).expect("a draft id");
    let revision: kr_protocol::ids::DraftRevision =
        serde_json::from_value(made["value"]["revision"].clone()).expect("a revision");
    let discard = next
        .session
        .compose(
            Method::DraftDiscard,
            ActionId::new(kr_ipc::new_uuid()),
            target.clone(),
            None,
            &json!({}),
            &DraftDiscardParams {
                draft_id,
                expected_transfer_ids: Some(kept_transfer_order(&kept(companion, session).await)),
                expected_revision: Some(revision),
            },
            kr_protocol::scalars::DurationMs::new(60_000),
        )
        .await
        .expect("composed");
    next.session
        .send(&discard)
        .await
        .expect("the host ended the draft");
    drafts.keep_discard_for_test(&next, session, &target, draft_id, revision, &discard);
    let old = Arc::clone(&next.session);
    old.transport().close();
    let last = on_another_connection(companion, &old).await;
    connected(companion).await;
    end(kept(companion, session).await);
    assert_eq!(
        draft_actions_in_the_book(&last.session).await,
        0,
        "the repeated discard"
    );
    adopted.stop().await;
}

fn drafts_in(folder: &Path) -> usize {
    std::fs::read_dir(folder)
        .map(|listing| {
            listing
                .flatten()
                .filter(|item| item.path().extension().is_some_and(|ext| ext == "draft"))
                .count()
        })
        .unwrap_or(0)
}

/// How many entries, copies and drafts the folder holds, in that order: a failure that names the
/// kind that stayed.
fn kinds_in(folder: &Path) -> (usize, usize, usize) {
    (entries_in(folder), copies_in(folder), drafts_in(folder))
}

/// Waits until the draft sweep that the reach of `first`'s connection started has ended. The
/// reach starts it in a task of its own after the connection is announced, so when a case first
/// holds the connection the sweep may not have begun, or may still be reading the host's
/// sessions. A case that holds a draft sweep, or counts what a sweep leaves, waits for this first
/// and before it makes a fixture, so that the only sweeps at work after it are the ones it means.
/// The wait covers the sweep of the connection `first` names. It does not cover a later
/// connection that the phone makes, and it is no barrier for a sweep that a case calls itself.
async fn first_sweep_ended(first: &Paired) {
    tokio::time::timeout(
        WATCHDOG,
        testing::until_swept(first.device_id.get(), first.link),
    )
    .await
    .expect("the draft sweep of the first reach ends");
}

/// KR-REQ-13.12, KR-REQ-23.41: an account replacement, end to end. When the host is reached as the
/// device is now, an upload still sent as the earlier principal is stopped with its copy, and an
/// entry, a copy and a draft that a process of the earlier principal left when it stopped before it
/// saw the change are dropped. Nothing of the earlier principal is resumed or read from the host.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_reach_as_another_principal_stops_what_it_sent_and_drops_what_it_left() {
    use kr_protocol::method::Method;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let paired = paired_of(companion).await;
    first_sweep_ended(&paired).await;
    let session = adopted.workers[0].session_id;
    let earlier = Paired {
        device_id: kr_protocol::ids::DeviceId::new(kr_ipc::new_uuid()),
        ..paired.clone()
    };

    // An upload that is still sent as the earlier principal, held in its content. The stop of a
    // sender waits for the sender to end, and a read of the content cannot be interrupted, so the
    // content is let go once the desk has asked the sender to stop, and not before.
    let bytes = pattern(5);
    let (content, gate, _release) = gated(&bytes);
    let upload_key = kr_ipc::new_uuid();
    let stop_asked = testing::hold_at(upload_key, testing::Point::CancelWaiting);
    let reached = testing::hold_at(paired.device_id.get(), testing::Point::HostReached);
    let running = {
        let sent = request(&adopted, &bytes, content, upload_key);
        let (desk, earlier) = (Arc::clone(&desk), earlier.clone());
        tokio::spawn(async move { desk.send(earlier, sent).await })
    };
    gate.reached().await;
    // What a process of the earlier principal left: an upload entry with its copy, and a draft.
    let left = vec![9_u8; 16];
    let key = kr_ipc::new_uuid();
    testing::keep(
        &folder(&phone),
        key,
        earlier.environment_id,
        earlier.device_id,
        None,
        net_support::on_the_host(&adopted.host),
        Some(kr_protocol::ids::TransferId::new(kr_ipc::new_uuid())),
        testing::Got::Begun,
        16,
        Held::new(left.clone()).digest(),
        testing::Where::Copy,
    );
    testing::keep_copy(&folder(&phone), key, &left);
    companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_drafts()
        .keep_for_test(
            &earlier,
            session,
            &net_support::on_the_session(&adopted.host, session),
            Some(kr_protocol::ids::DraftId::new(kr_ipc::new_uuid())),
            Some(kr_protocol::ids::DraftRevision::new(1)),
        );
    assert_eq!(entries_in(&folder(&phone)), 2);
    assert_eq!(copies_in(&folder(&phone)), 2);
    assert_eq!(drafts_in(&folder(&phone)), 1);
    let status_reads = control.sent(Method::UploadStatus);

    // The draft sweep of the reach is not a task of the desk: the desk's idle does not cover it, and
    // it starts with a read of the host's sessions. It is held before it reads the folder, so that
    // the draft is dropped after the desk's work has ended, the order the case must wait for. The
    // sweep of the first connection ended before the fixtures were made, and the end of the sweep
    // that this case waits for is told by the connection that started it.
    let sweeping = testing::hold_awaited(paired.device_id.get(), testing::Awaited::Sweeping);

    // The host is reached again, as the device is now.
    let old = Arc::clone(&paired.session);
    old.transport().close();
    let reach = on_another_connection(companion, &old).await;
    connected(companion).await;
    // The reach has registered what it starts. The sender is held in its content: the content is let
    // go once the stop was asked, or, when no stop is ever asked, once what the reach started is
    // over; the case reads what is left only after the work of the desk has ended.
    tokio::time::timeout(WATCHDOG, reached.until_passed(1))
        .await
        .expect("the host is reached");
    tokio::select! {
        () = stop_asked.until_passed(1) => {}
        () = desk.idle() => {}
    }
    gate.release();
    desk.idle().await;
    // The desk's work has ended, and the entries and copies are dropped by it. This is the point at
    // which the case counted them before it waited for the draft sweep, and the wait below comes
    // after it, so the desk's removal is not left to the sweep's end.
    assert_eq!(
        (entries_in(&folder(&phone)), copies_in(&folder(&phone))),
        (0, 0),
        "the desk dropped every entry and copy of the earlier principal by the time it was idle; kept (entries, copies)"
    );
    // The draft goes in the reach's draft sweep, which is let go now, before or after it came to
    // the hold, and waited for by the connection that started it. A failure says which of two
    // things it is: the sweep did not end within the bound, or it ended and something was still
    // kept, and then whether its read of the host's sessions had failed. The sweep's end says that
    // it ended, not that it removed anything, so the folder is read after it.
    sweeping.release();
    let kept = || kinds_in(&folder(&phone));
    let Ok(read_failed) = tokio::time::timeout(
        WATCHDOG,
        testing::until_swept(paired.device_id.get(), reach.link),
    )
    .await
    else {
        panic!(
            "SWEEP-LATE: the draft sweep of the reach did not end within the bound; kept (entries, copies, drafts): {:?}",
            kept()
        );
    };
    assert_eq!(
        kept(),
        (0, 0, 0),
        "SWEEP-ENDED-NOT-EMPTY read_failed={read_failed}: the draft sweep of the reach ended and every entry, copy and draft of the earlier principal is to be dropped; kept (entries, copies, drafts)"
    );
    let stopped = tokio::time::timeout(WATCHDOG, running)
        .await
        .expect("the upload of the earlier principal ends")
        .expect("the task ran")
        .expect_err("an upload of another principal is not sent on");
    assert_eq!(stopped.message, companion_tauri::open_transfers::CANCELLED);
    assert_eq!(
        control.sent(Method::UploadStatus),
        status_reads,
        "nothing of the earlier principal is read from the host or resumed"
    );
    adopted.stop().await;
}

/// KR-REQ-13.12, KR-REQ-23.41: the draft sweep of a reach ends, and says so, when it cannot read the
/// host's sessions. It removes nothing then, so a draft of the earlier principal is still kept, and
/// what a case that waits for the sweep reads names it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_draft_sweep_that_cannot_read_the_hosts_sessions_ends_and_leaves_the_draft()
{
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let paired = paired_of(companion).await;
    first_sweep_ended(&paired).await;
    let session = adopted.workers[0].session_id;
    let earlier = Paired {
        device_id: kr_protocol::ids::DeviceId::new(kr_ipc::new_uuid()),
        ..paired.clone()
    };
    // A sweep that the phone's own reconnection starts waits before it reads the folder, so that it
    // removes nothing while the case reads.
    let sweeping = testing::hold_awaited(paired.device_id.get(), testing::Awaited::Sweeping);
    let drafts = companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_drafts();
    drafts.keep_for_test(
        &earlier,
        session,
        &net_support::on_the_session(&adopted.host, session),
        Some(kr_protocol::ids::DraftId::new(kr_ipc::new_uuid())),
        Some(kr_protocol::ids::DraftRevision::new(1)),
    );
    assert_eq!(kinds_in(&folder(&phone)), (0, 0, 1));
    // The reach is on a connection that has ended: the host's sessions cannot be read. Its link is
    // a number that no connection of this phone has, so that its sweep is told from the sweeps that
    // the phone's own reconnection starts.
    let ended = Arc::clone(&paired.session);
    ended.transport().close();
    let on_ended = Paired {
        session: ended,
        link: u64::MAX,
        ..paired.clone()
    };
    // The call is bounded: a sweep that reached the folder would meet this case's own hold for the
    // device and wait for it, and the case must then fail at the bound and not wait on the harness.
    tokio::time::timeout(
        WATCHDOG,
        drafts.sweep_after_reach(on_ended, &pairing_in_force),
    )
    .await
    .expect("the draft sweep that cannot read the host's sessions returns");
    let read_failed = tokio::time::timeout(
        WATCHDOG,
        testing::until_swept(paired.device_id.get(), u64::MAX),
    )
    .await
    .expect("the draft sweep that cannot read the host's sessions ends");
    assert!(
        read_failed,
        "the sweep's exit is the failed read of the host's sessions; kept (entries, copies, drafts): {:?}",
        kinds_in(&folder(&phone))
    );
    assert_eq!(
        kinds_in(&folder(&phone)),
        (0, 0, 1),
        "a sweep that cannot read the host's sessions removes nothing: the draft is still kept, kept (entries, copies, drafts)"
    );
    sweeping.release();
    adopted.stop().await;
}

/// What an account left on a paired host: a published upload, an entry of an upload the host never
/// answered, a draft, and an upload still held by the desk and paused. All of it is the account's.
struct Left {
    handle: kr_protocol::transfer::AttachmentHandle,
    live_key: Uuid,
    entry_key: Uuid,
    /// The connection that replaced the one the account's upload was sent on.
    newer: Paired,
}

/// Leaves the work of `earlier` on the host and then replaces the connection, so that an account that
/// signed in since finds it on a connection of its own.
async fn left_by(adopted: &Adopted, phone: &Phone, desk: &Arc<Desk>, earlier: &Paired) -> Left {
    let companion = &phone.companion;
    let session = adopted.workers[0].session_id;
    // A published upload whose entry is kept until it is bound.
    let published = pattern(3);
    let handle = desk
        .send(
            earlier.clone(),
            request(
                adopted,
                &published,
                Arc::new(Held::new(published.clone())),
                kr_ipc::new_uuid(),
            ),
        )
        .await
        .expect("the upload is published");
    // An entry for an upload the host never answered, with its copy.
    let left = vec![9_u8; 16];
    let entry_key = kr_ipc::new_uuid();
    testing::keep(
        &folder(phone),
        entry_key,
        earlier.environment_id,
        earlier.device_id,
        earlier.account,
        net_support::on_the_host(&adopted.host),
        Some(kr_protocol::ids::TransferId::new(kr_ipc::new_uuid())),
        testing::Got::Begun,
        16,
        Held::new(left.clone()).digest(),
        testing::Where::Copy,
    );
    testing::keep_copy(&folder(phone), entry_key, &left);
    // A draft.
    companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_drafts()
        .keep_for_test(
            earlier,
            session,
            &net_support::on_the_session(&adopted.host, session),
            Some(kr_protocol::ids::DraftId::new(kr_ipc::new_uuid())),
            Some(kr_protocol::ids::DraftRevision::new(1)),
        );
    // An upload still sent when its connection ends and another comes up: it is paused, because the
    // connection that came up is not its account's.
    let bytes = pattern(5);
    let (content, gate, _release) = gated(&bytes);
    let live_key = kr_ipc::new_uuid();
    let exit = testing::hold_at(live_key, testing::Point::SenderExit);
    let sending = {
        let sent = request(adopted, &bytes, content, live_key);
        let (desk, earlier) = (Arc::clone(desk), earlier.clone());
        tokio::spawn(async move { desk.send(earlier, sent).await })
    };
    gate.reached().await;
    earlier.session.transport().close();
    let newer = on_another_connection(companion, &earlier.session).await;
    until("the desk is told of the new connection", || {
        desk.holds_newest_for_test(&newer)
    })
    .await;
    gate.release();
    // The sender ends however the reach treated it: it settles the upload as paused, or a reach
    // that stopped it drops the upload. What became of the upload is the case's to assert, once what
    // the desk started for itself is over.
    tokio::time::timeout(WATCHDOG, exit.until_passed(1))
        .await
        .expect("the sender of the upload ends");
    desk.idle().await;
    // The upload is paused while another account's connection is the newest: its command is told
    // that the file is kept for its account.
    let told = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the command is answered")
        .expect("the task ran")
        .expect_err("the command is told that the file is kept");
    assert_eq!(
        told.message,
        companion_tauri::open_transfers::KEPT_FOR_ITS_ACCOUNT
    );
    Left {
        handle,
        live_key,
        entry_key,
        newer,
    }
}

/// KR-REQ-13.12, KR-REQ-23.41: what one account left on a paired host is neither shown to nor acted
/// on for another account. The host sees one principal whoever is signed in, so the application tells
/// the accounts apart, and every desk and drafts operation acts on the account of the connection it
/// is given: the other account's uploads, copies and drafts stay on disk, hidden, and no call is made
/// to the host for them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_another_accounts_entries_are_neither_shown_nor_acted_on() {
    use kr_client::services::AccountMark;
    use kr_protocol::method::Method;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let paired = paired_of(companion).await;
    let session = adopted.workers[0].session_id;
    let earlier = Paired {
        account: Some(AccountMark::from_bytes([1; 32])),
        ..paired.clone()
    };
    let left = left_by(&adopted, &phone, &desk, &earlier).await;
    let now = Paired {
        account: Some(AccountMark::from_bytes([2; 32])),
        ..left.newer.clone()
    };
    let drafts = companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_drafts();
    let held = |when: &str| {
        let (entries, copies, kept) = (
            entries_in(&folder(&phone)),
            copies_in(&folder(&phone)),
            drafts_in(&folder(&phone)),
        );
        assert_eq!(
            (entries, copies, kept),
            (3, 2, 1),
            "{when}: the published entry, the hidden entry and the paused upload's entry, their two copies and the draft are all kept"
        );
    };
    assert!(
        desk.open(&earlier.who())
            .iter()
            .any(|view| view.state == companion_tauri::open_transfers::OpenState::Paused),
        "the earlier account's upload is paused: a reach of another account does not stop it"
    );
    held("before");
    let reads = control.sent(Method::UploadStatus);
    let begins = control.sent(Method::UploadBegin);

    // Nothing of the earlier account is shown to the new one, nor to a sign-in with no account.
    assert!(desk.open(&now.who()).is_empty(), "no upload is shown");
    assert!(
        desk.open(&left.newer.who()).is_empty(),
        "an organisation host with no account signed in shows nothing"
    );
    assert!(
        !drafts.kept(&now, session).expect("the draft is read").made,
        "no draft is read"
    );
    // A cancel finds no upload and records no key, for a held upload and for a kept entry.
    for key in [left.live_key, left.entry_key] {
        let refused = desk
            .cancel(now.who(), Some(now.clone()), key)
            .await
            .expect_err("no upload of the new account has that key");
        assert_eq!(
            refused.message,
            companion_tauri::open_transfers::NO_OPEN_UPLOAD
        );
        assert!(!desk.is_cancelled(key), "the key is not recorded");
    }
    // The host is reached under the new account, and the entries are read again.
    desk.host_reached(now.clone());
    desk.idle().await;
    desk.restart(now.clone()).await;
    drafts
        .sweep_after_reach(now.clone(), &pairing_in_force)
        .await;
    // The upload's handle is bound to a draft by the new account: the earlier account's entry stays.
    desk.bound(&now.who(), left.handle.transfer_id).await;
    held("after");
    assert_eq!(
        control.sent(Method::UploadStatus),
        reads,
        "nothing of the earlier account is read from the host"
    );
    assert_eq!(control.sent(Method::UploadBegin), begins);
    assert_eq!(
        desk.phase_for_test(left.live_key),
        Some("paused"),
        "the paused upload was not ended"
    );
    assert!(
        drafts
            .kept(&earlier, session)
            .expect("the draft is read")
            .made,
        "the earlier account's draft is still its own"
    );
    adopted.stop().await;
}

/// KR-REQ-13.12, KR-REQ-23.41: an account that signs in again finds what it left: the upload that was
/// paused goes on and is published, and the draft is read again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_an_account_sees_its_own_entries_and_drafts_again_when_it_signs_in_again() {
    use kr_client::services::AccountMark;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let paired = paired_of(companion).await;
    let session = adopted.workers[0].session_id;
    let earlier = Paired {
        account: Some(AccountMark::from_bytes([1; 32])),
        ..paired.clone()
    };
    let left = left_by(&adopted, &phone, &desk, &earlier).await;
    let now = Paired {
        account: Some(AccountMark::from_bytes([2; 32])),
        ..left.newer.clone()
    };
    let drafts = companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_drafts();
    assert!(
        desk.open(&earlier.who())
            .iter()
            .any(|view| view.state == companion_tauri::open_transfers::OpenState::Paused),
        "the earlier account's upload is paused: a reach of another account does not stop it"
    );
    // The other account reaches the host: nothing of the earlier account moves.
    desk.host_reached(now.clone());
    drafts
        .sweep_after_reach(now.clone(), &pairing_in_force)
        .await;
    desk.idle().await;
    assert_eq!(desk.phase_for_test(left.live_key), Some("paused"));

    // The earlier account reaches the host again: its upload goes on and is published, and its
    // draft is read again.
    let again = Paired {
        account: earlier.account,
        ..left.newer.clone()
    };
    desk.host_reached(again.clone());
    until(
        "the upload goes on when its account reaches the host",
        || desk.phase_for_test(left.live_key).is_none(),
    )
    .await;
    assert!(
        drafts
            .kept(&again, session)
            .expect("the draft is read")
            .made,
        "the draft is read again"
    );
    assert!(
        published_with_a_handle(&desk, &again.who(), left.live_key, pattern(5).len()),
        "the resumed upload's own entry is published, with the handle of the file's length"
    );
    assert!(
        desk.open(&again.who())
            .iter()
            .any(|view| view.handle.as_ref() == Some(&left.handle)),
        "the upload that was published before is shown again"
    );
    adopted.stop().await;
}

/// KR-REQ-13.12: an upload whose connection ended while another account's connection came up goes on
/// for no connection but its own account's: the sender that sees the end settles as paused, and the
/// connection that came up first is not used for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_send_is_not_resumed_on_a_connection_of_another_account() {
    use kr_client::services::AccountMark;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let paired = paired_of(companion).await;
    let earlier = Paired {
        account: Some(AccountMark::from_bytes([1; 32])),
        ..paired.clone()
    };
    let bytes = pattern(5);
    let (content, gate, _release) = gated(&bytes);
    let key = kr_ipc::new_uuid();
    let settled = testing::hold_at(key, testing::Point::SenderSettled);
    let sending = {
        let sent = request(&adopted, &bytes, content, key);
        let (desk, earlier) = (Arc::clone(&desk), earlier.clone());
        tokio::spawn(async move { desk.send(earlier, sent).await })
    };
    gate.reached().await;
    // The connection ends, and the phone makes another that is not the account's, while the content
    // still holds the driver.
    earlier.session.transport().close();
    let newer = on_another_connection(companion, &earlier.session).await;
    until("the desk is told of the new connection", || {
        desk.holds_newest_for_test(&newer)
    })
    .await;
    let chunks = control.sent(kr_protocol::method::Method::UploadChunk);
    gate.release();
    // The sender that sees the end settles, and what it handed on is decided; only then is the
    // desk's record read.
    tokio::time::timeout(WATCHDOG, settled.until_passed(1))
        .await
        .expect("the sender on the ended connection settles");
    desk.idle().await;
    assert_eq!(
        desk.resumed_on_for_test(key),
        None,
        "no resume used the connection of another account"
    );
    assert_eq!(
        desk.phase_for_test(key),
        Some("paused"),
        "the upload waits for a connection of its own account"
    );
    // The command is told that the file is kept for its account; the upload is not sent on the other
    // account's connection, and it is not cancelled.
    let told = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the command is answered")
        .expect("the task ran")
        .expect_err("the command is told that the file is kept");
    assert_eq!(
        told.message,
        companion_tauri::open_transfers::KEPT_FOR_ITS_ACCOUNT
    );
    assert_eq!(desk.phase_for_test(key), Some("paused"), "still held");
    assert_eq!(
        control.sent(kr_protocol::method::Method::UploadChunk),
        chunks,
        "the host was sent no more of the upload"
    );

    // Its own account's connection takes it up, and the host publishes the file.
    desk.host_reached(Paired {
        account: earlier.account,
        ..newer
    });
    until("the upload is published", || {
        desk.phase_for_test(key).is_none()
    })
    .await;
    assert_eq!(
        control.sent(kr_protocol::method::Method::UploadFinish),
        1,
        "the host was asked to publish the file once"
    );
    assert!(
        published_with_a_handle(&desk, &earlier.who(), key, bytes.len()),
        "the upload's own entry is published, with the handle of the file's length"
    );
    adopted.stop().await;
}

/// KR-REQ-13.12: an upload whose command was answered as kept stays paused through the reach of
/// another account, and the reach of its own account resumes it and the host publishes the file.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_reach_of_another_account_leaves_the_answered_upload_paused_and_its_own_resumes_it()
 {
    use kr_client::services::AccountMark;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let paired = paired_of(companion).await;
    let earlier = Paired {
        account: Some(AccountMark::from_bytes([1; 32])),
        ..paired.clone()
    };
    let bytes = pattern(5);
    let (content, gate, _release) = gated(&bytes);
    let in_memory = Arc::downgrade(&content);
    let key = kr_ipc::new_uuid();
    let sending = {
        let sent = request(&adopted, &bytes, content, key);
        let (desk, earlier) = (Arc::clone(&desk), earlier.clone());
        tokio::spawn(async move { desk.send(earlier, sent).await })
    };
    gate.reached().await;
    // The connection ends and the phone makes another that is not the account's.
    earlier.session.transport().close();
    let newer = on_another_connection(companion, &earlier.session).await;
    until("the desk is told of the new connection", || {
        desk.holds_newest_for_test(&newer)
    })
    .await;
    gate.release();
    let told = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the command is answered")
        .expect("the task ran")
        .expect_err("the command is told that the file is kept");
    assert_eq!(
        told.message,
        companion_tauri::open_transfers::KEPT_FOR_ITS_ACCOUNT
    );
    desk.idle().await;
    assert_eq!(desk.phase_for_test(key), Some("paused"));
    assert!(
        in_memory.upgrade().is_none(),
        "the answer let go of the file's bytes in memory"
    );
    let chunks = control.sent(kr_protocol::method::Method::UploadChunk);

    // Another account reaches the host: the upload stays paused and nothing more is sent.
    desk.host_reached(on_account(&newer, 2, 100));
    desk.idle().await;
    assert_eq!(desk.phase_for_test(key), Some("paused"));
    assert_eq!(
        control.sent(kr_protocol::method::Method::UploadChunk),
        chunks
    );

    // The upload's own account reaches the host again: the upload goes on and is published.
    desk.host_reached(on_account(&newer, 1, 200));
    until("the upload is published", || {
        desk.phase_for_test(key).is_none()
    })
    .await;
    assert_eq!(control.sent(kr_protocol::method::Method::UploadFinish), 1);
    assert!(
        published_with_a_handle(&desk, &earlier.who(), key, bytes.len()),
        "the upload's own entry is published, with the handle of the file's length"
    );
    adopted.stop().await;
}

/// KR-REQ-13.12: a cleanup that comes while a send's copy is on its way waits for the send's task,
/// so no resolution meets the upload before the send's own start: the cleanup holds the upload
/// stopping and releases nothing, whatever account is the newest. When the send has made its start,
/// the cleanup of a forgotten pairing ends the upload, and the command is answered as cancelled.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_cleanup_waits_for_the_send_and_releases_nothing_before_its_own_start() {
    use kr_client::services::AccountMark;
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let paired = paired_of(&phone.companion).await;
    let own = Paired {
        account: Some(AccountMark::from_bytes([1; 32])),
        ..paired.clone()
    };
    let key = kr_ipc::new_uuid();
    let bytes = pattern(5);
    let content = Arc::new(Held::new(bytes.clone()));
    let in_memory = Arc::downgrade(&content);
    let gate = desk.hold_after_copy_for_test();
    let after = testing::hold_at(key, Point::AfterCopy);
    let waited = testing::hold_at(key, Point::PlacingWaited);
    let send = {
        let sent = request(&adopted, &bytes, content, key);
        let (desk, own) = (Arc::clone(&desk), own.clone());
        tokio::spawn(async move { desk.send(own, sent).await })
    };
    after.until_passed(1).await;
    assert_eq!(
        testing::read_copy(&folder(&phone), key),
        Some(bytes.clone()),
        "the send placed its copy"
    );
    // Another account reached the host after the send's connection, and the pairing is forgotten:
    // the cleanup waits for the send's task, which is held before its own start.
    desk.host_reached(on_account(&paired, 2, 100));
    desk.forgotten(paired.device_id);
    waited.until_passed(1).await;
    assert_eq!(
        desk.phase_for_test(key),
        Some("stopping"),
        "the cleanup holds the upload stopping, and no resolution met it before the send's own start"
    );
    assert!(
        in_memory.upgrade().is_some(),
        "the upload's bytes are not released before the send's own start"
    );
    gate.add_permits(1);
    let told = tokio::time::timeout(WATCHDOG, send)
        .await
        .expect("the command is answered")
        .expect("the task ran")
        .expect_err("the command is told that the file was cancelled");
    assert_eq!(told.message, companion_tauri::open_transfers::CANCELLED);
    settled(&desk).await;
    assert_eq!(desk.phase_for_test(key), None, "the upload is ended");
    assert_eq!(
        control.sent(kr_protocol::method::Method::UploadFinish),
        0,
        "nothing was published"
    );
    adopted.stop().await;
}

/// Lets the threads held at a point go on when the case ends, so that a case that fails first leaves
/// no thread held.
struct LetsGo(Arc<testing::Hold>);

impl Drop for LetsGo {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// KR-REQ-13.12: a cancel by another account of an upload whose sender has not yet kept its entry
/// marks nothing: the upload is not recorded as cancelled, the cancel is answered as for an upload
/// the account does not have, and the upload goes on and is published.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_cancel_by_another_account_before_the_entry_is_kept_marks_nothing() {
    use kr_client::services::AccountMark;
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let paired = paired_of(&phone.companion).await;
    let earlier = Paired {
        account: Some(AccountMark::from_bytes([1; 32])),
        ..paired.clone()
    };
    let now = Paired {
        account: Some(AccountMark::from_bytes([2; 32])),
        ..paired
    };
    let key = kr_ipc::new_uuid();
    let first_line = testing::hold_at(key, Point::SenderStarting);
    let _letting_go = LetsGo(Arc::clone(&first_line));
    let bytes = pattern(3);
    // A file kept by its path has no entry before its sender's first write (the entry of a send that
    // keeps a copy is written before the copy is named): a cancel of another account then reaches
    // the check of the held upload's owner and not the check of the entry's.
    let sending = {
        let mut sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        sent.keeping = Keeping::Path(PathBuf::from("a-file-that-this-case-never-reads"));
        let (desk, earlier) = (Arc::clone(&desk), earlier.clone());
        tokio::spawn(async move { desk.send(earlier, sent).await })
    };
    until("the sender is at its first line", || {
        first_line.passed() >= 1
    })
    .await;
    assert_eq!(
        entries_in(&folder(&phone)),
        0,
        "the sender has not yet kept an entry"
    );

    let cancelling = {
        let desk = Arc::clone(&desk);
        let who = now.who();
        tokio::spawn(async move { desk.cancel(who, None, key).await })
    };
    until("the cancel is answered or has marked the upload", || {
        cancelling.is_finished() || desk.is_cancelled(key)
    })
    .await;
    assert!(
        !desk.is_cancelled(key),
        "a cancel by another account marks nothing"
    );
    let answer = within("the cancel's answer", cancelling)
        .await
        .expect("the task ran");
    assert_eq!(
        answer.err().map(|error| error.message),
        Some(companion_tauri::open_transfers::NO_OPEN_UPLOAD.to_owned()),
        "the cancel is answered as for an upload the account does not have"
    );

    first_line.release();
    let published = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the upload ends")
        .expect("the task ran");
    assert!(published.is_ok(), "the upload goes on: {published:?}");
    adopted.stop().await;
}

/// `count` uploads of `earlier` hold that many of the device's places on the host and are paused, and
/// the phone has made a connection that is not theirs. Answers that connection.
async fn places_held_by(
    adopted: &Adopted,
    phone: &Phone,
    desk: &Arc<Desk>,
    earlier: &Paired,
    count: usize,
) -> Paired {
    let bytes = pattern(5);
    let mut gates = Vec::new();
    for _ in 0..count {
        let (content, gate, release) = gated(&bytes);
        let sent = request(adopted, &bytes, content, kr_ipc::new_uuid());
        let (desk, earlier) = (Arc::clone(desk), earlier.clone());
        tokio::spawn(async move { desk.send(earlier, sent).await });
        gates.push((gate, release));
    }
    for (gate, _) in &gates {
        gate.reached().await;
    }
    earlier.session.transport().close();
    let newer = on_another_connection(&phone.companion, &earlier.session).await;
    until("the desk is told of the new connection", || {
        desk.holds_newest_for_test(&newer)
    })
    .await;
    for (gate, _) in &gates {
        gate.release();
    }
    until("both uploads are paused", || {
        desk.open(&earlier.who())
            .iter()
            .filter(|view| view.state == companion_tauri::open_transfers::OpenState::Paused)
            .count()
            == count
    })
    .await;
    newer
}

/// KR-REQ-13.12: the host counts a device's open transfers for every account of the device, so an
/// account cannot see or free the places another left. A begin the host refuses for that count frees
/// the other account's places, each read and cancelled once on the connection in force, and is tried
/// once more; two sends refused together free each place once and both go on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_begin_refused_for_the_devices_count_frees_the_other_accounts_places_and_goes_on()
 {
    use kr_client::services::AccountMark;
    use kr_protocol::method::Method;

    for together in [false, true] {
        let adopted = Adopted::start(1).await;
        let (phone, control) = phone_for(&adopted).await;
        let desk = desk_of(&phone.companion);
        let paired = paired_of(&phone.companion).await;
        let earlier = Paired {
            account: Some(AccountMark::from_bytes([1; 32])),
            ..paired.clone()
        };
        let newer = places_held_by(&adopted, &phone, &desk, &earlier, 2).await;
        let now = Paired {
            account: Some(AccountMark::from_bytes([2; 32])),
            ..newer
        };
        let (reads, cancels, begins) = (
            control.sent(Method::UploadStatus),
            control.sent(Method::UploadCancel),
            control.sent(Method::UploadBegin),
        );
        let bytes = pattern(3);
        let send = |desk: &Arc<Desk>| {
            let desk = Arc::clone(desk);
            let now = now.clone();
            let sent = request(
                &adopted,
                &bytes,
                Arc::new(Held::new(bytes.clone())),
                kr_ipc::new_uuid(),
            );
            async move { desk.send(now, sent).await }
        };
        let sent = if together {
            let (first, second) = tokio::join!(send(&desk), send(&desk));
            vec![first, second]
        } else {
            vec![send(&desk).await]
        };
        for outcome in sent {
            assert!(
                outcome.is_ok(),
                "the begin is tried again once the places are freed, and the upload is published: {:?}",
                outcome.err()
            );
        }
        assert_eq!(
            control.sent(Method::UploadCancel) - cancels,
            2,
            "each place is cancelled once ({together})"
        );
        assert_eq!(
            control.sent(Method::UploadStatus) - reads,
            2,
            "each is read before it is cancelled ({together})"
        );
        assert!(
            control.sent(Method::UploadBegin) - begins >= 2,
            "the begin was refused, then tried again ({together})"
        );
        assert!(
            desk.open(&earlier.who()).is_empty(),
            "the earlier account's uploads are gone ({together})"
        );
        assert_eq!(
            entries_in(&folder(&phone)),
            if together { 2 } else { 1 },
            "what is kept is the published uploads of the new account ({together})"
        );
        assert_eq!(copies_in(&folder(&phone)), 0);
        adopted.stop().await;
    }
}

/// KR-REQ-13.12: a begin the host refuses for the size of the file or for the bytes the environment
/// stages is not a refusal for the device's count of transfers, and no cancel of another account's
/// upload could make it pass: no place is freed, nothing is read or cancelled on the host, the begin
/// is not tried again and the other account's uploads are left. The host checks the size before the
/// count and the staged bytes after it, so the staged bytes are reached with one place held.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_begin_refused_for_a_size_limit_frees_no_place_and_is_not_tried_again() {
    use kr_client::services::AccountMark;
    use kr_protocol::method::Method;

    for (limit, limits, places) in [
        (
            "the size of a file",
            kr_transfer::Limits {
                max_file_len: 1,
                ..kr_transfer::Limits::default()
            },
            2,
        ),
        (
            "the bytes staged",
            kr_transfer::Limits {
                max_staged_len: 1,
                ..kr_transfer::Limits::default()
            },
            1,
        ),
    ] {
        let adopted = Adopted::start(1).await;
        let (phone, control) = phone_for(&adopted).await;
        let desk = desk_of(&phone.companion);
        let paired = paired_of(&phone.companion).await;
        let earlier = Paired {
            account: Some(AccountMark::from_bytes([1; 32])),
            ..paired.clone()
        };
        let newer = places_held_by(&adopted, &phone, &desk, &earlier, places).await;
        let now = Paired {
            account: Some(AccountMark::from_bytes([2; 32])),
            ..newer
        };
        adopted
            .host
            .controller()
            .transfer()
            .service()
            .set_limits(limits)
            .expect("the host's limits are set");
        let (reads, cancels, begins) = (
            control.sent(Method::UploadStatus),
            control.sent(Method::UploadCancel),
            control.sent(Method::UploadBegin),
        );
        let bytes = pattern(3);
        let sent = desk
            .send(
                now,
                request(
                    &adopted,
                    &bytes,
                    Arc::new(Held::new(bytes.clone())),
                    kr_ipc::new_uuid(),
                ),
            )
            .await;
        assert!(
            sent.as_ref()
                .err()
                .is_some_and(|error| error.message.contains("at most")),
            "the host's refusal for {limit} is told as it is: {sent:?}"
        );
        assert_eq!(
            control.sent(Method::UploadBegin) - begins,
            1,
            "the begin is not tried again ({limit})"
        );
        assert_eq!(
            control.sent(Method::UploadCancel) - cancels,
            0,
            "nothing is cancelled ({limit})"
        );
        assert_eq!(
            control.sent(Method::UploadStatus) - reads,
            0,
            "nothing is read ({limit})"
        );
        assert_eq!(
            desk.open(&earlier.who()).len(),
            places,
            "the other account's uploads are left ({limit})"
        );
        adopted.stop().await;
    }
}

/// KR-REQ-13.12: a send whose begin the host refused for the device's count while another send's
/// freeing ran, and whose own look for places comes after that freeing is over, finds nothing left
/// to free and still tries its begin once more: the place the other send freed may be its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_refused_begin_that_finds_the_places_already_freed_is_tried_once_more() {
    use kr_client::services::AccountMark;
    use kr_protocol::method::Method;
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let paired = paired_of(&phone.companion).await;
    let earlier = Paired {
        account: Some(AccountMark::from_bytes([1; 32])),
        ..paired.clone()
    };
    let newer = places_held_by(&adopted, &phone, &desk, &earlier, 2).await;
    let now = Paired {
        account: Some(AccountMark::from_bytes([2; 32])),
        ..newer
    };
    let (cancels, begins) = (
        control.sent(Method::UploadCancel),
        control.sent(Method::UploadBegin),
    );
    let bytes = pattern(3);
    let send = |key: Uuid| {
        let desk = Arc::clone(&desk);
        let now = now.clone();
        let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        async move { desk.send(now, sent).await }
    };
    // The second send's begin is refused, and the send is held before it looks for places to free.
    let second_key = kr_ipc::new_uuid();
    let refused = testing::hold_at(second_key, Point::Refused);
    let _letting_go = LetsGo(Arc::clone(&refused));
    let second = tokio::spawn(send(second_key));
    until("the second send's begin is refused", || {
        refused.passed() >= 1
    })
    .await;

    // The first send is refused too, frees both places and goes on, all before the second looks.
    let first = send(kr_ipc::new_uuid()).await;
    assert!(first.is_ok(), "the first send goes on: {first:?}");
    refused.release();
    let second = second.await.expect("the task ran");

    assert!(
        second.is_ok(),
        "the second send tries its begin once more: {second:?}"
    );
    assert_eq!(
        control.sent(Method::UploadCancel) - cancels,
        2,
        "each place is cancelled once"
    );
    assert_eq!(
        control.sent(Method::UploadBegin) - begins,
        4,
        "two begins refused, two tried again"
    );
    adopted.stop().await;
}

/// The request that makes a draft on the host for `session`, composed and not sent.
async fn compose_create(
    adopted: &Adopted,
    paired: &Paired,
    session: kr_protocol::ids::SessionId,
    text: &str,
) -> kr_client::session::ComposedMutation {
    use kr_protocol::ids::ActionId;
    use kr_protocol::method::Method;
    use kr_protocol::transfer::DraftCreateParams;

    paired
        .session
        .compose(
            Method::DraftCreate,
            ActionId::new(kr_ipc::new_uuid()),
            net_support::on_the_session(&adopted.host, session),
            None,
            &json!({}),
            &DraftCreateParams {
                environment_id: adopted.host.environment_id,
                device_id: Nullable::null(),
                session_id: Nullable::some(session),
                application_instance_id: Nullable::null(),
                text: text.to_owned(),
            },
            kr_protocol::scalars::DurationMs::new(60_000),
        )
        .await
        .expect("composed")
}

/// A draft the host holds for this device, which no entry of this application names.
async fn host_draft(
    adopted: &Adopted,
    paired: &Paired,
    session: kr_protocol::ids::SessionId,
) -> kr_protocol::ids::DraftId {
    use kr_protocol::transfer::DraftCreateResult;

    let composed = compose_create(adopted, paired, session, "a draft the host holds").await;
    let made: DraftCreateResult = paired
        .session
        .send(&composed)
        .await
        .expect("the host made the draft")
        .to_typed()
        .expect("a result");
    made.draft.draft_id
}

/// KR-REQ-23.41: the host counts a device's open drafts for every account of the device. A creation
/// the host refuses for that count discards the other account's empty drafts, each by its own
/// account's entry and in its own turn, and is tried once more; the new account's own entry is not
/// touched.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_a_draft_creation_refused_for_the_devices_count_discards_the_other_accounts_drafts_and_goes_on()
 {
    use kr_client::services::AccountMark;
    use kr_protocol::method::Method;

    let adopted = Adopted::start(3).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let drafts = companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_drafts();
    let paired = paired_of(companion).await;
    let earlier = Paired {
        account: Some(AccountMark::from_bytes([1; 32])),
        ..paired.clone()
    };
    let now = Paired {
        account: Some(AccountMark::from_bytes([2; 32])),
        ..paired.clone()
    };
    let sessions: Vec<_> = adopted
        .workers
        .iter()
        .map(|worker| worker.session_id)
        .collect();
    // The earlier account keeps a draft for each session, and the device holds the host's whole bound
    // of 64 open drafts.
    for session in &sessions {
        let id = host_draft(&adopted, &paired, *session).await;
        drafts.keep_for_test(
            &earlier,
            *session,
            &net_support::on_the_session(&adopted.host, *session),
            Some(id),
            Some(kr_protocol::ids::DraftRevision::new(1)),
        );
    }
    for _ in sessions.len()..64 {
        host_draft(&adopted, &paired, sessions[0]).await;
    }
    // A file of the new account is published, and its bind asks the host for a draft.
    let bytes = vec![7_u8; 1000];
    let handle = desk
        .send(
            now.clone(),
            request(
                &adopted,
                &bytes,
                Arc::new(Held::new(bytes.clone())),
                kr_ipc::new_uuid(),
            ),
        )
        .await
        .expect("the upload is published");
    let creates = control.sent(Method::DraftCreate);
    let bind: companion_tauri::paired_drafts::Bind = serde_json::from_value(json!({
        "session_id": sessions[0].to_string(),
        "text": "see the file",
        "transfer_id": handle.transfer_id,
        "contribution": contribution(),
    }))
    .expect("a bind");
    let bound = drafts
        .bind(
            now.clone(),
            net_support::on_the_session(&adopted.host, sessions[0]),
            bind,
        )
        .await;
    assert!(
        bound.is_ok(),
        "the creation is tried again once the places are freed, and the file is bound: {:?}",
        bound.err()
    );
    assert_eq!(
        control.sent(Method::DraftCreate) - creates,
        2,
        "refused once, then tried again"
    );
    assert_eq!(
        control.sent(Method::DraftDiscard),
        3,
        "the earlier account's three drafts"
    );
    for session in &sessions {
        assert!(
            !drafts
                .kept(&earlier, *session)
                .expect("the draft is read")
                .made,
            "the earlier account's entry went with the host's answer"
        );
    }
    assert!(
        drafts
            .kept(&now, sessions[0])
            .expect("the draft is read")
            .made,
        "the new account's draft is its own"
    );
    assert_eq!(
        drafts_in(&folder(&phone)),
        1,
        "only the new account's entry is kept"
    );
    adopted.stop().await;
}

/// The earlier account keeps a known draft for each of `sessions`, and the device holds the host's
/// whole bound of 64 open drafts.
async fn fill_the_hosts_drafts(
    adopted: &Adopted,
    drafts: &companion_tauri::paired_drafts::Drafts,
    paired: &Paired,
    earlier: &Paired,
    sessions: &[kr_protocol::ids::SessionId],
) {
    for session in sessions {
        let id = host_draft(adopted, paired, *session).await;
        drafts.keep_for_test(
            earlier,
            *session,
            &net_support::on_the_session(&adopted.host, *session),
            Some(id),
            Some(kr_protocol::ids::DraftRevision::new(1)),
        );
    }
    for _ in sessions.len()..64 {
        host_draft(adopted, paired, sessions[0]).await;
    }
}

/// KR-REQ-23.41: the freeing of another account's drafts reads each entry again in its own turn. A
/// draft its account bound again since the entries were collected, whose creation has no answer yet,
/// is left, and so is one its account has ended; only the draft that is still there as it was
/// collected is discarded, and the creation that was refused is tried again with the place freed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_a_draft_bound_again_after_the_cleanup_collected_it_is_left_alone() {
    use kr_client::services::AccountMark;
    use kr_protocol::method::Method;

    let adopted = Adopted::start(3).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let drafts = companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_drafts();
    let paired = paired_of(companion).await;
    // The screen belongs to the current pairing. Only the competing account is synthetic.
    let earlier = paired.clone();
    let now = Paired {
        account: Some(AccountMark::from_bytes([2; 32])),
        ..paired.clone()
    };
    let sessions: Vec<_> = adopted
        .workers
        .iter()
        .map(|worker| worker.session_id)
        .collect();
    let target = |index: usize| net_support::on_the_session(&adopted.host, sessions[index]);
    clear_screen(companion, sessions[2]);
    fill_the_hosts_drafts(&adopted, &drafts, &paired, &earlier, &sessions).await;
    let bytes = vec![7_u8; 1000];
    let handle = desk
        .send(
            now.clone(),
            request(
                &adopted,
                &bytes,
                Arc::new(Held::new(bytes.clone())),
                kr_ipc::new_uuid(),
            ),
        )
        .await
        .expect("the upload is published");
    let creates = control.sent(Method::DraftCreate);
    let discards = control.sent(Method::DraftDiscard);
    let collected = drafts.hold_after_collecting_for_test();
    let binding = {
        let bind: companion_tauri::paired_drafts::Bind = serde_json::from_value(json!({
            "session_id": sessions[0].to_string(),
            "text": "see the file",
            "transfer_id": handle.transfer_id,
            "contribution": contribution(),
        }))
        .expect("a bind");
        let (drafts, now, target) = (Arc::clone(&drafts), now.clone(), target(0));
        tokio::spawn(async move { drafts.bind(now, target, bind).await })
    };
    until("the freeing has collected the entries", || {
        collected.passed() >= 1
    })
    .await;

    // Since then the earlier account bound its second session's draft again, and the creation has
    // no answer, and it ended its third session's draft.
    let composed = compose_create(&adopted, &earlier, sessions[1], "bound again").await;
    drafts.keep_create_for_test(&earlier, sessions[1], &target(1), &composed);
    let reviewed = kept(companion, sessions[2]).await;
    assert!(reviewed["made"] == true && kept_transfer_order(&reviewed).is_empty());
    companion
        .call("draft_end", remove_shown(sessions[2], &reviewed))
        .expect("the earlier account ends its draft");
    collected.release();
    let bound = binding.await.expect("the task ran");

    assert!(
        bound.is_ok(),
        "the creation is tried again with the place freed: {bound:?}"
    );
    assert_eq!(
        control.sent(Method::DraftCreate) - creates,
        2,
        "refused once, then tried again"
    );
    assert_eq!(
        control.sent(Method::DraftDiscard) - discards,
        2,
        "the earlier account's own end, and the one draft the freeing found as it was collected"
    );
    assert_eq!(
        drafts_in(&folder(&phone)),
        2,
        "the new account's entry and the earlier account's draft whose creation has no answer"
    );
    assert!(
        !drafts
            .kept(&earlier, sessions[0])
            .expect("the draft is read")
            .made,
        "the draft still there as it was collected is gone"
    );
    adopted.stop().await;
}

/// KR-REQ-23.41: a freeing that finds no draft left as it was collected frees no place, so the
/// creation that was refused is not tried again: the one draft the earlier account kept was bound
/// again meanwhile and its creation has no answer, and the host's refusal stands.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_a_cleanup_that_finds_no_draft_left_as_collected_frees_no_place_and_asks_no_more()
 {
    use kr_client::services::AccountMark;
    use kr_protocol::method::Method;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let drafts = companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_drafts();
    let paired = paired_of(companion).await;
    let earlier = Paired {
        account: Some(AccountMark::from_bytes([1; 32])),
        ..paired.clone()
    };
    let now = Paired {
        account: Some(AccountMark::from_bytes([2; 32])),
        ..paired.clone()
    };
    let session = adopted.workers[0].session_id;
    let target = net_support::on_the_session(&adopted.host, session);
    fill_the_hosts_drafts(&adopted, &drafts, &paired, &earlier, &[session]).await;
    let bytes = vec![7_u8; 1000];
    let handle = desk
        .send(
            now.clone(),
            request(
                &adopted,
                &bytes,
                Arc::new(Held::new(bytes.clone())),
                kr_ipc::new_uuid(),
            ),
        )
        .await
        .expect("the upload is published");
    let creates = control.sent(Method::DraftCreate);
    let discards = control.sent(Method::DraftDiscard);
    let collected = drafts.hold_after_collecting_for_test();
    let binding = {
        let bind: companion_tauri::paired_drafts::Bind = serde_json::from_value(json!({
            "session_id": session.to_string(),
            "text": "see the file",
            "transfer_id": handle.transfer_id,
            "contribution": contribution(),
        }))
        .expect("a bind");
        let (drafts, now, target) = (Arc::clone(&drafts), now.clone(), target.clone());
        tokio::spawn(async move { drafts.bind(now, target, bind).await })
    };
    until("the freeing has collected the entry", || {
        collected.passed() >= 1
    })
    .await;
    let composed = compose_create(&adopted, &earlier, session, "bound again").await;
    drafts.keep_create_for_test(&earlier, session, &target, &composed);
    collected.release();
    let bound = binding.await.expect("the task ran");

    assert!(
        bound.is_err(),
        "the host's refusal stands, no place was freed: {bound:?}"
    );
    assert_eq!(
        control.sent(Method::DraftCreate) - creates,
        1,
        "the creation was asked for once"
    );
    assert_eq!(
        control.sent(Method::DraftDiscard) - discards,
        0,
        "nothing was discarded"
    );
    assert_eq!(
        drafts_in(&folder(&phone)),
        2,
        "the earlier account's draft whose creation has no answer is left, beside the new account's entry"
    );
    adopted.stop().await;
}

/// KR-REQ-13.12: while the host is out of reach the application still answers what it holds: an
/// upload whose connection ended reads as paused, with no connection to ask on, and reads as sent
/// again once the host is reached.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_paused_upload_is_read_while_the_host_is_out_of_reach() {
    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let (content, gate, _release) = gated(&bytes);
    let paired = paired_of(companion).await;
    let session = Arc::clone(&paired.session);
    let key = kr_ipc::new_uuid();
    let settled = testing::hold_at(key, testing::Point::SenderSettled);
    let sending = {
        let sent = request(&adopted, &bytes, content, key);
        let desk = Arc::clone(&desk);
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    gate.reached().await;
    // The host cannot be reached again while the dials are held.
    control.hold();
    session.transport().close();
    gate.release();
    tokio::time::timeout(WATCHDOG, async {
        while companion
            .call("connection_state", json!({}))
            .is_ok_and(|state| state["connected"] == true)
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the connection ends");
    // The sender sees the end and settles the upload as paused; only then is the upload read.
    let desk = desk_of(companion);
    tokio::time::timeout(WATCHDOG, settled.until_passed(1))
        .await
        .expect("the sender on the ended connection settles");
    assert_eq!(
        desk.phase_for_test(key),
        Some("paused"),
        "the sender settled the upload as paused"
    );

    let read = try_open(companion);
    assert!(
        read.is_ok(),
        "the application answers while the host is out of reach: {read:?}"
    );
    let read = read.unwrap_or_default();
    assert_eq!(read.len(), 1);
    assert_eq!(read[0]["state"], "paused");

    control.stop_holding();
    control.release_all();
    tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the upload resumes once the host is reached")
        .expect("the task ran")
        .expect("the upload is published");
    adopted.stop().await;
}

/// KR-REQ-13.12: a cancel that comes while the copy of the file is still being written finds no sender
/// to stop, and the upload does not start afterwards: nothing reaches the host, the copy is gone, and
/// the waiting call is told it was cancelled.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_cancel_while_the_copy_is_written_stops_the_upload_from_starting() {
    use kr_protocol::method::Method;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let gate = desk.hold_after_copy_for_test();
    let bytes = pattern(5);
    let key = kr_ipc::new_uuid();
    // One connection for the send and for the cancel: a second look at a connection that is being
    // taken up again is no part of what the case asks.
    let paired = paired_of(companion).await;
    let sending = {
        let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    tokio::time::timeout(WATCHDOG, async {
        while copies_in(&folder(&phone)) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the copy is written");
    // The cancel waits for the task that places the copy, which the case holds after the copy: it
    // finds no sender to stop and does not answer before the task is over.
    let waiting = testing::hold_at(key, testing::Point::PlacingWaited);
    let cancel = {
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.cancel(paired.who(), Some(paired), key).await })
    };
    passed(&waiting, 1).await;
    assert!(
        !cancel.is_finished(),
        "the cancel does not answer while the task that places the copy is held"
    );
    gate.add_permits(1);
    within(
        "the cancel's answer once the copy's task is released",
        cancel,
    )
    .await
    .expect("the task ran")
    .expect("the cancel is answered");

    let told = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the send ends")
        .expect("the task ran")
        .expect_err("a cancelled upload does not start");
    assert_eq!(told.message, companion_tauri::open_transfers::CANCELLED);
    assert_eq!(
        control.sent(Method::UploadBegin),
        0,
        "nothing reached the host"
    );
    assert_eq!(copies_in(&folder(&phone)), 0, "the copy is gone");
    assert_eq!(entries_in(&folder(&phone)), 0, "the entry is gone");
    // Nothing starts late either: what the desk started for itself is over before the host and the
    // folder are read again.
    desk.idle().await;
    assert_eq!(
        control.sent(Method::UploadBegin),
        0,
        "nothing reaches the host late"
    );
    assert_eq!(copies_in(&folder(&phone)), 0, "no copy is written late");
    assert_eq!(entries_in(&folder(&phone)), 0, "no entry is written late");
    adopted.stop().await;
}

/// A connection that is being taken up again is waited for: the helper that names the paired host
/// finds none held while the dials are held, counts that look, and returns the new connection once
/// contact is back.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn paired_of_waits_for_a_connection_that_is_being_taken_up_again() {
    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let old = paired_of(companion).await.session;
    // The host cannot be reached again while the dials are held.
    control.hold();
    old.transport().close();
    tokio::time::timeout(WATCHDOG, async {
        while companion
            .call("connection_state", json!({}))
            .is_ok_and(|state| state["connected"] == true)
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the connection ends");

    let missed = AtomicUsize::new(0);
    // Contact returns only after the helper has looked once and found no connection.
    let returning = async {
        while missed.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        control.stop_holding();
        control.release_all();
    };
    let (found, ()) = tokio::time::timeout(WATCHDOG, async {
        tokio::join!(
            paired_within(companion, CONNECTION_WAIT, &missed),
            returning
        )
    })
    .await
    .expect("the helper ends");
    let paired = found.expect("the helper waits for the connection that is taken up again");
    assert!(
        missed.load(Ordering::SeqCst) >= 1,
        "the helper looked while no connection was held"
    );
    assert!(
        !Arc::ptr_eq(&paired.session, &old),
        "the connection it returns is the new one"
    );
    adopted.stop().await;
}

/// The transfers the host holds open, as the requests this phone made say: reservations asked for,
/// less the ones cancelled or finished.
fn host_open(control: &LinkControl) -> usize {
    use kr_protocol::method::Method;

    control
        .sent(Method::UploadBegin)
        .saturating_sub(control.sent(Method::UploadCancel) + control.sent(Method::UploadFinish))
}

/// Waits, for at most the watchdog, until `done` holds.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    tokio::time::timeout(WATCHDOG, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
}

/// KR-REQ-13.12: a cancel that comes before the key is registered, while the bytes still go to the
/// application, is recorded: the send that follows is refused, and nothing is copied or asked of the
/// host.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_cancel_before_the_key_is_registered_refuses_the_send_and_nothing_begins() {
    use kr_protocol::method::Method;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let gate = desk.hold_before_admission_for_test();
    let bytes = pattern(5);
    let key = kr_ipc::new_uuid();
    let paired = paired_of(companion).await;
    let sending = {
        let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    let answer = within(
        "the answer to a cancel of a key that nothing holds",
        desk.cancel(paired.who(), Some(paired), key),
    )
    .await
    .expect("a cancel of a key nothing holds is answered");
    assert_eq!(answer.state, "forgotten");
    gate.add_permits(1);

    let told = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the send ends")
        .expect("the task ran")
        .expect_err("a key the person cancelled is refused");
    assert_eq!(told.message, companion_tauri::open_transfers::CANCELLED);
    desk.idle().await;
    assert_eq!(control.sent(Method::UploadBegin), 0, "nothing was begun");
    assert_eq!(entries_in(&folder(&phone)), 0, "no entry");
    assert_eq!(copies_in(&folder(&phone)), 0, "no copy");
    adopted.stop().await;
}

/// KR-REQ-13.12: a cancel that comes while the sender is being started, inside the one section that
/// checks and starts it, waits for that section and then finds the sender: it stops the sender
/// before the sender asks the host for anything, so the host is never asked and holds nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_cancel_that_comes_while_the_sender_starts_leaves_the_host_holding_nothing()
{
    use kr_protocol::method::Method;
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let (content, gate, _release) = gated(&bytes);
    let key = kr_ipc::new_uuid();
    let started = testing::hold_at(key, Point::Started);
    let first_line = testing::hold_at(key, Point::SenderStarting);
    let began = testing::hold_at(key, Point::CancelBegun);
    let waiting = testing::hold_at(key, Point::CancelWaiting);
    let paired = paired_of(companion).await;
    let sending = {
        let sent = request(&adopted, &bytes, content, key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    // The send is inside the section that starts the sender, and the sender is at its first line.
    started.until_passed(1).await;
    first_line.until_passed(1).await;
    let cancelling = {
        let desk = Arc::clone(&desk);
        tokio::spawn(async move { desk.cancel(paired.who(), Some(paired), key).await })
    };
    began.until_passed(1).await;
    started.release();
    // The cancel finds the sender and waits for it, or, without the cure, is over already.
    until("the cancel waits for the sender or ends", || {
        waiting.passed() >= 1 || cancelling.is_finished()
    })
    .await;
    first_line.release();
    gate.release();
    let answer = cancelling
        .await
        .expect("the task ran")
        .expect("the cancel is answered");

    let told = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the send ends")
        .expect("the task ran")
        .expect_err("the upload the person cancelled ends cancelled");
    assert_eq!(told.message, companion_tauri::open_transfers::CANCELLED);
    desk.idle().await;
    // A sender that was not stopped goes on at once when released; give it the time it needs.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(
        !gate.reached.load(Ordering::Acquire),
        "the sender went on to read the file"
    );
    assert_eq!(
        control.sent(Method::UploadBegin),
        0,
        "the sender was stopped before it asked the host for anything"
    );
    assert_eq!(
        answer.state, "forgotten",
        "the host holds nothing to cancel"
    );
    assert_eq!(host_open(&control), 0, "the host holds nothing");
    assert_eq!(entries_in(&folder(&phone)), 0, "no entry");
    assert_eq!(copies_in(&folder(&phone)), 0, "no copy");
    adopted.stop().await;
}

/// KR-REQ-13.12: the sender's handle is stored in the section that starts it, so a cancel that waits
/// for that section finds the handle and waits for the sender.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_handle_is_stored_before_the_cancel_can_take_it() {
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let (content, gate, _release) = gated(&bytes);
    let key = kr_ipc::new_uuid();
    let started = testing::hold_at(key, Point::Started);
    let began = testing::hold_at(key, Point::CancelBegun);
    let waiting = testing::hold_at(key, Point::CancelWaiting);
    let paired = paired_of(companion).await;
    let sending = {
        let sent = request(&adopted, &bytes, content, key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    started.until_passed(1).await;
    let cancelling = {
        let desk = Arc::clone(&desk);
        tokio::spawn(async move { desk.cancel(paired.who(), Some(paired), key).await })
    };
    began.until_passed(1).await;
    started.release();
    // The cancel took the handle of the sender that the section started, and waits for it.
    until("the cancel finds the sender or ends", || {
        waiting.passed() >= 1 || cancelling.is_finished()
    })
    .await;
    assert_eq!(
        waiting.passed(),
        1,
        "the cancel found the handle the section stored"
    );
    gate.release();
    cancelling
        .await
        .expect("the task ran")
        .expect("the cancel is answered");
    let _ = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the send ends");
    desk.idle().await;
    adopted.stop().await;
}

/// KR-REQ-13.12: cancels and sends that start together never leave work behind. A probe: the end
/// state of each round is read once both have ended and the desk's tasks are over.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_cancel_and_a_send_started_together_never_leave_work_behind() {
    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let paired = paired_of(companion).await;
    let mut forgotten_cancels = 0;
    for round in 0..200_usize {
        let key = kr_ipc::new_uuid();
        let sending = {
            let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
            let (desk, paired) = (Arc::clone(&desk), paired.clone());
            tokio::spawn(async move { desk.send(paired, sent).await })
        };
        for _ in 0..round % 7 {
            tokio::task::yield_now().await;
        }
        let answer = desk
            .cancel(paired.who(), Some(paired.clone()), key)
            .await
            .expect("the cancel is answered");
        let told = tokio::time::timeout(WATCHDOG, sending)
            .await
            .expect("the send ends")
            .expect("the task ran");
        desk.idle().await;
        let entry = folder(&phone).join(format!("{key}.upload"));
        let copy = folder(&phone).join(format!("{key}.bytes"));
        match told {
            Ok(_) => {
                assert_eq!(answer.state, "published", "round {round}");
                assert!(
                    !copy.exists(),
                    "round {round}: a published upload keeps no copy"
                );
                // Published entries end when bound; this probe leaves none behind.
                let _ = std::fs::remove_file(&entry);
            }
            Err(error) => {
                assert_eq!(
                    error.message,
                    companion_tauri::open_transfers::CANCELLED,
                    "round {round}"
                );
                assert!(!entry.exists(), "round {round}: no entry is left");
                assert!(!copy.exists(), "round {round}: no copy is left");
                if answer.state == "forgotten" {
                    forgotten_cancels += 1;
                }
            }
        }
    }
    // A cancel that came before the host's answer to the reservation names no transfer, and the host
    // may hold what it could not be told to cancel; every other cancelled round holds nothing.
    assert!(
        host_open(&control) <= forgotten_cancels,
        "the host holds {} open, {forgotten_cancels} cancels named no transfer",
        host_open(&control)
    );
    adopted.stop().await;
}

/// KR-REQ-13.12: a restart that is reading an entry's content when the person cancels it does not
/// start the upload: the cancel is finished against the host, and no sender is ever started.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_restart_does_not_start_an_upload_cancelled_while_its_content_is_read() {
    use kr_protocol::method::Method;
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let reading = Arc::new(std::sync::Mutex::new(None));
    let started = Arc::new(std::sync::Mutex::new(None));
    let key = left_by_a_first_process(
        &adopted,
        &phone,
        &control,
        &bytes,
        Keeping::Copy(bytes.clone()),
        |key| {
            // The restart that the reach makes is held once it has read the content.
            *reading.lock().expect("the slot") = Some(testing::hold_at(key, Point::Reading));
            let counting = testing::hold_at(key, Point::Started);
            counting.release();
            *started.lock().expect("the slot") = Some(counting);
        },
    )
    .await;
    let reading = reading.lock().expect("the slot").clone().expect("armed");
    let started = started.lock().expect("the slot").clone().expect("armed");
    reading.until_passed(1).await;

    let cancelling = {
        let (desk, paired) = (Arc::clone(&desk), paired_of(companion).await);
        tokio::spawn(async move { desk.cancel(paired.who(), Some(paired), key).await })
    };
    until("the key is recorded as cancelled", || {
        desk.is_cancelled(key)
    })
    .await;
    reading.release();
    let answer = cancelling
        .await
        .expect("the task ran")
        .expect("the cancel is answered");
    assert_eq!(answer.state, "cancelled");
    desk.idle().await;
    assert_eq!(started.passed(), 0, "no sender was started for the key");
    assert_eq!(
        control.sent(Method::UploadCancel),
        1,
        "the host was asked once"
    );
    assert_eq!(host_open(&control), 0, "the host holds nothing");
    assert_eq!(entries_in(&folder(&phone)), 0, "no entry is rewritten");
    adopted.stop().await;
}

/// KR-REQ-13.12: a cancel waits for a sender that is inside a blocking write of its journal; the
/// sender's write is not the last, and the entry is gone when the cancel answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_cancel_waits_for_a_sender_that_is_inside_a_blocking_write() {
    use testing::{Point, Step};

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let key = kr_ipc::new_uuid();
    let writing = testing::hold_at(key, Point::Writing(Step::Begun));
    let waiting = testing::hold_at(key, Point::CancelWaiting);
    let paired = paired_of(companion).await;
    let sending = {
        let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    // The host gave its identifier, and the sender is inside the write that keeps it.
    writing.until_passed(1).await;
    let cancelling = {
        let desk = Arc::clone(&desk);
        tokio::spawn(async move { desk.cancel(paired.who(), Some(paired), key).await })
    };
    // The cancel is in its step 2, waiting for the sender; it is not ready while the sender is held.
    waiting.until_passed(1).await;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(
            !cancelling.is_finished(),
            "the cancel answered while the sender was inside a write"
        );
    }
    writing.release();
    let answer = cancelling
        .await
        .expect("the task ran")
        .expect("the cancel is answered");
    assert_eq!(answer.state, "cancelled");
    let told = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the send ends")
        .expect("the task ran")
        .expect_err("cancelled");
    assert_eq!(told.message, companion_tauri::open_transfers::CANCELLED);
    desk.idle().await;
    assert_eq!(
        entries_in(&folder(&phone)),
        0,
        "the sender's write was not the last"
    );
    assert_eq!(host_open(&control), 0, "the host holds nothing");
    adopted.stop().await;
}

/// KR-REQ-13.12: two callers that start the same paused upload together, each from a list it read
/// while the upload was paused, start one sender.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_two_starts_of_one_upload_run_one_task() {
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let (content, gate, _release) = gated(&bytes);
    let key = kr_ipc::new_uuid();
    // Every start of the upload is counted: the hold is let go at once.
    let started = testing::hold_at(key, Point::Started);
    started.release();
    let claiming = testing::hold_at(key, Point::Claiming);
    let first = paired_of(companion).await;
    let session = Arc::clone(&first.session);
    let who = first.who();
    let sending = {
        let sent = request(&adopted, &bytes, content, key);
        let desk = Arc::clone(&desk);
        tokio::spawn(async move { desk.send(first, sent).await })
    };
    gate.reached().await;
    control.hold();
    session.transport().close();
    gate.release();
    until("the upload is paused", || {
        desk.open(&who)
            .iter()
            .any(|view| view.state == companion_tauri::open_transfers::OpenState::Paused)
    })
    .await;
    // The connection comes back: the application's own reach claims the upload, and a second reach
    // from the same list does too. Both are held at the claim, and let go together.
    control.stop_holding();
    control.release_all();
    let again = on_another_connection(companion, &session).await;
    let second = {
        let desk = Arc::clone(&desk);
        tokio::task::spawn_blocking(move || desk.host_reached(again))
    };
    claiming.until_passed(2).await;
    claiming.release();
    second.await.expect("the second reach ran");
    let handle = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the upload ends")
        .expect("the task ran")
        .expect("the upload is published");
    assert_eq!(handle.byte_len.get(), bytes.len() as u64);
    desk.idle().await;
    assert_eq!(
        started.passed(),
        2,
        "the send started one sender and the two claims started one more"
    );
    adopted.stop().await;
}

/// KR-REQ-13.12: a second cancel waits for the first and finds the key gone: the host is asked once,
/// and no entry is written after the removal.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_second_cancel_waits_for_the_first_and_does_not_rewrite_the_entry() {
    use kr_protocol::method::Method;
    use testing::{Point, Step};

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let key = kr_ipc::new_uuid();
    let writing = testing::hold_at(key, Point::Writing(Step::Begun));
    let began = testing::hold_at(key, Point::CancelBegun);
    let waiting = testing::hold_at(key, Point::CancelWaiting);
    let paired = paired_of(companion).await;
    let sending = {
        let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    // The host gave its identifier, and the sender is inside the write that keeps it.
    writing.until_passed(1).await;
    let first = {
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.cancel(paired.who(), Some(paired), key).await })
    };
    waiting.until_passed(1).await;
    let second = {
        let desk = Arc::clone(&desk);
        tokio::spawn(async move { desk.cancel(paired.who(), Some(paired), key).await })
    };
    began.until_passed(2).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    writing.release();
    let first = first
        .await
        .expect("the task ran")
        .expect("the first cancel is answered");
    let second = second
        .await
        .expect("the task ran")
        .expect("the second cancel is answered");
    assert_eq!(first.state, "cancelled");
    assert_eq!(
        second.state, "forgotten",
        "the key was gone when its turn came"
    );
    let _ = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the send ends");
    desk.idle().await;
    assert_eq!(
        control.sent(Method::UploadCancel),
        1,
        "the host was asked once"
    );
    assert_eq!(entries_in(&folder(&phone)), 0, "no entry is rewritten");
    assert_eq!(copies_in(&folder(&phone)), 0, "no copy");
    adopted.stop().await;
}

/// KR-REQ-13.12: a reach that comes between the stop of a paused upload and the removal of its entry
/// starts no sender, and no entry is written after the removal.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_reach_between_a_stop_and_a_removal_starts_no_sender() {
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let (content, gate, _release) = gated(&bytes);
    let key = kr_ipc::new_uuid();
    // Every start of the upload is counted: the hold is let go at once.
    let started = testing::hold_at(key, Point::Started);
    started.release();
    let stopped = testing::hold_at(key, Point::Stopped);
    let first = paired_of(companion).await;
    let (session, who, device_id) = (Arc::clone(&first.session), first.who(), first.device_id);
    let sending = {
        let sent = request(&adopted, &bytes, content, key);
        let desk = Arc::clone(&desk);
        tokio::spawn(async move { desk.send(first, sent).await })
    };
    gate.reached().await;
    control.hold();
    session.transport().close();
    gate.release();
    until("the upload is paused", || {
        desk.open(&who)
            .iter()
            .any(|view| view.state == companion_tauri::open_transfers::OpenState::Paused)
    })
    .await;

    // The host is forgotten: the upload is stopped, and its removal is held.
    desk.forgotten(device_id);
    stopped.until_passed(1).await;
    // The connection comes back and the host is reached, twice, before the removal.
    control.stop_holding();
    control.release_all();
    let again = on_another_connection(companion, &session).await;
    desk.host_reached(again);
    stopped.release();
    let told = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the send ends")
        .expect("the task ran")
        .expect_err("the upload of a forgotten host ends cancelled");
    assert_eq!(told.message, companion_tauri::open_transfers::CANCELLED);
    desk.idle().await;
    assert_eq!(started.passed(), 1, "no sender was started after the stop");
    assert_eq!(
        entries_in(&folder(&phone)),
        0,
        "no entry is written after the removal"
    );
    assert_eq!(copies_in(&folder(&phone)), 0, "no copy is left");
    adopted.stop().await;
}

/// Makes a folder unwritable for as long as it lives.
struct Unwritable(PathBuf);

impl Unwritable {
    fn new(folder: &Path) -> Self {
        use std::os::unix::fs::PermissionsExt as _;

        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o555))
            .expect("the folder is read only");
        Self(folder.to_path_buf())
    }
}

impl Drop for Unwritable {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt as _;

        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
    }
}

/// KR-REQ-13.12: a cancel pressed while the host is out of reach is kept, read as cancel asked, and
/// finished at the reach: the host is told once, no chunk or finish goes after it, and nothing is left.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_cancel_with_the_host_out_of_reach_is_kept_and_finished_at_the_reach() {
    use kr_protocol::method::Method;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let (content, gate, _release) = gated(&bytes);
    let key = kr_ipc::new_uuid();
    let paired = paired_of(companion).await;
    let session = Arc::clone(&paired.session);
    let sending = {
        let sent = request(&adopted, &bytes, content, key);
        let desk = Arc::clone(&desk);
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    gate.reached().await;
    control.hold();
    session.transport().close();
    gate.release();
    until("the upload is paused", || {
        try_open(companion).is_ok_and(|views| views.iter().any(|view| view["state"] == "paused"))
    })
    .await;

    let answered = companion.call("upload_cancel", json!({ "transferKey": key.to_string() }));
    assert!(
        answered.is_ok(),
        "the cancel is answered with no connection: {answered:?}"
    );
    let answered = answered.unwrap_or_default();
    assert_eq!(answered["state"], "asked");
    let listed = open(companion);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["state"], "cancelAsked");

    control.stop_holding();
    control.release_all();
    let told = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the send ends once the host is reached")
        .expect("the task ran")
        .expect_err("cancelled");
    assert_eq!(told.message, companion_tauri::open_transfers::CANCELLED);
    desk.idle().await;
    assert_eq!(
        control.sent(Method::UploadCancel),
        1,
        "the host is told once"
    );
    assert_eq!(
        control.sent(Method::UploadFinish),
        0,
        "nothing is finished after it"
    );
    assert_eq!(host_open(&control), 0, "the host holds nothing");
    assert_eq!(entries_in(&folder(&phone)), 0);
    assert_eq!(copies_in(&folder(&phone)), 0);
    adopted.stop().await;
}

/// KR-REQ-13.12: a reach that comes while a cancel waits for a sender that has not noticed its
/// connection end does not leave the cancel waiting for the next reach: the command looks for a
/// connection again and finishes the cancel.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_reach_during_a_cancel_finishes_it_at_once() {
    use kr_protocol::method::Method;
    use testing::{Point, Step};

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let bytes = pattern(5);
    let key = kr_ipc::new_uuid();
    // The sender is held inside the write that keeps the host's identifier: it is still sending.
    let writing = testing::hold_at(key, Point::Writing(Step::Begun));
    let waiting = testing::hold_at(key, Point::CancelWaiting);
    let paired = paired_of(companion).await;
    let session = Arc::clone(&paired.session);
    let sending = {
        let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        let desk = Arc::clone(&desk);
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    writing.until_passed(1).await;
    control.hold();
    session.transport().close();
    until("the connection ends", || {
        companion
            .call("connection_state", json!({}))
            .is_ok_and(|state| state["connected"] != true)
    })
    .await;
    // Once the cancel waits for the sender, contact returns and the host is reached; only then is
    // the sender let go.
    let returning = {
        let (control, desk, app) = (
            Arc::clone(&control),
            Arc::clone(&desk),
            companion.app.handle().clone(),
        );
        let old = Arc::clone(&session);
        tokio::spawn(async move {
            waiting.until_passed(1).await;
            control.stop_holding();
            control.release_all();
            until("the desk is told the host was reached", || {
                app.state::<companion_tauri::AppState>()
                    .paired_snapshot()
                    .is_ok_and(|(device_id, environment_id, session, link)| {
                        !Arc::ptr_eq(&session, &old)
                            && desk.holds_newest_for_test(&Paired {
                                device_id,
                                environment_id,
                                account: None,
                                session,
                                link,
                            })
                    })
            })
            .await;
            writing.release();
        })
    };
    // The command finds no connection the first time, and the second time finds the new one.
    let answered = companion
        .call("upload_cancel", json!({ "transferKey": key.to_string() }))
        .expect("the cancel is answered");
    returning.await.expect("the task ran");
    assert_eq!(
        answered["state"], "cancelled",
        "the barrier's attempt finished it on the new connection"
    );
    let told = tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the send ends")
        .expect("the task ran")
        .expect_err("cancelled");
    assert_eq!(told.message, companion_tauri::open_transfers::CANCELLED);
    desk.idle().await;
    assert_eq!(
        control.sent(Method::UploadCancel),
        1,
        "the host is told once"
    );
    assert_eq!(host_open(&control), 0);
    assert_eq!(entries_in(&folder(&phone)), 0);
    adopted.stop().await;
}

/// An upload that a first process began and left paused, with its entry in the folder, and the dials
/// held so that no reach has happened yet.
async fn left_paused(
    adopted: &Adopted,
    phone: &Phone,
    control: &LinkControl,
    bytes: &[u8],
) -> (Uuid, Arc<Desk>, Who) {
    let companion = &phone.companion;
    let first = Arc::new(Desk::default());
    first.keep_at(folder(phone));
    let (content, gate, release) = gated(bytes);
    let key = kr_ipc::new_uuid();
    let sent = request(adopted, bytes, content, key);
    let paired = paired_of(companion).await;
    let (session, who) = (Arc::clone(&paired.session), paired.who());
    let first_process = {
        let first = Arc::clone(&first);
        tokio::spawn(async move { first.send(paired, sent).await })
    };
    gate.reached().await;
    control.hold();
    session.transport().close();
    gate.release();
    drop(release);
    until("the first process pauses the upload", || {
        first
            .open(&who)
            .iter()
            .any(|view| view.state == companion_tauri::open_transfers::OpenState::Paused)
    })
    .await;
    first_process.abort();
    (key, first, who)
}

/// KR-REQ-13.12: an unfinished cancel that an earlier process recorded is read as cancel asked by the
/// application that starts next, and its first reach tells the host and removes the entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_restart_finishes_an_asked_cancel_and_shows_it_as_asked() {
    use kr_protocol::method::Method;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let bytes = pattern(5);
    let (key, first, who) = left_paused(&adopted, &phone, &control, &bytes).await;
    let asked = first
        .cancel(who.clone(), None, key)
        .await
        .expect("the earlier process records the cancel");
    assert_eq!(asked.state, "asked");

    let desk = desk_of(companion);
    let read = desk.open(&who);
    assert_eq!(read.len(), 1);
    assert_eq!(
        read[0].state,
        companion_tauri::open_transfers::OpenState::CancelAsked
    );

    let reached = testing::hold_at(who.device_id.get(), testing::Point::HostReached);
    control.stop_holding();
    control.release_all();
    // The host is reached: the reach has registered what it starts, and what it started is over
    // before anything is read.
    tokio::time::timeout(WATCHDOG, reached.until_passed(1))
        .await
        .expect("the host is reached");
    desk.idle().await;
    assert!(
        desk.open(&who).is_empty(),
        "the reach finished the cancel an earlier process recorded: no upload is open"
    );
    assert_eq!(
        control.sent(Method::UploadCancel),
        1,
        "the host is told once"
    );
    assert_eq!(host_open(&control), 0);
    assert_eq!(entries_in(&folder(&phone)), 0);
    adopted.stop().await;
}

/// KR-REQ-13.12: a restored upload whose cancel could not be recorded is still read as cancelled, and
/// the next reach finishes the cancel and never resumes the upload.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_restored_upload_whose_cancel_record_failed_is_finished_at_the_reach() {
    use kr_protocol::method::Method;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let bytes = pattern(5);
    let (key, _first, who) = left_paused(&adopted, &phone, &control, &bytes).await;
    let desk = desk_of(companion);
    let answer = {
        let _unwritable = Unwritable::new(&folder(&phone));
        desk.cancel(who.clone(), None, key).await
    }
    .expect("the cancel is answered");
    assert_eq!(answer.state, "asked");
    assert!(answer.said.is_some(), "the failed record is said");
    let read = desk.open(&who);
    assert_eq!(
        read[0].state,
        companion_tauri::open_transfers::OpenState::CancelAsked,
        "read as cancelled, not as waiting"
    );

    let reached = testing::hold_at(who.device_id.get(), testing::Point::HostReached);
    control.stop_holding();
    control.release_all();
    // The host is reached: the reach has registered what it starts, and what it started is over
    // before anything is read.
    tokio::time::timeout(WATCHDOG, reached.until_passed(1))
        .await
        .expect("the host is reached");
    desk.idle().await;
    assert!(
        desk.open(&who).is_empty(),
        "the reach finished the cancel and did not resume the upload: no upload is open"
    );
    assert_eq!(
        control.sent(Method::UploadCancel),
        1,
        "the host is told once"
    );
    assert_eq!(host_open(&control), 0, "the upload is not resumed");
    assert_eq!(entries_in(&folder(&phone)), 0);
    adopted.stop().await;
}

// ---- the freeing as work of the desk --------------------------------------------------------------

/// Account 2 has an upload sending on `desk`, held at its content, so that the host counts a place
/// for it.
async fn account_2_sending(
    adopted: &Adopted,
    desk: &Arc<Desk>,
    now: &Paired,
) -> (Arc<ChunkGate>, Releasing) {
    let bytes = pattern(5);
    let (content, gate, release) = gated(&bytes);
    let sent = request(adopted, &bytes, content, kr_ipc::new_uuid());
    let (desk, now) = (Arc::clone(desk), now.clone());
    tokio::spawn(async move { desk.send(now, sent).await });
    gate.reached().await;
    (gate, release)
}

/// What the freeing's cases stand on: a device with two accounts, and the places the host counts.
struct Places {
    adopted: Adopted,
    _phone: Phone,
    control: Arc<LinkControl>,
    desk: Arc<Desk>,
    /// Account 1, on the connection its uploads were paused on (it has ended).
    earlier: Paired,
    /// Account 2, on the connection in force.
    now: Paired,
    /// The paused uploads of account 1.
    keys: Vec<Uuid>,
    x_gate: Option<Arc<ChunkGate>>,
    _x_release: Option<Releasing>,
    /// The earlier process of the application that began account 1's kept upload, when the case
    /// stands on an entry that this desk holds no upload for.
    _first: Option<Arc<Desk>>,
}

impl Places {
    /// Account 1 left `count` paused uploads that the host still counts. With `sending` account 2
    /// has one more upload sending, so that the host counts two for the device with one paused upload.
    async fn start(count: usize, sending: bool) -> Self {
        use kr_client::services::AccountMark;

        let adopted = Adopted::start(1).await;
        let (phone, control) = phone_for(&adopted).await;
        let desk = desk_of(&phone.companion);
        let paired = paired_of(&phone.companion).await;
        let earlier = Paired {
            account: Some(AccountMark::from_bytes([1; 32])),
            ..paired.clone()
        };
        let newer = places_held_by(&adopted, &phone, &desk, &earlier, count).await;
        let now = Paired {
            account: Some(AccountMark::from_bytes([2; 32])),
            ..newer
        };
        let keys: Vec<Uuid> = desk
            .open(&earlier.who())
            .iter()
            .map(|view| view.key.parse().expect("a key"))
            .collect();
        assert_eq!(keys.len(), count, "account 1 left its uploads paused");
        let (mut x_gate, mut x_release) = (None, None);
        if sending {
            let (gate, release) = account_2_sending(&adopted, &desk, &now).await;
            (x_gate, x_release) = (Some(gate), Some(release));
        }
        Self {
            adopted,
            _phone: phone,
            control,
            desk,
            earlier,
            now,
            keys,
            x_gate,
            _x_release: x_release,
            _first: None,
        }
    }

    /// As `start(1, true)`, with account 1's upload kept in the folder by an earlier process: this
    /// desk holds no upload for it, as after a restart, and the host still counts its place.
    async fn start_kept() -> Self {
        use kr_client::services::AccountMark;

        let adopted = Adopted::start(1).await;
        let (phone, control) = phone_for(&adopted).await;
        let desk = desk_of(&phone.companion);
        let paired = paired_of(&phone.companion).await;
        let earlier = Paired {
            account: Some(AccountMark::from_bytes([1; 32])),
            ..paired.clone()
        };
        let first = Arc::new(Desk::default());
        first.keep_at(folder(&phone));
        let bytes = pattern(5);
        let (content, gate, release) = gated(&bytes);
        let sent = request(&adopted, &bytes, content, kr_ipc::new_uuid());
        let first_process = {
            let (first, earlier) = (Arc::clone(&first), earlier.clone());
            tokio::spawn(async move { first.send(earlier, sent).await })
        };
        gate.reached().await;
        earlier.session.transport().close();
        let newer = on_another_connection(&phone.companion, &earlier.session).await;
        until("the desk is told of the new connection", || {
            desk.holds_newest_for_test(&newer)
        })
        .await;
        gate.release();
        drop(release);
        until("the earlier process pauses the upload", || {
            first
                .open(&earlier.who())
                .iter()
                .any(|view| view.state == companion_tauri::open_transfers::OpenState::Paused)
        })
        .await;
        first_process.abort();
        let now = Paired {
            account: Some(AccountMark::from_bytes([2; 32])),
            ..newer
        };
        let keys: Vec<Uuid> = desk
            .open(&earlier.who())
            .iter()
            .map(|view| view.key.parse().expect("a key"))
            .collect();
        assert_eq!(keys.len(), 1, "account 1's upload is kept in the folder");
        assert_eq!(desk.held_count_for_test(), 0, "this desk holds no upload");
        let (x_gate, x_release) = account_2_sending(&adopted, &desk, &now).await;
        Self {
            adopted,
            _phone: phone,
            control,
            desk,
            earlier,
            now,
            keys,
            x_gate: Some(x_gate),
            _x_release: Some(x_release),
            _first: Some(first),
        }
    }

    /// Account 2's upload `key`, which the host refuses for the count of the device's open transfers.
    fn wanting(
        &self,
        key: Uuid,
    ) -> tokio::task::JoinHandle<companion_tauri::Result<kr_protocol::transfer::AttachmentHandle>>
    {
        let bytes = pattern(3);
        let sent = request(
            &self.adopted,
            &bytes,
            Arc::new(Held::new(bytes.clone())),
            key,
        );
        let (desk, now) = (Arc::clone(&self.desk), self.now.clone());
        tokio::spawn(async move { desk.send(now, sent).await })
    }

    /// Account 1 reaches the host on a connection that is `after` newer than the one in force.
    fn reach_of_account_1(&self, after: u64) -> Paired {
        let reached = Paired {
            link: self.now.link + after,
            account: self.earlier.account,
            ..self.now.clone()
        };
        self.desk.host_reached(reached.clone());
        reached
    }

    async fn end(self) {
        if let Some(gate) = &self.x_gate {
            gate.release();
        }
        self.adopted.stop().await;
    }
}

/// Waits, for at most the watchdog, until `count` operations are held at `gate`.
async fn arrived(gate: &testing::Gate, count: usize) {
    tokio::time::timeout(WATCHDOG, gate.until_arrived(count))
        .await
        .expect("the operation comes to the place the case holds");
}

async fn settled(desk: &Desk) {
    tokio::time::timeout(WATCHDOG, desk.idle())
        .await
        .expect("the desk's own tasks end");
}

/// Waits for `wait`, for at most the watchdog. A wait that never ends fails the case with a message
/// that names `what` it waited for, so that no case stands.
async fn within<T>(what: &str, wait: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(WATCHDOG, wait)
        .await
        .unwrap_or_else(|_| panic!("waited {WATCHDOG:?} for {what}"))
}

/// Whether the desk lists the upload `key` of `who` as published, with a handle of `byte_len`
/// bytes: the upload's own entry says the host published the file. A finish that the host refused
/// also takes the upload off the desk after one finish request, and lists nothing of the kind.
fn published_with_a_handle(desk: &Desk, who: &Who, key: Uuid, byte_len: usize) -> bool {
    use companion_tauri::open_transfers::OpenState;

    desk.open(who).iter().any(|view| {
        view.key == key.to_string()
            && view.state == OpenState::Published
            && view
                .handle
                .as_ref()
                .is_some_and(|handle| handle.byte_len.get() == byte_len as u64)
    })
}

/// Account 2's upload is refused for the count, the freeing stops the first of account 1's two
/// uploads and is held there, and the wanting upload is cancelled to its answer. Then the freeing is
/// let go and the desk is left to settle.
async fn wanting_upload_cancelled_during_the_freeing() -> (Places, usize) {
    use kr_protocol::method::Method;
    use testing::Awaited;

    let places = Places::start(2, false).await;
    let cancels = places.control.sent(Method::UploadCancel);
    let key = kr_ipc::new_uuid();
    let freeing = testing::hold_awaited(key, Awaited::Freeing);
    let sending = places.wanting(key);
    arrived(&freeing, 1).await;
    let stopping = places
        .keys
        .iter()
        .filter(|key| places.desk.phase_for_test(**key) == Some("stopping"))
        .count();
    assert_eq!(stopping, 1, "the freeing holds the first key it stopped");
    tokio::time::timeout(
        WATCHDOG,
        places
            .desk
            .cancel(places.now.who(), Some(places.now.clone()), key),
    )
    .await
    .expect("the cancel is answered")
    .expect("the cancel finds the upload");
    freeing.release();
    settled(&places.desk).await;
    tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the wanting send ends")
        .expect("the task ran")
        .expect_err("the wanting upload was cancelled");
    (places, cancels)
}

/// KR-REQ-13.12 (B1): a cancel of the upload that wants a place, while the freeing has one of the
/// other account's uploads stopped, leaves none stopped: the freeing is work of the desk's own, so it
/// finishes the key it holds, takes no further key for nobody, and the second upload is left paused.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_cancel_of_the_wanting_upload_during_the_freeing_leaves_no_other_upload_stopped()
 {
    use kr_protocol::method::Method;

    let (places, cancels) = wanting_upload_cancelled_during_the_freeing().await;
    for key in &places.keys {
        assert_ne!(
            places.desk.phase_for_test(*key),
            Some("stopping"),
            "no upload is left stopping"
        );
    }
    assert_eq!(
        places.control.sent(Method::UploadCancel) - cancels,
        1,
        "the host saw the first upload's cancel and no other"
    );
    let left = places.desk.open(&places.earlier.who());
    assert_eq!(left.len(), 1, "the first upload is gone");
    let second: Uuid = left[0].key.parse().expect("a key");
    assert_eq!(places.desk.phase_for_test(second), Some("paused"));
    places.end().await;
}

/// KR-REQ-13.12 (B6): the count of freed places survives the end of the wanting upload: the freeing
/// is a task of the desk's, so the cancel of the sender does not take the count with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_the_freed_count_survives_the_wanting_upload_ending() {
    let (places, _) = wanting_upload_cancelled_during_the_freeing().await;
    assert_eq!(
        places.desk.places_freed_for_test(),
        1,
        "the place the freeing freed is counted"
    );
    places.end().await;
}

/// KR-REQ-13.12 (B2): the account of an upload that the freeing has stopped reaches the host during
/// the freeing, and the host cannot be read for the upload: the decision section of the stop starts
/// the upload on the connection that came, and does not leave it paused with nothing to resume it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_reach_of_the_freed_uploads_account_during_the_freeing_resumes_it() {
    use kr_protocol::method::Method;
    use testing::Awaited;

    let places = Places::start(1, true).await;
    let a_key = places.keys[0];
    let key = kr_ipc::new_uuid();
    let freeing = testing::hold_awaited(key, Awaited::Freeing);
    let sending = places.wanting(key);
    arrived(&freeing, 1).await;
    assert_eq!(places.desk.phase_for_test(a_key), Some("stopping"));
    // The account signs in again on a newer connection while its upload is stopped: the reach skips it.
    let reached = places.reach_of_account_1(1_000);
    // The host's record cannot be read for the freeing.
    places.control.lose_only_the_answer_after(
        places.control.sent(Method::UploadStatus),
        Method::UploadStatus,
    );
    freeing.release();
    tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the wanting send ends")
        .expect("the task ran")
        .expect_err("nothing was freed, so the begin stays refused");
    settled(&places.desk).await;
    assert_eq!(
        places.desk.resumed_on_for_test(a_key),
        Some(reached.link),
        "the freed upload was resumed on the connection that came during the freeing"
    );
    places.end().await;
}

/// KR-REQ-13.12 (B3): a cancel that the freeing sent and that the host may have taken is recorded
/// first: the upload reads as cancel asked, nothing resumes it, and its account's reach finishes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_an_uncertain_cancel_stays_asked() {
    use companion_tauri::open_transfers::OpenState;
    use kr_protocol::method::Method;

    let places = Places::start(1, true).await;
    let a_key = places.keys[0];
    let cancels = places.control.sent(Method::UploadCancel);
    places
        .control
        .lose_only_the_answer_after(cancels, Method::UploadCancel);
    tokio::time::timeout(WATCHDOG, places.wanting(kr_ipc::new_uuid()))
        .await
        .expect("the wanting send ends")
        .expect("the task ran")
        .expect_err("the freeing was not told of the cancel, so nothing was freed");
    settled(&places.desk).await;
    let views = places.desk.open(&places.earlier.who());
    assert_eq!(views.len(), 1);
    assert_eq!(
        views[0].state,
        OpenState::CancelAsked,
        "the cancel the host may have taken was recorded before it was sent"
    );
    assert_eq!(places.desk.resumed_on_for_test(a_key), None);
    places.reach_of_account_1(1_000);
    settled(&places.desk).await;
    assert!(
        places.desk.open(&places.earlier.who()).is_empty(),
        "the reach finished the cancel"
    );
    assert_eq!(
        places.control.sent(Method::UploadCancel) - cancels,
        2,
        "the host was told again"
    );
    places.end().await;
}

/// KR-REQ-13.12 (B4): the freeing leaves an upload that is sending alone: its sender is not stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_the_freeing_leaves_a_sending_upload_alone() {
    use kr_client::services::AccountMark;
    use kr_protocol::method::Method;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let paired = paired_of(&phone.companion).await;
    let one = Paired {
        account: Some(AccountMark::from_bytes([1; 32])),
        ..paired.clone()
    };
    let two = Paired {
        account: Some(AccountMark::from_bytes([2; 32])),
        ..paired
    };
    let bytes = pattern(5);
    let a_key = kr_ipc::new_uuid();
    let waiting = testing::hold_at(a_key, testing::Point::CancelWaiting);
    let mut gates = Vec::new();
    let mut sends = Vec::new();
    for (paired, key) in [(&one, a_key), (&two, kr_ipc::new_uuid())] {
        let (content, gate, release) = gated(&bytes);
        let sent = request(&adopted, &bytes, content, key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        sends.push(tokio::spawn(async move { desk.send(paired, sent).await }));
        gate.reached().await;
        gates.push((gate, release));
    }
    let generation = desk.generation_for_test(a_key);
    assert!(generation.is_some());
    let cancels = control.sent(Method::UploadCancel);
    // Account 2's third upload is refused for the count, and the freeing meets account 1's sender.
    let wanting = {
        let sent = request(
            &adopted,
            &bytes,
            Arc::new(Held::new(bytes.clone())),
            kr_ipc::new_uuid(),
        );
        let (desk, two) = (Arc::clone(&desk), two.clone());
        tokio::spawn(async move { desk.send(two, sent).await })
    };
    until("the freeing has run its course or stops the sender", || {
        waiting.passed() >= 1 || wanting.is_finished()
    })
    .await;
    let (kept, phase, asked) = (
        desk.generation_for_test(a_key),
        desk.phase_for_test(a_key),
        waiting.passed(),
    );
    for (gate, _) in &gates {
        gate.release();
    }
    assert_eq!(asked, 0, "no stop of the sender was asked for");
    assert_eq!(kept, generation, "the sender's generation is unchanged");
    assert_eq!(phase, Some("sending"));
    assert_eq!(control.sent(Method::UploadCancel), cancels);
    wanting
        .await
        .expect("the task ran")
        .expect_err("nothing was freed, so the begin stays refused");
    for send in sends {
        tokio::time::timeout(WATCHDOG, send)
            .await
            .expect("the upload ends")
            .expect("the task ran")
            .expect("the sender that was left alone publishes");
    }
    adopted.stop().await;
}

/// KR-REQ-13.12 (B5): a freeing that panics still settles the sender: the sender is told nothing was
/// freed, does not ask the host again, and ends with the begin's refusal. No upload is left stopping.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_panic_in_the_freeing_still_settles_the_sender() {
    use kr_protocol::method::Method;
    use testing::{Fault, Point};

    let places = Places::start(1, true).await;
    let a_key = places.keys[0];
    let key = kr_ipc::new_uuid();
    let _armed = testing::arm(key, Fault::PanicInFreeing);
    let exited = testing::hold_at(key, Point::SenderExit);
    let begins = places.control.sent(Method::UploadBegin);
    let sending = places.wanting(key);
    tokio::time::timeout(WATCHDOG, exited.until_passed(1))
        .await
        .expect("the sender ends");
    assert_eq!(
        places.desk.phase_for_test(key),
        None,
        "the sender settled: the upload is no longer held"
    );
    assert_eq!(
        places.control.sent(Method::UploadBegin) - begins,
        1,
        "the begin was not asked again"
    );
    assert_eq!(places.desk.phase_for_test(a_key), Some("paused"));
    tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the send answers")
        .expect("the task ran")
        .expect_err("the begin's refusal");
    places.end().await;
}

/// KR-REQ-13.12 (B7): a start candidate that a reach read before the freeing recorded the cancel is
/// refused after it: the host sees no resume of an upload whose cancel it may have taken.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_start_candidate_read_before_the_mark_is_refused_after_it() {
    use companion_tauri::open_transfers::OpenState;
    use kr_protocol::method::Method;
    use testing::Point;

    let places = Places::start(1, true).await;
    let a_key = places.keys[0];
    // Account 1's reach reads the paused upload as a candidate and is held at the claim. Its
    // connection has the number of the one in force, so it does not become the newest. The equal
    // number is a device of the rig: the owner gives each installation its own number, and the case
    // checks that the atomic mark, not the order of the connections, refuses the start.
    let claiming = testing::hold_at(a_key, Point::Claiming);
    let reached = Paired {
        account: places.earlier.account,
        ..places.now.clone()
    };
    let reach = {
        let (desk, reached) = (Arc::clone(&places.desk), reached);
        tokio::task::spawn_blocking(move || desk.host_reached(reached))
    };
    tokio::time::timeout(WATCHDOG, claiming.until_passed(1))
        .await
        .expect("the reach holds its candidate");
    // The freeing records the cancel for the upload, and the host does not answer it.
    places.control.lose_only_the_answer_after(
        places.control.sent(Method::UploadCancel),
        Method::UploadCancel,
    );
    tokio::time::timeout(WATCHDOG, places.wanting(kr_ipc::new_uuid()))
        .await
        .expect("the wanting send ends")
        .expect("the task ran")
        .expect_err("nothing was freed");
    settled(&places.desk).await;
    assert_eq!(places.desk.phase_for_test(a_key), Some("paused"));
    claiming.release();
    tokio::time::timeout(WATCHDOG, reach)
        .await
        .expect("the reach ends")
        .expect("the reach ran");
    settled(&places.desk).await;
    assert_eq!(
        places.desk.resumed_on_for_test(a_key),
        None,
        "the candidate was refused: the upload was not resumed"
    );
    assert_eq!(places.desk.phase_for_test(a_key), Some("paused"));
    assert_eq!(
        places.desk.open(&places.earlier.who())[0].state,
        OpenState::CancelAsked
    );
    places.end().await;
}

/// KR-REQ-13.12 (M2): a reach reads the host's record of an upload that the freeing then marks as
/// cancelled, and does not start it. The restart reads the record (the host holds the upload, so it
/// is still receiving) and waits for the key's turn, which the freeing holds. The freeing records the
/// cancel and the host does not answer it; the barrier's attempt on the reach's connection is not
/// answered either, so the marked entry is still there when the restart has the turn. It finds the
/// mark, and finishes the cancel on its own connection: the entry is gone and the host was asked a
/// third time.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_act_on_does_not_start_an_entry_the_freeing_marked_after_its_status_read() {
    use companion_tauri::open_transfers::OpenState;
    use kr_protocol::method::Method;
    use testing::{Awaited, Point};

    let places = Places::start_kept().await;
    let a_key = places.keys[0];
    let cancels = places.control.sent(Method::UploadCancel);
    let key = kr_ipc::new_uuid();
    let freeing = testing::hold_awaited(key, Awaited::Freeing);
    let before_tail = testing::hold_awaited(a_key, Awaited::BeforeTail);
    let sending = places.wanting(key);
    arrived(&freeing, 1).await;
    // The freeing holds the kept entry's turn. Account 1 reaches the host: the restart reads the
    // host's record of the upload, then asks for the turn.
    let wanted = testing::hold_at(a_key, Point::TurnWanted);
    places.reach_of_account_1(1_000);
    tokio::time::timeout(WATCHDOG, wanted.until_passed(1))
        .await
        .expect("the restart waits for the entry's turn");
    // The host does not answer a cancel: the freeing's, nor the attempt that follows it.
    places
        .control
        .lose_the_answer_to(Some(Method::UploadCancel));
    freeing.release();
    arrived(&before_tail, 1).await;
    assert_eq!(
        places.control.sent(Method::UploadCancel) - cancels,
        2,
        "the freeing and the attempt on the reach's connection both asked the host"
    );
    assert_eq!(
        places.desk.open(&places.earlier.who())[0].state,
        OpenState::CancelAsked,
        "the entry is marked and stays"
    );
    places.control.lose_the_answer_to(None);
    before_tail.release();
    tokio::time::timeout(WATCHDOG, sending)
        .await
        .expect("the wanting send ends")
        .expect("the task ran")
        .expect_err("nothing was freed");
    settled(&places.desk).await;
    assert!(
        places.desk.open(&places.earlier.who()).is_empty(),
        "the restart finished the cancel the freeing recorded: the entry is gone"
    );
    assert_eq!(
        places.control.sent(Method::UploadCancel) - cancels,
        3,
        "the host was asked a third time, by the restart"
    );
    assert_eq!(
        places.desk.phase_for_test(a_key),
        None,
        "nothing was started"
    );
    places.end().await;
}

// ---- the draft a prompt ends -----------------------------------------------------------------------

/// KR-REQ-23.41 (E1): a prompt that the host applied ends the local draft even when the main
/// connection ended after the draft's text was set: the account is read before the prompt is sent
/// and needs no connection, and the prompt goes on the session's own link.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_a_prompt_applied_after_the_main_connection_ended_ends_the_local_draft() {
    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let taken = Arc::new(net_support::worker::Upstream::default());
    let instance = adopted.workers[0].register_agent_on(Arc::clone(&taken) as _);
    let session = adopted.workers[0].session_id;
    companion
        .call(
            "session_open",
            json!({ "sessionId": session.to_string(), "grantId": null, "opening": "screen" }),
        )
        .expect("the session opens");
    let draft = made_draft(&bind(companion, session, &handed(companion)).expect("a bind"));
    set_text(companion, session, "the text").expect("the text reaches the draft");
    assert_eq!(drafts_in(&folder(&phone)), 1, "the draft is kept");
    let pressed = current_shown(companion, session).unwrap();
    // The main connection ends and stays down; the session's own link is up.
    let main = paired_of(companion).await;
    control.hold();
    main.session.transport().close();
    until("the main connection has ended", || {
        companion
            .call("connection_state", json!({}))
            .is_ok_and(|state| state["connected"] != true)
    })
    .await;
    let applied = companion
        .call(
            "agent_prompt_submit",
            json!({
                "params": draft_prompt(session, instance, draft), "expected":pressed,
                "opening": "screen",
            }),
        )
        .expect("the prompt is applied over the session's own link");
    assert_eq!(taken.prompts().len(), 1, "the agent has the prompt");
    assert_retired(&phone, &applied["action_id"]);
    let proof: Value = serde_json::from_slice(&draft_file(&phone).1).unwrap();
    assert_eq!(proof["draftId"], json!(draft));
    let drafts = companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_drafts();
    let view = drafts.kept(&main, session).unwrap();
    assert!(
        !view.made && view.attachments.is_empty(),
        "the draft and its attachment are gone"
    );
    control.stop_holding();
    adopted.stop().await;
}

async fn applied_for(
    drafts: &companion_tauri::paired_drafts::Drafts,
    paired: &Paired,
    session: kr_protocol::ids::SessionId,
    id: kr_protocol::ids::DraftId,
) {
    let view = json!(drafts.kept(paired, session).unwrap());
    let mut expected = remove_shown(session, &view)["expected"].clone();
    expected["draftId"] = json!(id);
    let shown = serde_json::from_value(expected).unwrap();
    let answer = drafts
        .send_shown(&paired.who(), session, &shown, async {
            Ok(companion_tauri::commands::Settled {
                receipt: None,
                action_id: None,
                value: Some(json!({})),
                answer_lost: false,
            })
        })
        .await;
    assert_eq!(answer.is_ok(), view["draftId"] == json!(id));
}

/// The draft entries `drafts` keeps for `session`, as a person of each account would see them.
fn draft_made(
    drafts: &companion_tauri::paired_drafts::Drafts,
    paired: &Paired,
    session: kr_protocol::ids::SessionId,
) -> bool {
    drafts
        .kept(paired, session)
        .expect("the entry is read")
        .made
}

/// KR-REQ-23.41 (E2): the prompt that was applied for a draft ends the entry kept for that draft,
/// and an entry kept for another draft stays: another bind made it after the prompt was written.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_a_sent_prompt_ends_the_entry_of_its_own_draft_only() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let paired = paired_of(companion).await;
    let session = adopted.workers[0].session_id;
    let drafts = companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_drafts();
    let kept_for = kr_protocol::ids::DraftId::new(kr_ipc::new_uuid());
    drafts.keep_for_test(
        &paired,
        session,
        &net_support::on_the_session(&adopted.host, session),
        Some(kept_for),
        Some(kr_protocol::ids::DraftRevision::new(1)),
    );
    let other = kr_protocol::ids::DraftId::new(kr_ipc::new_uuid());
    applied_for(&drafts, &paired, session, other).await;
    assert!(
        draft_made(&drafts, &paired, session),
        "the entry of another draft stays"
    );
    applied_for(&drafts, &paired, session, kept_for).await;
    assert!(
        !draft_made(&drafts, &paired, session),
        "the entry of the draft the prompt named ends"
    );
    adopted.stop().await;
}

/// KR-REQ-23.41 (E3): the entry that ends is the one of the account the prompt was made under: an
/// account that signs in after the prompt was written does not end, or keep, the earlier account's.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_23_41_a_sent_prompt_ends_the_entry_of_the_account_it_was_made_under() {
    use kr_client::services::AccountMark;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let paired = paired_of(companion).await;
    let session = adopted.workers[0].session_id;
    let drafts = companion
        .app
        .state::<companion_tauri::AppState>()
        .paired_drafts();
    let one = Paired {
        account: Some(AccountMark::from_bytes([1; 32])),
        ..paired.clone()
    };
    let two = Paired {
        account: Some(AccountMark::from_bytes([2; 32])),
        ..paired
    };
    let (first, second) = (
        kr_protocol::ids::DraftId::new(kr_ipc::new_uuid()),
        kr_protocol::ids::DraftId::new(kr_ipc::new_uuid()),
    );
    for (account, draft) in [(&one, first), (&two, second)] {
        drafts.keep_for_test(
            account,
            session,
            &net_support::on_the_session(&adopted.host, session),
            Some(draft),
            Some(kr_protocol::ids::DraftRevision::new(1)),
        );
    }
    // The second account names the first's draft: its own entry is another draft, and the first's
    // is another account's.
    applied_for(&drafts, &two, session, first).await;
    assert!(
        draft_made(&drafts, &one, session),
        "another account's entry stays"
    );
    assert!(draft_made(&drafts, &two, session));
    applied_for(&drafts, &one, session, first).await;
    assert!(
        !draft_made(&drafts, &one, session),
        "the entry of the account the prompt was made under ends"
    );
    assert!(
        draft_made(&drafts, &two, session),
        "the other account's stays"
    );
    adopted.stop().await;
}

// ---- the transfers a record of the account holds ---------------------------------------------------

/// A published upload that `paired`'s account made, kept as an entry, and its handle.
async fn published_for(
    adopted: &Adopted,
    desk: &Arc<Desk>,
    paired: &Paired,
) -> kr_protocol::transfer::AttachmentHandle {
    let bytes = vec![7_u8; 64];
    let sent = request(
        adopted,
        &bytes,
        Arc::new(Held::new(bytes.clone())),
        kr_ipc::new_uuid(),
    );
    desk.send(paired.clone(), sent)
        .await
        .expect("the upload is published")
}

/// The draft's attachment for `handle`, written as the command writes it before it ends the
/// upload's entry.
async fn attached_as(
    adopted: &Adopted,
    drafts: &companion_tauri::paired_drafts::Drafts,
    paired: &Paired,
    session: kr_protocol::ids::SessionId,
    handle: &kr_protocol::transfer::AttachmentHandle,
) -> kr_protocol::ids::DraftId {
    let bind: companion_tauri::paired_drafts::Bind = serde_json::from_value(json!({
        "session_id": session.to_string(),
        "text": "see the file",
        "transfer_id": handle.transfer_id,
        "contribution": contribution(),
    }))
    .expect("a bind");
    drafts
        .bind(
            paired.clone(),
            net_support::on_the_session(&adopted.host, session),
            bind,
        )
        .await
        .expect("the bind")
        .draft_id
}

/// KR-REQ-13.12 (F1, F2): a transfer is the signed-in account's to read only while a record of that
/// account holds it. The upload's entry holds it, then the draft's attachment, and between the bind
/// (which writes the attachment) and the end of the entry both do, so no moment shows it as free;
/// another account of the device finds no record of its own, although the host would answer it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_transfer_is_held_by_the_account_whose_record_names_it() {
    use kr_client::services::AccountMark;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let state = companion.app.state::<companion_tauri::AppState>();
    let drafts = state.paired_drafts();
    let paired = paired_of(companion).await;
    let one = Paired {
        account: Some(AccountMark::from_bytes([1; 32])),
        ..paired.clone()
    };
    let two = Paired {
        account: Some(AccountMark::from_bytes([2; 32])),
        ..paired.clone()
    };
    let session = adopted.workers[0].session_id;
    let handle = published_for(&adopted, &desk, &one).await;
    let id = handle.transfer_id;
    assert!(
        state.holds_transfer(&one.who(), id),
        "the account's own entry holds it"
    );
    assert!(
        !state.holds_transfer(&two.who(), id),
        "another account's call finds no record of its own"
    );
    attached_as(&adopted, &drafts, &one, session, &handle).await;
    assert!(
        desk.holds(&one.who(), id) && drafts.holds(&one.who(), id),
        "between the bind and the end of the entry both records hold it"
    );
    desk.bound(&one.who(), id).await;
    assert!(!desk.holds(&one.who(), id), "the entry ended with the bind");
    assert!(
        state.holds_transfer(&one.who(), id),
        "the draft's attachment holds it after the entry ended"
    );
    assert!(
        !state.holds_transfer(&two.who(), id),
        "the bound upload's id is not another account's to read"
    );
    let none = Paired {
        account: None,
        ..paired
    };
    assert!(
        state.holds_transfer(
            &none.who(),
            kr_protocol::ids::TransferId::new(kr_ipc::new_uuid())
        ),
        "on a host with no organisation nothing is compared"
    );
    adopted.stop().await;
}

/// KR-REQ-13.12 (F3): after send or deliberate Clear no local record remains.
/// A sweep must keep an unsent attachment. The membership suite also covers
/// the signed-in account's status across a sweep and an explicit Clear.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_the_status_is_refused_after_the_last_local_record_ends() {
    use kr_client::services::AccountMark;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let state = companion.app.state::<companion_tauri::AppState>();
    let drafts = state.paired_drafts();
    let one = Paired {
        account: Some(AccountMark::from_bytes([1; 32])),
        ..paired_of(companion).await
    };
    let session = adopted.workers[0].session_id;
    clear_screen(companion, session);
    for ending in ["sent", "discarded", "swept"] {
        // A Clear uses the pairing that owns the screen. Send and sweep retain
        // the separate account fixture.
        let one = if ending == "discarded" {
            paired_of(companion).await
        } else {
            one.clone()
        };
        let handle = published_for(&adopted, &desk, &one).await;
        let id = handle.transfer_id;
        let draft = attached_as(&adopted, &drafts, &one, session, &handle).await;
        desk.bound(&one.who(), id).await;
        assert!(state.holds_transfer(&one.who(), id), "held ({ending})");
        match ending {
            "sent" => applied_for(&drafts, &one, session, draft).await,
            "discarded" => {
                let seen = kept(companion, session).await;
                assert_eq!(kept_transfer_order(&seen), [id]);
                companion
                    .call("draft_end", remove_shown(session, &seen))
                    .expect("the draft is discarded");
            }
            _ => {
                drafts.sweep(one.clone(), &[], &pairing_in_force).await;
                assert!(state.holds_transfer(&one.who(), id));
                assert!(drafts.holds(&one.who(), id));
                assert_eq!(drafts.kept(&one, session).unwrap().draft_id, Some(draft));
                continue;
            }
        }
        assert!(!desk.holds(&one.who(), id));
        assert!(!drafts.holds(&one.who(), id));
        if one.account.is_some() {
            assert!(
                !state.holds_transfer(&one.who(), id),
                "no record holds the transfer after the draft was {ending}"
            );
        }
    }
    adopted.stop().await;
}

/// Waits, within the watchdog, until `count` threads have come to the hold.
async fn passed(hold: &testing::Hold, count: usize) {
    tokio::time::timeout(WATCHDOG, hold.until_passed(count))
        .await
        .expect("the operation comes to the place the case holds");
}

/// What the folder holds after a reach over an entry that never got an identifier.
struct AfterTheReach {
    copy: Option<Vec<u8>>,
    entries: usize,
}

/// An entry that asked for its reservation and never got an identifier, with its copy, left in the
/// folder before a reach. `held` names the pairing in force as its owner, or an identity that no
/// record of the host names. Returns what the folder holds after the reach; the case judges it.
async fn reach_over_an_entry_with_no_identifier(held: bool) -> AfterTheReach {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let paired = paired_of(&phone.companion).await;
    let desk = desk_of(&phone.companion);
    let root = folder(&phone);
    let key = kr_ipc::new_uuid();
    let (environment_id, device_id) = if held {
        (paired.environment_id, paired.device_id)
    } else {
        (
            kr_protocol::ids::EnvironmentId::new(kr_ipc::new_uuid()),
            kr_protocol::ids::DeviceId::new(kr_ipc::new_uuid()),
        )
    };
    testing::keep(
        &root,
        key,
        environment_id,
        device_id,
        None,
        net_support::on_the_host(&adopted.host),
        None,
        testing::Got::Beginning,
        10,
        Held::new(vec![0; 10]).digest(),
        testing::Where::Copy,
    );
    testing::keep_copy(&root, key, &[0; 10]);
    tokio::time::timeout(WATCHDOG, desk.restart(paired))
        .await
        .expect("the reach ends");
    let after = AfterTheReach {
        copy: testing::read_copy(&root, key),
        entries: entries_in(&root),
    };
    adopted.stop().await;
    after
}

/// KR-REQ-13.12 (F6): the copy of an upload whose reservation was asked for and never answered stays
/// at a reach when no record of the host names its identity: the bytes may be the only copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_reach_keeps_the_copy_of_an_entry_that_never_got_an_identifier_when_no_record_names_its_identity()
 {
    let after = reach_over_an_entry_with_no_identifier(false).await;
    assert_eq!(
        after.copy,
        Some(vec![0; 10]),
        "the copy of an upload that never got an identifier stays"
    );
    assert_eq!(after.entries, 1, "its entry stays");
}

/// KR-REQ-13.12 (F6): the same for an entry of the pairing in force, which the page offers to cancel.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_reach_keeps_the_copy_of_an_entry_that_never_got_an_identifier_when_its_identity_is_held()
 {
    let after = reach_over_an_entry_with_no_identifier(true).await;
    assert_eq!(
        after.copy,
        Some(vec![0; 10]),
        "the copy of an upload that never got an identifier stays"
    );
    assert_eq!(after.entries, 1, "its entry stays");
}

/// KR-REQ-13.12 (F6): a published upload's copy is still spare: the host holds the bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_reach_still_removes_the_copy_of_a_published_entry() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let paired = paired_of(&phone.companion).await;
    let desk = desk_of(&phone.companion);
    let root = folder(&phone);
    let (published, bytes) = published_with_a_lost_answer(&adopted, &phone).await;
    tokio::time::timeout(WATCHDOG, desk.restart(paired.clone()))
        .await
        .expect("the first reach ends");
    testing::keep_copy(&root, published, &bytes);
    assert_eq!(copies_in(&root), 1, "the stray copy is there");
    tokio::time::timeout(WATCHDOG, desk.restart(paired))
        .await
        .expect("the second reach ends");
    assert_eq!(copies_in(&root), 0, "a published upload keeps no copy");
    adopted.stop().await;
}

/// What a case sets up before a cleanup's work panics.
#[derive(Clone, Copy)]
struct PanickingCleanup {
    /// The copy is placed and the send waits before its start; otherwise the copy is written beside
    /// its name and held there.
    after_copy: bool,
    /// The fault of the send's own end. With none the send's start is refused, because the cleanup
    /// holds the upload stopped.
    fault: Option<testing::Fault>,
    /// The newest connection the desk knows belongs to another account of the host, so that the
    /// cleanup's resolution has no connection to start the upload on.
    other_account: bool,
}

/// The schedule of a panicking cleanup at the moment its resolution has run. The case judges the
/// upload's phase; `finish` then runs the rest of the schedule and ends the desk.
struct Resolved {
    /// The upload's phase once the resolution has run.
    phase: Option<&'static str>,
    placed: bool,
    root: PathBuf,
    desk: Arc<Desk>,
    sender: Arc<testing::Hold>,
    /// Lets a thread held at the sender's first line go on when the schedule ends, so that a case
    /// that fails first leaves none held.
    _lets_go: LetsGo,
    sender_of: Paired,
    adopted: Adopted,
    _phone: Phone,
    _control: Arc<LinkControl>,
    /// The faults stay armed until the schedule ends.
    _faults: (testing::Armed, Option<testing::Armed>),
}

/// What a reach of the upload's account found after the resolution, for an upload whose copy was
/// never placed.
struct AfterALaterReach {
    senders: usize,
    copies: usize,
    entries: usize,
}

impl Resolved {
    /// Checks that the resolution started no sender for the upload the cleanup kept, runs the later
    /// reach (only for an upload whose copy was never placed), and ends the desk.
    async fn finish(self) -> Option<AfterALaterReach> {
        let Resolved {
            placed,
            root,
            desk,
            sender,
            sender_of,
            adopted,
            _phone,
            _control,
            _faults,
            ..
        } = self;
        assert_eq!(
            sender.passed(),
            0,
            "the resolution started a sender for an upload that the cleanup kept"
        );
        let later = if placed {
            None
        } else {
            // A reach of the upload's account afterwards finds nothing to start.
            desk.host_reached(Paired {
                link: sender_of.link + 2,
                ..sender_of.clone()
            });
            settled(&desk).await;
            Some(AfterALaterReach {
                senders: sender.passed(),
                copies: copies_in(&root),
                entries: entries_in(&root),
            })
        };
        sender.release();
        settled(&desk).await;
        desk.sends_idle().await;
        adopted.stop().await;
        later
    }
}

/// A cleanup whose work will panic comes while a send's copy is on its way. The cleanup waits for the
/// send's task and does not begin its work, decide or start a sender until the task is over; and the
/// send's own end removes nothing. Returns the schedule at the moment the cleanup's resolution has
/// run; the case judges what the resolution did with an upload whose copy was never placed.
async fn a_cleanup_whose_work_panics_waits_for_the_send(setup: PanickingCleanup) -> Resolved {
    a_cleanup_whose_work_panics_waits_for_a_send(setup, false).await
}

/// As [`a_cleanup_whose_work_panics_waits_for_the_send`], for a send that keeps its file by its path
/// (`path`): it writes no copy and no entry before its sender's first write.
async fn a_cleanup_whose_work_panics_waits_for_a_send(
    setup: PanickingCleanup,
    path: bool,
) -> Resolved {
    use testing::{Awaited, Fault, Point};

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let paired = paired_of(&phone.companion).await;
    let root = folder(&phone);
    let sender_of = if setup.other_account {
        on_account(&paired, 1, 0)
    } else {
        paired.clone()
    };
    let key = kr_ipc::new_uuid();
    let bytes = vec![5_u8; 16];
    let gate = desk.hold_after_copy_for_test();
    let after = testing::hold_at(key, Point::AfterCopy);
    let staged = testing::hold_at(key, Point::CopyStaged);
    if setup.after_copy {
        staged.release();
    } else {
        gate.add_permits(1);
    }
    let waiting = testing::hold_at(key, Point::PlacingWaited);
    let stopped = testing::hold_at(key, Point::Stopped);
    let tail = testing::hold_awaited(key, Awaited::BeforeTail);
    // No sender may start for an upload that the cleanup kept: a thread that comes to this hold is
    // a failure, and `finish` and the drop of the schedule let any such thread go.
    let sender = testing::hold_at(key, Point::SenderStarting);
    let lets_go = LetsGo(Arc::clone(&sender));
    let panics = testing::arm(key, Fault::PanicInWork);
    let fault = setup.fault.map(|fault| testing::arm(key, fault));
    let send = {
        let mut sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        if path {
            sent.keeping = Keeping::Path(PathBuf::from("a-file-that-this-case-never-reads"));
        }
        let (desk, sender_of) = (Arc::clone(&desk), sender_of.clone());
        tokio::spawn(async move { desk.send(sender_of, sent).await })
    };
    if setup.after_copy {
        passed(&after, 1).await;
    } else {
        passed(&staged, 1).await;
    }
    if setup.other_account {
        // Another account's connection is the newest the desk knows for the host.
        desk.host_reached(on_account(&paired, 2, 1));
        settled(&desk).await;
    }
    desk.forgotten(paired.device_id);
    passed(&waiting, 1).await;
    assert_eq!(
        desk.phase_for_test(key),
        Some("stopping"),
        "the cleanup holds the upload while it waits for the copy"
    );
    assert_eq!(
        stopped.passed(),
        0,
        "the cleanup's work does not begin while the copy is on its way"
    );
    assert_eq!(
        sender.passed(),
        0,
        "no sender starts while the copy is on its way"
    );
    if setup.after_copy {
        gate.add_permits(1);
    } else {
        staged.release();
    }
    let ended = within("the send's answer", send)
        .await
        .expect("the task ran");
    assert!(
        ended.is_err(),
        "the send of a stopped upload is not answered with a handle"
    );
    passed(&stopped, 1).await;
    // The cleanup's work begins after the send's task is over, and nothing is removed yet.
    desk.sends_idle().await;
    // An upload that keeps its file by its path has no copy and, before its sender's first write,
    // no entry.
    let placed = !path && !matches!(setup.fault, Some(Fault::CopyFails));
    assert_eq!(
        testing::read_copy(&root, key).is_some(),
        placed,
        "the send's own end left what the cleanup keeps"
    );
    assert_eq!(
        entries_in(&root),
        usize::from(placed),
        "the entry of an admitted upload exists once its copy is placed"
    );
    stopped.release();
    // The work panics before the decision.
    arrived(&tail, 1).await;
    tail.release();
    settled(&desk).await;
    let phase = desk.phase_for_test(key);
    assert_ne!(
        phase,
        Some("stopping"),
        "the cleanup's resolution ended its stop"
    );
    Resolved {
        phase,
        placed,
        root,
        desk,
        sender,
        _lets_go: lets_go,
        sender_of,
        adopted,
        _phone: phone,
        _control,
        _faults: (panics, fault),
    }
}

/// What ends a send of an admitted upload by its own fault, with its copy placed or not.
#[derive(Clone, Copy)]
enum SendEnd {
    /// The start is refused because a cleanup holds the upload stopped.
    Refused,
    /// The directory flush after the copy's rename fails: the copy is placed and the write fails.
    Flush,
    /// The task of the send panics after the copy is placed.
    Panic,
}

/// The schedule of a forget at the moment its work has begun, after the send of the upload ended by
/// its own fault. The case judges what the send's own end left; `finish` then lets the work run and
/// ends the desk.
struct AtTheForgetsWork {
    /// The upload's copy, read when the work began.
    copy: Option<Vec<u8>>,
    /// The bytes the send carried.
    bytes: Vec<u8>,
    /// The entries in the folder, read when the work began.
    entries: usize,
    key: Uuid,
    root: PathBuf,
    desk: Arc<Desk>,
    stopped: Arc<testing::Hold>,
    /// The send's task: whether the desk refused the send.
    send: tokio::task::JoinHandle<bool>,
    adopted: Adopted,
    _phone: Phone,
    _control: Arc<LinkControl>,
    _fault: Option<testing::Armed>,
}

/// What the folder and the desk hold once the forget's work has run.
struct AfterTheForget {
    refused: bool,
    copies: usize,
    entries: usize,
    ended: bool,
}

impl AtTheForgetsWork {
    /// Lets the work run, waits for the send's answer and for the desk to settle, and ends the desk.
    async fn finish(self) -> AfterTheForget {
        let AtTheForgetsWork {
            key,
            root,
            desk,
            stopped,
            send,
            adopted,
            _phone,
            _control,
            _fault,
            ..
        } = self;
        stopped.release();
        settled(&desk).await;
        let refused = tokio::time::timeout(WATCHDOG, send)
            .await
            .expect("the send answers")
            .expect("the task ran");
        let after = AfterTheForget {
            refused,
            copies: copies_in(&root),
            entries: entries_in(&root),
            ended: desk.generation_for_test(key).is_none(),
        };
        adopted.stop().await;
        after
    }
}

/// The cleanup that keeps the pair of an upload that is held.
#[derive(Clone, Copy)]
enum Cleanup {
    /// The person forgot the host the upload goes to.
    Forget,
    /// A later pairing of the same host replaced the upload's pairing.
    Supersede,
}

/// A forget, or a replaced pairing, stops an admitted upload whose copy is on its way, and the send
/// then ends by `end`. The cleanup has marked the upload kept before it waits for the copy, so the
/// send's own end removes neither the entry nor the copy: both stand when the cleanup's work
/// begins, and the work removes them. Returns the schedule at the moment the work has begun.
async fn a_cleanup_at_the_sends_own_end(cleanup: Cleanup, end: SendEnd) -> AtTheForgetsWork {
    use testing::{Fault, Point};

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let paired = paired_of(&phone.companion).await;
    let root = folder(&phone);
    let key = kr_ipc::new_uuid();
    let bytes = vec![5_u8; 16];
    let staged = testing::hold_at(key, Point::CopyStaged);
    let waiting = testing::hold_at(key, Point::PlacingWaited);
    let stopped = testing::hold_at(key, Point::Stopped);
    let fault = match end {
        SendEnd::Refused => None,
        SendEnd::Flush => Some(testing::arm(key, Fault::CopyFlushFails)),
        SendEnd::Panic => Some(testing::arm(key, Fault::PanicInSend)),
    };
    let send = {
        let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await.is_err() })
    };
    passed(&staged, 1).await;
    match cleanup {
        Cleanup::Forget => desk.forgotten(paired.device_id),
        Cleanup::Supersede => desk.host_reached(newer_pairing(&paired)),
    }
    passed(&waiting, 1).await;
    staged.release();
    passed(&stopped, 1).await;
    AtTheForgetsWork {
        copy: testing::read_copy(&root, key),
        bytes,
        entries: entries_in(&root),
        key,
        root,
        desk,
        stopped,
        send,
        adopted,
        _phone: phone,
        _control,
        _fault: fault,
    }
}

/// KR-REQ-13.12 (F7): a send whose start is refused by the cleanup that holds its upload stopped
/// removes nothing of the pair the cleanup keeps.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_sends_own_end_leaves_the_kept_pair_when_its_start_is_refused() {
    let work = a_cleanup_at_the_sends_own_end(Cleanup::Forget, SendEnd::Refused).await;
    assert_eq!(
        work.copy,
        Some(work.bytes.clone()),
        "the send's own end left the copy the forget kept"
    );
    assert_eq!(work.entries, 1, "and its entry");
    let after = work.finish().await;
    assert!(after.refused, "the stopped send is refused");
    assert_eq!(after.copies, 0, "the forget's work removed the copy");
    assert_eq!(after.entries, 0, "and the entry");
    assert!(after.ended, "and ended the upload");
}

/// KR-REQ-13.12 (F7): the same when the write of the copy fails after the rename.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_sends_own_end_leaves_the_kept_pair_when_its_copy_write_fails() {
    let work = a_cleanup_at_the_sends_own_end(Cleanup::Forget, SendEnd::Flush).await;
    assert_eq!(
        work.copy,
        Some(work.bytes.clone()),
        "the send's own end left the copy the forget kept"
    );
    assert_eq!(work.entries, 1, "and its entry");
    let after = work.finish().await;
    assert!(after.refused, "the stopped send is refused");
    assert_eq!(after.copies, 0, "the forget's work removed the copy");
    assert_eq!(after.entries, 0, "and the entry");
    assert!(after.ended, "and ended the upload");
}

/// KR-REQ-13.12 (F7): the same when the send's task panics.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_sends_own_end_leaves_the_kept_pair_when_its_task_panics() {
    let work = a_cleanup_at_the_sends_own_end(Cleanup::Forget, SendEnd::Panic).await;
    assert_eq!(
        work.copy,
        Some(work.bytes.clone()),
        "the send's own end left the copy the forget kept"
    );
    assert_eq!(work.entries, 1, "and its entry");
    let after = work.finish().await;
    assert!(after.refused, "the stopped send is refused");
    assert_eq!(after.copies, 0, "the forget's work removed the copy");
    assert_eq!(after.entries, 0, "and the entry");
    assert!(after.ended, "and ended the upload");
}

/// KR-REQ-13.12 (F7): the same for the cleanup of a replaced pairing: a send whose start is refused
/// removes nothing of the pair that the supersede keeps.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_sends_own_end_leaves_the_pair_a_replaced_pairing_kept() {
    let work = a_cleanup_at_the_sends_own_end(Cleanup::Supersede, SendEnd::Refused).await;
    assert_eq!(
        work.copy,
        Some(work.bytes.clone()),
        "the send's own end left the copy the replaced pairing's cleanup kept"
    );
    assert_eq!(work.entries, 1, "and its entry");
    let after = work.finish().await;
    assert!(after.refused, "the stopped send is refused");
    assert_eq!(after.copies, 0, "the cleanup's work removed the copy");
    assert_eq!(after.entries, 0, "and the entry");
    assert!(after.ended, "and ended the upload");
}

/// KR-REQ-13.12 (F7): the entry of an admitted upload is on disk before its copy is given its name,
/// so a crash between the two leaves an entry and no copy, never a copy and no entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_the_entry_of_an_admitted_upload_is_written_before_its_copy_is_named() {
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let paired = paired_of(&phone.companion).await;
    let root = folder(&phone);
    let key = kr_ipc::new_uuid();
    let bytes = vec![5_u8; 16];
    let before = testing::hold_at(key, Point::BeforePlace);
    let sender = testing::hold_at(key, Point::SenderStarting);
    let send = {
        let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    passed(&before, 1).await;
    assert_eq!(entries_in(&root), 1, "the entry is on disk");
    assert_eq!(
        testing::read_copy(&root, key),
        None,
        "the copy has no name yet"
    );
    assert_eq!(staged_copies_in(&root), 1, "the copy waits beside its name");
    before.release();
    passed(&sender, 1).await;
    assert_eq!(
        testing::read_copy(&root, key),
        Some(bytes),
        "the copy is placed"
    );
    sender.release();
    tokio::time::timeout(WATCHDOG, send)
        .await
        .expect("the send answers")
        .expect("the task ran")
        .expect("the upload publishes");
    adopted.stop().await;
}

/// KR-REQ-13.12 (F7): a forget waits for the copy of an admitted upload before it removes any file:
/// the copy is placed, and the work then removes the entry and the copy, so none is placed after.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_forget_waits_for_the_copy_of_an_admitted_upload_before_it_removes_its_files()
 {
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let paired = paired_of(&phone.companion).await;
    let root = folder(&phone);
    let key = kr_ipc::new_uuid();
    let bytes = vec![5_u8; 16];
    let staged = testing::hold_at(key, Point::CopyStaged);
    let waiting = testing::hold_at(key, Point::PlacingWaited);
    let stopped = testing::hold_at(key, Point::Stopped);
    let send = {
        let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    passed(&staged, 1).await;
    desk.forgotten(paired.device_id);
    passed(&waiting, 1).await;
    assert_eq!(
        stopped.passed(),
        0,
        "the forget's work does not begin while the copy is on its way"
    );
    staged.release();
    passed(&stopped, 1).await;
    assert_eq!(
        testing::read_copy(&root, key),
        Some(bytes),
        "the copy was placed before the work began"
    );
    stopped.release();
    settled(&desk).await;
    let answered = tokio::time::timeout(WATCHDOG, send)
        .await
        .expect("the send answers")
        .expect("the task ran");
    assert!(answered.is_err(), "the stopped send is refused");
    assert_eq!(copies_in(&root), 0, "no copy is left");
    assert_eq!(entries_in(&root), 0, "no entry is left");
    assert_eq!(staged_copies_in(&root), 0, "no staged copy is left");
    adopted.stop().await;
}

/// KR-REQ-13.12 (F7): a cancel that comes while the copy is on its way joins it the same way, so the
/// cancel's removal comes after the placement and no pair is left.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_cancel_while_the_copy_is_on_its_way_leaves_no_pair() {
    use testing::Point;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let paired = paired_of(&phone.companion).await;
    let root = folder(&phone);
    let key = kr_ipc::new_uuid();
    let bytes = vec![5_u8; 16];
    let staged = testing::hold_at(key, Point::CopyStaged);
    let waiting = testing::hold_at(key, Point::PlacingWaited);
    let stopped = testing::hold_at(key, Point::Stopped);
    let send = {
        let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.send(paired, sent).await })
    };
    passed(&staged, 1).await;
    let cancel = {
        let (desk, paired) = (Arc::clone(&desk), paired.clone());
        tokio::spawn(async move { desk.cancel(paired.who(), Some(paired), key).await })
    };
    passed(&waiting, 1).await;
    assert_eq!(
        stopped.passed(),
        0,
        "the cancel's work does not begin while the copy is on its way"
    );
    staged.release();
    passed(&stopped, 1).await;
    stopped.release();
    tokio::time::timeout(WATCHDOG, cancel)
        .await
        .expect("the cancel answers")
        .expect("the task ran")
        .expect("the cancel is done");
    settled(&desk).await;
    let answered = tokio::time::timeout(WATCHDOG, send)
        .await
        .expect("the send answers")
        .expect("the task ran");
    assert!(answered.is_err(), "the cancelled send is refused");
    assert_eq!(copies_in(&root), 0, "no copy is left");
    assert_eq!(entries_in(&root), 0, "no entry is left");
    assert_eq!(staged_copies_in(&root), 0, "no staged copy is left");
    adopted.stop().await;
}

/// KR-REQ-13.12 (F7): a send whose copy fails to be named, with no cleanup involved, removes its own
/// entry and its own copy, and its upload leaves the desk.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn kr_req_13_12_a_failed_copy_write_removes_the_sends_own_entry_and_copy() {
    use testing::Fault;

    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let desk = desk_of(&phone.companion);
    let paired = paired_of(&phone.companion).await;
    let root = folder(&phone);
    let key = kr_ipc::new_uuid();
    let bytes = vec![5_u8; 16];
    let _flush = testing::arm(key, Fault::CopyFlushFails);
    let sent = request(&adopted, &bytes, Arc::new(Held::new(bytes.clone())), key);
    let answered = tokio::time::timeout(WATCHDOG, desk.send(paired, sent))
        .await
        .expect("the send answers");
    assert!(answered.is_err(), "the copy's write failed");
    desk.sends_idle().await;
    assert_eq!(copies_in(&root), 0, "the send's own copy is removed");
    assert_eq!(entries_in(&root), 0, "and its own entry");
    assert_eq!(staged_copies_in(&root), 0, "no staged copy is left");
    assert!(
        desk.generation_for_test(key).is_none(),
        "the upload left the desk"
    );
    adopted.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_forget_removes_the_transfer_from_both_the_upload_and_the_draft() {
    let adopted = Adopted::start(1).await;
    let (phone, _control) = phone_for(&adopted).await;
    let companion = &phone.companion;
    let desk = desk_of(companion);
    let state = companion.app.state::<companion_tauri::AppState>();
    let drafts = state.paired_drafts();
    let paired = paired_of(companion).await;
    let handle = published_for(&adopted, &desk, &paired).await;
    let id = handle.transfer_id;
    attached_as(
        &adopted,
        &drafts,
        &paired,
        adopted.workers[0].session_id,
        &handle,
    )
    .await;
    let who = paired.who();
    assert!(desk.holds(&who, id) && drafts.holds(&who, id));
    let reference = companion.device().view().hosts[0].reference.clone();
    companion
        .call_within("hosts_forget", json!({"reference":reference}), WATCHDOG)
        .await
        .expect("the host is forgotten");
    tokio::time::timeout(WATCHDOG, desk.idle())
        .await
        .expect("cleanup finished");
    assert!(!desk.holds(&who, id));
    assert!(!drafts.holds(&who, id));
    adopted.stop().await;
}

fn shown_entry(
    drafts: &companion_tauri::paired_drafts::Drafts,
    paired: &Paired,
    session: kr_protocol::ids::SessionId,
) -> companion_tauri::paired_drafts::ShownDraft {
    let view = json!(drafts.kept(paired, session).expect("read draft"));
    serde_json::from_value(remove_shown(session, &view)["expected"].clone()).expect("shown draft")
}

// What the person saw before pressing Remove. An unknown revision is distinct from no draft.
fn clear_screen(c: &Companion, session: kr_protocol::ids::SessionId) {
    let screen = c
        .call(
            "session_open",
            json!({"sessionId":session,"grantId":null,"opening":"clear-review"}),
        )
        .unwrap();
    assert_eq!(screen["state"], "open");
}

fn remove_shown(session: kr_protocol::ids::SessionId, shown: &Value) -> Value {
    let ids: Vec<_> = shown["attachments"]
        .as_array()
        .expect("attachments")
        .iter()
        .map(|row| &row["handle"]["transfer_id"])
        .collect();
    json!({"subject":on_session(session),"sessionId":session.to_string(),"opening":"clear-review",
        "expected":{"draftId":shown["draftId"],"revision":shown["revision"],"transferIds":ids}})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn exact_remove_contract() {
    use kr_protocol::method::Method;
    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let c = &phone.companion;
    let session = adopted.workers[0].session_id;
    clear_screen(c, session);
    bind(c, session, &handed(c)).unwrap();
    bind(c, session, &handed(c)).unwrap();
    let seen = kept(c, session).await;
    let expected = remove_shown(session, &seen);
    let bytes = draft_file(&phone).1;
    let probe = |mut req: Value, why: &str| {
        let expected = req["expected"].as_object_mut().unwrap();
        match why {
            "extra" => {
                expected.insert("unexpected".into(), json!(1));
            }
            "different_id" => {
                expected.insert("draftId".into(), json!(kr_ipc::new_uuid()));
            }
            "revision" => {
                expected.insert("revision".into(), json!("2"));
            }
            "null_revision" => {
                expected.insert("revision".into(), Value::Null);
            }
            "missing" => {
                expected
                    .get_mut("transferIds")
                    .unwrap()
                    .as_array_mut()
                    .unwrap()
                    .pop();
            }
            "extra_file" => expected
                .get_mut("transferIds")
                .unwrap()
                .as_array_mut()
                .unwrap()
                .push(json!(kr_ipc::new_uuid())),
            "other_file" => expected.get_mut("transferIds").unwrap()[0] = json!(kr_ipc::new_uuid()),
            "order" => expected
                .get_mut("transferIds")
                .unwrap()
                .as_array_mut()
                .unwrap()
                .reverse(),
            _ => unreachable!(),
        }
        let r = c.call("draft_end", req);
        assert!(r.is_err(), "MUTATION {why}");
        assert_eq!(control.sent(Method::DraftDiscard), 0);
        assert_eq!(draft_file(&phone).1, bytes);
    };
    for kind in [
        "extra",
        "different_id",
        "revision",
        "null_revision",
        "missing",
        "extra_file",
        "other_file",
        "order",
    ] {
        probe(expected.clone(), kind);
    }
    c.call("draft_end", expected.clone()).expect("matched");
    assert!(c.call("draft_end", expected).is_err(), "MUTATION absent");
    assert_eq!(control.sent(Method::DraftDiscard), 1);
    assert_eq!(kept(c, session).await["made"], false);
    adopted.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn legacy_remove_contract() {
    let (adopted, phone, previous, expected) = rebound_draft().await;
    let c = &phone.companion;
    let session = adopted.workers[0].session_id;
    clear_screen(c, session);
    let (path, b) = draft_file(&phone);
    let mut old: Value = serde_json::from_slice(&b).unwrap();
    old["attachments"] = json!([previous, expected[0], expected[1]]);
    let legacy = serde_json::to_vec(&old).unwrap();
    std::fs::write(&path, &legacy).unwrap();
    let seen = kept(c, session).await;
    assert_eq!(seen["attachments"], expected);
    assert_eq!(std::fs::read(&path).unwrap(), legacy);
    assert!(
        c.call("draft_end", remove_shown(session, &seen)).is_ok(),
        "MUTATION legacy"
    );
    assert_eq!(kept(c, session).await["made"], false);
    adopted.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn serial_remove_contract() {
    use kr_protocol::method::Method;
    use std::future::{Future, poll_fn};
    use std::task::Poll;
    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let c = &phone.companion;
    let session = adopted.workers[0].session_id;
    clear_screen(c, session);
    bind(c, session, &handed(c)).expect("first file");
    let paired = paired_of(c).await;
    let drafts = c.app.state::<companion_tauri::AppState>().paired_drafts();
    let shown = shown_entry(&drafts, &paired, session);
    let target = net_support::on_the_session(&adopted.host, session);
    let params = serde_json::from_value(page_bind(session, &handed(c))).unwrap();
    control.hold_next_request(Method::AgentDraftAddAttachment);
    let adding = {
        let desk = Arc::clone(&drafts);
        let who = paired.clone();
        let where_to = target.clone();
        tokio::spawn(async move { desk.bind(who, where_to, params).await })
    };
    control.until_request_held().await;
    // Poll once while the bind holds the turn. A stale comparison now would see a null revision.
    let state = c.app.state::<companion_tauri::AppState>();
    let subject = serde_json::from_value(on_session(session)).unwrap();
    let visit = companion_tauri::paired_drafts::Visit::enter(
        &state,
        &subject,
        session,
        "clear-review",
        None,
    )
    .await
    .unwrap();
    let mut removing = Box::pin(drafts.end(&visit, shown));
    let blocked = poll_fn(|cx| Poll::Ready(removing.as_mut().poll(cx))).await;
    let sent_before = control.sent(Method::DraftDiscard);
    control.release_request();
    let added = tokio::time::timeout(WATCHDOG, adding)
        .await
        .unwrap()
        .unwrap()
        .expect("second file");
    assert!(blocked.is_pending(), "MUTATION turn");
    assert_eq!(sent_before, 0);
    let bytes = draft_file(&phone).1;
    let refusal = tokio::time::timeout(WATCHDOG, removing)
        .await
        .unwrap()
        .expect_err("the reviewed list changed");
    assert_eq!(refusal.code, kr_protocol::error::ErrorCode::DraftConflict);
    assert_eq!(control.sent(Method::DraftDiscard), 0);
    assert_eq!(draft_file(&phone).1, bytes);
    let after = drafts.kept(&paired, session).unwrap();
    assert_eq!(after.draft_id, Some(added.draft_id));
    assert_eq!(after.revision, Some(added.revision));
    assert_eq!(after.attachments.len(), 2);
    adopted.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn remove_shown_cannot_discard_the_replacement_draft() {
    use kr_protocol::method::Method;
    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let c = &phone.companion;
    let session = adopted.workers[0].session_id;
    clear_screen(c, session);
    let handle = handed(c);
    bind(c, session, &handle).expect("first draft");
    let first = kept(c, session).await;
    let old = remove_shown(session, &first);
    c.call("draft_end", old.clone()).expect("deliberate clear");
    bind(c, session, &handle).expect("same file on new draft");
    let current = kept(c, session).await;
    assert_ne!(first["draftId"], current["draftId"]);
    assert_eq!(first["revision"], current["revision"]);
    let stale = c.call("draft_end", old);
    let after = kept(c, session).await;
    adopted.stop().await;
    assert!(stale.is_err(), "stale Remove reached a replacement");
    assert_eq!(after, current);
    assert_eq!(control.sent(Method::DraftDiscard), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn remove_shown_checks_revision_and_ordered_membership_independently() {
    use kr_protocol::method::Method;
    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let c = &phone.companion;
    let session = adopted.workers[0].session_id;
    clear_screen(c, session);
    bind(c, session, &handed(c)).expect("first");
    let old = remove_shown(session, &kept(c, session).await);
    bind(c, session, &handed(c)).expect("second");
    let before = kept(c, session).await;
    let mut reversed = remove_shown(session, &before);
    reversed["expected"]["transferIds"]
        .as_array_mut()
        .unwrap()
        .reverse();
    let earlier = remove_shown(session, &before);
    set_text(c, session, "other text").expect("edit");
    let current = kept(c, session).await;
    reversed["expected"]["revision"] = current["revision"].clone();
    let mut missing = old;
    missing["expected"]["revision"] = current["revision"].clone();
    for request in [earlier, missing, reversed] {
        assert!(
            c.call("draft_end", request).is_err(),
            "stale Remove reached a changed draft"
        );
        assert_eq!(control.sent(Method::DraftDiscard), 0);
        assert_eq!(kept(c, session).await, current);
    }
    c.call("draft_end", remove_shown(session, &current))
        .expect("current Remove");
    assert_eq!(control.sent(Method::DraftDiscard), 1);
    adopted.stop().await;
}

async fn stopped_bind_with_files(confirmed: bool) {
    use kr_protocol::method::Method;
    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let c = &phone.companion;
    let session = adopted.workers[0].session_id;
    clear_screen(c, session);
    if confirmed {
        bind(c, session, &handed(c)).expect("known binding");
    }
    let pending = handed(c);
    let drafts = c.app.state::<companion_tauri::AppState>().paired_drafts();
    let paired = paired_of(c).await;
    let target = net_support::on_the_session(&adopted.host, session);
    let params = serde_json::from_value(page_bind(session, &pending)).unwrap();
    control.hold_next_request(Method::AgentDraftAddAttachment);
    let task = tokio::spawn(async move { drafts.bind(paired, target, params).await });
    control.until_request_held().await;
    task.abort();
    assert!(task.await.is_err());
    control.release_request();
    let shown = kept(c, session).await;
    assert!(shown["revision"].is_null());
    assert_eq!(
        shown["attachments"].as_array().unwrap().len(),
        usize::from(confirmed)
    );
    if confirmed {
        let before = draft_file(&phone).1;
        let sent = control.sent(Method::AgentDraftAddAttachment);
        let refused = bind(c, session, &pending);
        assert!(refused.is_err(), "a new bind discarded confirmed files");
        assert_eq!(draft_file(&phone).1, before);
        assert_eq!(control.sent(Method::DraftDiscard), 0);
        assert_eq!(control.sent(Method::AgentDraftAddAttachment), sent);
        assert_eq!(open(c)[0]["handle"], pending);
        c.call("draft_end", remove_shown(session, &shown))
            .expect("explicit Remove");
    }
    let next = bind(c, session, &pending).expect("deliberate new bind");
    assert_ne!(next["value"]["draftId"], shown["draftId"]);
    assert_eq!(control.sent(Method::DraftDiscard), 1);
    assert_eq!(
        control.sent(Method::UploadBegin),
        1 + usize::from(confirmed)
    );
    adopted.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn remove_shown_is_required_after_a_stopped_bind_with_confirmed_files() {
    stopped_bind_with_files(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn remove_shown_is_not_required_when_no_file_was_confirmed() {
    stopped_bind_with_files(false).await;
}

fn kept_transfer_order(view: &Value) -> Vec<kr_protocol::ids::TransferId> {
    view["attachments"]
        .as_array()
        .expect("kept files")
        .iter()
        .map(|file| serde_json::from_value(file["handle"]["transfer_id"].clone()).expect("file id"))
        .collect()
}

/// Observe membership at the answer and after a later bind. The second read cannot
/// establish what the first prompt carried.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn one_phone_adds_one_file_after_its_previous_prompt_answers() {
    use kr_protocol::ids::TransferId;

    for unknown in [false, true] {
        let adopted = Adopted::start(1).await;
        let (phone, _control) = phone_for(&adopted).await;
        let companion = &phone.companion;
        let paired = paired_of(companion).await;
        let actor = kr_transport::listener::device_principal(&paired.device_id);
        let service = adopted.host.controller().transfer().service();
        let held = Arc::new(net_support::worker::HeldUpstream::default());
        let taken = Arc::new(net_support::worker::Upstream::default());
        let instance = if unknown {
            adopted.workers[0].register_agent_on(Arc::clone(&held) as _)
        } else {
            adopted.workers[0].register_agent_on(Arc::clone(&taken) as _)
        };
        let session = adopted.workers[0].session_id;
        companion
            .call(
                "session_open",
                json!({"sessionId":session.to_string(),"grantId":null,"opening":"screen"}),
            )
            .expect("the session opens");
        let a = handed(companion);
        let a_id: TransferId = serde_json::from_value(a["transfer_id"].clone()).unwrap();
        let first = made_draft(&bind(companion, session, &a).expect("first bind"));
        let edit = set_text(companion, session, "review").expect("text");
        let confirmed = kept(companion, session).await;
        assert_eq!(confirmed["draftId"], first.to_string());
        assert_eq!(edit["draftId"], confirmed["draftId"]);
        assert_eq!(edit["revision"], confirmed["revision"]);
        assert_eq!(kept_transfer_order(&confirmed), [a_id]);
        let result = companion
            .call(
                "agent_prompt_submit",
                json!({
                    "params": draft_prompt(session, instance, first), "opening": "screen",
                    "expected":remove_shown(session, &confirmed)["expected"]
                }),
            )
            .expect("the worker responds");
        assert_eq!(result["answer_lost"], false);
        assert!(result["receipt"]["state"].is_null());
        assert_eq!(
            !result["value"].is_null() || result["receipt"]["state"] == "applied",
            !unknown
        );
        let current = kept(companion, session).await;
        assert_eq!(current["made"], unknown);
        if unknown {
            assert_eq!(current["draftId"], first.to_string());
            assert_eq!(kept_transfer_order(&current), [a_id]);
        } else {
            assert!(kept_transfer_order(&current).is_empty());
        }
        let at_answer = service.draft(&actor, first).expect("first host draft");
        assert_eq!(at_answer.attachments.len(), 1);
        assert_eq!(at_answer.attachments[0].handle.transfer_id, a_id);
        assert!(at_answer.attachments[0].handle.submitted);
        let before = service
            .insertion_submission(&actor, session, first)
            .expect("draft was recorded");
        assert_eq!(before.facts.bindings.len(), 1);
        assert_eq!(before.facts.bindings[0].transfer_id, a_id);
        let b = companion
            .call_bytes(
                "attachment_upload_bytes",
                vec![8_u8; 47],
                &[("kr-file-name", "later.bin")],
            )
            .expect("second upload");
        let b_id: TransferId = serde_json::from_value(b["transfer_id"].clone()).unwrap();
        assert_ne!(a_id, b_id);
        let second = made_draft(&bind(companion, session, &b).expect("second bind"));
        let original = service.draft(&actor, first).expect("original draft");
        let later = service.draft(&actor, second).expect("later draft");
        let latest = service
            .insertion_submission(&actor, session, first)
            .expect("same submitted draft");
        let after = kept(companion, session).await;
        let expected_first = if unknown {
            vec![a_id, b_id]
        } else {
            vec![a_id]
        };
        let expected_later = if unknown {
            vec![a_id, b_id]
        } else {
            vec![b_id]
        };
        assert_eq!(first == second, unknown);
        assert_eq!(
            original
                .attachments
                .iter()
                .map(|a| a.handle.transfer_id)
                .collect::<Vec<_>>(),
            expected_first
        );
        assert_eq!(
            latest
                .facts
                .bindings
                .iter()
                .map(|a| a.transfer_id)
                .collect::<Vec<_>>(),
            expected_first
        );
        assert_eq!(
            later
                .attachments
                .iter()
                .map(|a| a.handle.transfer_id)
                .collect::<Vec<_>>(),
            expected_later
        );
        let selected = later.attachments.last().expect("B");
        assert_eq!(selected.handle.submitted, unknown);
        assert_eq!(after["draftId"], second.to_string());
        let shown = kept_transfer_order(&after);
        assert_eq!(shown.len(), later.attachments.len());
        assert_eq!(held.prompts().len() + taken.prompts().len(), 1);
        held.release();
        adopted.stop().await;
        println!(
            "NATIVE_ORDER unknown={unknown} same_draft={} first_at_answer=1 first_after={} later={} retained={} prompts=1 order_matches={}",
            first == second,
            expected_first.len(),
            expected_later.len(),
            selected.handle.submitted,
            shown == expected_later
        );
        assert_eq!(
            shown, expected_later,
            "native order changed after the later bind"
        );
    }
}

/// Poll the actual text update while the second bind is held before transport.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_native_text_update_waits_for_an_outstanding_bind() {
    use kr_protocol::ids::TransferId;
    use kr_protocol::method::Method;
    use std::future::{Future, poll_fn};
    use std::task::Poll;

    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let c = &phone.companion;
    let session = adopted.workers[0].session_id;
    let paired = paired_of(c).await;
    let actor = kr_transport::listener::device_principal(&paired.device_id);
    let target = net_support::on_the_session(&adopted.host, session);
    let drafts = c.app.state::<companion_tauri::AppState>().paired_drafts();
    let a = handed(c);
    let first = bind(c, session, &a).expect("first binding");
    let id = made_draft(&first);
    let b = handed(c);
    let a_id: TransferId = serde_json::from_value(a["transfer_id"].clone()).unwrap();
    let b_id: TransferId = serde_json::from_value(b["transfer_id"].clone()).unwrap();
    assert_ne!(a_id, b_id);
    assert_eq!(first["value"]["revision"], "2");
    let pressed = shown_entry(&drafts, &paired, session);
    let request = serde_json::from_value(page_bind(session, &b)).unwrap();
    control.hold_next_request(Method::AgentDraftAddAttachment);
    let binding = {
        let drafts = Arc::clone(&drafts);
        let paired = paired.clone();
        let target = target.clone();
        tokio::spawn(async move { drafts.bind(paired, target, request).await })
    };
    control.until_request_held().await;
    let mut edit = Box::pin(drafts.set_text(
        paired.clone(),
        target,
        session,
        "after both".to_owned(),
        pressed,
    ));
    let first_poll = poll_fn(|cx| Poll::Ready(edit.as_mut().poll(cx))).await;
    let pending = first_poll.is_pending();
    let held = control.request_is_held() && !binding.is_finished();
    let shown = drafts.kept(&paired, session).unwrap();
    let service = adopted.host.controller().transfer().service();
    let before = service.draft(&actor, id).unwrap();
    let updates = control.sent(Method::DraftUpdate);
    control.release_request();
    let bound = tokio::time::timeout(WATCHDOG, binding)
        .await
        .expect("bind finished")
        .expect("bind task")
        .expect("second binding");
    assert!(held);
    assert_eq!(updates, 0);
    assert_eq!(shown.draft_id, Some(id));
    assert!(shown.revision.is_none());
    assert_eq!(shown.attachments.len(), 1);
    assert_eq!(shown.attachments[0].handle.transfer_id, a_id);
    assert_eq!(before.revision.get(), 2);
    assert_eq!(before.attachments.len(), 1);
    assert_eq!(before.attachments[0].handle.transfer_id, a_id);
    assert_eq!(bound.draft_id, id);
    assert_eq!(bound.attachment.handle.transfer_id, b_id);
    assert_eq!(bound.revision.get(), 3);
    let answer = match first_poll {
        Poll::Ready(answer) => answer,
        Poll::Pending => tokio::time::timeout(WATCHDOG, edit)
            .await
            .expect("edit finished"),
    };
    assert!(pending, "native text update returned before the held bind");
    assert_eq!(
        answer.unwrap_err().code,
        kr_protocol::error::ErrorCode::DraftConflict
    );
    assert_eq!(
        control.sent(Method::DraftUpdate),
        0,
        "the first press did not authorise B"
    );
    let refreshed = shown_entry(&drafts, &paired, session);
    let edited = drafts
        .set_text(
            paired,
            net_support::on_the_session(&adopted.host, session),
            session,
            "after both".to_owned(),
            refreshed,
        )
        .await
        .expect("a new press after review");
    let stored = service.draft(&actor, id).unwrap();
    let view = kept(c, session).await;
    let count = control.sent(Method::DraftUpdate);
    assert_eq!(control.sent(Method::AgentDraftAddAttachment), 2);
    adopted.stop().await;
    println!(
        "NATIVE_WAIT held=true pending={pending} updates_held={updates} initial=2 bound=3 updates_after={count} final={}",
        stored.revision.get()
    );
    assert_eq!(count, 1);
    assert_eq!(edited.draft_id, id);
    assert_eq!(edited.text, "after both");
    assert_eq!(edited.revision.get(), 4);
    assert_eq!(stored.text, edited.text);
    assert_eq!(stored.revision, edited.revision);
    assert_eq!(
        stored
            .attachments
            .iter()
            .map(|a| a.handle.transfer_id)
            .collect::<Vec<_>>(),
        [a_id, b_id]
    );
    assert_eq!(view["draftId"], id.to_string());
    assert_eq!(view["revision"], "4");
    assert_eq!(kept_transfer_order(&view), [a_id, b_id]);
}

// A retired slot contains one proof and no draft payload.
fn assert_retired(phone: &Phone, action: &Value) {
    assert_eq!(drafts_in(&folder(phone)), 1);
    let bytes = draft_file(phone).1;
    let record: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(record["version"], 2);
    assert_eq!(&record["retired"], action);
    let _: kr_protocol::scalars::Digest256 =
        serde_json::from_value(record["delivery"].clone()).unwrap();
    let fields = record.as_object().unwrap();
    let allowed = [
        "version", "deviceId", "account", "target", "draftId", "retired", "delivery",
    ];
    assert_eq!(fields.len(), allowed.len());
    assert!(allowed.iter().all(|name| fields.contains_key(*name)));
}

#[cfg(unix)]
mod draft_revision {
    #[cfg(target_os = "linux")]
    mod prompt_proof;
    #[cfg(target_os = "linux")]
    mod restart;
    use super::*;
    use kr_protocol::ids::{DraftRevision, TransferId};
    use kr_protocol::method::Method;
    use std::future::{Future, poll_fn};
    use std::task::Poll;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Order {
        Stable,
        Before,
        Waiting,
        Other,
        HostBind,
        HostText,
        Unsupported,
        Lost,
        Late,
        Offline,
        Edited,
        Bound,
        #[cfg(target_os = "linux")]
        Proof(prompt_proof::Case),
        #[cfg(target_os = "linux")]
        Restart {
            delayed: bool,
        },
    }

    // The marker and format number are the only permitted changes to the original bytes.
    fn check_marker(phone: &Phone, initial: &[u8], method: Method) -> Value {
        let disk = draft_file(phone).1;
        let saved: Value = serde_json::from_slice(&disk).unwrap();
        let mark = &saved["submission"];
        assert_eq!(saved["version"], 2);
        assert_eq!(mark.as_object().unwrap().len(), 5);
        let _: kr_protocol::scalars::Digest256 =
            serde_json::from_value(mark["delivery"].clone()).unwrap();
        assert_eq!(mark["method"], method.as_str());
        assert_eq!(mark["methodVersion"], 1);
        let _: kr_protocol::scalars::Digest256 =
            serde_json::from_value(mark["proof"].clone()).unwrap();
        let _: kr_protocol::ids::ActionId =
            serde_json::from_value(mark["actionId"].clone()).unwrap();
        let text = std::str::from_utf8(&disk).unwrap();
        let (head, tail) = text.split_once(",\"submission\":").unwrap();
        let (_, rows) = tail.split_once(",\"attachments\":").unwrap();
        let plain =
            format!("{head},\"attachments\":{rows}").replacen("\"version\":2", "\"version\":1", 1);
        assert_eq!(plain.as_bytes(), initial);
        mark["actionId"].clone()
    }

    async fn check(queue: bool, order: Order) {
        use kr_protocol::broker::{
            InstanceCapabilityIdentity, InstanceCapabilityRecord, InstanceCapabilityState,
            InstanceEvidenceSource, InstanceInvalidation,
        };
        use kr_protocol::ids::{AgentTurnId, CapabilityId, CapabilityRevision};
        let adopted = Adopted::start(if order == Order::Other { 2 } else { 1 }).await;
        let worker = &adopted.workers[0];
        let session = worker.session_id;
        let upstream = Arc::new(net_support::worker::Upstream::default());
        let instance = worker.register_agent(Arc::clone(&upstream));
        let (command, method) = if queue {
            let broker = worker.service.broker();
            broker
                .record_capability(InstanceCapabilityRecord {
                    capability_id: CapabilityId::new("agent.prompt.queue").unwrap(),
                    capability_version: "1".to_owned(),
                    application_instance_id: instance,
                    identity: InstanceCapabilityIdentity::default(),
                    revision: CapabilityRevision::new(1),
                    state: InstanceCapabilityState::QualifiedAvailable,
                    source: InstanceEvidenceSource::HostProbe,
                    invalidated_by: [InstanceInvalidation::BindingChanged].into_iter().collect(),
                    disabled_reason: Nullable::null(),
                    observed_at: TimestampMs::new(1),
                })
                .unwrap();
            broker
                .set_turn(instance, Some(AgentTurnId::new("turn-1").unwrap()))
                .unwrap();
            ("agent_prompt_queue", Method::AgentPromptQueue)
        } else {
            ("agent_prompt_submit", Method::AgentPromptSubmit)
        };
        let (phone, control) = phone_for(&adopted).await;
        let c = &phone.companion;
        let paired = paired_of(c).await;
        let actor = kr_transport::listener::device_principal(&paired.device_id);
        let service = adopted.host.controller().transfer().service();
        let open_screen = |name: &str| {
            let value = c
                .call(
                    "session_open",
                    json!({"sessionId":session,"grantId":null,"opening":name}),
                )
                .unwrap();
            assert_eq!(value["state"], "open");
        };
        open_screen("earlier");
        let a = handed(c);
        let b = c
            .call_bytes(
                "attachment_upload_bytes",
                vec![8_u8; 80],
                &[("kr-file-name", "other.bin")],
            )
            .unwrap();
        let a_id: TransferId = serde_json::from_value(a["transfer_id"].clone()).unwrap();
        let b_id: TransferId = serde_json::from_value(b["transfer_id"].clone()).unwrap();
        assert_ne!(a_id, b_id);
        let id = made_draft(&bind(c, session, &a).unwrap());
        c.call(
            "session_leave",
            json!({"sessionId":session,"opening":"earlier"}),
        )
        .unwrap();
        open_screen("current");
        let pressed = current_shown(c, session).unwrap();
        assert_eq!(
            pressed,
            json!({"draftId":id, "revision":"2", "transferIds":[a_id]})
        );
        let updated = set_shown_text(c, session, "confirmed", &pressed).unwrap();
        assert_eq!(updated["draftId"], pressed["draftId"]);
        assert_eq!(updated["revision"], "3");
        let expected = json!({"draftId":updated["draftId"],"revision":updated["revision"],"transferIds":pressed["transferIds"]});
        assert_eq!(current_shown(c, session).unwrap(), expected);
        let body = json!({"params":draft_prompt(session, instance, id), "opening":"current","expected":expected});
        let submitted = |file| service.attachment_handle(&actor, file).unwrap().submitted;
        let initial = draft_file(&phone).1;
        assert!(!submitted(a_id) && !submitted(b_id));

        #[cfg(target_os = "linux")]
        if let Order::Restart { delayed } = order {
            let mut body = body;
            body["localId"] = json!(format!("local:{session}:{}", kr_ipc::new_uuid()));
            let mut malformed = body.clone();
            malformed["localId"] = json!(format!("local:{}:1-abc", kr_ipc::new_uuid()));
            assert_eq!(
                c.call(command, malformed).unwrap_err()["code"],
                "DRAFT_CONFLICT"
            );
            assert_eq!(control.sent(method), 0);
            assert_eq!(draft_file(&phone).1, initial);
            let local_id = body["localId"].clone();
            let reply = if delayed {
                // Lose only the answer, after the worker has applied the prompt.
                let pause = Arc::new(tokio::sync::Notify::new());
                *control.next_prompt_reply.lock().unwrap() = Some(Arc::clone(&pause));
                let pending = c.start_call(command, body);
                control.until_the_host_answers(1, method).await;
                assert_eq!(upstream.prompts().len(), 1);
                assert!(!pending.is_finished());
                let pending_view = kept(c, session).await;
                assert_eq!(pending_view["submittedLocalId"], local_id);
                assert_eq!(
                    pending_view["submittedActionId"],
                    control.sent_actions(method)[0]
                );
                let disk: Value = serde_json::from_slice(&draft_file(&phone).1).unwrap();
                assert_eq!(disk["submission"]["localId"], local_id);
                c.app
                    .state::<companion_tauri::AppState>()
                    .paired_links()
                    .lose_connection(session);
                pause.notify_one();
                tokio::time::timeout(WATCHDOG, pending)
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap()
            } else {
                c.call(command, body).unwrap()
            };
            restart::recover(phone, &control, paired, session, method, reply, delayed).await;
            assert_eq!(control.sent(method), 1);
            assert_eq!(upstream.prompts().len(), 1);
            assert_eq!(control.sent(Method::DraftDiscard), 0);
            assert!(submitted(a_id) && !submitted(b_id));
            adopted.stop().await;
            return;
        }
        #[cfg(target_os = "linux")]
        if let Order::Proof(which) = order {
            prompt_proof::Press {
                phone: &phone,
                control: &control,
                actor: actor.clone(),
                session,
                method,
                command,
                initial: &initial,
            }
            .exercise(which, body)
            .await;
            assert_eq!(control.sent(method), 1);
            assert_eq!(upstream.prompts().len(), 1);
            assert_eq!(control.sent(Method::DraftDiscard), 0);
            assert!(submitted(a_id) && !submitted(b_id));
            adopted.stop().await;
            return;
        }

        if order == Order::Before {
            // B completed after the press. Check each field again with both files present.
            let later = bind(c, session, &b).unwrap();
            assert_eq!(made_draft(&later), id);
            let shown = current_shown(c, session).unwrap();
            assert_eq!(
                shown,
                json!({"draftId":id,"revision":"4","transferIds":[a_id,b_id]})
            );
            let before = draft_file(&phone).1;
            let mut changed_id = shown.clone();
            changed_id["draftId"] = json!(kr_ipc::new_uuid());
            let mut changed_revision = shown.clone();
            changed_revision["revision"] = json!("3");
            let mut unknown = shown.clone();
            unknown["revision"] = Value::Null;
            let mut reduced = shown.clone();
            reduced["transferIds"] = json!([a_id]);
            let mut reversed = shown.clone();
            reversed["transferIds"] = json!([b_id, a_id]);
            let mut replaced = shown.clone();
            replaced["transferIds"] = json!([a_id, kr_ipc::new_uuid()]);
            let updates = control.sent(Method::DraftUpdate);
            for stale in [
                expected,
                changed_id,
                changed_revision,
                unknown,
                reduced,
                reversed,
                replaced,
            ] {
                let mut request = body.clone();
                request["expected"] = stale.clone();
                assert_eq!(
                    c.call(command, request).unwrap_err()["code"],
                    "DRAFT_CONFLICT"
                );
                assert_eq!(
                    set_shown_text(c, session, "unconfirmed", &stale).unwrap_err()["code"],
                    "DRAFT_CONFLICT"
                );
            }
            let mut missing = body.clone();
            missing.as_object_mut().unwrap().remove("expected");
            assert_eq!(
                c.call(command, missing).unwrap_err()["code"],
                "DRAFT_CONFLICT"
            );
            assert_eq!(control.sent(Method::DraftUpdate), updates);
            assert_eq!(control.sent(method), 0);
            assert!(upstream.prompts().is_empty());
            assert!(!submitted(a_id) && !submitted(b_id));
            assert_eq!(draft_file(&phone).1, before);
            let host = service.draft(&actor, id).unwrap();
            assert_eq!(host.text, "confirmed");
            assert_eq!(host.revision.get(), 4);
        } else if order == Order::Unsupported {
            control
                .draft_revision_main_only
                .set(paired.session.transport().connection_id())
                .unwrap();
            assert!(paired.session.transport().supports_draft_revision());
            let refusal = c.call(command, body).unwrap_err();
            assert_eq!(refusal["code"], "RESOURCE_UNAVAILABLE");
            assert_eq!(
                refusal["message"],
                "Update the host before sending a draft."
            );
            assert_eq!(refusal["retry"], "transient");
            assert_eq!(refusal["user_action"], "nothing");
            assert_eq!(control.sent(method), 0);
            assert_eq!(draft_file(&phone).1, initial);
            assert!(!submitted(a_id) && !submitted(b_id));
            assert!(upstream.prompts().is_empty());
        } else if matches!(
            order,
            Order::Late | Order::Offline | Order::Edited | Order::Bound
        ) {
            // Hold the actual answer after the scripted upstream acknowledged the request.
            // Closing the worker link loses the reply, without forging a receipt.
            let pause = Arc::new(tokio::sync::Notify::new());
            *control.next_prompt_reply.lock().unwrap() = Some(Arc::clone(&pause));
            let sending = c.start_call(command, body);
            control.until_the_host_answers(1, method).await;
            assert_eq!(upstream.prompts().len(), 1);
            assert!(!sending.is_finished());
            let action = check_marker(&phone, &initial, method);
            assert_eq!(control.sent_actions(method), [action.as_str().unwrap()]);
            let state = c.app.state::<companion_tauri::AppState>();
            state.paired_links().lose_connection(session);
            pause.notify_one();
            let lost = tokio::time::timeout(WATCHDOG, sending)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(lost["answer_lost"], true);
            assert_eq!(lost["action_id"], action);
            c.call(
                "session_leave",
                json!({"sessionId":session,"opening":"current"}),
            )
            .unwrap();
            open_screen("reopened");
            let restarted = companion_tauri::paired_drafts::Drafts::default();
            restarted.keep_at(folder(&phone));
            let view = json!(restarted.kept(&paired, session).unwrap());
            assert_eq!(view["submittedActionId"], action);
            assert_eq!(kept(c, session).await, view);
            let params = json!({"params":{"action_id":action,"session_id":session},"opening":"reopened","pairedDraft":true});
            let held = Arc::new(tokio::sync::Notify::new());
            *control.next_action_reply.lock().unwrap() = Some(Arc::clone(&held));
            let lookup = c.start_call("action_read", params.clone());
            control.until_the_host_answers(1, Method::ActionRead).await;
            assert!(!lookup.is_finished());
            let changed = match order {
                Order::Edited => {
                    let update = set_text(c, session, "next note").unwrap();
                    assert_eq!(update["revision"], "4");
                    assert_eq!(service.draft(&actor, id).unwrap().text, "next note");
                    Some(draft_file(&phone).1)
                }
                Order::Bound => {
                    assert_eq!(made_draft(&bind(c, session, &b).unwrap()), id);
                    assert_eq!(kept_transfer_order(&kept(c, session).await), [a_id, b_id]);
                    Some(draft_file(&phone).1)
                }
                Order::Offline => {
                    control.hold();
                    paired.session.transport().close();
                    until("main link ended", || {
                        c.call("connection_state", json!({}))
                            .is_ok_and(|state| state["connected"] != true)
                    })
                    .await;
                    None
                }
                _ => None,
            };
            held.notify_one();
            let answer = tokio::time::timeout(WATCHDOG, lookup)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(answer["receipt"]["state"], "applied");
            assert_eq!(answer["receipt"]["action_id"], action);
            assert_eq!(answer["receipt"]["actor_id"], json!(actor));
            assert_eq!(answer["receipt"]["method"], method.as_str());
            let now = json!(restarted.kept(&paired, session).unwrap());
            assert!(now.get("submittedActionId").unwrap().is_null());
            if let Some(bytes) = changed {
                assert_eq!(now["made"], true);
                assert_eq!(now["revision"], "4");
                assert_eq!(draft_file(&phone).1, bytes);
                let detached: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(detached["version"], 2);
                let slot = detached["submission"].as_object().unwrap();
                assert_eq!(slot.len(), 5);
                assert_eq!(slot["actionId"], action);
                assert!(slot["proof"].is_null());
                let _: kr_protocol::scalars::Digest256 =
                    serde_json::from_value(slot["delivery"].clone()).unwrap();
            } else {
                assert_eq!(now["made"], false);
                assert_retired(&phone, &action);
            }
            if order == Order::Offline {
                control.stop_holding();
            }
            assert_eq!(control.sent(method), 1);
            assert_eq!(upstream.prompts().len(), 1);
            assert_eq!(control.sent(Method::DraftDiscard), 0);
            assert_eq!(control.sent(Method::ActionRead), 1);
        } else if order == Order::Lost {
            control.lose_only_the_answer_after(0, method);
            let reply = c.call(command, body).unwrap();
            assert_eq!(reply["answer_lost"], true);
            assert!(reply["value"].is_null() && reply["receipt"].is_null());
            assert!(reply["action_id"].is_string());
            assert_eq!(
                control.sent_actions(method),
                [reply["action_id"].as_str().unwrap().to_owned()]
            );
            assert_eq!(check_marker(&phone, &initial, method), reply["action_id"]);
            let kept_after_loss = companion_tauri::paired_drafts::Drafts::default();
            kept_after_loss.keep_at(folder(&phone));
            let view = kept_after_loss.kept(&paired, session).unwrap();
            assert_eq!(view.draft_id, Some(id));
            assert_eq!(view.revision, Some(DraftRevision::new(3)));
            assert_eq!(view.attachments.len(), 1);
            assert_eq!(view.attachments[0].handle.transfer_id, a_id);
        } else {
            control.hold_next_request(method);
            let sender = c.start_call(command, body);
            control.until_request_held().await;
            let drafts = c.app.state::<companion_tauri::AppState>().paired_drafts();
            let target = net_support::on_the_session(&adopted.host, session);
            let params: companion_tauri::paired_drafts::Bind =
                serde_json::from_value(page_bind(session, &b)).unwrap();
            let mut late = Box::pin(drafts.bind(paired.clone(), target, params.clone()));
            match order {
                Order::Waiting => {
                    let first = poll_fn(|cx| Poll::Ready(late.as_mut().poll(cx))).await;
                    assert!(first.is_pending());
                    assert_eq!(control.sent(Method::AgentDraftAddAttachment), 1);
                    let action = check_marker(&phone, &initial, method);
                    assert_eq!(kept(c, session).await["submittedActionId"], action);
                }
                Order::Other => {
                    let other = adopted.workers[1].session_id;
                    let later = bind(c, other, &b).unwrap();
                    assert_ne!(made_draft(&later), id);
                    assert_eq!(kept_transfer_order(&kept(c, other).await), [b_id]);
                }
                Order::HostBind => {
                    service
                        .draft_add_attachment(
                            &actor,
                            &kr_protocol::transfer::AgentDraftAddAttachmentParams {
                                draft_id: id,
                                expected_revision: DraftRevision::new(3),
                                transfer_id: b_id,
                                contribution: params.contribution,
                            },
                            None,
                            None,
                        )
                        .unwrap();
                }
                Order::HostText => {
                    service
                        .draft_update(
                            &actor,
                            &kr_protocol::transfer::DraftUpdateParams {
                                draft_id: id,
                                expected_revision: DraftRevision::new(3),
                                text: "other editor".to_owned(),
                            },
                            None,
                        )
                        .unwrap();
                }
                Order::Stable => {}
                _ => unreachable!(),
            }
            let racing = matches!(order, Order::HostText | Order::HostBind);
            let before = service.draft(&actor, id).unwrap();
            assert_eq!(before.revision.get(), if racing { 4 } else { 3 });
            assert!(control.request_is_held() && !sender.is_finished());
            assert!(!submitted(a_id) && !submitted(b_id));
            assert!(upstream.prompts().is_empty());
            control.release_request();
            let result = tokio::time::timeout(WATCHDOG, sender)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(control.sent(method), 1);
            if racing {
                assert_eq!(result.unwrap_err()["code"], "DRAFT_CONFLICT");
                assert!(!submitted(a_id) && !submitted(b_id));
                assert_eq!(service.draft(&actor, id).unwrap(), before);
                let mut interrupted: Value = serde_json::from_slice(&initial).unwrap();
                interrupted["revision"] = Value::Null;
                assert_eq!(
                    serde_json::from_slice::<Value>(&draft_file(&phone).1).unwrap(),
                    interrupted,
                    "a refused prompt revision stayed confirmed"
                );
                assert!(upstream.prompts().is_empty());
                let reopened = companion_tauri::paired_drafts::Drafts::default();
                reopened.keep_at(folder(&phone));
                let view = json!(reopened.kept(&paired, session).unwrap());
                assert!(view["revision"].is_null());
                assert_eq!(kept_transfer_order(&view), [a_id]);
                c.call(
                    "session_leave",
                    json!({"sessionId":session,"opening":"current"}),
                )
                .unwrap();
                clear_screen(c, session);
                let review = c
                    .call("draft_read", remove_shown(session, &view))
                    .expect("explicit review");
                assert_eq!(review["revision"], "4");
                assert_eq!(
                    kept_transfer_order(&review),
                    before
                        .attachments
                        .iter()
                        .map(|a| a.handle.transfer_id)
                        .collect::<Vec<_>>()
                );
                assert!(set_text(c, session, "stale").is_err());
                assert_eq!(control.sent(Method::DraftUpdate), 1);
                assert_eq!(control.sent(method), 1);
                assert_eq!(control.sent(Method::DraftDiscard), 0);
                assert_eq!(service.draft(&actor, id).unwrap(), before);
                assert_eq!(kept(c, session).await, view);
                assert!(upstream.prompts().is_empty());
                c.call("draft_end", remove_shown(session, &review))
                    .expect("the later Clear");
                assert_eq!(control.sent(Method::DraftDiscard), 1);
                assert_eq!(kept(c, session).await["made"], false);
            } else {
                let applied = result.unwrap();
                assert_eq!(applied["answer_lost"], false);
                assert!(applied["value"].is_object());
                assert_eq!(upstream.prompts().len(), 1);
                assert!(submitted(a_id) && !submitted(b_id));
                assert_eq!(kept(c, session).await["made"], false);
                if order == Order::Waiting {
                    let rebound = tokio::time::timeout(WATCHDOG, late).await.unwrap().unwrap();
                    assert_ne!(rebound.draft_id, id);
                    assert_eq!(rebound.revision.get(), 2);
                    assert_eq!(kept_transfer_order(&kept(c, session).await), [b_id]);
                    assert!(!submitted(b_id));
                }
            }
        }
        println!(
            "DRAFT_REVISION {command} {order:?} sent={} edit={} prompts={}",
            control.sent(method),
            control.sent(Method::DraftUpdate),
            upstream.prompts().len()
        );
        adopted.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn submit_late() {
        check(false, Order::Late).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn submit_offline() {
        check(false, Order::Offline).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn submit_edited() {
        check(false, Order::Edited).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn submit_bound() {
        check(false, Order::Bound).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn queue_late() {
        check(true, Order::Late).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn queue_offline() {
        check(true, Order::Offline).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn queue_edited() {
        check(true, Order::Edited).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn queue_bound() {
        check(true, Order::Bound).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn submit_stable() {
        check(false, Order::Stable).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn submit_before() {
        check(false, Order::Before).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn submit_waiting() {
        check(false, Order::Waiting).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn submit_other() {
        check(false, Order::Other).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn submit_host_bind() {
        check(false, Order::HostBind).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn submit_host_text() {
        check(false, Order::HostText).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn submit_unsupported() {
        check(false, Order::Unsupported).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn submit_lost() {
        check(false, Order::Lost).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn queue_stable() {
        check(true, Order::Stable).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn queue_before() {
        check(true, Order::Before).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn queue_waiting() {
        check(true, Order::Waiting).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn queue_other() {
        check(true, Order::Other).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn queue_host_bind() {
        check(true, Order::HostBind).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn queue_host_text() {
        check(true, Order::HostText).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn queue_unsupported() {
        check(true, Order::Unsupported).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn queue_lost() {
        check(true, Order::Lost).await;
    }
}

mod bind_recovery {
    use super::*;
    use companion_tauri::paired_drafts::{Bind, Drafts, REMOVE_FIRST};
    use kr_protocol::error::{ErrorCode, ProtocolError};
    use kr_protocol::method::Method;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Cause {
        Conflict,
        Unknown,
        LostAnswer,
        ChangedMembers,
    }

    async fn second(cause: Cause) {
        let adopted = Adopted::start(1).await;
        let (phone, control) = phone_for(&adopted).await;
        let companion = &phone.companion;
        let session = adopted.workers[0].session_id;
        let paired = paired_of(companion).await;
        let actor = kr_transport::listener::device_principal(&paired.device_id);
        let service = adopted.host.controller().transfer().service();
        let id =
            made_draft(&bind(companion, session, &handed(companion)).expect("a confirmed file"));
        let old = service.draft(&actor, id).unwrap();
        let first = old.attachments[0].handle.transfer_id;
        let grant = old.attachments[0]
            .read_grant
            .as_ref()
            .expect("manual grant")
            .grant_id;
        assert_eq!(service.read_grant(grant).unwrap().transfer_id, first);
        let pending = handed(companion);
        let second: kr_protocol::ids::TransferId =
            serde_json::from_value(pending["transfer_id"].clone()).unwrap();
        let method = Method::AgentDraftAddAttachment;
        match cause {
            Cause::Conflict => control.refuse_request(Some((
                method,
                ProtocolError::new(ErrorCode::DraftConflict, "the draft changed"),
            ))),
            Cause::Unknown => control.refuse_request(Some((
                method,
                ProtocolError::new(ErrorCode::OutcomeUnknown, "no final result"),
            ))),
            Cause::LostAnswer => control.lose_only_the_answer_after(control.sent(method), method),
            Cause::ChangedMembers => {
                let other = handed(companion);
                let params = page_bind(session, &other);
                service
                    .draft_add_attachment(
                        &actor,
                        &kr_protocol::transfer::AgentDraftAddAttachmentParams {
                            draft_id: id,
                            expected_revision: old.revision,
                            transfer_id: serde_json::from_value(other["transfer_id"].clone())
                                .unwrap(),
                            contribution: serde_json::from_value(params["contribution"].clone())
                                .unwrap(),
                        },
                        None,
                        None,
                    )
                    .expect("another writer adds a file");
            }
        }
        let before = control.sent(method);
        let result = bind(companion, session, &pending);
        control.refuse_request(None);
        control.lose_the_answer_to(None);
        let discards = control.sent(Method::DraftDiscard);
        let attempts = control.sent(method) - before;
        if cause == Cause::LostAnswer && discards == 0 {
            // The fixture drops the answer as soon as the request leaves the phone.
            until("the host committed the second file", || {
                service
                    .draft(&actor, id)
                    .is_ok_and(|d| d.attachments.iter().any(|a| a.handle.transfer_id == second))
            })
            .await;
        }
        let reopened = Drafts::default();
        reopened.keep_at(folder(&phone));
        let local = reopened.kept(&paired, session).expect("phone draft");
        let earlier = local.draft_id == Some(id)
            && local.attachments.len() == 1
            && local.attachments[0].handle.transfer_id == first;
        let host = service.draft(&actor, id).ok();
        let bound = host.as_ref().is_some_and(|d| {
            d.attachments
                .first()
                .is_some_and(|a| a.handle.transfer_id == first)
        });
        let accepted = host
            .as_ref()
            .is_some_and(|d| d.attachments.iter().any(|a| a.handle.transfer_id == second));
        let readable = service
            .read_grant(grant)
            .is_ok_and(|g| g.transfer_id == first);
        let prior = host.as_ref().map_or(0, |d| d.attachments.len());
        let pending_discard = local.made
            && !serde_json::from_slice::<Value>(&draft_file(&phone).1).unwrap()["discard"]
                .is_null();
        let recovery = result
            .as_ref()
            .err()
            .is_some_and(|err| err["code"] == "DRAFT_CONFLICT" && err["message"] == REMOVE_FIRST);
        println!(
            "RECOVER {cause:?} attempts={attempts} discards={discards} local={earlier} host={bound} grant={readable} files={prior} new={accepted} unknown={} discard_pending={pending_discard} recovery={recovery}",
            local.revision.is_none()
        );
        // A refusal injected by the fixture stops the request before it reaches the transport.
        let writes = usize::from(matches!(cause, Cause::LostAnswer | Cause::ChangedMembers));
        assert!(
            earlier
                && bound
                && readable
                && discards == 0
                && attempts == writes
                && local.revision.is_none()
                && !pending_discard
                && recovery,
            "ordinary Add must preserve the confirmed file"
        );
        assert_eq!(accepted, cause == Cause::LostAnswer);
        assert_eq!(
            prior,
            if matches!(cause, Cause::LostAnswer | Cause::ChangedMembers) {
                2
            } else {
                1
            }
        );
        let bytes = draft_file(&phone).1;
        let retry: Bind = serde_json::from_value(page_bind(session, &pending)).unwrap();
        let blocked = reopened
            .bind(
                paired.clone(),
                net_support::on_the_session(&adopted.host, session),
                retry,
            )
            .await
            .expect_err("a later Add needs explicit recovery");
        assert_eq!(blocked.message, REMOVE_FIRST);
        assert_eq!(draft_file(&phone).1, bytes);
        assert_eq!(control.sent(Method::DraftDiscard), 0);
        assert_eq!(control.sent(method), before + writes);
        adopted.stop().await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn unrecognised_conflict() {
        second(Cause::Conflict).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn uncertain_bind() {
        second(Cause::Unknown).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn lost_after_commit() {
        second(Cause::LostAnswer).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn changed_membership() {
        second(Cause::ChangedMembers).await;
    }
    async fn empty_first(code: ErrorCode) {
        let adopted = Adopted::start(1).await;
        let (phone, control) = phone_for(&adopted).await;
        let companion = &phone.companion;
        let session = adopted.workers[0].session_id;
        let pending = handed(companion);
        control.refuse_request(Some((
            Method::AgentDraftAddAttachment,
            ProtocolError::new(code, "changed"),
        )));
        assert!(bind(companion, session, &pending).is_err());
        control.refuse_request(None);
        assert_eq!(control.sent(Method::DraftDiscard), 1);
        assert_eq!(kept(companion, session).await["made"], false);
        assert_eq!(control.sent(Method::DraftRead), 1);
        let frame = control.discard_frames.lock().unwrap()[0].clone();
        let checked: kr_protocol::transfer::DraftDiscardParams = frame.params.to_typed().unwrap();
        assert_eq!(checked.expected_transfer_ids, Some(vec![]));
        assert_eq!(
            checked.expected_revision,
            Some(kr_protocol::ids::DraftRevision::new(1))
        );
        println!("FIRST_UNCERTAIN empty read=1 discard=1 files=0 revision=1");
        bind(companion, session, &pending).expect("first bind can start again");
        assert_eq!(control.sent(Method::DraftCreate), 2);
        adopted.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn empty_first_bind() {
        empty_first(ErrorCode::DraftConflict).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn unknown_first_bind() {
        empty_first(ErrorCode::OutcomeUnknown).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn a_known_empty_draft_can_retry_the_first_bind() {
        let adopted = Adopted::start(1).await;
        let (phone, control) = phone_for(&adopted).await;
        let c = &phone.companion;
        let session = adopted.workers[0].session_id;
        let paired = paired_of(c).await;
        let actor = kr_transport::listener::device_principal(&paired.device_id);
        let draft_id = host_draft(&adopted, &paired, session).await;
        let expected_revision = kr_protocol::ids::DraftRevision::new(1);
        let target = net_support::on_the_session(&adopted.host, session);
        c.app
            .state::<companion_tauri::AppState>()
            .paired_drafts()
            .keep_for_test(
                &paired,
                session,
                &target,
                Some(draft_id),
                Some(expected_revision),
            );
        adopted
            .host
            .controller()
            .transfer()
            .service()
            .draft_update(
                &actor,
                &kr_protocol::transfer::DraftUpdateParams {
                    draft_id,
                    expected_revision,
                    text: "later".to_owned(),
                },
                None,
            )
            .expect("the text moves on");
        let result = bind(c, session, &handed(c)).expect("first bind");
        assert_eq!(made_draft(&result), draft_id);
        assert_eq!(result["value"]["revision"], "3");
        assert_eq!(control.sent(Method::AgentDraftAddAttachment), 2);
        assert_eq!(control.sent(Method::DraftDiscard), 0);
        adopted.stop().await;
    }
    async fn quota(after_collection: bool) {
        use kr_client::services::AccountMark;
        let adopted = Adopted::start(1).await;
        let (phone, control) = phone_for(&adopted).await;
        let c = &phone.companion;
        let drafts = c.app.state::<companion_tauri::AppState>().paired_drafts();
        let paired = paired_of(c).await;
        let earlier = Paired {
            account: Some(AccountMark::from_bytes([1; 32])),
            ..paired.clone()
        };
        let now = Paired {
            account: Some(AccountMark::from_bytes([2; 32])),
            ..paired.clone()
        };
        let session = adopted.workers[0].session_id;
        let target = net_support::on_the_session(&adopted.host, session);
        let desk = desk_of(c);
        let make_bind = async |who: &Paired, byte: u8| {
            let bytes = vec![byte; 64];
            let handle = desk
                .send(
                    who.clone(),
                    request(
                        &adopted,
                        &bytes,
                        Arc::new(Held::new(bytes.clone())),
                        kr_ipc::new_uuid(),
                    ),
                )
                .await
                .expect("file published");
            serde_json::from_value::<Bind>(json!({"session_id":session.to_string(),"text":"file","transfer_id":handle.transfer_id,"contribution":contribution()})).unwrap()
        };
        let first = make_bind(&earlier, 5).await;
        let second = make_bind(&now, 6).await;
        fill_the_hosts_drafts(&adopted, &drafts, &paired, &earlier, &[session]).await;
        let id = drafts.kept(&earlier, session).unwrap().draft_id.unwrap();
        let actor = kr_transport::listener::device_principal(&paired.device_id);
        let service = adopted.host.controller().transfer().service();
        let a = async || {
            drafts
                .bind(earlier.clone(), target.clone(), first)
                .await
                .expect("the first account confirms its attachment")
        };
        let creates = control.sent(Method::DraftCreate);
        let discards = control.sent(Method::DraftDiscard);
        let (bound, answer) = if after_collection {
            let gate = drafts.hold_after_collecting_for_test();
            let other = Arc::clone(&drafts);
            let owner = now.clone();
            let dest = target.clone();
            let attempt = tokio::spawn(async move { other.bind(owner, dest, second).await });
            until("quota recovery collected the entry", || gate.passed() >= 1).await;
            let confirmed = a().await;
            gate.release();
            (confirmed, attempt.await.expect("quota result"))
        } else {
            let confirmed = a().await;
            (
                confirmed,
                drafts.bind(now.clone(), target.clone(), second).await,
            )
        };
        assert_eq!(bound.draft_id, id);
        let first_id = bound.attachment.handle.transfer_id;
        let grant = bound
            .attachment
            .read_grant
            .as_ref()
            .expect("manual grant")
            .grant_id;
        let local = drafts.kept(&earlier, session).unwrap();
        let earlier_file = local.draft_id == Some(id)
            && local.attachments.len() == 1
            && local.attachments[0].handle.transfer_id == first_id;
        let host = service.draft(&actor, id).is_ok_and(|d| {
            d.attachments.len() == 1 && d.attachments[0].handle.transfer_id == first_id
        });
        let readable = service
            .read_grant(grant)
            .is_ok_and(|g| g.transfer_id == first_id);
        let ended = control.sent(Method::DraftDiscard) - discards;
        let created = control.sent(Method::DraftCreate) - creates;
        println!(
            "QUOTA after_collection={after_collection} discards={ended} creates={created} local={earlier_file} host={host} grant={readable} refused={}",
            answer.is_err()
        );
        assert!(
            earlier_file && host && readable && ended == 0 && created == 1 && answer.is_err(),
            "quota recovery must preserve another account's confirmed file"
        );
        assert!(!drafts.kept(&now, session).unwrap().made);
        let reopened = Drafts::default();
        reopened.keep_at(folder(&phone));
        let kept = reopened.kept(&earlier, session).unwrap();
        assert_eq!(kept.draft_id, Some(id));
        assert_eq!(kept.revision, Some(bound.revision));
        assert_eq!(kept.attachments.len(), 1);
        adopted.stop().await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn quota_confirmed_before_scan() {
        quota(false).await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn quota_confirmed_after_scan() {
        quota(true).await;
    }
}

mod reviewed_clear {
    use super::*;
    use kr_protocol::ids::{DraftRevision, TransferId};
    use kr_protocol::method::Method;
    use kr_protocol::transfer::{DraftRecord, DraftUpdateParams};
    use kr_transfer::TransferError;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Case {
        Stable,
        Newer,
        Unseen,
    }

    fn membership(record: &DraftRecord) -> Vec<TransferId> {
        record
            .attachments
            .iter()
            .map(|a| a.handle.transfer_id)
            .collect()
    }

    // Paired replies expose each grant with the staging path withheld.
    // Compare the full original grant separately through the host service.
    fn device_files(files: &[kr_protocol::transfer::DraftAttachment]) -> Value {
        use kr_protocol::hostinfo::export::{ContentClass, withheld};
        let mut device = files.to_vec();
        for file in &mut device {
            let grant = file.read_grant.0.as_mut().expect("manual binding");
            grant.host_path = withheld(ContentClass::Path, &grant.host_path);
        }
        json!(device)
    }

    async fn check(case: Case) {
        let adopted = Adopted::start(1).await;
        let (phone, control) = phone_for(&adopted).await;
        let c = &phone.companion;
        let session = adopted.workers[0].session_id;
        clear_screen(c, session);
        let paired = paired_of(c).await;
        let actor = kr_transport::listener::device_principal(&paired.device_id);
        let service = adopted.host.controller().transfer().service();
        let state = c.app.state::<companion_tauri::AppState>();
        let drafts = state.paired_drafts();
        let desk = state.transfers();
        let subject = on_session(session).to_string();
        let sample = |letter: u8| {
            let key = kr_ipc::new_uuid().to_string();
            let name = format!("{}.bin", char::from(letter));
            let handle = c
                .call_bytes(
                    "attachment_upload_bytes",
                    vec![letter; 64],
                    &[
                        ("kr-file-name", &name),
                        ("kr-transfer-key", &key),
                        ("kr-subject", &subject),
                    ],
                )
                .unwrap();
            assert_eq!(handle["session_id"], json!(session));
            handle
        };
        let id =
            |v: &Value| serde_json::from_value::<TransferId>(v["transfer_id"].clone()).unwrap();
        let a = sample(b'A');
        let draft_id = made_draft(&bind(c, session, &a).unwrap());
        let b = sample(b'B');
        assert_eq!(made_draft(&bind(c, session, &b).unwrap()), draft_id);
        let ab = [id(&a), id(&b)];
        assert_ne!(ab[0], ab[1]);
        let original = service.draft(&actor, draft_id).unwrap();
        assert_eq!(original.revision.get(), 3);
        assert_eq!(membership(&original), ab);
        let confirmed = kept(c, session).await;
        assert_eq!(
            confirmed,
            json!({"discardPending":false,"discardUnknown":false,"submittedActionId":null,"submittedLocalId":null,"made":true,"draftId":draft_id,"revision":"3",
                                     "attachments":device_files(&original.attachments)})
        );
        assert!(open(c).is_empty());

        let add = Method::AgentDraftAddAttachment;
        let mut handles = vec![a, b];
        if case == Case::Unseen {
            // Hold the real reply after the controller commits C. Stop the native bind
            // before it can consume that reply or replace the last confirmed files.
            let third = sample(b'C');
            assert!(!ab.contains(&id(&third)));
            let binding = serde_json::from_value(page_bind(session, &third)).unwrap();
            let target = net_support::on_the_session(&adopted.host, session);
            let waiting = Arc::clone(&drafts);
            let context = paired.clone();
            let release = Arc::new(tokio::sync::Notify::new());
            *control.next_bind_reply.lock().unwrap() = Some(Arc::clone(&release));
            let task = tokio::spawn(async move { waiting.bind(context, target, binding).await });
            control.until_the_host_answers(3, add).await;
            assert!(control.next_bind_reply.lock().unwrap().is_none());
            assert!(!task.is_finished());
            let committed = service.draft(&actor, draft_id).unwrap();
            assert_eq!(committed.revision.get(), 4);
            assert_eq!(membership(&committed), [ab[0], ab[1], id(&third)]);
            task.abort();
            assert!(task.await.is_err_and(|e| e.is_cancelled()));
            release.notify_one();
            desk.restart(paired.clone()).await;
            assert_eq!(service.draft(&actor, draft_id).unwrap(), committed);
            handles.push(third);
        }

        let listed = open(c);
        let extra = usize::from(case == Case::Unseen);
        assert_eq!(listed.len(), extra);
        if extra == 1 {
            assert_eq!(listed[0]["handle"], handles[2]);
            assert_eq!(listed[0]["sessionId"], json!(session));
            assert_eq!(listed[0]["state"], "published");
        }
        let shown = kept(c, session).await;
        let mut expected = confirmed.clone();
        if case == Case::Unseen {
            expected["revision"] = Value::Null;
        }
        assert_eq!(shown, expected);
        assert_eq!(kept_transfer_order(&shown), ab);
        let press = remove_shown(session, &shown);
        assert_eq!(
            press["expected"],
            json!({"draftId":draft_id,"revision":expected["revision"],"transferIds":ab})
        );
        let (path, bytes) = draft_file(&phone);
        let reread = || {
            let reopened = companion_tauri::paired_drafts::Drafts::default();
            reopened.keep_at(folder(&phone));
            json!(reopened.kept(&paired, session).unwrap())
        };
        assert_eq!(reread(), shown);
        if case == Case::Newer {
            // Change only the host text after the caller captured the reviewed list.
            service
                .draft_update(
                    &actor,
                    &DraftUpdateParams {
                        draft_id,
                        expected_revision: DraftRevision::new(3),
                        text: "another edit".to_owned(),
                    },
                    None,
                )
                .unwrap();
        }
        let before = service.draft(&actor, draft_id).unwrap();
        assert_eq!(before.draft_id, draft_id);
        assert_eq!(before.session_id.0, Some(session));
        assert_eq!(
            before.revision.get(),
            if case == Case::Stable { 3 } else { 4 }
        );
        if case == Case::Newer {
            assert_eq!(before.text, "another edit");
        }
        let ids: Vec<_> = handles.iter().map(id).collect();
        assert_eq!(membership(&before), ids);
        assert_eq!(shown["attachments"], device_files(&before.attachments[..2]));
        assert_eq!(kept(c, session).await, shown);
        assert_eq!(control.sent(Method::DraftDiscard), 0);
        let grants = || {
            before
                .attachments
                .iter()
                .map(|a| {
                    let grant = a
                        .read_grant
                        .as_ref()
                        .expect("each manual binding has a grant");
                    assert_eq!(grant.transfer_id, a.handle.transfer_id);
                    assert_eq!(grant.environment_id, paired.environment_id);
                    assert_eq!(grant.insertion_method, a.insertion_method);
                    match service.read_grant(grant.grant_id) {
                        Ok(live) => {
                            assert_eq!(&live, grant);
                            "live"
                        }
                        Err(TransferError::PermissionDenied { detail })
                            if detail.contains("revoked") =>
                        {
                            "revoked"
                        }
                        Err(e) => panic!("unexpected grant result: {e}"),
                    }
                })
                .collect::<Vec<_>>()
        };
        let published = || {
            for (item, letter) in handles.iter().zip(b'A'..=b'C') {
                let handle = service.attachment_handle(&actor, id(item)).unwrap();
                assert_eq!(&json!(handle), item);
                let name = kr_transfer::StorageName::derive(
                    handle.transfer_id,
                    &handle.original_file_name,
                )
                .published()
                .unwrap();
                let file = service
                    .staging()
                    .complete()
                    .display_path()
                    .join(name.as_str());
                assert_eq!(std::fs::read(file).unwrap(), vec![letter; 64]);
            }
            assert_eq!(control.sent(Method::UploadBegin), handles.len());
            assert_eq!(control.sent(add), handles.len());
            assert_eq!(control.sent(Method::AgentPromptSubmit), 0);
            assert_eq!(control.sent(Method::AgentPromptQueue), 0);
            assert_eq!(entries_in(&folder(&phone)), extra);
            assert_eq!(copies_in(&folder(&phone)), 0);
            assert_eq!(staged_copies_in(&folder(&phone)), 0);
        };
        published();
        let live = grants();
        assert_eq!(live, vec!["live"; ids.len()]);

        let result = c.call("draft_end", press.clone());
        let after = kept(c, session).await;
        let host = match service.draft(&actor, draft_id) {
            Ok(record) => Some(record),
            Err(TransferError::UnknownDraft { draft }) if draft == draft_id.to_string() => None,
            Err(e) => panic!("unexpected host read: {e}"),
        };
        let remaining = grants();
        let discards = control.sent(Method::DraftDiscard);
        assert!(discards <= 1);
        assert_eq!(open(c), listed);
        assert_eq!(reread(), after);
        published();
        let empty = json!({"discardPending":false,"discardUnknown":false,"submittedActionId":null,"submittedLocalId":null,"made":false,"draftId":null,"revision":null,"attachments":[]});
        let record = match std::fs::read(&path) {
            Ok(current) => {
                assert_eq!(current, bytes);
                "same"
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => "absent",
            Err(e) => panic!("unexpected native read: {e}"),
        };
        let names = |members: &[TransferId]| -> String {
            members
                .iter()
                .map(|v| {
                    let index = ids.iter().position(|id| id == v).expect("known member");
                    ['A', 'B', 'C'][index]
                })
                .collect()
        };
        let host_after = host.as_ref().map(membership).unwrap_or_default();
        let caller_after = kept_transfer_order(&after);
        let observation = json!({
            "case": format!("{case:?}"), "reply": if result.is_ok() {"ok"} else {"refused"},
            "phoneBefore":names(&kept_transfer_order(&shown)), "phoneRevision":shown["revision"],
            "hostBefore":names(&ids), "hostRevision":before.revision.get(),
            "phoneAfter":names(&caller_after), "hostAfter":names(&host_after),
            "grantsBefore":live, "grantsAfter":remaining, "entry":record,
            "open":if listed.is_empty(){""}else{"C"}, "published":names(&ids), "discards":discards,
            "phoneUnchanged":after==shown, "hostUnchanged":host.as_ref()==Some(&before),
            "phoneEmpty":after==empty, "hostAbsent":host.is_none()
        });
        println!("G73_CLEAR {observation}");
        if case == Case::Stable {
            assert_eq!(result.unwrap(), Value::Null);
            assert_eq!(discards, 1);
            assert_eq!(after, empty);
            assert_eq!(record, "absent");
            assert!(host.is_none());
            assert_eq!(remaining, vec!["revoked"; ids.len()]);
        } else {
            // Compare the complete records, including the original grants and their order.
            let preserved = after == shown
                && record == "same"
                && host.as_ref() == Some(&before)
                && caller_after == ab
                && host_after == ids
                && remaining == live;
            assert!(
                result.is_err() && preserved,
                "G73_CLEAR_REVIEW_REQUIRED {case:?}"
            );
            assert_eq!(result.unwrap_err()["code"], "DRAFT_CONFLICT");
            assert_eq!(discards, 1);
            assert_eq!(control.sent(Method::DraftRead), 0);
            let read = c
                .call("draft_read", press.clone())
                .expect("review changed list");
            let rows: Vec<_> = before
                .attachments
                .iter()
                .map(|item| {
                    json!({"handle":{
                        "transfer_id":item.handle.transfer_id,
                        "original_file_name":item.handle.original_file_name,
                        "byte_len":item.handle.byte_len
                    }})
                })
                .collect();
            assert_eq!(
                read,
                json!({"draftId":draft_id,"revision":"4","attachments":rows})
            );
            assert_eq!(control.sent(Method::DraftRead), 1);
            assert_eq!(control.sent(Method::DraftDiscard), 1);
            assert_eq!(kept(c, session).await, shown);
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            assert_eq!(service.draft(&actor, draft_id).unwrap(), before);
            assert_eq!(grants(), live);
            assert_eq!(
                c.call("draft_end", press).unwrap_err()["code"],
                "DRAFT_CONFLICT"
            );
            assert_eq!(control.sent(Method::DraftDiscard), 1);
            let reviewed = remove_shown(session, &read);
            c.call("draft_end", reviewed)
                .expect("new explicit decision");
            assert_eq!(control.sent(Method::DraftDiscard), 2);
            let frames = control.discard_frames.lock().unwrap().clone();
            assert_eq!(frames.len(), 2);
            assert_ne!(frames[0].action_id, frames[1].action_id);
            let conditions: Vec<kr_protocol::transfer::DraftDiscardParams> = frames
                .iter()
                .map(|frame| frame.params.to_typed().unwrap())
                .collect();
            assert_eq!(
                conditions[0].expected_transfer_ids.as_deref(),
                Some(&ab[..])
            );
            assert_eq!(
                conditions[0].expected_revision,
                if case == Case::Unseen {
                    None
                } else {
                    Some(DraftRevision::new(3))
                }
            );
            assert_eq!(conditions[1].expected_transfer_ids.as_ref(), Some(&ids));
            assert_eq!(conditions[1].expected_revision, Some(before.revision));
            assert_eq!(kept(c, session).await, empty);
            assert!(matches!(
                service.draft(&actor, draft_id),
                Err(TransferError::UnknownDraft { .. })
            ));
            assert_eq!(grants(), vec!["revoked"; ids.len()]);
            assert_eq!(open(c), listed);
            published();
            println!(
                "CLEAR_REVIEW {case:?} read=1 old=blocked action=new host=absent grants=revoked bytes=same"
            );
        }
        adopted.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn matching_revision_clears_reviewed_files() {
        check(Case::Stable).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn newer_revision_keeps_reviewed_files() {
        check(Case::Newer).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn interrupted_bind_keeps_the_unseen_file() {
        check(Case::Unseen).await;
    }
}

mod clear_authority {
    use super::*;
    use kr_protocol::error::ErrorCode;
    use kr_protocol::ids::ActionId;
    use kr_protocol::method::Method;
    use kr_protocol::transfer::{DraftDiscardParams, DraftDiscardResult};
    use kr_transfer::RetainedOutcome;

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn the_actual_link_and_target_must_match_before_either_call() {
        let adopted = Adopted::start(1).await;
        let (phone, control) = phone_for(&adopted).await;
        let c = &phone.companion;
        let session = adopted.workers[0].session_id;
        clear_screen(c, session);
        bind(c, session, &handed(c)).unwrap();
        let before = draft_file(&phone);
        let press = remove_shown(session, &kept(c, session).await);
        for command in ["draft_read", "draft_end"] {
            control.without_clear.store(true, Ordering::SeqCst);
            let err = c.call(command, press.clone()).unwrap_err();
            assert_eq!(err["code"], "RESOURCE_UNAVAILABLE");
            assert_eq!(
                err["message"],
                companion_tauri::paired_drafts::UPDATE_THE_HOST
            );
            control.without_clear.store(false, Ordering::SeqCst);
            let mut replaced = press.clone();
            replaced["opening"] = json!("departed");
            assert_eq!(
                c.call(command, replaced).unwrap_err()["code"],
                "STALE_SESSION"
            );
            let mut wrong = press.clone();
            wrong["subject"]["sessionEpoch"] = json!("2");
            assert!(c.call(command, wrong).is_err());
            let mut absent = press.clone();
            absent.as_object_mut().unwrap().remove("opening");
            assert!(c.call(command, absent).is_err());
            assert_eq!(draft_file(&phone), before);
        }
        assert_eq!(control.sent(Method::DraftRead), 0);
        assert_eq!(control.sent(Method::DraftDiscard), 0);
        c.call("draft_end", press).unwrap();
        assert_eq!(control.sent(Method::DraftDiscard), 1);
        adopted.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn changing_the_opening_while_clear_waits_never_discards() {
        use std::future::{Future, poll_fn};
        use std::task::Poll;
        let adopted = Adopted::start(1).await;
        let (phone, control) = phone_for(&adopted).await;
        let c = &phone.companion;
        let session = adopted.workers[0].session_id;
        clear_screen(c, session);
        bind(c, session, &handed(c)).unwrap();
        let paired = paired_of(c).await;
        let state = c.app.state::<companion_tauri::AppState>();
        let drafts = state.paired_drafts();
        let shown = shown_entry(&drafts, &paired, session);
        let subject = serde_json::from_value(on_session(session)).unwrap();
        let visit = companion_tauri::paired_drafts::Visit::enter(
            &state,
            &subject,
            session,
            "clear-review",
            None,
        )
        .await
        .unwrap();
        let owner = paired.who();
        let before = draft_file(&phone);
        let mut pending =
            Box::pin(drafts.send_shown(&owner, session, &shown, std::future::pending()));
        assert!(
            poll_fn(|cx| Poll::Ready(pending.as_mut().poll(cx)))
                .await
                .is_pending()
        );
        let mut call = Box::pin(drafts.end(&visit, shown_entry(&drafts, &paired, session)));
        assert!(
            poll_fn(|cx| Poll::Ready(call.as_mut().poll(cx)))
                .await
                .is_pending()
        );
        c.call(
            "session_leave",
            json!({"sessionId":session,"opening":"clear-review"}),
        )
        .unwrap();
        let next = c
            .call(
                "session_open",
                json!({"sessionId":session,"opening":"another","grantId":null}),
            )
            .unwrap();
        assert_eq!(next["state"], "open");
        drop(pending);
        let err = tokio::time::timeout(WATCHDOG, call)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::StaleSession);
        assert_eq!(draft_file(&phone), before);
        assert_eq!(control.sent(Method::DraftDiscard), 0);
        adopted.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn a_committed_first_bind_needs_evidence_under_the_current_account() {
        let adopted = Adopted::start(1).await;
        let (phone, control) = phone_for(&adopted).await;
        let c = &phone.companion;
        let session = adopted.workers[0].session_id;
        clear_screen(c, session);
        let paired = paired_of(c).await;
        let actor = kr_transport::listener::device_principal(&paired.device_id);
        let service = adopted.host.controller().transfer().service();
        let drafts = c.app.state::<companion_tauri::AppState>().paired_drafts();
        let third = handed(c);
        let binding = serde_json::from_value(page_bind(session, &third)).unwrap();
        let target = net_support::on_the_session(&adopted.host, session);
        let waiting = Arc::clone(&drafts);
        let context = paired.clone();
        let release = Arc::new(tokio::sync::Notify::new());
        *control.next_bind_reply.lock().unwrap() = Some(Arc::clone(&release));
        let task = tokio::spawn(async move { waiting.bind(context, target, binding).await });
        control
            .until_the_host_answers(1, Method::AgentDraftAddAttachment)
            .await;
        assert!(!task.is_finished());
        task.abort();
        assert!(task.await.is_err_and(|e| e.is_cancelled()));
        release.notify_one();
        desk_of(c).restart(paired.clone()).await;
        let seen = kept(c, session).await;
        let draft_id = serde_json::from_value(seen["draftId"].clone()).unwrap();
        assert_eq!(
            seen,
            json!({"discardPending":false,"discardUnknown":false,"submittedActionId":null,"submittedLocalId":null,"made":true,"draftId":draft_id,"revision":null,"attachments":[]})
        );
        let host = service.draft(&actor, draft_id).unwrap();
        assert_eq!(host.attachments.len(), 1);
        let item = &host.attachments[0];
        assert_eq!(json!(item.handle.transfer_id), third["transfer_id"]);
        let grant = item.read_grant.as_ref().unwrap();
        let original = draft_file(&phone);
        let stopped = bind(c, session, &third).unwrap_err();
        assert_eq!(stopped["code"], "DRAFT_CONFLICT");
        assert_eq!(control.sent(Method::DraftDiscard), 0);
        assert_eq!(control.sent(Method::AgentDraftAddAttachment), 1);
        assert_eq!(draft_file(&phone), original);
        let press = remove_shown(session, &seen);
        assert_eq!(
            c.call("draft_end", press.clone()).unwrap_err()["code"],
            "DRAFT_CONFLICT"
        );
        let frame = control.discard_frames.lock().unwrap()[0].clone();
        assert_eq!(
            frame.params.to_typed::<DraftDiscardParams>().unwrap(),
            DraftDiscardParams {
                draft_id,
                expected_transfer_ids: Some(vec![]),
                expected_revision: None
            }
        );
        assert_eq!(draft_file(&phone), original);
        let path = std::fs::read_dir(folder(&phone))
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|v| v == "upload"))
            .unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let mut wrong: Value = serde_json::from_slice(&bytes).unwrap();
        wrong["account"] = json!(kr_client::services::AccountMark::from_bytes([73; 32]).to_hex());
        let foreign = serde_json::to_vec(&wrong).unwrap();
        std::fs::write(&path, &foreign).unwrap();
        let denied = c.call("draft_read", press.clone()).unwrap_err();
        assert_eq!(denied["code"], "DRAFT_CONFLICT");
        assert!(!denied.to_string().contains(&item.handle.original_file_name));
        assert!(
            !denied
                .to_string()
                .contains(&item.handle.transfer_id.to_string())
        );
        assert_eq!(draft_file(&phone), original);
        std::fs::write(&path, &bytes).unwrap();
        let read = c.call("draft_read", press).unwrap();
        assert_eq!(
            read,
            json!({"draftId":draft_id,"revision":host.revision,"attachments":[{"handle":{
            "transfer_id":item.handle.transfer_id,"original_file_name":item.handle.original_file_name,"byte_len":item.handle.byte_len}}]})
        );
        let decision = remove_shown(session, &read);
        std::fs::write(&path, &foreign).unwrap();
        assert!(c.call("draft_end", decision.clone()).is_err());
        assert_eq!(service.draft(&actor, draft_id).unwrap(), host);
        assert_eq!(&service.read_grant(grant.grant_id).unwrap(), grant);
        assert_eq!(control.sent(Method::DraftDiscard), 1);
        std::fs::write(&path, &bytes).unwrap();
        c.call("draft_end", decision).unwrap();
        assert_eq!(control.sent(Method::DraftDiscard), 2);
        assert!(matches!(
            service.draft(&actor, draft_id),
            Err(kr_transfer::TransferError::UnknownDraft { .. })
        ));
        assert_eq!(
            service.read_grant(grant.grant_id).unwrap_err().code(),
            ErrorCode::PermissionDenied
        );
        assert_eq!(open(c)[0]["handle"], third);
        println!(
            "FIRST_BIND empty=checked unseen=kept foreign=hidden evidence=rechecked reviewed=cleared"
        );
        adopted.stop().await;
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Saved {
        Applied,
        Refused,
        Missing,
    }

    async fn historical(case: Saved) {
        let adopted = Adopted::start(1).await;
        let (phone, control) = phone_for(&adopted).await;
        let c = &phone.companion;
        let session = adopted.workers[0].session_id;
        let paired = paired_of(c).await;
        let actor = kr_transport::listener::device_principal(&paired.device_id);
        let service = adopted.host.controller().transfer().service();
        let drafts = c.app.state::<companion_tauri::AppState>().paired_drafts();
        let target = net_support::on_the_session(&adopted.host, session);
        let draft_id = host_draft(&adopted, &paired, session).await;
        let old = service.draft(&actor, draft_id).unwrap();
        let action = ActionId::new(kr_ipc::new_uuid());
        let legacy = DraftDiscardParams {
            draft_id,
            expected_transfer_ids: None,
            expected_revision: None,
        };
        let frame = paired
            .session
            .compose(
                Method::DraftDiscard,
                action,
                target.clone(),
                None,
                &json!({}),
                &legacy,
                kr_protocol::scalars::DurationMs::new(60_000),
            )
            .await
            .unwrap();
        let original = kr_cbor::to_canonical_vec(frame.request()).unwrap();
        let digest = kr_protocol::digest::mutation_digest(frame.request(), &actor).unwrap();
        let answer = match case {
            Saved::Applied => {
                // Reconstruct a historical effect with today's checked service. The retained
                // reply below belongs to the original frame, which is never admitted anew.
                let applied = service
                    .draft_discard(
                        &actor,
                        &DraftDiscardParams {
                            draft_id,
                            expected_transfer_ids: Some(vec![]),
                            expected_revision: Some(old.revision),
                        },
                        None,
                    )
                    .unwrap();
                assert_eq!(applied, DraftDiscardResult { draft_id });
                Some(RetainedOutcome::Ok(
                    kr_cbor::to_canonical_vec(&applied).unwrap(),
                ))
            }
            Saved::Refused => Some(RetainedOutcome::Error {
                code: ErrorCode::DraftConflict,
                detail: "recorded refusal".to_owned(),
            }),
            Saved::Missing => None,
        };
        if let Some(outcome) = &answer {
            assert_eq!(
                service
                    .record_action(&actor, action.get(), "draft.discard", digest, outcome)
                    .unwrap(),
                None
            );
        }
        drafts.keep_discard_for_test(&paired, session, &target, draft_id, old.revision, &frame);
        let stored = draft_file(&phone);
        let saved: Value = serde_json::from_slice(&stored.1).unwrap();
        let hex = original
            .iter()
            .map(|v| format!("{v:02x}"))
            .collect::<String>();
        assert_eq!(saved["discard"]["request"], hex);
        let connection = Arc::clone(&paired.session);
        connection.transport().close();
        let replacement = on_another_connection(c, &connection).await;
        connected(c).await;
        clear_screen(c, session);
        let press = remove_shown(session, &kept(c, session).await);
        control.without_clear.store(true, Ordering::SeqCst);
        assert_eq!(
            c.call("draft_read", press.clone()).unwrap_err()["code"],
            "RESOURCE_UNAVAILABLE"
        );
        assert_eq!(control.sent(Method::DraftDiscard), 0);
        assert_eq!(draft_file(&phone), stored);
        control.without_clear.store(false, Ordering::SeqCst);
        if case == Saved::Missing {
            assert_eq!(
                c.call("draft_read", press.clone()).unwrap_err()["code"],
                "OUTCOME_UNKNOWN"
            );
            assert_eq!(draft_file(&phone), stored);
            assert_eq!(control.sent(Method::DraftRead), 0);
            drafts.armed_ago_for_test(
                action,
                Duration::from_millis(frame.window_valid_for_ms() + 31_000),
            );
        }
        let view = c.call("draft_read", press).unwrap();
        let frames = control.discard_frames.lock().unwrap().clone();
        assert_eq!(frames.len(), 1 + usize::from(case == Saved::Missing));
        for mut sent in frames {
            assert_eq!(sent.action_id, action);
            assert_eq!(
                kr_protocol::digest::mutation_digest(&sent, &actor).unwrap(),
                digest
            );
            // Only the request correlation number is local to the replacement link.
            sent.request_id = frame.request().request_id;
            assert_eq!(kr_cbor::to_canonical_vec(&sent).unwrap(), original);
        }
        assert_eq!(
            service
                .retained_action(&actor, action.get(), "draft.discard", digest)
                .unwrap(),
            answer
        );
        assert_eq!(draft_actions_in_the_book(&replacement.session).await, 0);
        if case == Saved::Applied {
            assert!(view.is_null());
            assert_eq!(control.sent(Method::DraftRead), 0);
            assert_eq!(kept(c, session).await["made"], false);
        } else {
            assert_eq!(control.sent(Method::DraftRead), 1);
            assert_eq!(
                view,
                json!({"draftId":draft_id,"revision":old.revision,"attachments":[]})
            );
            assert_eq!(service.draft(&actor, draft_id).unwrap(), old);
            assert_eq!(kept(c, session).await["made"], true);
            assert!(
                serde_json::from_slice::<Value>(&draft_file(&phone).1).unwrap()["discard"]
                    .is_null()
            );
            assert_eq!(
                control.sent(Method::DraftDiscard),
                1 + usize::from(case == Saved::Missing)
            );
        }
        println!("SAVED_CLEAR {case:?} canonical=same issued=original new=0 resolved=true");
        adopted.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn legacy_applied_is_resolved_under_current_authority() {
        historical(Saved::Applied).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn legacy_conflict_keeps_the_draft_for_review() {
        historical(Saved::Refused).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn legacy_without_a_record_is_never_admitted_again() {
        historical(Saved::Missing).await;
    }
}

/// The same transport refusal that can leave a draft empty can also arrive
/// when a previous first binding is already present at the host.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_uncertain_first_bind_cannot_release_a_populated_slot() {
    use kr_protocol::error::{ErrorCode, ProtocolError};
    use kr_protocol::ids::DraftRevision;
    use kr_protocol::method::Method;
    let adopted = Adopted::start(1).await;
    let (phone, control) = phone_for(&adopted).await;
    let c = &phone.companion;
    let session = adopted.workers[0].session_id;
    let paired = paired_of(c).await;
    let actor = kr_transport::listener::device_principal(&paired.device_id);
    let service = adopted.host.controller().transfer().service();
    let id = host_draft(&adopted, &paired, session).await;
    let revision = DraftRevision::new(1);
    let drafts = c.app.state::<companion_tauri::AppState>().paired_drafts();
    drafts.keep_for_test(
        &paired,
        session,
        &net_support::on_the_session(&adopted.host, session),
        Some(id),
        Some(revision),
    );
    let pending = handed(c);
    let params = page_bind(session, &pending);
    service
        .draft_add_attachment(
            &actor,
            &kr_protocol::transfer::AgentDraftAddAttachmentParams {
                draft_id: id,
                expected_revision: revision,
                transfer_id: serde_json::from_value(pending["transfer_id"].clone()).unwrap(),
                contribution: serde_json::from_value(params["contribution"].clone()).unwrap(),
            },
            None,
            None,
        )
        .unwrap();
    let before = service.draft(&actor, id).unwrap();
    assert_eq!(before.attachments.len(), 1);
    let grant = before.attachments[0].read_grant.as_ref().unwrap();
    assert_eq!(&service.read_grant(grant.grant_id).unwrap(), grant);
    control.refuse_request(Some((
        Method::AgentDraftAddAttachment,
        ProtocolError::new(ErrorCode::OutcomeUnknown, "changed"),
    )));
    let refusal = bind(c, session, &pending).unwrap_err();
    control.refuse_request(None);
    assert_eq!(refusal["code"], "DRAFT_CONFLICT");
    assert_eq!(control.sent(Method::DraftRead), 1);
    assert_eq!(control.sent(Method::DraftDiscard), 0);
    assert_eq!(service.draft(&actor, id).unwrap(), before);
    assert_eq!(&service.read_grant(grant.grant_id).unwrap(), grant);
    assert_eq!(
        kept(c, session).await,
        json!({"discardPending":false,"discardUnknown":false,"submittedActionId":null,"submittedLocalId":null,"made":true,"draftId":id,"revision":null,"attachments":[]})
    );
    assert_eq!(open(c)[0]["handle"], pending);
    adopted.stop().await;
    println!("FIRST_UNCERTAIN populated read=1 discard=0 grant=live");
}

fn stop_after_leave(
    phone: Phone,
    tap: &LinkControl,
    paired: Paired,
) -> (impl FnOnce() -> Phone, Arc<LinkControl>) {
    tap.unreachable(true);
    paired.session.close();
    drop(paired);
    let Phone {
        companion,
        secrets,
        room,
        data,
        ..
    } = phone;
    drop(companion);
    let next = LinkControl::new();
    let control = Arc::clone(&next);
    let boot = move || {
        let mut parts = support::parts(Arc::clone(&secrets), Arc::clone(&room));
        support::govern(&mut parts, &control);
        let paste = support::StubIntake::holding("", false);
        let companion = Companion::start(
            data.path(),
            parts,
            Arc::new(support::NoOwner),
            paste.clone(),
        );
        Phone {
            companion,
            secrets,
            room,
            data,
            paste,
        }
    };
    (boot, next)
}

mod clear_continuity {
    mod recheck;
    use super::*;
    use kr_protocol::error::ErrorCode;
    use kr_protocol::ids::{DraftRevision, RequestId, SessionId};
    use kr_protocol::method::Method;
    use kr_protocol::transfer::{DraftDiscardParams, DraftUpdateParams};
    use net_support::worker::Worker;

    #[cfg(target_os = "linux")]
    mod channel_queue;
    mod clear_submission;
    #[cfg(target_os = "linux")]
    mod recorded_prompt;

    fn stop_phone(
        phone: Phone,
        tap: &LinkControl,
        paired: Paired,
        session: SessionId,
    ) -> (impl FnOnce() -> Phone, Arc<LinkControl>) {
        phone
            .companion
            .call(
                "session_leave",
                json!({"sessionId":session,"opening":"clear-review"}),
            )
            .unwrap();
        stop_after_leave(phone, tap, paired)
    }

    fn no_dispatch(worker: &Worker) {
        assert!(worker.service.received().iter().all(|(name, _)| !matches!(
            name.method(),
            Some(
                Method::DraftRead
                    | Method::DraftDiscard
                    | Method::AgentDraftAddAttachment
                    | Method::DraftUpdate
                    | Method::AgentPromptSubmit
                    | Method::AgentPromptQueue
            )
        )));
    }

    fn open_as(c: &Companion, session: SessionId, name: &str) {
        let screen = c
            .call(
                "session_open",
                json!({"sessionId":session,"opening":name,"grantId":null}),
            )
            .unwrap();
        assert_eq!(screen["state"], "open");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn a_stopped_edit_recovers_after_the_first_explicit_conflict_on_reopen() {
        let adopted = Adopted::start(1).await;
        let session = adopted.workers[0].session_id;
        let (phone, tap) = phone_for(&adopted).await;
        let c = &phone.companion;
        let paired = paired_of(c).await;
        first_sweep_ended(&paired).await;
        clear_screen(c, session);
        let id = made_draft(&bind(c, session, &handed(c)).unwrap());
        let initial = kept(c, session).await;
        let stored = draft_file(&phone);
        let actor = kr_transport::listener::device_principal(&paired.device_id);
        let service = adopted.host.controller().transfer().service();
        let saved_note = c
            .app
            .state::<companion_tauri::AppState>()
            .drafts()
            .save(
                companion_tauri::drafts::SaveParams {
                    id: None,
                    expected_revision: None,
                    session_id: session,
                    application_instance_id: None,
                    agent_binding_revision: None,
                    state: kr_protocol::transfer::DraftState::Open,
                    text: "a local note".to_owned(),
                    attachments: vec![],
                },
                kr_ipc::now_ms(),
            )
            .unwrap()
            .draft;
        let note = companion_tauri::drafts::drafts_in(phone.data.path())
            .join(format!("{}.draft", saved_note.id));
        let old_note = std::fs::read(&note).unwrap();
        let release = Arc::new(tokio::sync::Notify::new());
        *tap.next_text_reply.lock().unwrap() = Some(Arc::clone(&release));
        let drafts = c.app.state::<companion_tauri::AppState>().paired_drafts();
        let shown = shown_entry(&drafts, &paired, session);
        let target = net_support::on_the_session(&adopted.host, session);
        let old = paired.clone();
        let edit = tokio::spawn(async move {
            drafts
                .set_text(old, target, session, "on the host".to_owned(), shown)
                .await
        });
        tap.until_the_host_answers(1, Method::DraftUpdate).await;
        assert!(!edit.is_finished());
        let current = service.draft(&actor, id).unwrap();
        assert_eq!(current.text, "on the host");
        assert_eq!(current.revision, DraftRevision::new(3));
        edit.abort();
        assert!(matches!(edit.await,Err(e) if e.is_cancelled()));
        release.notify_one();
        assert_eq!(draft_file(&phone), stored);
        let (boot, next) = stop_phone(phone, &tap, paired, session);
        let phone = boot();
        let c = &phone.companion;
        support::took_up(c.app.handle()).await;
        connected(c).await;
        let paired = paired_of(c).await;
        first_sweep_ended(&paired).await;
        clear_screen(c, session);
        assert_eq!(kept(c, session).await, initial);
        let refusal = set_text(c, session, "next press").unwrap_err();
        assert_eq!(refusal["code"], "DRAFT_CONFLICT");
        let interrupted = kept(c, session).await;
        assert!(
            interrupted["revision"].is_null(),
            "a reopened edit still named the refused revision"
        );
        assert_eq!(interrupted["attachments"], initial["attachments"]);
        assert!(set_text(c, session, "a second press").is_err());
        assert_eq!(next.sent(Method::DraftUpdate), 1);
        assert_eq!(next.sent(Method::DraftDiscard), 0);
        assert_eq!(next.sent(Method::DraftRead), 0);
        let review = c
            .call("draft_read", remove_shown(session, &interrupted))
            .unwrap();
        assert_eq!(review["revision"], "3");
        assert_eq!(kept(c, session).await, interrupted);
        assert_eq!(service.draft(&actor, id).unwrap(), current);
        assert_eq!(std::fs::read(&note).unwrap(), old_note);
        assert_eq!(next.sent(Method::DraftDiscard), 0);
        c.call("draft_end", remove_shown(session, &review)).unwrap();
        assert_eq!(next.sent(Method::DraftDiscard), 1);
        assert_eq!(kept(c, session).await["made"], false);
        assert_eq!(std::fs::read(&note).unwrap(), old_note);
        adopted.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn an_edit_refused_before_dispatch_preserves_its_known_revision() {
        let adopted = Adopted::start(1).await;
        let session = adopted.workers[0].session_id;
        let (phone, tap) = phone_for(&adopted).await;
        let c = &phone.companion;
        let paired = paired_of(c).await;
        bind(c, session, &handed(c)).unwrap();
        let stored = draft_file(&phone);
        let mut stale = current_shown(c, session).unwrap();
        stale["revision"] = json!("1");
        assert_eq!(
            set_shown_text(c, session, "local", &stale).unwrap_err()["code"],
            "DRAFT_CONFLICT"
        );
        assert_eq!(draft_file(&phone), stored);
        let drafts = c.app.state::<companion_tauri::AppState>().paired_drafts();
        let shown = shown_entry(&drafts, &paired, session);
        tap.hold();
        paired.session.transport().close();
        until("the original connection ended", || {
            !paired.session.can_write()
        })
        .await;
        let target = net_support::on_the_session(&adopted.host, session);
        assert!(
            drafts
                .set_text(paired.clone(), target, session, "offline".to_owned(), shown)
                .await
                .is_err()
        );
        assert_eq!(tap.sent(Method::DraftUpdate), 0);
        assert_eq!(draft_file(&phone), stored);
        tap.stop_holding();
        tap.release_all();
        on_another_connection(c, &paired.session).await;
        connected(c).await;
        assert_eq!(kept(c, session).await["revision"], "2");
        assert_eq!(set_text(c, session, "deliberate").unwrap()["revision"], "3");
        assert_eq!(tap.sent(Method::DraftUpdate), 1);
        adopted.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn a_lost_edit_reply_preserves_files_without_retry_or_a_known_revision() {
        let adopted = Adopted::start(1).await;
        let session = adopted.workers[0].session_id;
        let (phone, tap) = phone_for(&adopted).await;
        let c = &phone.companion;
        let paired = paired_of(c).await;
        let id = made_draft(&bind(c, session, &handed(c)).unwrap());
        let initial = kept(c, session).await;
        tap.lose_only_the_answer_after(0, Method::DraftUpdate);
        let refusal = set_text(c, session, "lost").unwrap_err();
        assert_eq!(refusal["code"], "OUTCOME_UNKNOWN");
        let after = kept(c, session).await;
        assert!(after["revision"].is_null());
        assert_eq!(after["attachments"], initial["attachments"]);
        assert!(set_text(c, session, "again").is_err());
        assert_eq!(tap.sent(Method::DraftUpdate), 1);
        assert_eq!(tap.sent(Method::DraftDiscard), 0);
        let actor = kr_transport::listener::device_principal(&paired.device_id);
        let service = adopted.host.controller().transfer().service();
        until("the original edit committed", || {
            service.draft(&actor, id).is_ok_and(|d| d.text == "lost")
        })
        .await;
        paired.session.transport().close();
        let current = on_another_connection(c, &paired.session).await;
        connected(c).await;
        first_sweep_ended(&current).await;
        assert_eq!(kept(c, session).await, after);
        clear_screen(c, session);
        let review = c.call("draft_read", remove_shown(session, &after)).unwrap();
        assert_eq!(review["revision"], "3");
        assert_eq!(kept(c, session).await, after);
        assert_eq!(tap.sent(Method::DraftUpdate), 1);
        adopted.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn a_failed_local_conflict_save_is_not_a_confirmed_host_revision() {
        use std::os::unix::fs::PermissionsExt as _;
        let adopted = Adopted::start(1).await;
        let session = adopted.workers[0].session_id;
        let (phone, tap) = phone_for(&adopted).await;
        let c = &phone.companion;
        let paired = paired_of(c).await;
        let id = made_draft(&bind(c, session, &handed(c)).unwrap());
        let initial = draft_file(&phone);
        let actor = kr_transport::listener::device_principal(&paired.device_id);
        let service = adopted.host.controller().transfer().service();
        let moved = service
            .draft_update(
                &actor,
                &DraftUpdateParams {
                    draft_id: id,
                    expected_revision: DraftRevision::new(2),
                    text: "changed on the host".to_owned(),
                },
                None,
            )
            .unwrap()
            .draft;
        let directory = folder(&phone);
        let mode = std::fs::metadata(&directory).unwrap().permissions();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o500)).unwrap();
        let result = set_text(c, session, "cannot store the answer");
        std::fs::set_permissions(&directory, mode).unwrap();
        assert_eq!(
            result.unwrap_err()["code"],
            "RESOURCE_UNAVAILABLE",
            "a storage failure was hidden"
        );
        assert_eq!(draft_file(&phone), initial);
        assert_eq!(tap.sent(Method::DraftUpdate), 1);
        assert_eq!(
            set_text(c, session, "explicit press").unwrap_err()["code"],
            "DRAFT_CONFLICT"
        );
        assert!(kept(c, session).await["revision"].is_null());
        assert_eq!(tap.sent(Method::DraftUpdate), 2);
        assert_eq!(tap.sent(Method::DraftDiscard), 0);
        assert_eq!(service.draft(&actor, id).unwrap(), moved);
        adopted.stop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn a_lost_refusal_recovers_only_the_original_list_and_requires_this_opening() {
        let mut adopted = Adopted::start(1).await;
        adopted.host.comes_back_at_its_address();
        let session = adopted.workers[0].session_id;
        let (phone, tap) = phone_for(&adopted).await;
        let c = &phone.companion;
        let paired = paired_of(c).await;
        first_sweep_ended(&paired).await;
        clear_screen(c, session);
        let a = handed(c);
        let id = made_draft(&bind(c, session, &a).unwrap());
        let b = handed(c);
        assert_eq!(made_draft(&bind(c, session, &b).unwrap()), id);
        let shown = kept(c, session).await;
        let ids = kept_transfer_order(&shown);
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);
        assert_eq!(shown["revision"], "3");
        let original = draft_file(&phone);
        let actor = kr_transport::listener::device_principal(&paired.device_id);
        let service = adopted.host.controller().transfer().service();
        let moved = service
            .draft_update(
                &actor,
                &DraftUpdateParams {
                    draft_id: id,
                    expected_revision: DraftRevision::new(3),
                    text: "other edit".to_owned(),
                },
                None,
            )
            .unwrap()
            .draft;
        assert_eq!(moved.revision.get(), 4);
        tap.lose_only_the_answer_after(0, Method::DraftDiscard);
        let press = remove_shown(session, &shown);
        let lost = c.call("draft_end", press.clone()).unwrap_err();
        assert_eq!(lost["code"], "OUTCOME_UNKNOWN");
        assert_eq!(tap.sent(Method::DraftDiscard), 1);
        let mut sent = tap.discard_frames.lock().unwrap()[0].clone();
        let params: DraftDiscardParams = sent.params.to_typed().unwrap();
        assert_eq!(params.draft_id, id);
        assert_eq!(params.expected_transfer_ids.as_ref(), Some(&ids));
        assert_eq!(params.expected_revision, Some(DraftRevision::new(3)));
        let digest = kr_protocol::digest::mutation_digest(&sent, &actor).unwrap();
        let recorded = || {
            service
                .retained_action(&actor, sent.action_id.get(), "draft.discard", digest)
                .unwrap()
        };
        until("the host recorded a checked refusal", || {
            recorded().is_some()
        })
        .await;
        let refusal = recorded().unwrap();
        assert!(matches!(
            &refusal,
            kr_transfer::RetainedOutcome::Error {
                code: ErrorCode::DraftConflict,
                ..
            }
        ));
        assert_eq!(service.draft(&actor, id).unwrap(), moved);
        let (path, pending) = draft_file(&phone);
        assert_eq!(path, original.0);
        let mut disk: Value = serde_json::from_slice(&pending).unwrap();
        sent.request_id = RequestId::new(0);
        let canonical = kr_cbor::to_canonical_vec(&sent).unwrap();
        let hex = canonical
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        assert_eq!(disk["discard"]["request"], hex);
        disk["discard"] = Value::Null;
        assert_eq!(disk, serde_json::from_slice::<Value>(&original.1).unwrap());
        let previous = paired.session.transport().connection_id();
        let (boot, next) = stop_phone(phone, &tap, paired, session);
        let adopted = adopted.restart().await;
        let phone = boot();
        let c = &phone.companion;
        support::took_up(c.app.handle()).await;
        connected(c).await;
        let fresh = paired_of(c).await;
        first_sweep_ended(&fresh).await;
        assert_ne!(fresh.session.transport().connection_id(), previous);
        assert_eq!(
            kr_transport::listener::device_principal(&fresh.device_id),
            actor
        );
        assert_eq!(std::fs::read(&path).unwrap(), pending);
        let mut blocked = shown.clone();
        blocked["discardPending"] = json!(true);
        assert_eq!(kept(c, session).await, blocked);
        assert_eq!(next.sent(Method::DraftDiscard), 0);
        assert_eq!(next.sent(Method::DraftRead), 0);
        let service = adopted.host.controller().transfer().service();
        assert_eq!(
            service
                .retained_action(&actor, sent.action_id.get(), "draft.discard", digest)
                .unwrap(),
            Some(refusal)
        );
        let mut request = press;
        open_as(c, session, "after-restart");
        request["opening"] = json!("after-restart");
        let review = c
            .call("draft_read", request.clone())
            .expect("resolve refusal, then review");
        let mut frame = next.discard_frames.lock().unwrap()[0].clone();
        frame.request_id = sent.request_id;
        assert_eq!(kr_cbor::to_canonical_vec(&frame).unwrap(), canonical);
        assert_eq!(next.sent(Method::DraftDiscard), 1);
        assert_eq!(next.sent(Method::DraftRead), 1);
        assert_eq!(kept(c, session).await, shown);
        assert_eq!(draft_file(&phone), original);
        assert_eq!(review["revision"], "4");
        assert_eq!(review["draftId"], json!(id));
        assert_eq!(kept_transfer_order(&review), ids);
        assert_eq!(draft_actions_in_the_book(&fresh.session).await, 0);
        let mut decision = remove_shown(session, &review);
        decision["opening"] = json!("after-restart");
        c.call(
            "session_leave",
            json!({"sessionId":session,"opening":"after-restart"}),
        )
        .unwrap();
        open_as(c, session, "replacement");
        assert!(c.call("draft_end", decision.clone()).is_err());
        // Changing only the token cannot transport the last screen's review.
        decision["opening"] = json!("replacement");
        assert_eq!(
            c.call("draft_end", decision.clone()).unwrap_err()["code"],
            "DRAFT_CONFLICT"
        );
        assert_eq!(next.sent(Method::DraftDiscard), 1);
        assert_eq!(next.sent(Method::DraftRead), 1);
        assert_eq!(draft_file(&phone), original);
        let current = service.draft(&actor, id).unwrap();
        assert_eq!(current.attachments, moved.attachments);
        assert_eq!(current.revision, moved.revision);
        for a in &moved.attachments {
            let grant = a.read_grant.as_ref().unwrap();
            assert_eq!(&service.read_grant(grant.grant_id).unwrap(), grant);
        }
        request["opening"] = json!("replacement");
        assert_eq!(c.call("draft_read", request).unwrap(), review);
        assert_eq!(draft_file(&phone), original);
        c.call("draft_end", decision).unwrap();
        assert_eq!(next.sent(Method::DraftRead), 2);
        assert_eq!(next.sent(Method::DraftDiscard), 2);
        let last = next.discard_frames.lock().unwrap()[1].clone();
        assert_ne!(last.action_id, sent.action_id);
        let checked: DraftDiscardParams = last.params.to_typed().unwrap();
        assert_eq!(checked.expected_transfer_ids, Some(ids));
        assert_eq!(checked.expected_revision, Some(moved.revision));
        assert!(!path.try_exists().unwrap());
        assert!(matches!(
            service.draft(&actor, id),
            Err(kr_transfer::TransferError::UnknownDraft { .. })
        ));
        no_dispatch(&adopted.workers[0]);
        fresh.session.close();
        adopted.stop().await;
        println!(
            "CLEAR_COLD outcome=conflict phone=restart daemon=restart worker=readopted saved=AB canonical=equal replay=1 transferred_review=blocked new_press=1"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn replacing_a_worker_never_moves_the_saved_draft_to_its_successor() {
        let mut adopted = Adopted::start(1).await;
        adopted.host.comes_back_at_its_address();
        let previous = adopted.workers[0].session_id;
        let (phone, tap) = phone_for(&adopted).await;
        let c = &phone.companion;
        let paired = paired_of(c).await;
        let actor = kr_transport::listener::device_principal(&paired.device_id);
        first_sweep_ended(&paired).await;
        clear_screen(c, previous);
        let id = made_draft(&bind(c, previous, &handed(c)).unwrap());
        assert_eq!(made_draft(&bind(c, previous, &handed(c)).unwrap()), id);
        let before = kept(c, previous).await;
        let order = kept_transfer_order(&before);
        assert_eq!(order.len(), 2);
        assert_ne!(order[0], order[1]);
        let saved = draft_file(&phone);
        let (boot, next) = stop_phone(phone, &tap, paired, previous);

        // The old worker ends. A new worker owns a different session on this host.
        let Adopted {
            host,
            owner,
            mut workers,
        } = adopted;
        let stopped = host.shut_down().await;
        workers.pop().unwrap().stop().await;
        let worker = Worker::start_reserved(stopped.tree(), 2).await;
        let current = worker.session_id;
        assert_ne!(current, previous);
        {
            let client = worker.client().await;
            assert!(kr_protocol::action::supports_draft_revision(
                &client.acknowledgement().capabilities
            ));
        }
        worker
            .service
            .withhold_capability(kr_protocol::action::DRAFT_REVISION_CAPABILITY);
        {
            let older = worker.client().await;
            let capabilities = &older.acknowledgement().capabilities;
            assert!(!kr_protocol::action::supports_draft_revision(capabilities));
            assert!(!kr_protocol::action::supports_draft_clear(capabilities));
        }
        let settings = stopped.settings().clone();
        let adopted = Adopted {
            host: stopped.start(settings).await,
            owner,
            workers: vec![worker],
        };
        adopted.until_adopted(&adopted.workers[0]).await;
        let phone = boot();
        let c = &phone.companion;
        support::took_up(c.app.handle()).await;
        connected(c).await;
        let paired = paired_of(c).await;
        first_sweep_ended(&paired).await;
        let service = adopted.host.controller().transfer().service();
        assert_eq!(
            kr_transport::listener::device_principal(&paired.device_id),
            actor
        );
        assert_eq!(draft_file(&phone), saved);
        assert_eq!(kept(c, previous).await, before);
        assert_eq!(kept(c, current).await["made"], false);
        assert_eq!(next.sent(Method::DraftDiscard), 0);
        assert_eq!(next.sent(Method::DraftRead), 0);
        let earlier = service.draft(&actor, id).unwrap();
        assert_eq!(
            earlier
                .attachments
                .iter()
                .map(|item| item.handle.transfer_id)
                .collect::<Vec<_>>(),
            order
        );

        open_as(c, current, "new-worker");
        let mut stale = remove_shown(current, &before);
        stale["opening"] = json!("new-worker");
        for command in ["draft_read", "draft_end"] {
            assert!(c.call(command, stale.clone()).is_err());
        }
        assert_eq!(next.sent(Method::DraftDiscard), 0);
        assert_eq!(next.sent(Method::DraftRead), 0);
        assert_eq!(std::fs::read(&saved.0).unwrap(), saved.1);

        // Clear belongs to the controller. The new worker has no draft capability.
        assert!(paired.session.transport().supports_draft_clear());
        let fresh = made_draft(&bind(c, current, &handed(c)).unwrap());
        assert_ne!(fresh, id);
        let new_view = kept(c, current).await;
        let mut press = remove_shown(current, &new_view);
        press["opening"] = json!("new-worker");
        next.without_clear.store(true, Ordering::SeqCst);
        for command in ["draft_end", "draft_read"] {
            assert_eq!(
                c.call(command, press.clone()).unwrap_err()["code"],
                "RESOURCE_UNAVAILABLE"
            );
        }
        assert_eq!(next.sent(Method::DraftDiscard), 0);
        assert_eq!(next.sent(Method::DraftRead), 0);
        assert_eq!(kept(c, current).await, new_view);
        next.without_clear.store(false, Ordering::SeqCst);
        let named = c.call("draft_read", press.clone()).unwrap();
        assert_eq!(kept_transfer_order(&named), kept_transfer_order(&new_view));
        c.call("draft_end", press).unwrap();
        assert_eq!(next.sent(Method::DraftRead), 1);
        assert_eq!(next.sent(Method::DraftDiscard), 1);
        let frames = next.discard_frames.lock().unwrap().clone();
        assert_eq!(frames.len(), 1);
        let checked: DraftDiscardParams = frames[0].params.to_typed().unwrap();
        assert_eq!(checked.draft_id, fresh);
        assert_eq!(checked.expected_revision, Some(DraftRevision::new(2)));
        assert_eq!(
            checked.expected_transfer_ids,
            Some(kept_transfer_order(&new_view))
        );
        assert_eq!(next.sent(Method::DraftUpdate), 0);
        assert_eq!(kept(c, current).await["made"], false);
        assert_eq!(draft_file(&phone), saved);
        assert_eq!(kept(c, previous).await, before);
        assert_eq!(service.draft(&actor, id).unwrap(), earlier);
        no_dispatch(&adopted.workers[0]);
        paired.session.close();
        adopted.stop().await;
        println!(
            "CLEAR_WORKER stopped=1 successor=different prior=AB bytes=same worker_revision=withheld controller_clear=checked fallback=0"
        );
    }

    // The controller has claimed the original discard, but it has no execution
    // and no retained outcome. No replay below can be a fresh first admission.
    mod recovery {
        use super::*;
        use kr_protocol::ids::{ActionId, DraftId};
        use kr_protocol::transfer::{
            AgentDraftAddAttachmentParams, DraftReadCondition, DraftState,
        };

        struct Routed {
            adopted: Adopted,
            phone: Phone,
            tap: Arc<LinkControl>,
            session: SessionId,
            id: DraftId,
            paired: Paired,
            frame: kr_client::session::ComposedMutation,
            condition: DraftReadCondition,
            press: Value,
            prior: Value,
            pending: (PathBuf, Vec<u8>),
            note: (PathBuf, Vec<u8>),
        }

        impl Routed {
            async fn start() -> Self {
                Self::with_two_files(false).await
            }

            async fn with_two_files(second: bool) -> Self {
                let adopted = Adopted::start(1).await;
                let session = adopted.workers[0].session_id;
                let (phone, tap) = phone_for(&adopted).await;
                let c = &phone.companion;
                let initial = paired_of(c).await;
                first_sweep_ended(&initial).await;
                let id = made_draft(&bind(c, session, &handed(c)).unwrap());
                if second {
                    bind(c, session, &handed(c)).unwrap();
                }
                let prior = kept(c, session).await;
                let press = remove_shown(session, &prior);
                let note = c
                    .app
                    .state::<companion_tauri::AppState>()
                    .drafts()
                    .save(
                        companion_tauri::drafts::SaveParams {
                            id: None,
                            expected_revision: None,
                            session_id: session,
                            application_instance_id: None,
                            agent_binding_revision: None,
                            state: DraftState::Open,
                            text: "unsent local note".to_owned(),
                            attachments: vec![],
                        },
                        kr_ipc::now_ms(),
                    )
                    .unwrap()
                    .draft;
                let path = companion_tauri::drafts::drafts_in(phone.data.path())
                    .join(format!("{}.draft", note.id));
                let bytes = std::fs::read(&path).unwrap();
                let note = (path, bytes);
                let (frame, condition) =
                    seed(&adopted, &phone, &initial, id, session, &prior).await;
                let pending = draft_file(&phone);
                initial.session.transport().close();
                let paired = on_another_connection(c, &initial.session).await;
                connected(c).await;
                first_sweep_ended(&paired).await;
                clear_screen(c, session);
                assert_eq!(draft_file(&phone), pending);
                Self {
                    adopted,
                    phone,
                    tap,
                    session,
                    id,
                    paired,
                    frame,
                    condition,
                    press,
                    prior,
                    pending,
                    note,
                }
            }

            fn expire(&self) {
                self.phone
                    .companion
                    .app
                    .state::<companion_tauri::AppState>()
                    .paired_drafts()
                    .armed_ago_for_test(
                        self.frame.action_id(),
                        Duration::from_millis(self.frame.window_valid_for_ms() + 31_000),
                    );
            }

            fn no_effect(&self) {
                let actor = kr_transport::listener::device_principal(&self.paired.device_id);
                let service = self.adopted.host.controller().transfer().service();
                assert_eq!(
                    service
                        .retained_action(
                            &actor,
                            self.frame.action_id().get(),
                            "draft.discard",
                            self.condition.payload_digest
                        )
                        .unwrap(),
                    None
                );
                for mut copy in self.tap.discard_frames.lock().unwrap().clone() {
                    copy.request_id = self.frame.request().request_id;
                    assert_eq!(
                        kr_cbor::to_canonical_vec(&copy).unwrap(),
                        kr_cbor::to_canonical_vec(self.frame.request()).unwrap()
                    );
                }
                assert_eq!(std::fs::read(&self.note.0).unwrap(), self.note.1);
                assert_eq!(self.tap.sent(Method::AgentPromptSubmit), 0);
                assert_eq!(self.tap.sent(Method::AgentPromptQueue), 0);
            }

            fn saved(&self) -> Value {
                serde_json::from_slice(&draft_file(&self.phone).1).unwrap()
            }
        }

        async fn seed(
            adopted: &Adopted,
            phone: &Phone,
            paired: &Paired,
            id: DraftId,
            session: SessionId,
            shown: &Value,
        ) -> (kr_client::session::ComposedMutation, DraftReadCondition) {
            let actor = kr_transport::listener::device_principal(&paired.device_id);
            let action = ActionId::new(kr_ipc::new_uuid());
            let request = DraftDiscardParams {
                draft_id: id,
                expected_transfer_ids: Some(kept_transfer_order(shown)),
                expected_revision: serde_json::from_value(shown["revision"].clone()).unwrap(),
            };
            let frame = paired
                .session
                .compose(
                    Method::DraftDiscard,
                    action,
                    net_support::on_the_session(&adopted.host, session),
                    None,
                    &json!({}),
                    &request,
                    companion_tauri::commands::MUTATION_TTL,
                )
                .await
                .unwrap();
            let digest = kr_protocol::digest::mutation_digest(frame.request(), &actor).unwrap();
            let directory = adopted.host.network().devices();
            assert!(directory.action_route(&actor, action).unwrap().is_none());
            let _ = directory
                .claim_action_route(&actor, action, None, digest, kr_ipc::now_ms())
                .unwrap();
            let (path, bytes) = draft_file(phone);
            let mut file: Value = serde_json::from_slice(&bytes).unwrap();
            let raw = kr_cbor::to_canonical_vec(frame.request()).unwrap();
            let hex = raw.iter().map(|b| format!("{b:02x}")).collect::<String>();
            let reach = frame.reach().unwrap();
            file["discard"] = json!({"actionId":action,"request":hex,"host":reach.host,"actor":reach.actor,
                "windowIssuedAtMs":frame.window_issued_at_ms(),"windowValidForMs":frame.window_valid_for_ms()});
            std::fs::write(path, serde_json::to_vec(&file).unwrap()).unwrap();
            (
                frame,
                DraftReadCondition {
                    action_id: action,
                    payload_digest: digest,
                },
            )
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
        async fn contradictory_unknown_discards_cannot_replace_or_authorise_a_draft() {
            let f = Routed::start().await;
            let c = &f.phone.companion;
            let mut overlap = f.saved();
            overlap["lastUnknownDiscard"] = json!(f.condition);
            let mut orphan = overlap.clone();
            orphan["discard"] = Value::Null;
            orphan["draftId"] = Value::Null;
            orphan["revision"] = Value::Null;
            orphan["attachments"] = json!([]);
            let mut creating = overlap.clone();
            creating["create"] = overlap["discard"].clone();
            creating["discard"] = Value::Null;
            let mut extra = creating.clone();
            extra["create"] = Value::Null;
            extra["lastUnknownDiscard"]["request"] = json!("unexpected");
            for damaged in [overlap, orphan, creating, extra] {
                let bytes = serde_json::to_vec(&damaged).unwrap();
                std::fs::write(&f.pending.0, &bytes).unwrap();
                let failure = try_kept(c, f.session).await.unwrap_err();
                assert_eq!(
                    failure["message"],
                    companion_tauri::paired_drafts::NEWER_DRAFT
                );
                assert!(c.call("draft_end", f.press.clone()).is_err());
                assert_eq!(std::fs::read(&f.pending.0).unwrap(), bytes);
            }
            assert_eq!(f.tap.sent(Method::DraftDiscard), 0);
            assert_eq!(f.tap.sent(Method::DraftRead), 0);
            std::fs::write(&f.pending.0, &f.pending.1).unwrap();
            assert_eq!(kept(c, f.session).await["discardPending"], true);
            f.no_effect();
            f.adopted.stop().await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
        async fn an_unknown_revision_needs_a_new_review_after_a_change_of_opening() {
            let f = Routed::start().await;
            let c = &f.phone.companion;
            let mut file = f.saved();
            file["revision"] = Value::Null;
            std::fs::write(&f.pending.0, serde_json::to_vec(&file).unwrap()).unwrap();
            let shown = kept(c, f.session).await;
            f.expire();
            c.call("draft_read", remove_shown(f.session, &shown))
                .unwrap();
            let after = kept(c, f.session).await;
            assert!(after["revision"].is_null());
            assert_eq!(after["discardUnknown"], true);
            let saved = draft_file(&f.phone);
            let opened = c
                .call(
                    "session_open",
                    json!({"sessionId":f.session,"grantId":null,"opening":"after-recovery"}),
                )
                .unwrap();
            assert_eq!(opened["state"], "open");
            let mut press = remove_shown(f.session, &after);
            press["opening"] = json!("after-recovery");
            let refused = c.call("draft_end", press.clone()).unwrap_err();
            assert_eq!(refused["code"], "DRAFT_CONFLICT");
            assert_eq!(draft_file(&f.phone), saved);
            assert_eq!(f.tap.sent(Method::DraftDiscard), 1);
            assert_eq!(f.tap.sent(Method::DraftRead), 1);
            let review = c.call("draft_read", press).unwrap();
            assert_eq!(kept_transfer_order(&review), kept_transfer_order(&f.prior));
            assert_eq!(review["revision"], f.prior["revision"]);
            assert_eq!(f.tap.sent(Method::DraftDiscard), 1);
            f.no_effect();
            let mut clear = remove_shown(f.session, &review);
            clear["opening"] = json!("after-recovery");
            c.call("draft_end", clear)
                .expect("reviewed in the new opening");
            assert_eq!(f.tap.sent(Method::DraftDiscard), 2);
            assert_eq!(kept(c, f.session).await["made"], false);
            assert_eq!(std::fs::read(&f.note.0).unwrap(), f.note.1);
            f.adopted.stop().await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
        async fn the_same_revision_cannot_confirm_a_different_transfer_order() {
            let f = Routed::with_two_files(true).await;
            let c = &f.phone.companion;
            let mut disk = f.saved();
            let files = disk["attachments"].as_array_mut().unwrap();
            assert_eq!(files.len(), 2);
            files.reverse();
            let bytes = serde_json::to_vec(&disk).unwrap();
            std::fs::write(&f.pending.0, &bytes).unwrap();
            let local = kept(c, f.session).await;
            assert_eq!(local["revision"], f.prior["revision"]);
            let mut ids = kept_transfer_order(&f.prior);
            ids.reverse();
            assert_eq!(kept_transfer_order(&local), ids);
            f.expire();
            let press = remove_shown(f.session, &local);
            let refused = c.call("draft_read", press).unwrap_err();
            assert_eq!(refused["code"], "DRAFT_CONFLICT");
            assert_eq!(f.tap.sent(Method::DraftRead), 1);
            assert_eq!(std::fs::read(&f.pending.0).unwrap(), bytes);
            assert_eq!(kept(c, f.session).await["discardPending"], true);
            f.no_effect();
            std::fs::write(&f.pending.0, &f.pending.1).unwrap();
            let review = c.call("draft_read", f.press.clone()).unwrap();
            assert_eq!(kept_transfer_order(&review), kept_transfer_order(&f.prior));
            let restored = kept(c, f.session).await;
            assert_eq!(restored["revision"], f.prior["revision"]);
            assert_eq!(restored["discardPending"], false);
            assert_eq!(restored["discardUnknown"], true);
            f.no_effect();
            f.adopted.stop().await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
        async fn a_review_after_the_bound_restores_only_the_unchanged_draft() {
            let f = Routed::start().await;
            let c = &f.phone.companion;
            let actor = kr_transport::listener::device_principal(&f.paired.device_id);
            let service = f.adopted.host.controller().transfer().service();
            let original = service.draft(&actor, f.id).unwrap();
            let grant = original.attachments[0].read_grant.as_ref().unwrap();
            let pending = c.call("draft_read", f.press.clone()).unwrap_err();
            assert_eq!(pending["code"], "OUTCOME_UNKNOWN");
            assert_eq!(f.tap.sent(Method::DraftRead), 0);
            assert_eq!(draft_file(&f.phone), f.pending);
            assert_eq!(
                draft_actions_in_the_book(&f.paired.session).await,
                0,
                "a lookup occupied the next press"
            );
            f.expire();
            let refused = c.call("draft_end", f.press.clone()).unwrap_err();
            assert_eq!(refused["code"], "OUTCOME_UNKNOWN");
            assert_eq!(f.tap.sent(Method::DraftRead), 0);
            assert_eq!(draft_file(&f.phone), f.pending);
            let blocked = kept(c, f.session).await;
            assert_eq!(blocked["discardPending"], true);
            assert_eq!(blocked["discardUnknown"], false);
            assert!(set_text(c, f.session, "not decided").is_err());
            assert_eq!(f.tap.sent(Method::DraftUpdate), 0);
            let review = c.call("draft_read", f.press.clone()).unwrap();
            assert_eq!(review["revision"], f.prior["revision"]);
            assert_eq!(kept_transfer_order(&review), kept_transfer_order(&f.prior));
            assert_eq!(f.tap.sent(Method::DraftRead), 1);
            assert_eq!(f.tap.sent(Method::DraftDiscard), 3);
            assert_eq!(draft_actions_in_the_book(&f.paired.session).await, 0);
            let mut restored = f.prior.clone();
            restored["discardUnknown"] = json!(true);
            assert_eq!(kept(c, f.session).await, restored);
            let mut disk: Value = serde_json::from_slice(&f.pending.1).unwrap();
            disk["discard"] = Value::Null;
            disk["lastUnknownDiscard"] = json!(f.condition);
            assert_eq!(f.saved(), disk);
            assert_eq!(service.draft(&actor, f.id).unwrap(), original);
            assert_eq!(&service.read_grant(grant.grant_id).unwrap(), grant);
            f.no_effect();
            set_text(c, f.session, "a separate edit").unwrap();
            assert_eq!(kept(c, f.session).await["discardUnknown"], true);
            assert_eq!(f.tap.sent(Method::DraftUpdate), 1);
            f.no_effect();
            f.adopted.stop().await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
        async fn changed_files_require_another_press_without_creating_a_grant() {
            let f = Routed::start().await;
            let c = &f.phone.companion;
            let actor = kr_transport::listener::device_principal(&f.paired.device_id);
            let service = f.adopted.host.controller().transfer().service();
            let before = service.draft(&actor, f.id).unwrap();
            let extra = handed(c);
            let bind: companion_tauri::paired_drafts::Bind =
                serde_json::from_value(page_bind(f.session, &extra)).unwrap();
            let changed = service
                .draft_add_attachment(
                    &actor,
                    &AgentDraftAddAttachmentParams {
                        draft_id: f.id,
                        expected_revision: before.revision,
                        transfer_id: bind.transfer_id,
                        contribution: bind.contribution,
                    },
                    None,
                    None,
                )
                .unwrap()
                .draft;
            assert_eq!(changed.attachments.len(), 2);
            f.expire();
            let review = c
                .call("draft_read", f.press.clone())
                .expect("read the changed list");
            assert_eq!(
                kept_transfer_order(&review),
                changed
                    .attachments
                    .iter()
                    .map(|a| a.handle.transfer_id)
                    .collect::<Vec<_>>()
            );
            let held = kept(c, f.session).await;
            assert_eq!(held["attachments"], f.prior["attachments"]);
            assert!(held["revision"].is_null());
            assert_eq!(held["discardUnknown"], true);
            assert_eq!(held["discardPending"], false);
            assert!(set_text(c, f.session, "cannot confirm changed files").is_err());
            assert!(c.call("draft_end", f.press.clone()).is_err());
            assert_eq!(f.tap.sent(Method::DraftDiscard), 1);
            assert_eq!(f.tap.sent(Method::DraftUpdate), 0);
            assert_eq!(service.draft(&actor, f.id).unwrap(), changed);
            for item in &changed.attachments {
                let grant = item.read_grant.as_ref().unwrap();
                assert_eq!(&service.read_grant(grant.grant_id).unwrap(), grant);
            }
            f.no_effect();
            c.call("draft_end", remove_shown(f.session, &review))
                .expect("a separate Clear");
            let frames = f.tap.discard_frames.lock().unwrap().clone();
            assert_eq!(frames.len(), 2);
            assert_ne!(frames[1].action_id, f.condition.action_id);
            assert_ne!(
                frames[1].action_window_id,
                f.frame.request().action_window_id
            );
            let params: DraftDiscardParams = frames[1].params.to_typed().unwrap();
            assert_eq!(params.expected_revision, Some(changed.revision));
            assert_eq!(
                params.expected_transfer_ids,
                Some(kept_transfer_order(&review))
            );
            assert_eq!(kept(c, f.session).await["made"], false);
            assert_eq!(std::fs::read(&f.note.0).unwrap(), f.note.1);
            f.adopted.stop().await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
        async fn a_lookup_already_held_by_someone_else_cannot_be_settled_or_authorise_a_read() {
            let f = Routed::start().await;
            f.expire();
            assert!(matches!(
                f.paired.session.repeat(&f.frame).await,
                Err(kr_client::ClientError::OutcomeUnknown { .. })
            ));
            assert_eq!(draft_actions_in_the_book(&f.paired.session).await, 1);
            let c = &f.phone.companion;
            assert_eq!(
                c.call("draft_read", f.press.clone()).unwrap_err()["code"],
                "OUTCOME_UNKNOWN"
            );
            assert_eq!(draft_actions_in_the_book(&f.paired.session).await, 1);
            assert_eq!(f.tap.sent(Method::DraftRead), 0);
            assert_eq!(f.tap.sent(Method::DraftDiscard), 1);
            assert_eq!(draft_file(&f.phone), f.pending);
            f.paired.session.settle(f.frame.action_id()).await;
            c.call("draft_read", f.press.clone())
                .expect("the next explicit review");
            assert_eq!(draft_actions_in_the_book(&f.paired.session).await, 0);
            f.no_effect();
            f.adopted.stop().await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
        async fn a_missing_draft_keeps_the_original_unknown_request() {
            let f = Routed::start().await;
            let actor = kr_transport::listener::device_principal(&f.paired.device_id);
            let request: DraftDiscardParams = f.frame.request().params.to_typed().unwrap();
            f.adopted
                .host
                .controller()
                .transfer()
                .service()
                .draft_discard(&actor, &request, None)
                .unwrap();
            f.expire();
            assert!(
                f.phone
                    .companion
                    .call("draft_read", f.press.clone())
                    .is_err()
            );
            assert_eq!(
                f.tap.sent(Method::DraftRead),
                1,
                "the host condition was not checked"
            );
            assert_eq!(draft_file(&f.phone), f.pending);
            assert_eq!(draft_actions_in_the_book(&f.paired.session).await, 0);
            f.no_effect();
            f.adopted.stop().await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
        async fn a_storage_refusal_preserves_an_exact_retry_and_its_note() {
            use std::os::unix::fs::PermissionsExt as _;
            let f = Routed::start().await;
            f.expire();
            let c = &f.phone.companion;
            let directory = folder(&f.phone);
            let mode = std::fs::metadata(&directory).unwrap().permissions();
            std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o500)).unwrap();
            let answer = c.call("draft_read", f.press.clone());
            std::fs::set_permissions(&directory, mode).unwrap();
            assert_eq!(answer.unwrap_err()["code"], "RESOURCE_UNAVAILABLE");
            assert_eq!(f.tap.sent(Method::DraftRead), 1);
            assert_eq!(draft_file(&f.phone), f.pending);
            assert_eq!(draft_actions_in_the_book(&f.paired.session).await, 0);
            f.no_effect();
            c.call("draft_read", f.press.clone())
                .expect("retry after the folder is writable");
            assert_eq!(f.saved()["lastUnknownDiscard"], json!(f.condition));
            f.no_effect();
            f.adopted.stop().await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
        async fn a_replaced_opening_cannot_use_the_held_recovery_answer() {
            let f = Routed::start().await;
            f.expire();
            let c = &f.phone.companion;
            let release = Arc::new(tokio::sync::Notify::new());
            *f.tap.next_review_reply.lock().unwrap() = Some(Arc::clone(&release));
            let call = c.start_call("draft_read", f.press.clone());
            f.tap.until_the_host_answers(1, Method::DraftRead).await;
            assert!(!call.is_finished());
            c.call(
                "session_leave",
                json!({"sessionId":f.session,"opening":"clear-review"}),
            )
            .unwrap();
            release.notify_one();
            let refused = tokio::time::timeout(WATCHDOG, call).await.unwrap().unwrap();
            assert!(refused.is_err());
            assert_eq!(draft_file(&f.phone), f.pending);
            assert_eq!(draft_actions_in_the_book(&f.paired.session).await, 0);
            f.no_effect();
            f.adopted.stop().await;
        }
        #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
        async fn restarting_the_phone_restarts_the_wait_and_preserves_the_warning() {
            let f = Routed::start().await;
            f.expire();
            let (boot, tap) = stop_phone(f.phone, &f.tap, f.paired, f.session);
            let phone = boot();
            let c = &phone.companion;
            support::took_up(c.app.handle()).await;
            connected(c).await;
            let current = paired_of(c).await;
            first_sweep_ended(&current).await;
            clear_screen(c, f.session);
            assert_eq!(tap.sent(Method::DraftDiscard), 0);
            assert_eq!(tap.sent(Method::DraftRead), 0);
            assert_eq!(
                c.call("draft_read", f.press.clone()).unwrap_err()["code"],
                "OUTCOME_UNKNOWN"
            );
            assert_eq!(tap.sent(Method::DraftRead), 0);
            assert_eq!(draft_file(&phone), f.pending);
            let drafts = c.app.state::<companion_tauri::AppState>().paired_drafts();
            drafts.armed_ago_for_test(
                f.frame.action_id(),
                Duration::from_millis(f.frame.window_valid_for_ms() + 31_000),
            );
            c.call("draft_read", f.press.clone()).unwrap();
            assert_eq!(tap.sent(Method::DraftRead), 1);
            assert_eq!(draft_actions_in_the_book(&current.session).await, 0);
            let recovered = kept(c, f.session).await;
            assert_eq!(recovered["discardUnknown"], true);
            assert_eq!(recovered["discardPending"], false);
            let (reopen, again) = stop_phone(phone, &tap, current, f.session);
            let phone = reopen();
            let c = &phone.companion;
            support::took_up(c.app.handle()).await;
            connected(c).await;
            let last = paired_of(c).await;
            first_sweep_ended(&last).await;
            assert_eq!(kept(c, f.session).await, recovered);
            assert_eq!(again.sent(Method::DraftDiscard), 0);
            assert_eq!(again.sent(Method::DraftRead), 0);
            assert_eq!(std::fs::read(&f.note.0).unwrap(), f.note.1);
            f.adopted.stop().await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
        async fn a_queued_clear_cannot_turn_an_old_lookup_into_a_new_discard() {
            use std::future::{Future, poll_fn};
            use std::task::Poll;
            let f = Routed::start().await;
            f.expire();
            let c = &f.phone.companion;
            let state = c.app.state::<companion_tauri::AppState>();
            let drafts = state.paired_drafts();
            let subject = serde_json::from_value(on_session(f.session)).unwrap();
            let visit = companion_tauri::paired_drafts::Visit::enter(
                &state,
                &subject,
                f.session,
                "clear-review",
                None,
            )
            .await
            .unwrap();
            let release = Arc::new(tokio::sync::Notify::new());
            *f.tap.next_review_reply.lock().unwrap() = Some(Arc::clone(&release));
            let owner = c.start_call("draft_read", f.press.clone());
            f.tap.until_the_host_answers(1, Method::DraftRead).await;
            let mut queued =
                Box::pin(drafts.end(&visit, shown_entry(&drafts, &f.paired, f.session)));
            let waited = poll_fn(|cx| Poll::Ready(queued.as_mut().poll(cx))).await;
            release.notify_one();
            assert!(waited.is_pending());
            let answer = tokio::time::timeout(WATCHDOG, owner)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(answer["revision"], f.prior["revision"]);
            assert!(
                tokio::time::timeout(WATCHDOG, queued)
                    .await
                    .unwrap()
                    .is_err()
            );
            assert_eq!(f.tap.sent(Method::DraftDiscard), 1);
            assert_eq!(f.saved()["lastUnknownDiscard"], json!(f.condition));
            f.no_effect();
            f.adopted.stop().await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
        async fn replacement_of_the_saved_entry_with_a_reply_held_preserves_the_new_bytes() {
            let f = Routed::start().await;
            f.expire();
            let c = &f.phone.companion;
            let release = Arc::new(tokio::sync::Notify::new());
            *f.tap.next_review_reply.lock().unwrap() = Some(Arc::clone(&release));
            let call = c.start_call("draft_read", f.press.clone());
            f.tap.until_the_host_answers(1, Method::DraftRead).await;
            let mut later = f.saved();
            later["revision"] = json!("7");
            let bytes = serde_json::to_vec(&later).unwrap();
            std::fs::write(&f.pending.0, &bytes).unwrap();
            release.notify_one();
            let result = tokio::time::timeout(WATCHDOG, call).await.unwrap().unwrap();
            assert!(result.is_err());
            assert_eq!(draft_file(&f.phone).1, bytes);
            assert_eq!(draft_actions_in_the_book(&f.paired.session).await, 0);
            f.no_effect();
            f.adopted.stop().await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
        async fn a_later_refusal_preserves_the_previous_unknown_and_uses_only_the_new_action() {
            let f = Routed::start().await;
            f.expire();
            let c = &f.phone.companion;
            c.call("draft_read", f.press.clone()).unwrap();
            let prior = kept(c, f.session).await;
            let (next, condition) =
                seed(&f.adopted, &f.phone, &f.paired, f.id, f.session, &prior).await;
            assert_ne!(condition.action_id, f.condition.action_id);
            let blocked = kept(c, f.session).await;
            assert_eq!(blocked["discardPending"], true);
            assert_eq!(blocked["discardUnknown"], true);
            let drafts = c.app.state::<companion_tauri::AppState>().paired_drafts();
            drafts.armed_ago_for_test(
                next.action_id(),
                Duration::from_millis(next.window_valid_for_ms() + 31_000),
            );
            let before = draft_file(&f.phone);
            // A local refusal on the issuing session makes no look-up and proves nothing.
            assert_eq!(
                c.call("draft_read", f.press.clone()).unwrap_err()["code"],
                "OUTCOME_UNKNOWN"
            );
            assert_eq!(draft_file(&f.phone), before);
            assert_eq!(f.tap.sent(Method::DraftDiscard), 1);
            assert_eq!(f.tap.sent(Method::DraftRead), 1);
            let actor = kr_transport::listener::device_principal(&f.paired.device_id);
            let service = f.adopted.host.controller().transfer().service();
            let outcome = kr_transfer::RetainedOutcome::Error {
                code: ErrorCode::DraftConflict,
                detail: "a recorded conflict".to_owned(),
            };
            assert_eq!(
                service
                    .record_action(
                        &actor,
                        condition.action_id.get(),
                        "draft.discard",
                        condition.payload_digest,
                        &outcome
                    )
                    .unwrap(),
                None
            );
            f.paired.session.transport().close();
            let held = on_another_connection(c, &f.paired.session).await;
            connected(c).await;
            first_sweep_ended(&held).await;
            c.call("draft_read", f.press.clone())
                .expect("the recorded refusal wins");
            assert_eq!(kept(c, f.session).await, prior);
            assert_eq!(f.saved()["lastUnknownDiscard"], json!(f.condition));
            assert!(f.saved()["discard"].is_null());
            assert_eq!(f.tap.sent(Method::DraftRead), 2);
            assert_eq!(f.tap.sent(Method::DraftDiscard), 2);
            let frames = f.tap.discard_frames.lock().unwrap().clone();
            assert_eq!(frames[0].action_id, f.condition.action_id);
            assert_eq!(frames[1].action_id, condition.action_id);
            assert_eq!(draft_actions_in_the_book(&held.session).await, 0);
            assert_eq!(std::fs::read(&f.note.0).unwrap(), f.note.1);
            f.adopted.stop().await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
        async fn repeated_recovery_keeps_one_inert_identity_and_no_old_frame() {
            let f = Routed::start().await;
            f.expire();
            let c = &f.phone.companion;
            c.call("draft_read", f.press.clone()).unwrap();
            let first = f.saved();
            let prior = kept(c, f.session).await;
            let (frame, condition) =
                seed(&f.adopted, &f.phone, &f.paired, f.id, f.session, &prior).await;
            let drafts = c.app.state::<companion_tauri::AppState>().paired_drafts();
            drafts.armed_ago_for_test(
                frame.action_id(),
                Duration::from_millis(frame.window_valid_for_ms() + 31_000),
            );
            f.paired.session.transport().close();
            let current = on_another_connection(c, &f.paired.session).await;
            connected(c).await;
            first_sweep_ended(&current).await;
            c.call("draft_read", f.press.clone()).unwrap();
            let mut expected = first;
            expected["lastUnknownDiscard"] = json!(condition);
            assert_eq!(f.saved(), expected);
            assert_eq!(
                f.saved()["lastUnknownDiscard"].as_object().unwrap().len(),
                2
            );
            assert!(f.saved()["discard"].is_null());
            assert_eq!(kept(c, f.session).await, prior);
            assert_eq!(draft_actions_in_the_book(&current.session).await, 0);
            assert_eq!(f.tap.sent(Method::DraftDiscard), 2);
            assert_eq!(f.tap.sent(Method::DraftRead), 2);
            assert_eq!(std::fs::read(&f.note.0).unwrap(), f.note.1);
            f.adopted.stop().await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
        async fn a_text_only_change_cannot_restore_editing_from_matching_files() {
            let f = Routed::start().await;
            let c = &f.phone.companion;
            let actor = kr_transport::listener::device_principal(&f.paired.device_id);
            let service = f.adopted.host.controller().transfer().service();
            let before = service.draft(&actor, f.id).unwrap();
            let moved = service
                .draft_update(
                    &actor,
                    &DraftUpdateParams {
                        draft_id: f.id,
                        expected_revision: before.revision,
                        text: "host side".to_owned(),
                    },
                    None,
                )
                .unwrap()
                .draft;
            f.expire();
            let view = c.call("draft_read", f.press.clone()).unwrap();
            assert_eq!(view["revision"], json!(moved.revision));
            assert_eq!(kept_transfer_order(&view), kept_transfer_order(&f.prior));
            let after = kept(c, f.session).await;
            assert!(after["revision"].is_null());
            assert_eq!(after["discardUnknown"], true);
            assert!(set_text(c, f.session, "unconfirmed").is_err());
            assert_eq!(f.tap.sent(Method::DraftUpdate), 0);
            assert_eq!(service.draft(&actor, f.id).unwrap(), moved);
            f.no_effect();
            f.adopted.stop().await;
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
        async fn an_unconfirmed_local_revision_stays_unconfirmed_after_the_owner_read() {
            let f = Routed::start().await;
            let c = &f.phone.companion;
            let mut file = f.saved();
            // A prior explicit review supplied a revision to Clear, not to the saved text.
            file["revision"] = Value::Null;
            std::fs::write(&f.pending.0, serde_json::to_vec(&file).unwrap()).unwrap();
            let shown = kept(c, f.session).await;
            assert!(shown["revision"].is_null());
            f.expire();
            let review = c
                .call("draft_read", remove_shown(f.session, &shown))
                .unwrap();
            assert_eq!(review["revision"], f.prior["revision"]);
            let after = kept(c, f.session).await;
            assert!(after["revision"].is_null());
            assert_eq!(after["discardUnknown"], true);
            assert_eq!(after["discardPending"], false);
            assert!(set_text(c, f.session, "unconfirmed").is_err());
            assert_eq!(f.tap.sent(Method::DraftUpdate), 0);
            f.no_effect();
            f.adopted.stop().await;
        }
    }
}
