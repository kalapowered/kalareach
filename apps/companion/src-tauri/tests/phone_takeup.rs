//! A paired phone always takes up its connection: one decision from the device's records, at the
//! pairing's end, at the application's start and at a return, and never a host that the person left.
//!
//! The daemon is kr-controller's in-process host, with its test support included by path, and the
//! device is this crate's own backend on the mock runtime. A case that needs the state of a process
//! that ended makes that state with the records' own functions and starts the application on the
//! folder, so no task of an older application can write to it.

#[path = "../../../../crates/kr-controller/tests/net_support/mod.rs"]
mod net_support;
mod support;

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use companion_tauri::device::usefile::{Mark, UseState};
use companion_tauri::device::{HOSTS_DIRECTORY, UseRead};
use companion_tauri::state::testing::ChoicePoint;
use kr_client::pairing::candidate::CandidateRoom;
use kr_client::pairing::checkpoint::PairingId;
use kr_client::pairing::paired::{PairedHost, PairedHosts};
use kr_crypto::keys::DeviceKeys;
use kr_crypto::store::{MemoryStore, SecretStore};
use kr_protocol::ids::{DeviceId, DeviceKeyRevision, GrantId};
use kr_protocol::invitation::{InviteEntry, InviteGrantKind};
use kr_protocol::rights::ActionRight;
use net_support::pairing::{self as calls, Signer};
use net_support::{Host, proposal};
use serde_json::json;
use support::{
    Companion, LinkControl, NoOwner, Phone, StubIntake, pair, reference_for,
    unpaired_phone_controlled,
};
use tauri::Manager as _;

/// How long a choice that is under way is given to arrive at the pause before the case reads that
/// none is.
const QUIET: Duration = Duration::from_secs(1);

/// How many choices the case lets go before it reads what stands.
const SETTLE_ROUNDS: usize = 8;

/// How long a take-up that is owed is given once nothing stands in its way.
const TAKEN_WITHIN: Duration = Duration::from_secs(45);

/// The host in use, by the identity the host declares.
fn in_use(companion: &Companion) -> Option<DeviceId> {
    companion
        .device()
        .host_in_use()
        .ok()
        .flatten()
        .map(|host| host.host_device_id)
}

/// The identity `host` declares.
fn declared_by(host: &Host) -> DeviceId {
    host.network().pairing().identity().device_id
}

