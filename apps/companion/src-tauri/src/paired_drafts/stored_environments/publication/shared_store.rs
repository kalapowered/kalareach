#![cfg(test)]

// The applications share the two directories, but no turns, sessions or store objects.
use super::*;
use kr_client::transport::{ControlTransport, TransportFuture};
use kr_protocol::envelope::{ControlFrame, Outcome as Reply, ParamsValue, Response};
use kr_protocol::error::{ProtocolError, RetryCategory};
use kr_protocol::hello::{ActionWindow, ReceiveLimits};
use kr_protocol::ids::{ActionWindowId, BootEpoch, ConnectionId};
use kr_protocol::scalars::DurationMs;
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::mpsc;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(15);

struct Note {
    key: (DraftId, DraftRevision),
    path: PathBuf,
    bytes: Vec<u8>,
}

impl Note {
    fn edit(data: &Path, session: SessionId, before: (DraftId, DraftRevision)) -> Self {
        let path = crate::drafts::drafts_in(data).join(format!("{}.draft", before.0));
        let old = fs::read(&path).unwrap();
        let key = note(data, Some(before), session, "Second window's separate note");
        assert_eq!(key.0, before.0);
        assert_eq!(key.1.get(), before.1.get() + 1);
        let bytes = fs::read(&path).unwrap();
        assert_ne!(bytes, old);
        Self { key, path, bytes }
    }
    fn check(&self, data: &Path, session: SessionId) {
        assert_eq!(fs::read(&self.path).unwrap(), self.bytes);
        original_note(data, self.key, "Second window's separate note");
        assert_eq!(desk(data).read().unwrap().drafts[0].session_id, session);
    }
}

// A channel acknowledgement fixes the order. The first caller cannot receive a
// reply until the second caller has finished its edit.
#[derive(Debug)]
struct Wire {
    id: ConnectionId,
    sent: mpsc::UnboundedSender<Box<MutationRequest>>,
    incoming: tokio::sync::Mutex<mpsc::UnboundedReceiver<ControlFrame>>,
    closed: AtomicBool,
}
impl ControlTransport for Wire {
    fn connection_id(&self) -> ConnectionId {
        self.id
    }
    fn limits(&self) -> ReceiveLimits {
        ReceiveLimits::default()
    }
    fn initial_action_window(&self) -> ActionWindow {
        ActionWindow {
            action_window_id: ActionWindowId::new("window-1").unwrap(),
            connection_id: self.id,
            boot_epoch: BootEpoch::new(1),
            issued_at_ms: TimestampMs::new(1),
            valid_for_ms: DurationMs::new(60_000),
        }
    }
    fn ended_by_this_device(&self) -> Option<kr_client::transport::DeviceEnd> {
        None
    }
    fn claim_receiver(&self) -> kr_client::Result<()> {
        Ok(())
    }
    fn send<'a>(&'a self, frame: &'a ControlFrame) -> TransportFuture<'a, ()> {
        let ControlFrame::Mutation(request) = frame else {
            panic!("unexpected read")
        };
        self.sent.send(request.clone()).unwrap();
        Box::pin(async { Ok(()) })
    }
    fn recv(&self) -> TransportFuture<'_, Option<ControlFrame>> {
        Box::pin(async move { Ok(self.incoming.lock().await.recv().await) })
    }
    fn stream_opener(&self) -> Option<Arc<dyn kr_client::transport::StreamOpener>> {
        None
    }
    fn revoke_streams(&self) {}
    fn host_states_placement_reading(&self) -> bool {
        false
    }
    fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

