//! Forget while a draft is open. Both visits use the same pairing record and
//! directory. Only the installed link and the session object change.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use companion_tauri::AppState;
use companion_tauri::commands::Settled;
use companion_tauri::connection::{Attempt, Connection, Standing, keep};
use companion_tauri::contact::Target;
use companion_tauri::open_transfers::{Paired, kept_in, testing};
use companion_tauri::paired_drafts::{Drafts, ShownDraft};
use companion_tauri::state::Started;
use kr_client::Session;
use kr_client::pairing::checkpoint::PairingId;
use kr_client::pairing::paired::PairedHost;
use kr_client::transport::{ControlTransport, TransportFuture};
use kr_crypto::keys::DeviceKeys;
use kr_protocol::envelope::{ActionTarget, ControlFrame, Outcome, ParamsValue, Response};
use kr_protocol::error::ErrorCode;
use kr_protocol::hello::{ActionWindow, ReceiveLimits};
use kr_protocol::ids::{
    ActionWindowId, BootEpoch, ConnectionId, DeviceId, DeviceKeyRevision, DraftId, DraftRevision,
    EnvironmentId, GrantId, RequestId, SessionEpoch, SessionId,
};
use kr_protocol::method::Method;
use kr_protocol::pairing::NetworkConfig;
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{DurationMs, Nullable, TimestampMs};
use kr_protocol::session::SessionListResult;
use kr_protocol::transfer::{DraftDiscardParams, DraftRecord, DraftState, DraftUpdateResult};
use serde_json::json;
use tauri::Manager as _;
use tokio::sync::{Mutex, mpsc};
use tokio::time::timeout;

use super::support::{Phone, WATCHDOG, hostless_phone};

// No socket or daemon. Answer the supervisor's list and let the test decide
// when a draft update or discard comes back.
#[derive(Debug)]
struct Replies {
    pending: std::sync::Mutex<Option<(Method, tokio::sync::oneshot::Sender<RequestId>)>>,
    id: ConnectionId,
    frames: mpsc::UnboundedSender<ControlFrame>,
    incoming: Mutex<mpsc::UnboundedReceiver<ControlFrame>>,
    updates: mpsc::UnboundedSender<RequestId>,
    discards: mpsc::UnboundedSender<(RequestId, DraftDiscardParams)>,
    closed: AtomicBool,
}

type Channels = (
    Arc<Replies>,
    mpsc::UnboundedReceiver<RequestId>,
    mpsc::UnboundedReceiver<(RequestId, DraftDiscardParams)>,
);

impl Replies {
    fn channels() -> Channels {
        let (frames, incoming) = mpsc::unbounded_channel();
        let (updates, received) = mpsc::unbounded_channel();
        let (discards, discards_rx) = mpsc::unbounded_channel();
        let replies = Arc::new(Replies {
            pending: std::sync::Mutex::new(None),
            id: ConnectionId::new(kr_ipc::new_uuid()),
            frames,
            incoming: Mutex::new(incoming),
            updates,
            discards,
            closed: AtomicBool::new(false),
        });

        (replies, received, discards_rx)
    }

    fn refuse(&self, request_id: RequestId, code: ErrorCode, words: &str) {
        self.frames
            .send(ControlFrame::Response(Response {
                request_id,
                outcome: Outcome::Error(kr_protocol::error::ProtocolError::new(code, words)),
            }))
            .unwrap();
    }

    fn answer(&self, request_id: RequestId, value: ParamsValue) {
        self.frames
            .send(ControlFrame::Response(Response {
                request_id,
                outcome: Outcome::Ok(value),
            }))
            .unwrap();
    }
}

impl ControlTransport for Replies {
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

    fn send<'a>(&'a self, frame: &'a ControlFrame) -> TransportFuture<'a, ()> {
        match frame {
            ControlFrame::Request(read) => {
                assert_eq!(read.method.as_str(), Method::SessionList.as_str());
                let list = SessionListResult { sessions: vec![] };
                self.answer(read.request_id, ParamsValue::from_typed(&list).unwrap());
            }
            ControlFrame::Mutation(write)
                if write.method.as_str() == Method::DraftDiscard.as_str() =>
            {
                self.discards
                    .send((write.request_id, write.params.to_typed().unwrap()))
                    .unwrap();
            }
            ControlFrame::Mutation(write) => {
                if let Some((expected, tx)) = self.pending.lock().unwrap().take() {
                    assert_eq!(write.method.as_str(), expected.as_str());
                    tx.send(write.request_id).unwrap();
                } else {
                    assert_eq!(write.method.as_str(), Method::DraftUpdate.as_str());
                    self.updates.send(write.request_id).unwrap();
                }
            }
            _ => panic!("unexpected frame"),
        }
        Box::pin(async { Ok(()) })
    }