/// Waits until a host is in use, for at most `within`.
async fn until_in_use(companion: &Companion, within: Duration) -> Option<DeviceId> {
    tokio::time::timeout(within, async {
        loop {
            if let Some(id) = in_use(companion) {
                return id;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .ok()
}

/// Waits until the application's connection is up, for at most `within`.
async fn until_connected(companion: &Companion, within: Duration) -> bool {
    tokio::time::timeout(within, async {
        loop {
            if companion
                .call("connection_state", json!({}))
                .is_ok_and(|state| state["connected"] == true)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .is_ok()
}

/// Lets every choice that is under way end: each one that reaches the pause inside the gate is let
/// go, until none has come for [`QUIET`], and then the gate is taken once.
async fn until_no_choice_is_under_way(companion: &Companion) {
    let state = companion.app.state::<companion_tauri::AppState>();
    for _ in 0..SETTLE_ROUNDS {
        let mut hold = state.hold_the_choice_at(ChoicePoint::BeforeStart);
        if tokio::time::timeout(QUIET, hold.reached()).await.is_err() {
            break;
        }
        hold.release();
    }
    let handle = companion.app.handle().clone();
    tokio::task::spawn_blocking(move || {
        handle
            .state::<companion_tauri::AppState>()
            .under_the_choice_gate(|| ());
    })
    .await
    .expect("the gate is taken once the choices are over");
}

/// Records `host` as a host this computer is paired with, as a device that is not its owner, in the
/// records under `data`, with no application running.
fn list_without_an_application(data: &Path, host: &Host, name: &str) -> PairedHost {
    let identity = host.network().pairing().identity();
    let record = PairedHost {
        host_device_id: identity.device_id,
        host_key_revision: DeviceKeyRevision::new(1),
        host_keys: identity.keys,
        host_endpoint_id: host.network().endpoint_id(),
        network_config: host.network().network_config().expect("the configuration"),
        device_id: DeviceId::new(kr_ipc::new_uuid()),
        grant_id: GrantId::new(kr_ipc::new_uuid()),
        proposed_grant: proposal(&[ActionRight::SessionView]),
        name: Some(name.to_owned()),
        paired_at_ms: 1_000,
        device_key_revision: DeviceKeyRevision::new(1),
    };
    PairedHosts::open(data.join(HOSTS_DIRECTORY))
        .expect("the records open")
        .record(record.clone())
        .expect("the host is recorded");
    record
}

/// The file that the first start of a fresh install writes: no host in use and nothing seen, so a
/// pairing recorded after it is owed. Written by hand, in the shape the reader requires.
fn the_first_start_wrote_its_file(data: &Path) {
    std::fs::write(
        data.join("command-host"),
        r#"{"version":1,"in_use":null,"seen":[]}"#,
    )
    .expect("the file of the first start is written");
}

/// A phone whose records stand in the folder `data`, started over them.
fn phone_on(data: tempfile::TempDir, host: &Host) -> Phone {
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let room: Arc<dyn CandidateRoom> = Arc::new(host.room.clone());
    let paste = StubIntake::holding("", false);
    let companion = Companion::start(
        data.path(),
        support::parts(Arc::clone(&secrets), Arc::clone(&room)),
        Arc::new(NoOwner),
        Arc::clone(&paste) as Arc<dyn companion_tauri::pairing::IntakePlatform>,
    );
    Phone {
        companion,
        paste,
        secrets,
        room,
        data,
    }
}

/// The first pairing's take-up could not be kept, and every change of the pairing that asked for it
/// has ended by the time what stopped the write is gone: the pairing is taken up all the same. A
/// directory stands where the choice is staged, and the pairing is made as a device that is not its
/// owner, whose first contact write does not call the pairing's callback again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_take_up_that_could_not_be_kept_is_made_once_what_stopped_it_is_gone() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let phone = unpaired_phone_controlled(&host, &LinkControl::new());
    let companion = &phone.companion;
    let blocked = phone.data.path().join("command-host.new");
    std::fs::create_dir(&blocked).expect("the staged file's place is taken");

    pair(&phone, &host, &owner, &[ActionRight::SessionView]).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        in_use(companion),
        None,
        "the choice could not be kept, so none is in use"
    );

    std::fs::remove_dir(&blocked).expect("the place is free");
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host)),
        "the pairing is taken up once nothing stands in the way of its write"
    );
    host.stop().await;
}

/// The list of hosts cannot be read when the application asks for the take-up: nothing is chosen
/// then, and the pairing is taken up when the list can be read again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pairing_is_taken_up_once_the_list_of_hosts_can_be_read() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    list_without_an_application(data.path(), &host, "Studio");
    let phone = phone_on(data, &host);
    let companion = &phone.companion;

    // A directory stands where the list is kept, so reading it fails.
    let file = phone.data.path().join(HOSTS_DIRECTORY).join("hosts.json");
    let aside = file.with_file_name("hosts.aside");
    std::fs::rename(&file, &aside).expect("the list is put aside");
    std::fs::create_dir(&file).expect("a directory stands in its place");
    companion_tauri::hosts::take_up_now(companion.app.handle()).await;
    assert_eq!(
        in_use(companion),
        None,
        "a list that cannot be read chooses nothing"
    );

    std::fs::remove_dir(&file).expect("the place is free");
    std::fs::rename(&aside, &file).expect("the list is back");
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host)),
        "the pairing is taken up once the list can be read"
    );
    host.stop().await;
}

/// A process ended after the pairing's record was written and before anything was chosen: the
/// folder holds the file that the first start wrote (no host in use, nothing seen), the record and
/// no attempt, and no application ran over it. The next start takes the pairing up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pairing_that_a_process_end_left_without_a_choice_is_taken_up_at_the_next_start() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    list_without_an_application(data.path(), &host, "Studio");

    let phone = phone_on(data, &host);
    companion_tauri::hosts::take_up_now(phone.companion.app.handle()).await;
    assert_eq!(
        until_in_use(&phone.companion, TAKEN_WITHIN).await,
        Some(declared_by(&host)),
        "the start takes up the pairing that no choice followed"
    );
    host.stop().await;
}

