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
use kr_protocol::transfer::{DraftRecord, DraftState, DraftUpdateResult};
use serde_json::json;
use tauri::Manager as _;
use tokio::sync::{Mutex, mpsc};
use tokio::time::timeout;

use super::support::{Phone, WATCHDOG, hostless_phone};

// No socket or daemon. Answer the supervisor's list and let the test decide
// when the one draft update comes back.
#[derive(Debug)]
struct Replies {
    id: ConnectionId,
    frames: mpsc::UnboundedSender<ControlFrame>,
    incoming: Mutex<mpsc::UnboundedReceiver<ControlFrame>>,
    updates: mpsc::UnboundedSender<RequestId>,
    closed: AtomicBool,
}

impl Replies {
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
            ControlFrame::Mutation(write) => {
                assert_eq!(write.method.as_str(), Method::DraftUpdate.as_str());
                self.updates.send(write.request_id).unwrap();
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

    async fn reach(&self) -> Visit {
        let (frames, incoming) = mpsc::unbounded_channel();
        let (updates, received) = mpsc::unbounded_channel();
        let replies = Arc::new(Replies {
            id: ConnectionId::new(kr_ipc::new_uuid()),
            frames,
            incoming: Mutex::new(incoming),
            updates,
            closed: AtomicBool::new(false),
        });
        let host = &self.host;
        let device = self.phone.companion.device();
        device.pairing().hosts.record(host.clone()).unwrap();
        let connection = Connection::assembled(
            Session::start(replies.clone()).unwrap(),
            self.target.environment_id,
            Standing::Paired {
                device_id: host.device_id,
                rights: vec![ActionRight::SessionView],
                host: Box::new(host.clone()),
            },
            None,
            None,
        );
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
