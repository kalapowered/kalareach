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

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use companion_tauri::device::HOSTS_DIRECTORY;
use companion_tauri::state::testing::ChoicePoint;
use kr_client::pairing::candidate::CandidateRoom;
use kr_client::pairing::paired::{PairedHost, PairedHosts};
use kr_crypto::keys::DeviceKeys;
use kr_crypto::store::{MemoryStore, SecretStore};
use kr_protocol::ids::{DeviceId, DeviceKeyRevision, GrantId};
use kr_protocol::rights::ActionRight;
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
fn list_without_an_application(data: &Path, host: &Host, name: &str) {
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
        .record(record)
        .expect("the host is recorded");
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
/// folder holds the record, no attempt and no use file, and no application ran over it. The next
/// start takes the pairing up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pairing_that_a_process_end_left_without_a_choice_is_taken_up_at_the_next_start() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    list_without_an_application(data.path(), &host, "Studio");
    assert!(
        !data.path().join("command-host").exists(),
        "no use file stands"
    );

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
    use companion_tauri::device::UseRead;

    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let phone = unpaired_phone_controlled(&host, &LinkControl::new());
    let companion = &phone.companion;
    let device = companion.device();
    let file = phone.data.path().join("command-host");

    assert_eq!(device.use_read(), UseRead::Absent);
    std::fs::write(&file, "not a host").expect("the file is written");
    assert!(matches!(device.use_read(), UseRead::Invalid(_)));
    std::fs::remove_file(&file).expect("the file is removed");
    std::fs::create_dir(&file).expect("a directory stands in its place");
    assert!(matches!(device.use_read(), UseRead::Unreadable(_)));
    std::fs::remove_dir(&file).expect("the place is free");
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