/// Two pairings were never taken up: the newer one is, the older one is not, and a forget of the
/// newer one leaves none in use, so the older one is never taken in its place.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn of_two_pairings_that_were_never_taken_up_only_the_newer_is_and_the_older_never_is() {
    let owner = DeviceKeys::generate().expect("keys");
    let older = Host::start(&owner).await;
    let newer = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    list_without_an_application(data.path(), &older, "Older");
    list_without_an_application(data.path(), &newer, "Newer");

    let phone = phone_on(data, &older);
    let companion = &phone.companion;
    companion_tauri::hosts::take_up_now(companion.app.handle()).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&newer)),
        "the newer pairing is the one taken up"
    );

    let reference = reference_for(companion, &newer);
    companion
        .call("hosts_forget", json!({ "reference": reference }))
        .expect("the newer host is forgotten");
    companion_tauri::hosts::take_up_now(companion.app.handle()).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        in_use(companion),
        None,
        "the host the person left is not replaced by the older pairing"
    );
    older.stop().await;
    newer.stop().await;
}

/// The host in use is forgotten while a second host is paired and the pairing screen still shows
/// the pairing as made: none is in use afterwards, and the second host is not taken in its place.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_forgotten_while_another_is_paired_leaves_none_in_use() {
    let owner = DeviceKeys::generate().expect("keys");
    let first = Host::start(&owner).await;
    let second = Host::start(&owner).await;
    let phone = unpaired_phone_controlled(&first, &LinkControl::new());
    let companion = &phone.companion;
    pair(&phone, &first, &owner, &[ActionRight::SessionView]).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&first)),
        "the first host is taken up"
    );
    pair(&phone, &second, &owner, &[ActionRight::SessionView]).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        in_use(companion),
        Some(declared_by(&first)),
        "the host in use stays the first one"
    );

    let reference = reference_for(companion, &first);
    companion
        .call("hosts_forget", json!({ "reference": reference }))
        .expect("the host in use is forgotten");
    until_no_choice_is_under_way(companion).await;
    companion_tauri::hosts::take_up_now(companion.app.handle()).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        in_use(companion),
        None,
        "the host that was left is not replaced by the other pairing"
    );
    first.stop().await;
    second.stop().await;
}

/// The use file holds something that no build wrote: a pairing that ends does not replace it, and
/// the person's choice by hand writes a file that reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_use_file_that_cannot_be_understood_is_not_replaced_by_a_pairing() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    let file = data.path().join("command-host");
    std::fs::write(&file, "not a host").expect("the file is written");
    let phone = phone_on(data, &host);
    let companion = &phone.companion;

    pair(&phone, &host, &owner, &[ActionRight::SessionView]).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        std::fs::read_to_string(&file).expect("the file stands"),
        "not a host",
        "a file that cannot be understood is an error, and no take-up writes over it"
    );
    assert_eq!(in_use(companion), None, "nothing is in use");

    let reference = reference_for(companion, &host);
    companion
        .call("hosts_use", json!({ "reference": reference }))
        .expect("a choice by hand is kept");
    assert_eq!(
        in_use(companion),
        Some(declared_by(&host)),
        "the choice by hand mends the file"
    );
    host.stop().await;
}

/// The reads that the decision stands on keep their answers apart: a use file that is absent, one
/// that cannot be read and one that cannot be understood are three answers, and a host in use
/// whose records cannot be read is an error, not none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_reads_of_the_records_keep_their_answers_apart() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let phone = unpaired_phone_controlled(&host, &LinkControl::new());
    let companion = &phone.companion;
    let device = companion.device();
    let file = phone.data.path().join("command-host");

    assert_eq!(
        device.use_read(),
        UseRead::State(UseState::default()),
        "the first start of a fresh install wrote the file: no host in use and nothing seen"
    );
    std::fs::remove_file(&file).expect("the file is removed");
    assert_eq!(device.use_read(), UseRead::Absent);
    std::fs::write(&file, "not a host").expect("the file is written");
    assert!(matches!(device.use_read(), UseRead::Invalid(_)));
    std::fs::remove_file(&file).expect("the file is removed");
    std::fs::create_dir(&file).expect("a directory stands in its place");
    assert!(matches!(device.use_read(), UseRead::Unreadable(_)));
    std::fs::remove_dir(&file).expect("the place is free");
    the_first_start_wrote_its_file(phone.data.path());
    assert!(
        device.host_in_use().expect("the records read").is_none(),
        "no host is in use before a pairing"
    );

    pair(&phone, &host, &owner, &[ActionRight::SessionView]).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host))
    );
    assert!(matches!(device.use_read(), UseRead::State(_)));

    let list = phone.data.path().join(HOSTS_DIRECTORY).join("hosts.json");
    let aside = list.with_file_name("hosts.aside");
    std::fs::rename(&list, &aside).expect("the list is put aside");
    std::fs::create_dir(&list).expect("a directory stands in its place");
    assert!(
        device.host_in_use().is_err(),
        "a host in use whose records cannot be read is an error, not none"
    );
    std::fs::remove_dir(&list).expect("the place is free");
    std::fs::rename(&aside, &list).expect("the list is back");
    assert!(device.host_in_use().expect("the records read").is_some());
    host.stop().await;
}