    fn claim_receiver(&self) -> kr_client::Result<()> {
        Ok(())
    }

    fn recv(&self) -> TransportFuture<'_, Option<ControlFrame>> {
        Box::pin(async move { Ok(self.incoming.lock().await.recv().await) })
    }

    fn stream_opener(&self) -> Option<Arc<dyn kr_client::transport::StreamOpener>> {
        None
    }

    fn revoke_streams(&self) {}

    fn supports_draft_clear(&self) -> bool {
        true
    }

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

struct Visit {
    paired: Paired,
    sweep: Arc<testing::Gate>,
    replies: Arc<Replies>,
    updates: mpsc::UnboundedReceiver<RequestId>,
    discards: mpsc::UnboundedReceiver<(RequestId, DraftDiscardParams)>,
}

impl Visit {
    async fn finish_sweep(&self) {
        self.sweep.release();
        let ended = testing::until_swept(self.paired.device_id.get(), self.paired.link);
        assert!(!timeout(WATCHDOG, ended).await.expect("sweep ended"));
    }
}

impl Drop for Visit {
    fn drop(&mut self) {
        self.sweep.release();
        self.paired.session.close();
    }
}

struct Scene {
    phone: Phone,
    host: PairedHost,
    session: SessionId,
    target: ActionTarget,
    drafts: Arc<Drafts>,
}

impl Scene {
    async fn new() -> Self {
        let phone = hostless_phone();
        // Only keep() below supplies a connection. Stop automatic take-up
        // before the first synthetic record exists.
        super::ended(&phone.companion).await;
        let drafts = phone.companion.app.state::<AppState>().paired_drafts();
        let keys = DeviceKeys::generate().unwrap().public_keys();
        let host = PairedHost {
            host_device_id: DeviceId::new(kr_ipc::new_uuid()),
            host_key_revision: DeviceKeyRevision::new(1),
            host_endpoint_id: keys.transport,
            host_keys: keys,
            network_config: NetworkConfig::empty(),
            device_id: DeviceId::new(kr_ipc::new_uuid()),
            grant_id: GrantId::new(kr_ipc::new_uuid()),
            proposed_grant: super::proposal(&[ActionRight::SessionView]),
            name: None,
            paired_at_ms: 1_000,
            device_key_revision: DeviceKeyRevision::new(1),
        };
        let session = SessionId::new(kr_ipc::new_uuid());
        let target = ActionTarget {
            session_id: Nullable::some(session),
            session_epoch: Nullable::some(SessionEpoch::V1),
            ..ActionTarget::environment(EnvironmentId::new(kr_ipc::new_uuid()))
        };
        Self {
            phone,
            host,
            session,
            target,
            drafts,
        }
    }

    fn connection(&self, replies: &Arc<Replies>) -> Connection {
        let host = &self.host;
        Connection::assembled(
            Session::start(replies.clone()).unwrap(),
            self.target.environment_id,
            Standing::Paired {
                device_id: host.device_id,
                rights: vec![ActionRight::SessionView],
                host: Box::new(host.clone()),
            },
            None,
            None,
        )
    }