struct Window {
    app: AppState,
    paired: Paired,
    requests: mpsc::UnboundedReceiver<Box<MutationRequest>>,
    replies: mpsc::UnboundedSender<ControlFrame>,
}
impl Window {
    async fn open(data: &Path, host: &PairedHost, file: &DraftFile) -> Self {
        let app = AppState::new();
        app.paired_drafts()
            .keep_at(crate::open_transfers::kept_in(data));
        app.drafts().keep_at(data.to_owned());
        let (sent, requests) = mpsc::unbounded_channel();
        let (replies, incoming) = mpsc::unbounded_channel();
        let wire = Wire {
            id: ConnectionId::new(kr_ipc::new_uuid()),
            sent,
            incoming: tokio::sync::Mutex::new(incoming),
            closed: AtomicBool::new(false),
        };
        app.connected(Connection::assembled(
            kr_client::Session::start(Arc::new(wire)).unwrap(),
            file.environment_id,
            Standing::Paired {
                device_id: host.device_id,
                rights: vec![],
                host: Box::new(host.clone()),
            },
            None,
            None,
        ));
        let paired = app.paired().await.unwrap();
        assert!(app.paired_drafts().may_publish_for_test(&paired));
        assert!(file.belongs_to(&paired.who()));
        Self {
            app,
            paired,
            requests,
            replies,
        }
    }
    async fn start(
        &mut self,
        file: &DraftFile,
        text: &str,
    ) -> (
        Box<MutationRequest>,
        tokio::task::JoinHandle<Result<Updated>>,
    ) {
        let drafts = self.app.paired_drafts();
        let paired = self.paired.clone();
        let target = file.target.clone();
        let session = file.session_id;
        let shown = confirmation(file);
        let input = text.to_owned();
        let task =
            tokio::spawn(
                async move { drafts.set_text(paired, target, session, input, shown).await },
            );
        let request = timeout(LIMIT, self.requests.recv()).await.unwrap().unwrap();
        assert_eq!(request.method.as_str(), Method::DraftUpdate.as_str());
        assert_eq!(request.target, file.target);
        assert_eq!(
            request.params.to_typed::<DraftUpdateParams>().unwrap(),
            DraftUpdateParams {
                draft_id: file.draft_id.unwrap(),
                expected_revision: file.revision.unwrap(),
                text: text.to_owned()
            }
        );
        (request, task)
    }
    fn answer(&self, request: &MutationRequest, outcome: Reply) {
        self.replies
            .send(ControlFrame::Response(Response {
                request_id: request.request_id,
                outcome,
            }))
            .unwrap();
    }
}

async fn ordinary_text(replaced: bool, eof: bool) {
    let root = tempfile::tempdir().unwrap();
    let data = root.path();
    let (_, file) = example(false);
    let host = host();
    let mut a = Window::open(data, &host, &file).await;
    let mut b = Window::open(data, &host, &file).await;
    let first = a.app.paired_drafts();
    let second = b.app.paired_drafts();
    assert!(!Arc::ptr_eq(&first, &second));
    assert_ne!(
        a.paired.session.transport().connection_id(),
        b.paired.session.transport().connection_id()
    );
    first.write_main(&a.paired, None, &file).unwrap();
    let path = first.path(key_of_file(&file)).unwrap();
    assert_eq!(path, second.path(key_of_file(&file)).unwrap());
    let original = fs::read(&path).unwrap();
    let initial = note(data, None, file.session_id, "Original local note");
    let (request, task) = a.start(&file, "First edit").await;
    assert_eq!(fs::read(&path).unwrap(), original);
    let edited = Note::edit(data, file.session_id, initial);
    let mut expected = file.clone();
    if replaced {
        let record = reply(&file);
        let (next, save) = b.start(&file, &record.text).await;
        assert_ne!(next.action_id, request.action_id);
        expected.keep_latest();
        expected.revision = Some(record.revision);
        b.answer(
            &next,
            Reply::Ok(ParamsValue::from_typed(&DraftUpdateResult { draft: record }).unwrap()),
        );
        let result = timeout(LIMIT, save).await.unwrap().unwrap().unwrap();
        assert_eq!(Some(result.revision), expected.revision);
        assert_eq!(result.text, "host side");
        assert!(b.requests.try_recv().is_err());
        assert_eq!(
            second.entry(&b.paired, file.session_id).unwrap(),
            Some(expected.clone())
        );
    } else {
        expected.revision = None;
    }
    let before_reply = fs::read(&path).unwrap();
    assert_eq!(before_reply != original, replaced);
    assert!(first.may_publish_for_test(&a.paired));
    assert!(!task.is_finished());
    let action_id = request.action_id;
    let verdict = if eof {
        drop(a.replies);
        ClientError::SubmissionUncertain { action_id }
    } else {
        let error = ProtocolError::new(ErrorCode::OutcomeUnknown, "unknown result");
        a.answer(&request, Reply::Error(error.clone()));
        ClientError::OutcomeUnknown { action_id, error }
    };
    let error = timeout(LIMIT, task).await.unwrap().unwrap().unwrap_err();
    assert!(a.requests.try_recv().is_err());
    let pending = a.paired.session.submitted_actions().await;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].action_id, action_id);
    assert_eq!(pending[0].params, request.params);
    let after = fs::read(&path).unwrap();
    if replaced {
        assert_eq!(after, before_reply);
    } else {
        assert_ne!(after, original);
    }
    assert_eq!(after, serde_json::to_vec(&expected).unwrap());
    assert_eq!(
        second.entry(&b.paired, file.session_id).unwrap(),
        Some(expected)
    );
    edited.check(data, file.session_id);
    assert_eq!(
        error.code,
        ErrorCode::OutcomeUnknown,
        "local publication masked an unresolved draft.update"
    );
    assert_eq!(error.retry, RetryCategory::OutcomeUnknown);
    assert_eq!(error, CommandError::from(verdict));
}