/// The digests of the pairings in `listed`.
fn marks_of(listed: &[PairedHost]) -> BTreeSet<Mark> {
    listed
        .iter()
        .map(|host| Mark::of(&PairingId::of(host)))
        .collect()
}

/// The pairings that the records list now, read through the application's own device.
fn listed_by(companion: &Companion) -> Vec<PairedHost> {
    companion
        .device()
        .pairing()
        .hosts
        .list()
        .expect("the records read")
}

/// A bare host identity, which an earlier build wrote, is migrated when the application opens: the
/// listed pairing of that host is in use, and every listed pairing is seen.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bare_host_identity_from_an_earlier_build_is_migrated_to_that_host_in_use() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let other = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    list_without_an_application(data.path(), &other, "Other");
    list_without_an_application(data.path(), &host, "Studio");
    std::fs::write(
        data.path().join("command-host"),
        declared_by(&host).to_string(),
    )
    .expect("the file of the earlier build is written");

    let phone = phone_on(data, &host);
    let companion = &phone.companion;
    let in_use_now = companion
        .device()
        .host_in_use()
        .expect("the records read")
        .expect("the host the earlier build chose is in use");
    assert_eq!(in_use_now.host_device_id, declared_by(&host));
    assert_eq!(
        companion.device().use_read(),
        UseRead::State(UseState {
            in_use: Some(Mark::of(&PairingId::of(&in_use_now))),
            seen: marks_of(&listed_by(companion)),
        }),
        "the file is written in the new shape, every listed pairing seen"
    );
    host.stop().await;
    other.stop().await;
}

/// A bare host identity that no listed pairing declares is migrated to none in use, with every
/// listed pairing seen: a host the person left is not taken up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bare_host_identity_that_no_pairing_declares_is_migrated_to_none_in_use() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let left = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    list_without_an_application(data.path(), &host, "Studio");
    std::fs::write(
        data.path().join("command-host"),
        declared_by(&left).to_string(),
    )
    .expect("the file of the earlier build is written");

    let phone = phone_on(data, &host);
    let companion = &phone.companion;
    assert_eq!(in_use(companion), None);
    assert_eq!(
        companion.device().use_read(),
        UseRead::State(UseState {
            in_use: None,
            seen: marks_of(&listed_by(companion)),
        })
    );
    host.stop().await;
    left.stop().await;
}

/// A file that is absent where hosts are listed means no host in use and every listed pairing seen:
/// the migration writes it so, and nothing is taken up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_absent_file_where_hosts_are_listed_sees_every_pairing_and_takes_none() {
    let owner = DeviceKeys::generate().expect("keys");
    let older = Host::start(&owner).await;
    let newer = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    list_without_an_application(data.path(), &older, "Older");
    list_without_an_application(data.path(), &newer, "Newer");

    let phone = phone_on(data, &older);
    let companion = &phone.companion;
    companion_tauri::hosts::take_up_now(companion.app.handle()).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(in_use(companion), None, "no pairing is taken up");
    assert_eq!(
        companion.device().use_read(),
        UseRead::State(UseState {
            in_use: None,
            seen: marks_of(&listed_by(companion)),
        })
    );
    older.stop().await;
    newer.stop().await;
}

/// A file that is absent where no host is listed is written as no host in use and nothing seen, so
/// the first pairing is owed and is taken up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_absent_file_where_no_host_is_listed_sees_nothing_and_the_first_pairing_is_taken() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let phone = unpaired_phone_controlled(&host, &LinkControl::new());
    assert_eq!(
        std::fs::read(phone.data.path().join("command-host")).expect("the file stands"),
        br#"{"version":1,"in_use":null,"seen":[]}"#.to_vec(),
        "the first start writes the file: no host in use and nothing seen"
    );

    pair(&phone, &host, &owner, &[ActionRight::SessionView]).await;
    assert_eq!(
        until_in_use(&phone.companion, TAKEN_WITHIN).await,
        Some(declared_by(&host)),
        "the first pairing is owed, so it is taken up"
    );
    host.stop().await;
}

