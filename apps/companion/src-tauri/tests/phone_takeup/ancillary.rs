//! A local Forget can end contact before the host list proves removal.
use super::*;
use companion_platform::notify::{Permission, PreviewKeys};
use companion_platform::push::PendingRegistration;
use companion_tauri::AppState;
use companion_tauri::open_transfers::{kept_in, testing};
use companion_tauri::push::{HostLine, Native, PushDesk, PushFuture, Reach, Registrar, Wiring};
use kr_client::uploads::{Content, Held};
use kr_protocol::ids::ActionId;
use kr_protocol::scalars::AuthorisationKey;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A push desk's registrar that remembers which hosts it was told to forget.
#[derive(Default)]
struct Registrations {
    forgotten: std::sync::Mutex<Vec<DeviceId>>,
}

impl Registrar for Registrations {
    fn connect<'a>(
        &'a self,
        _host: &'a PairedHost,
        _reach: Reach,
    ) -> PushFuture<'a, Box<dyn HostLine + 'a>> {
        Box::pin(async { Err("this case registers nothing".to_owned()) })
    }

    fn can_ask(&self, _host: DeviceId, _action: ActionId) -> bool {
        false
    }

    fn forgotten(&self, host: DeviceId) {
        self.forgotten.lock().expect("the record").push(host);
    }
}

/// A platform that gives the desk no notifications: the case runs no registration.
struct NoNotifications;

impl Native for NoNotifications {
    fn permission(&self) -> PushFuture<'_, Permission> {
        Box::pin(async { Err("no notifications here".to_owned()) })
    }

    fn ask_permission(&self) -> PushFuture<'_, Permission> {
        Box::pin(async { Err("no notifications here".to_owned()) })
    }

    fn token(&self) -> PushFuture<'_, Option<String>> {
        Box::pin(async { Ok(None) })
    }

    fn pending_set<'a>(&'a self, _record: &'a PendingRegistration) -> PushFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn pending_get(&self) -> PushFuture<'_, Option<PendingRegistration>> {
        Box::pin(async { Ok(None) })
    }

    fn preview_keys<'a>(&'a self, _keys: &'a PreviewKeys) -> PushFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn route(&self) -> PushFuture<'_, Option<String>> {
        Box::pin(async { Ok(None) })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Refused,
    Listed,
    Absent,
    Flush,
    Gone,
}