#[tokio::test]
async fn unknown_reply_invalidates_only_the_original_revision() {
    ordinary_text(false, false).await;
}
#[tokio::test]
async fn dropped_reply_invalidates_only_the_original_revision() {
    ordinary_text(false, true).await;
}
#[tokio::test]
async fn unknown_reply_after_another_save_stays_unknown() {
    ordinary_text(true, false).await;
}
#[tokio::test]
async fn dropped_reply_after_another_save_stays_unknown() {
    ordinary_text(true, true).await;
}

// The older copy of A has its own grant. Updating only that grant preserves
// both the shown order (B,A) and every field of the displayed attachments.
fn same_view(file: &DraftFile) -> DraftFile {
    let mut other = file.clone();
    other.attachments[0].read_grant.0.as_mut().unwrap().grant_id =
        GrantId::new(Uuid::from_bytes([93; 16]));
    assert!(other.consistent());
    assert_ne!(other, *file);
    let mut old = file.clone();
    let mut new = other.clone();
    old.keep_latest();
    new.keep_latest();
    assert_eq!(old, new);
    other
}

struct Release<'a>(&'a crate::open_transfers::testing::Hold);
impl Drop for Release<'_> {
    fn drop(&mut self) {
        self.0.release();
    }
}

#[tokio::test]
async fn staged_worker_and_late_unlink_compare_even_the_hidden_grant() {
    let (root, state, host, file) = setup();
    let first = state.paired_drafts();
    let a = state.paired().await.unwrap();
    first.write_main(&a, None, &file).unwrap();
    let path = first.path(key_of_file(&file)).unwrap();
    let initial = note(root.path(), None, file.session_id, "Original local note");
    let b = Window::open(root.path(), &host, &file).await;
    let second = b.app.paired_drafts();
    let replacement = same_view(&file);
    let staged = Release(first.staged.get_or_init(Default::default));
    let writer = std::thread::spawn({
        let store = Arc::clone(&first);
        let old = file.clone();
        move || {
            let mut unknown = old.clone();
            unknown.revision = None;
            store.replace_exact(&old, &unknown, || true)
        }
    });
    staged.0.until_passed(1).await;
    let original = fs::read(&path).unwrap();
    second
        .write_main(&b.paired, Some(&file), &replacement)
        .unwrap();
    let saved = fs::read(&path).unwrap();
    assert_ne!(saved, original);
    let edited = Note::edit(root.path(), file.session_id, initial);
    drop(staged);
    assert_eq!(
        writer.join().unwrap().unwrap_err().code,
        ErrorCode::DraftConflict
    );
    assert_eq!(fs::read(&path).unwrap(), saved);
    assert_eq!(
        first.remove_exact(&file, || true).unwrap_err().code,
        ErrorCode::DraftConflict
    );
    assert_eq!(fs::read(&path).unwrap(), saved);
    assert_eq!(
        first.entry(&a, file.session_id).unwrap(),
        Some(replacement.clone())
    );
    assert_eq!(fs::read_dir(first.root().unwrap()).unwrap().count(), 1);
    edited.check(root.path(), file.session_id);
    first.replace_exact(&replacement, &file, || true).unwrap();
    assert_eq!(fs::read(&path).unwrap(), original);
    first.remove_exact(&file, || true).unwrap();
    assert!(!path.try_exists().unwrap());
    edited.check(root.path(), file.session_id);
}