/// A file in the new shape is not rewritten by the migration, whatever it holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_in_the_new_shape_is_left_as_it_is() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    list_without_an_application(data.path(), &host, "Studio");
    let listed = PairedHosts::open(data.path().join(HOSTS_DIRECTORY))
        .expect("the records open")
        .list()
        .expect("the records read");
    let state = UseState {
        in_use: None,
        seen: marks_of(&listed),
    };
    let file = data.path().join("command-host");
    std::fs::write(&file, state.to_bytes()).expect("the file is written");

    let phone = phone_on(data, &host);
    until_no_choice_is_under_way(&phone.companion).await;
    assert_eq!(
        std::fs::read(&file).expect("the file stands"),
        state.to_bytes()
    );
    assert_eq!(in_use(&phone.companion), None);
    host.stop().await;
}

/// A device whose file could not be written refuses a pairing and says why, and does not lose the
/// invitation that was held; once the file is on disk the start goes through.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_could_not_save_its_settings_refuses_a_pairing_until_it_can() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    let blocked = data.path().join("command-host.new");
    std::fs::create_dir(&blocked).expect("the staged file's place is taken");
    let phone = phone_on(data, &host);
    let companion = &phone.companion;
    assert_eq!(companion.device().use_read(), UseRead::Absent);

    let mut client = host.client().await;
    let invited = calls::invite_direct(
        host.environment_id,
        &mut client,
        InviteGrantKind::SessionInvitation,
        &proposal(&[ActionRight::SessionView]),
        &Signer::OwnerDevice(&owner),
    )
    .await
    .expect("a direct invitation");
    let InviteEntry::Direct { qr_text } = &invited.entry else {
        panic!("a direct invitation");
    };
    phone.paste.copy(qr_text.as_str(), false);
    companion
        .call("pairing_paste", json!({}))
        .expect("the invitation is read");
    let refused = companion
        .call("pairing_start_read", json!({}))
        .expect_err("the start is refused");
    assert!(
        refused["message"]
            .as_str()
            .is_some_and(|words| words.contains("could not save its settings")),
        "the refusal says why: {refused}"
    );
    assert_eq!(companion.device().use_read(), UseRead::Absent);

    std::fs::remove_dir(&blocked).expect("the place is free");
    companion
        .device()
        .migrate()
        .expect("the file is written once nothing stands in its way");
    assert_eq!(
        companion.device().use_read(),
        UseRead::State(UseState::default())
    );
    companion
        .call("pairing_start_read", json!({}))
        .expect("the start goes through, with the invitation still held");
    host.stop().await;
}

/// A file that cannot be read is not migrated and not replaced, and a pairing is still allowed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_that_cannot_be_read_is_not_migrated_and_a_pairing_is_still_allowed() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    let file = data.path().join("command-host");
    std::fs::create_dir(&file).expect("a directory stands where the file is read");
    let phone = phone_on(data, &host);
    assert!(matches!(
        phone.companion.device().use_read(),
        UseRead::Unreadable(_)
    ));

    pair(&phone, &host, &owner, &[ActionRight::SessionView]).await;
    until_no_choice_is_under_way(&phone.companion).await;
    assert!(
        file.is_dir(),
        "what stands where the file is read is not replaced"
    );
    assert!(matches!(
        phone.companion.device().use_read(),
        UseRead::Unreadable(_)
    ));
    host.stop().await;
}