async fn check(end: End) {
    use tauri::Manager as _;

    let owner = DeviceKeys::generate().expect("fixture keys");
    let host = Host::start(&owner).await;
    let control = LinkControl::new();
    let phone = unpaired_phone_controlled(&host, &control);
    let companion = &phone.companion;
    pair(&phone, &host, &owner, &[ActionRight::SessionView]).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host))
    );
    until_no_choice_is_under_way(companion).await;
    let draft = DraftAtForget::seed(&phone, &host).await;
    let state = companion.app.state::<AppState>();
    let transfer = state.transfers();
    transfer.idle().await;
    let device = companion.device();
    let original = listed_by(companion).pop().expect("the listed pairing");
    let reference = reference_for(companion, &host);
    let id = original.host_device_id;
    let who = draft.paired.who();
    let key = kr_ipc::new_uuid();
    let bytes = b"private staged file";
    let root = kept_in(phone.data.path());
    testing::keep(
        &root,
        key,
        draft.paired.environment_id,
        original.device_id,
        None,
        net_support::on_the_host(&host),
        None,
        testing::Got::Beginning,
        bytes.len() as u64,
        Held::new(bytes.to_vec()).digest(),
        testing::Where::Copy,
    );
    testing::keep_copy(&root, key, bytes);
    let path = root.join(format!("{key}.upload"));
    let entry = std::fs::read(&path).unwrap();
    let settings = state.settings().unwrap();
    let request = AuthorisationKey::from_bytes([41; 32]);
    settings
        .requests()
        .raise(&reference, request, "one")
        .unwrap();

    let registrations = Arc::new(Registrations::default());
    let directory = phone.data.path().join(companion_tauri::push::DIRECTORY);
    // The desk reads its record only where the directory and the file are the user's alone, whatever
    // the umask of the process that runs the case: the product's own writers make them so.
    kr_ipc::paths::create_private_directory(&directory).unwrap();
    let record = directory.join("push.json");
    let fixture = json!({"version": 1, "hosts": {(id.to_string()): {
        "phase": "attention", "words": "fixture", "updated_ms": 1
    }}});
    kr_ipc::paths::write_owner_only_file(&record, &serde_json::to_vec(&fixture).unwrap()).unwrap();
    let push = PushDesk::open(
        phone.data.path(),
        Arc::clone(&device),
        Arc::new(NoNotifications),
        Arc::clone(&registrations) as Arc<dyn Registrar>,
        Wiring::product().unwrap(),
        |_| {},
    );
    assert_eq!(push.view().hosts[0].words, "fixture");
    state.push_opened(Arc::clone(&push));
    let calls = Arc::new(AtomicUsize::new(0));
    let at_link = Arc::clone(&calls);
    control.at_the_forget(move || {
        at_link.fetch_add(1, Ordering::SeqCst);
    });
    let kept = || {
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
        (
            transfer
                .open(&who)
                .iter()
                .any(|view| view.key == key.to_string()),
            std::fs::read(&path).ok().as_ref() == Some(&entry),
            testing::read_copy(&root, key).as_deref() == Some(bytes.as_slice()),
            settings.requests().holds(&request),
            saved["hosts"].get(id.to_string()).is_some(),
            registrations.forgotten.lock().unwrap().is_empty(),
        )
    };
    assert_eq!(kept(), (true, true, true, true, true, true));
    let before = views_of(companion);
    let list = &device.pairing().hosts;
    if end == End::Refused {
        std::fs::create_dir(phone.data.path().join("command-host.new")).unwrap();
    }
    let write = (end == End::Listed).then(|| list.fail_hosts_write());
    let flush = matches!(end, End::Flush | End::Absent).then(|| list.fail_hosts_flush());
    let read =
        matches!(end, End::Listed | End::Absent).then(|| list.fail_the_read_after_a_failed_write());
    let (answer, after, waiting) = forgotten_by_hand(companion, &before, &reference).await;
    drop((read, write, flush));
    transfer.idle().await;
    let removed = matches!(end, End::Absent | End::Flush | End::Gone);
    assert_eq!(listed_by(companion).is_empty(), removed);
    assert_eq!(answer.is_ok(), end == End::Gone);
    assert_eq!(after.connected, end == End::Refused);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        usize::from(end != End::Refused)
    );
    if removed {
        draft.removed();
    } else {
        draft.preserved(end == End::Refused);
    }
    let actual = kept();
    let keep = !removed;
    waiting.release();
    host.stop().await;
    assert_eq!(
        actual,
        (keep, keep, keep, keep, keep, keep),
        "{end:?}: upload, entry, copy, settings request, notification, registrar"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unproved_forget_preserves_ancillary_records_for_a_listed_host() {
    check(End::Listed).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_forget_preserves_ancillary_records_and_contact() {
    check(End::Refused).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unknown_removal_settled_as_absent_cleans_ancillary_records() {
    check(End::Absent).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_gone_host_with_a_flush_error_loses_its_ancillary_records() {
    check(End::Flush).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_durable_removal_cleans_ancillary_records() {
    check(End::Gone).await;
}

/// Force the list to become unreadable between the removal and this attempt's settle step.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unreadable_settle_cannot_turn_an_unknown_removal_into_absence() {
    use companion_tauri::device::Removal;
    use tauri::Manager as _;

    let owner = DeviceKeys::generate().unwrap();
    let host = Host::start(&owner).await;
    let phone = unpaired_phone_controlled(&host, &LinkControl::new());
    let companion = &phone.companion;
    pair(&phone, &host, &owner, &[ActionRight::SessionView]).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host))
    );
    until_no_choice_is_under_way(companion).await;
    let draft = DraftAtForget::seed(&phone, &host).await;
    let state = companion.app.state::<AppState>();
    let device = companion.device();
    let held = listed_by(companion).pop().unwrap();
    let path = phone.data.path().join(HOSTS_DIRECTORY).join("hosts.json");
    let original = std::fs::read(&path).unwrap();
    let order = device.order_forget().await.unwrap();
    let paused = state.hold_the_choice_at(ChoicePoint::BeforeGate);
    let write = device.pairing().hosts.fail_hosts_write();
    let reread = device.pairing().hosts.fail_the_read_after_a_failed_write();
    let answer = state.forget_host(PairingId::of(&held), "fixture", |id| {
        let removal = device.forget_host(id)?;
        assert!(matches!(removal, Removal::Unknown(_)));
        std::fs::write(&path, b"[").unwrap();
        Ok(removal)
    });
    drop((reread, write, order));
    std::fs::write(path, original).unwrap();
    assert!(answer.act.unwrap().is_some());
    assert_eq!(answer.read.unwrap().lists(held.host_device_id), None);
    assert!(!answer.absent);
    draft.preserved(false);
    paused.release();
    host.stop().await;
}