    async fn reach(&self) -> Visit {
        let (replies, received, discards) = Replies::channels();
        let host = &self.host;
        let device = self.phone.companion.device();
        device.pairing().hosts.record(host.clone()).unwrap();
        let connection = self.connection(&replies);
        let session = connection.session();
        let sweep = testing::hold_awaited(host.device_id.get(), testing::Awaited::Sweeping);
        let app = self.phone.companion.app.handle().clone();
        let state = self.phone.companion.app.state::<AppState>();
        state
            .choose_host("draft test", || {
                device.use_host(host)?;
                Ok(Started {
                    target: Target::Paired {
                        id: PairingId::of(host),
                        reference: companion_tauri::device::hosts::reference_of(host),
                        name: "Studio".into(),
                    },
                    spawn: Box::new(move |choice| {
                        let mut offered = Some(connection);
                        tauri::async_runtime::spawn(keep(app, choice, None, move || {
                            std::future::ready(
                                offered.take().map_or(Attempt::Nothing, Attempt::Reached),
                            )
                        }))
                    }),
                })
            })
            .unwrap();
        sweep.until_arrived(1).await;
        // paired_snapshot() would register a writer itself. Read the slot
        // without changing what the supervisor registered.
        let (link, installed) = state.contact_owner().installed().unwrap();
        assert!(Arc::ptr_eq(&installed.session(), &session));
        assert_eq!(
            device.paired_as(host.host_device_id).unwrap(),
            Some(host.device_id)
        );
        let paired = Paired {
            device_id: host.device_id,
            environment_id: self.target.environment_id,
            account: None,
            session,
            link,
        };
        assert!(self.drafts.may_publish_for_test(&paired));
        Visit {
            paired,
            sweep,
            replies,
            updates: received,
            discards,
        }
    }

    async fn forget(&self, visit: &Visit) {
        let reference = companion_tauri::device::hosts::reference_of(&self.host);
        self.phone
            .companion
            .call_within("hosts_forget", json!({ "reference": reference }), WATCHDOG)
            .await
            .expect("Forget must not wait for the draft turn");
        assert!(super::listed_by(&self.phone.companion).is_empty());
        assert!(!self.drafts.may_publish_for_test(&visit.paired));
    }

    fn seed(&self, paired: &Paired, id: DraftId, revision: Option<DraftRevision>) {
        self.drafts
            .keep_for_test(paired, self.session, &self.target, Some(id), revision);
        let view = self.drafts.kept(paired, self.session).unwrap();
        assert_eq!(view.draft_id, Some(id));
        assert_eq!(view.revision, revision);
    }

    fn only_file(&self) -> PathBuf {
        let mut files = std::fs::read_dir(kept_in(self.phone.data.path()))
            .unwrap()
            .map(|item| item.unwrap().path())
            .filter(|p| p.extension().is_some_and(|ext| ext == "draft"));
        let path = files.next().unwrap();
        assert!(files.next().is_none());
        path
    }
}

fn shown(id: DraftId) -> ShownDraft {
    serde_json::from_value(json!({
        "draftId": id, "revision": DraftRevision::new(1), "transferIds": []
    }))
    .unwrap()
}