/// A forget whose first write fails removes nothing: the host stays listed and in use, its
/// connection stays, and the words say why. Once the write can be made the forget goes through.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forget_whose_first_write_fails_removes_nothing() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let phone = unpaired_phone_controlled(&host, &LinkControl::new());
    let companion = &phone.companion;
    pair(&phone, &host, &owner, &[ActionRight::SessionView]).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host)),
        "the pairing is taken up"
    );
    until_no_choice_is_under_way(companion).await;
    assert!(
        until_connected(companion, TAKEN_WITHIN).await,
        "the connection is up"
    );
    let blocked = phone.data.path().join("command-host.new");
    std::fs::create_dir(&blocked).expect("the staged file's place is taken");

    let reference = reference_for(companion, &host);
    let refused = companion
        .call("hosts_forget", json!({ "reference": reference }))
        .expect_err("the forget is refused");
    assert!(
        refused["message"]
            .as_str()
            .is_some_and(|words| words.contains("could not save its choice")),
        "the refusal says why: {refused}"
    );
    assert_eq!(
        in_use(companion),
        Some(declared_by(&host)),
        "the host stays listed and in use"
    );
    assert_eq!(
        companion
            .call("connection_state", json!({}))
            .expect("the connection's state")["connected"],
        true,
        "its connection stays"
    );

    std::fs::remove_dir(&blocked).expect("the place is free");
    companion
        .call("hosts_forget", json!({ "reference": reference }))
        .expect("the forget goes through once the file can be written");
    assert_eq!(in_use(companion), None);
    host.stop().await;
}

/// A host that is forgotten and paired with again is a new pairing, under another identity that the
/// host gives this device: it is taken up once. The host keeps its side of the first pairing, so the
/// second is made with the records' own functions.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_forgotten_and_paired_with_again_is_taken_up_once() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    let first = list_without_an_application(data.path(), &host, "Studio");
    let phone = phone_on(data, &host);
    let companion = &phone.companion;
    companion_tauri::hosts::take_up_now(companion.app.handle()).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host))
    );
    let reference = reference_for(companion, &host);
    companion
        .call("hosts_forget", json!({ "reference": reference }))
        .expect("the host is forgotten");
    assert_eq!(in_use(companion), None, "none is in use after the forget");

    let mut again = first;
    again.device_id = DeviceId::new(kr_ipc::new_uuid());
    companion
        .device()
        .pairing()
        .hosts
        .record(again)
        .expect("the host is paired with again");
    companion_tauri::hosts::take_up_now(companion.app.handle()).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host)),
        "the new pairing is taken up"
    );
    until_no_choice_is_under_way(companion).await;
    let state = companion.app.state::<companion_tauri::AppState>();
    let chosen = state.contact_owner().stand().choice;
    companion_tauri::hosts::take_up_now(companion.app.handle()).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        state.contact_owner().stand().choice,
        chosen,
        "a later decision chooses nothing again"
    );
    host.stop().await;
}

/// A pairing that was seen and then forgotten is cut from what is seen, so a pairing that comes
/// back with the same three identities is owed again: of the two pairings owed the last is taken
/// and the other is seen.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forgotten_pairing_that_comes_back_with_the_same_identities_is_owed_again() {
    let owner = DeviceKeys::generate().expect("keys");
    let a = Host::start(&owner).await;
    let b = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    let record_a = list_without_an_application(data.path(), &a, "A");
    let record_b = list_without_an_application(data.path(), &b, "B");
    let seen_a = UseState {
        in_use: None,
        seen: marks_of(std::slice::from_ref(&record_a)),
    };
    std::fs::write(data.path().join("command-host"), seen_a.to_bytes()).expect("the file is made");
    let phone = phone_on(data, &a);
    let companion = &phone.companion;
    let state = companion.app.state::<companion_tauri::AppState>();

    // The decision waits before the gate while A is forgotten and comes back.
    let mut waiting = state.hold_the_choice_at(ChoicePoint::BeforeGate);
    let handle = companion.app.handle().clone();
    let asked = tokio::spawn(async move { companion_tauri::hosts::take_up_now(&handle).await });
    waiting.reached().await;
    let reference = reference_for(companion, &a);
    companion
        .call("hosts_forget", json!({ "reference": reference }))
        .expect("A is forgotten");
    companion
        .device()
        .pairing()
        .hosts
        .record(record_a.clone())
        .expect("A is recorded again with the same identities");
    waiting.release();
    tokio::time::timeout(TAKEN_WITHIN, asked)
        .await
        .expect("the decision ends")
        .expect("the ask ends");

    assert_eq!(
        in_use(companion),
        Some(declared_by(&a)),
        "the last pairing owed is taken"
    );
    assert_eq!(
        companion.device().use_read(),
        UseRead::State(UseState {
            in_use: Some(Mark::of(&PairingId::of(&record_a))),
            seen: marks_of(&[record_b, record_a]),
        }),
        "the other pairing is seen by the same write"
    );
    a.stop().await;
    b.stop().await;
}