const PROBE: &str = "KR_DRAFT_8618_CHILD";
const CASE: &str = "paired_drafts::stored_environments::publication::shared_store::another_process_observes_the_lock_only_at_publication";

fn probe(data: &Path, busy: bool) {
    use std::os::unix::fs::MetadataExt as _;
    let lock = fs::metadata(data.join("paired-drafts.lock")).unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            CASE,
            "--test-threads=1",
            "--nocapture",
            "--color",
            "never",
        ])
        .env(PROBE, "read")
        .current_dir(data)
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        output.status.success(),
        "{stdout} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("1 passed; 0 failed; 0 ignored"), "{stdout}");
    let expected = format!("peer {} {} {busy}", lock.dev(), lock.ino());
    assert!(
        stdout.lines().any(|line| line == expected),
        "{stdout} expected {expected}"
    );
}

#[tokio::test]
async fn another_process_observes_the_lock_only_at_publication() {
    use std::os::unix::fs::MetadataExt as _;
    if std::env::var_os(PROBE).is_some() {
        let handle = fs::File::open("paired-drafts.lock").unwrap();
        let lock = handle.metadata().unwrap();
        let busy = match kr_flush::lock::try_exclusive(&handle) {
            Ok(()) => {
                kr_flush::lock::release(&handle).unwrap();
                false
            }
            Err(fs::TryLockError::WouldBlock) => true,
            Err(error) => panic!("{error:?}"),
        };
        println!("\npeer {} {} {busy}", lock.dev(), lock.ino());
    } else {
        let (root, state, _host, file) = setup();
        let store = state.paired_drafts();
        let paired = state.paired().await.unwrap();
        store.write_main(&paired, None, &file).unwrap();
        let path = store.path(key_of_file(&file)).unwrap();
        let lock_path = root.path().join("paired-drafts.lock");
        let lock = fs::File::open(&lock_path).unwrap();
        let initial = lock.metadata().unwrap().ino();
        let before = fs::read(&path).unwrap();
        let after = same_view(&file);
        let staged = Release(store.staged.get_or_init(Default::default));
        let allowed = Release(store.permitted.get_or_init(Default::default));
        let worker = std::thread::spawn({
            let drafts = Arc::clone(&store);
            let next = after.clone();
            move || drafts.replace_exact(&file, &next, || true)
        });
        staged.0.until_passed(1).await;
        probe(root.path(), false);
        drop(staged);
        allowed.0.until_passed(1).await;
        assert_eq!(fs::read(&path).unwrap(), before);
        probe(root.path(), true);
        drop(allowed);
        worker.join().unwrap().unwrap();
        assert_eq!(
            fs::read(&path).unwrap(),
            serde_json::to_vec(&after).unwrap()
        );
        assert_eq!(fs::metadata(&lock_path).unwrap().ino(), initial);
        probe(root.path(), false);
    }
}

mod same_revision;
mod unknown_edit;