fn applied() -> Settled {
    Settled {
        receipt: None,
        value: Some(json!({})),
        action_id: None,
        answer_lost: false,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_send_reply_keeps_the_new_draft_when_the_computer_returns() {
    let scene = Scene::new().await;
    let old = scene.reach().await;
    old.finish_sweep().await;
    let first = DraftId::new(kr_ipc::new_uuid());
    let second = DraftId::new(kr_ipc::new_uuid());
    assert_ne!(first, second);
    let revision = Some(DraftRevision::new(1));
    scene.seed(&old.paired, first, revision);
    let path = scene.only_file();
    let who = old.paired.who();
    let press = shown(first);
    let mut replacement = None;
    // This future is polled only after send_shown accepts the original entry.
    let sent = scene.drafts.send_shown(&who, scene.session, &press, async {
        scene.forget(&old).await;
        assert!(!path.try_exists().unwrap());
        let fresh = scene.reach().await;
        fresh.finish_sweep().await;
        assert!(fresh.paired.link > old.paired.link);
        assert!(!scene.drafts.may_publish_for_test(&old.paired));
        // Model a record left by a different process, outside this turn.
        scene.seed(&fresh.paired, second, revision);
        assert_eq!(scene.only_file(), path);
        replacement = Some((fresh, std::fs::read(&path).unwrap()));
        Ok(applied())
    });
    assert!(
        timeout(super::TAKEN_WITHIN, sent)
            .await
            .unwrap()
            .unwrap()
            .value
            .is_some()
    );
    let (fresh, bytes) = replacement.unwrap();
    assert!(
        path.try_exists().unwrap(),
        "late send deleted the replacement"
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    let current = scene.drafts.kept(&fresh.paired, scene.session).unwrap();
    assert_eq!(current.draft_id, Some(second));
    assert_eq!(current.revision, revision);
    // The identical local success still removes the draft it actually names.
    scene
        .drafts
        .send_shown(&fresh.paired.who(), scene.session, &shown(second), async {
            Ok(applied())
        })
        .await
        .unwrap();
    assert!(!path.try_exists().unwrap());
    scene.forget(&fresh).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_save_and_the_old_sweep_leave_new_drafts_alone_after_forget() {
    let scene = Scene::new().await;
    let mut old = scene.reach().await;
    let first = DraftId::new(kr_ipc::new_uuid());
    scene.seed(&old.paired, first, Some(DraftRevision::new(1)));
    let path = scene.only_file();
    let mut saving = Box::pin(scene.drafts.set_text(
        old.paired.clone(),
        scene.target.clone(),
        scene.session,
        "late edit".into(),
        shown(first),
    ));
    let request = timeout(super::TAKEN_WITHIN, async {
        tokio::select! {
            request = old.updates.recv() => request.expect("draft update"),
            _ = &mut saving => panic!("the save finished before the reply"),
        }
    })
    .await
    .unwrap();
    scene.forget(&old).await;
    assert!(!path.try_exists().unwrap());

    // Both supervisors have read the list. Each awaits its own gate even
    // though the pairing record again names the same device.
    let fresh = scene.reach().await;
    assert!(fresh.paired.link > old.paired.link);
    assert!(!scene.drafts.may_publish_for_test(&old.paired));
    let second = DraftId::new(kr_ipc::new_uuid());
    scene.seed(&fresh.paired, second, None);
    assert_eq!(scene.only_file(), path);
    let kept = std::fs::read(&path).unwrap();
    let other = Paired {
        device_id: DeviceId::new(kr_ipc::new_uuid()),
        ..fresh.paired.clone()
    };
    let foreign = DraftId::new(kr_ipc::new_uuid());
    assert_ne!(other.device_id, fresh.paired.device_id);
    scene.seed(&other, foreign, None);
    let result = DraftUpdateResult {
        draft: DraftRecord {
            draft_id: first,
            revision: DraftRevision::new(2),
            environment_id: scene.target.environment_id,
            device_id: Nullable::some(old.paired.device_id),
            session_id: Nullable::some(scene.session),
            application_instance_id: Nullable::null(),
            state: DraftState::Open,
            text: "late edit".into(),
            attachments: Vec::new(),
            created_at_ms: TimestampMs::new(1),
            updated_at_ms: TimestampMs::new(2),
        },
    };
    old.replies
        .answer(request, ParamsValue::from_typed(&result).unwrap());
    let refused = timeout(WATCHDOG, saving).await.unwrap().unwrap_err();
    assert_eq!(refused.code, ErrorCode::PermissionDenied);
    assert_eq!(
        refused.message,
        "This connection can no longer save drafts for this pairing."
    );
    assert_eq!(std::fs::read(&path).unwrap(), kept);
    assert!(scene.drafts.may_publish_for_test(&fresh.paired));
    old.finish_sweep().await;
    assert!(
        scene.drafts.kept(&other, scene.session).unwrap().made,
        "the old sweep removed a new record"
    );
    assert_eq!(
        scene.drafts.kept(&other, scene.session).unwrap().draft_id,
        Some(foreign)
    );
    assert_eq!(std::fs::read(&path).unwrap(), kept);
    fresh.finish_sweep().await;
    assert!(!scene.drafts.kept(&other, scene.session).unwrap().made);
    assert_eq!(scene.only_file(), path);
    assert_eq!(std::fs::read(&path).unwrap(), kept);
    assert_eq!(
        scene
            .drafts
            .kept(&fresh.paired, scene.session)
            .unwrap()
            .draft_id,
        Some(second)
    );
    scene.forget(&fresh).await;
    assert!(!path.try_exists().unwrap());
}

// The other application has a separate store and turn map, but the same
// directory. It writes its own note and a confirmed paired draft.
struct OtherApp {
    state: AppState,
    path: PathBuf,
    bytes: Vec<u8>,
}

impl OtherApp {
    fn open(scene: &Scene) -> Self {
        use companion_tauri::drafts::{SaveParams, drafts_in};
        let state = AppState::new();
        let data = scene.phone.data.path();
        state.drafts().keep_at(data.to_owned());
        state.paired_drafts().keep_at(kept_in(data));
        assert!(!Arc::ptr_eq(&state.paired_drafts(), &scene.drafts));
        let note = state
            .drafts()
            .save(
                SaveParams {
                    id: None,
                    expected_revision: None,
                    session_id: scene.session,
                    application_instance_id: None,
                    agent_binding_revision: None,
                    state: DraftState::Open,
                    text: "Keep this note".into(),
                    attachments: Vec::new(),
                },
                TimestampMs::new(1000),
            )
            .unwrap()
            .draft;
        let path = drafts_in(data).join(format!("{}.draft", note.id.0));
        let bytes = std::fs::read(&path).unwrap();
        Self { state, path, bytes }
    }

    fn note_stays(&self, scene: &Scene) {
        assert_eq!(std::fs::read(&self.path).unwrap(), self.bytes);
        let notes = scene
            .phone
            .companion
            .app
            .state::<AppState>()
            .drafts()
            .read()
            .unwrap();
        assert_eq!(notes.drafts.len(), 1);
        assert_eq!(notes.drafts[0].text, "Keep this note");
        assert_eq!(notes.drafts[0].session_id, scene.session);
        assert!(notes.pending_removals.is_empty());
    }

    async fn save(&self, scene: &Scene, visit: &Visit, draft: DraftId) -> Vec<u8> {
        let (replies, mut updates, _discards) = Replies::channels();
        self.state.connected(scene.connection(&replies));
        let paired = self.state.paired().await.unwrap();
        assert_ne!(
            paired.session.transport().connection_id(),
            visit.paired.session.transport().connection_id()
        );
        assert_eq!(paired.device_id, visit.paired.device_id);
        let store = self.state.paired_drafts();
        store.keep_for_test(
            &paired,
            scene.session,
            &scene.target,
            Some(draft),
            Some(DraftRevision::new(1)),
        );
        let mut save = Box::pin(store.set_text(
            paired.clone(),
            scene.target.clone(),
            scene.session,
            "New text".into(),
            shown(draft),
        ));
        let request = timeout(WATCHDOG, async {
            tokio::select! {
                id = updates.recv() => id.unwrap(),
                _ = &mut save => panic!("the new save returned before the answer"),
            }
        })
        .await
        .unwrap();
        let answer = DraftUpdateResult {
            draft: DraftRecord {
                draft_id: draft,
                revision: DraftRevision::new(2),
                environment_id: paired.environment_id,
                device_id: Nullable::some(paired.device_id),
                session_id: Nullable::some(scene.session),
                application_instance_id: Nullable::null(),
                state: DraftState::Open,
                text: "New text".into(),
                attachments: vec![],
                created_at_ms: TimestampMs::new(1),
                updated_at_ms: TimestampMs::new(2),
            },
        };
        replies.answer(request, ParamsValue::from_typed(&answer).unwrap());
        let saved = timeout(WATCHDOG, save).await.unwrap().unwrap();
        assert_eq!(saved.revision, DraftRevision::new(2));
        let read = scene.drafts.kept(&visit.paired, scene.session).unwrap();
        assert_eq!(read.draft_id, Some(draft));
        assert_eq!(read.revision, Some(saved.revision));
        self.note_stays(scene);
        std::fs::read(scene.only_file()).unwrap()
    }
}

impl Visit {
    async fn start_discard(&mut self, scene: &Scene, draft: DraftId) -> RequestId {
        scene.seed(&self.paired, draft, Some(DraftRevision::new(1)));
        let path = scene.only_file();
        let original = std::fs::read(&path).unwrap();
        self.sweep.release();
        let (request, params) = timeout(WATCHDOG, self.discards.recv())
            .await
            .expect("the sweep asked to discard")
            .unwrap();
        assert_eq!(params.draft_id, draft);
        assert_eq!(params.expected_revision, Some(DraftRevision::new(1)));
        assert_eq!(params.expected_transfer_ids, Some(vec![]));
        assert_ne!(std::fs::read(&path).unwrap(), original);
        request
    }

    fn discarded(&self, request: RequestId, draft_id: DraftId) {
        let answer = kr_protocol::transfer::DraftDiscardResult { draft_id };
        self.replies
            .answer(request, ParamsValue::from_typed(&answer).unwrap());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sweep_answer_after_forget_preserves_the_other_apps_draft() {
    let scene = Scene::new().await;
    let second = OtherApp::open(&scene);
    let mut old = scene.reach().await;
    let initial = DraftId::new(kr_ipc::new_uuid());
    let request = old.start_discard(&scene, initial).await;
    let path = scene.only_file();
    scene.forget(&old).await;
    assert!(!path.try_exists().unwrap());
    second.note_stays(&scene);

    let fresh = scene.reach().await;
    fresh.finish_sweep().await;
    assert!(fresh.paired.link > old.paired.link);
    let new_id = DraftId::new(kr_ipc::new_uuid());
    let bytes = second.save(&scene, &fresh, new_id).await;
    assert_eq!(scene.only_file(), path);
    old.discarded(request, initial);
    old.finish_sweep().await;
    assert!(
        path.try_exists().unwrap(),
        "late discard deleted the replacement"
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(
        scene
            .drafts
            .kept(&fresh.paired, scene.session)
            .unwrap()
            .draft_id,
        Some(new_id)
    );
    scene.forget(&fresh).await;
    assert!(!path.try_exists().unwrap());
    second.note_stays(&scene);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sweep_conflict_preserves_the_revision_saved_by_another_app() {
    let scene = Scene::new().await;
    let mut visit = scene.reach().await;
    let second = OtherApp::open(&scene);
    let draft = DraftId::new(kr_ipc::new_uuid());
    let request = visit.start_discard(&scene, draft).await;
    let bytes = second.save(&scene, &visit, draft).await;
    // This link can still publish. Only the comparison after the answer
    // protects the new revision from the write that clears the pending action.
    assert!(scene.drafts.may_publish_for_test(&visit.paired));
    visit
        .replies
        .refuse(request, ErrorCode::DraftConflict, "draft changed");
    visit.finish_sweep().await;
    let current = scene.drafts.kept(&visit.paired, scene.session).unwrap();
    assert_eq!(
        current.revision,
        Some(DraftRevision::new(2)),
        "late conflict rewrote the replacement"
    );
    assert_eq!(std::fs::read(scene.only_file()).unwrap(), bytes);
    scene.forget(&visit).await;
    second.note_stays(&scene);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sweep_removes_the_unchanged_draft_it_finished() {
    let scene = Scene::new().await;
    let mut visit = scene.reach().await;
    let draft = DraftId::new(kr_ipc::new_uuid());
    let request = visit.start_discard(&scene, draft).await;
    let path = scene.only_file();
    visit.discarded(request, draft);
    visit.finish_sweep().await;
    assert!(
        !path.try_exists().unwrap(),
        "the completed empty draft remained"
    );
    assert!(scene.drafts.may_publish_for_test(&visit.paired));
    scene.forget(&visit).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uncertain_forget_cleans_only_after_the_list_confirms_absence() {
    for absent in [false, true] {
        let scene = Scene::new().await;
        let visit = scene.reach().await;
        visit.finish_sweep().await;
        let second = OtherApp::open(&scene);
        let bytes = second
            .save(&scene, &visit, DraftId::new(kr_ipc::new_uuid()))
            .await;
        let path = scene.only_file();
        let device = scene.phone.companion.device();
        let hosts = &device.pairing().hosts;
        let write = (!absent).then(|| hosts.fail_hosts_write());
        let flush = absent.then(|| hosts.fail_hosts_flush());
        let reread = hosts.fail_the_read_after_a_failed_write();
        let reference = companion_tauri::device::hosts::reference_of(&scene.host);
        let told = scene
            .phone
            .companion
            .call_within("hosts_forget", json!({"reference":reference}), WATCHDOG)
            .await
            .unwrap_err();
        drop((reread, flush, write));
        assert!(!scene.drafts.may_publish_for_test(&visit.paired));
        assert_eq!(super::listed_by(&scene.phone.companion).is_empty(), absent);
        let message = told["message"].as_str().unwrap();
        if absent {
            assert!(message.contains("may come back after a restart"));
            assert!(
                !path.try_exists().unwrap(),
                "settled absence left the paired draft"
            );
        } else {
            assert!(message.contains("did not finish forgetting"));
            assert!(
                path.try_exists().unwrap(),
                "an uncertain removal erased a listed draft"
            );
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
        second.note_stays(&scene);
    }
}

// Independent app instance with the same local store. The old request names
// a different draft. Its absence says nothing about the replacement.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_missing_draft_reply_after_forget_must_not_delete_another_apps_save() {
    let scene = Scene::new().await;
    let mut old = scene.reach().await;
    old.finish_sweep().await;
    let first = DraftId::new(kr_ipc::new_uuid());
    scene.seed(&old.paired, first, Some(DraftRevision::new(1)));
    let path = scene.only_file();
    let mut save = Box::pin(scene.drafts.set_text(
        old.paired.clone(),
        scene.target.clone(),
        scene.session,
        "Old edit".into(),
        shown(first),
    ));
    let request = timeout(WATCHDOG, async {
        tokio::select! {
            id = old.updates.recv() => id.expect("the old draft update"),
            _ = &mut save => panic!("the old save completed before the reply"),
        }
    })
    .await
    .unwrap();
    scene.forget(&old).await;
    assert!(!path.try_exists().unwrap());
    let current = scene.reach().await;
    current.finish_sweep().await;
    assert!(!scene.drafts.may_publish_for_test(&old.paired));
    let second = OtherApp::open(&scene);
    let replacement = DraftId::new(kr_ipc::new_uuid());
    assert_ne!(replacement, first);
    let bytes = second.save(&scene, &current, replacement).await;
    assert_eq!(scene.only_file(), path);
    old.replies.refuse(
        request,
        ErrorCode::InvalidArgument,
        "no draft for the old edit",
    );
    let refusal = timeout(WATCHDOG, save).await.unwrap().unwrap_err();
    assert_eq!(refusal.code, ErrorCode::PermissionDenied);
    assert!(refusal.message.contains("gone on the host"));
    second.note_stays(&scene);
    assert!(scene.drafts.may_publish_for_test(&current.paired));
    assert!(
        path.try_exists().unwrap(),
        "late missing-draft reply deleted the other application's saved record"
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    scene.forget(&current).await;
}

#[derive(Clone, Copy)]
enum Edit {
    Text,
    Bind,
    Create,
}

#[derive(Clone, Copy)]
enum WhilePending {
    Unchanged,
    OtherApp,
    Returned,
}

async fn missing_reply(edit: Edit, during: WhilePending) {
    use companion_tauri::paired_drafts::Bind;
    use kr_protocol::ids::TransferId;
    use kr_protocol::scalars::U64;
    use kr_protocol::transfer::{AttachmentContribution, InsertionMethod};
    let scene = Scene::new().await;
    let old = scene.reach().await;
    old.finish_sweep().await;
    let first = DraftId::new(kr_ipc::new_uuid());
    if !matches!(edit, Edit::Create) {
        scene.seed(&old.paired, first, Some(DraftRevision::new(1)));
    }
    let expected = match edit {
        Edit::Text => Method::DraftUpdate,
        Edit::Bind => Method::AgentDraftAddAttachment,
        Edit::Create => Method::DraftCreate,
    };
    let (tx, rx) = tokio::sync::oneshot::channel();
    *old.replies.pending.lock().unwrap() = Some((expected, tx));
    let mut call = Box::pin(async {
        if matches!(edit, Edit::Text) {
            scene
                .drafts
                .set_text(
                    old.paired.clone(),
                    scene.target.clone(),
                    scene.session,
                    "Previous text".into(),
                    shown(first),
                )
                .await
                .map(|_| ())
        } else {
            let bind = Bind {
                session_id: scene.session,
                text: "Draft text".into(),
                transfer_id: TransferId::new(kr_ipc::new_uuid()),
                contribution: AttachmentContribution {
                    operation_id: "attach".into(),
                    accepted_media_types: vec!["application/octet-stream".into()],
                    max_byte_len: U64::new(1 << 20),
                    max_count: U64::new(4),
                    insertion_method: InsertionMethod::ManualTerminalWorkflow,
                    external_destination: Nullable::null(),
                    model_media_capability: false,
                },
            };
            scene
                .drafts
                .bind(old.paired.clone(), scene.target.clone(), bind)
                .await
                .map(|_| ())
        }
    });
    let id = timeout(WATCHDOG, async {
        tokio::select! {
            request = rx => request.expect("the original operation reached the host"),
            _ = &mut call => panic!("unexpected completion before the answer"),
        }
    })
    .await
    .unwrap();
    let path = scene.only_file();
    let pending = std::fs::read(&path).unwrap();
    let returned = if matches!(during, WhilePending::Returned) {
        scene.forget(&old).await;
        assert!(!path.try_exists().unwrap());
        let next = scene.reach().await;
        next.finish_sweep().await;
        assert!(next.paired.link > old.paired.link);
        Some(next)
    } else {
        None
    };
    let current = returned.as_ref().unwrap_or(&old);
    let other = OtherApp::open(&scene);
    let replacement = if matches!(during, WhilePending::Unchanged) {
        None
    } else {
        let next = DraftId::new(kr_ipc::new_uuid());
        let bytes = other.save(&scene, current, next).await;
        assert_eq!(scene.only_file(), path);
        assert_ne!(bytes, pending);
        Some((next, bytes))
    };
    assert_eq!(
        scene.drafts.may_publish_for_test(&old.paired),
        returned.is_none()
    );
    let reason = if matches!(edit, Edit::Create) {
        "no session for that draft"
    } else {
        "no draft for this session"
    };
    old.replies.refuse(id, ErrorCode::InvalidArgument, reason);
    let error = timeout(WATCHDOG, call).await.unwrap().unwrap_err();
    assert_eq!(error.code, ErrorCode::PermissionDenied);
    assert!(error.message.contains("gone on the host"));
    other.note_stays(&scene);
    if let Some((next, bytes)) = replacement {
        assert!(
            path.try_exists().unwrap(),
            "a stale removal deleted another application's draft"
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        let still = scene.drafts.kept(&current.paired, scene.session).unwrap();
        assert_eq!(still.draft_id, Some(next));
        assert_eq!(still.revision, Some(DraftRevision::new(2)));
    } else {
        assert!(
            !path.try_exists().unwrap(),
            "the matching missing draft survived"
        );
    }
    scene.forget(current).await;
    other.note_stays(&scene);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn missing_text_keeps_another_apps_draft_on_a_live_link() {
    missing_reply(Edit::Text, WhilePending::OtherApp).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn missing_bind_keeps_another_apps_draft_on_a_live_link() {
    missing_reply(Edit::Bind, WhilePending::OtherApp).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn missing_create_keeps_another_apps_draft_on_a_live_link() {
    missing_reply(Edit::Create, WhilePending::OtherApp).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn missing_bind_keeps_the_returned_computers_new_draft() {
    missing_reply(Edit::Bind, WhilePending::Returned).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn missing_create_keeps_the_returned_computers_new_draft() {
    missing_reply(Edit::Create, WhilePending::Returned).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn missing_text_removes_its_own_unchanged_record() {
    missing_reply(Edit::Text, WhilePending::Unchanged).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn missing_bind_removes_its_own_unconfirmed_record() {
    missing_reply(Edit::Bind, WhilePending::Unchanged).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn missing_create_removes_its_own_pending_record() {
    missing_reply(Edit::Create, WhilePending::Unchanged).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_old_send_cannot_remove_an_identical_copy_after_forget() {
    let scene = Scene::new().await;
    let old = scene.reach().await;
    old.finish_sweep().await;
    let id = DraftId::new(kr_ipc::new_uuid());
    let revision = Some(DraftRevision::new(1));
    scene.seed(&old.paired, id, revision);
    let path = scene.only_file();
    let bytes = std::fs::read(&path).unwrap();
    let who = old.paired.who();
    let press = shown(id);
    let mut returned = None;
    let sent = scene.drafts.send_shown(&who, scene.session, &press, async {
        scene.forget(&old).await;
        assert!(!path.exists());
        let current = scene.reach().await;
        current.finish_sweep().await;
        let other = OtherApp::open(&scene);
        other.state.paired_drafts().keep_for_test(
            &current.paired,
            scene.session,
            &scene.target,
            Some(id),
            revision,
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        returned = Some(current);
        Ok(applied())
    });
    timeout(WATCHDOG, sent).await.unwrap().unwrap();
    assert!(
        path.try_exists().unwrap(),
        "old send deleted the same draft after Forget"
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    scene.forget(&returned.unwrap()).await;
}
