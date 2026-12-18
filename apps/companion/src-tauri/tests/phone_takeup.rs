//! A paired phone always takes up its connection: one decision from the device's records, at the
//! pairing's end and at the application's start, when a return asks for it, and never a host that
//! the person left.
//!
//! The daemon is kr-controller's in-process host, with its test support included by path, and the
//! device is this crate's own backend on the mock runtime. A case that needs the state of a process
//! that ended makes that state with the records' own functions and starts the application on the
//! folder, so no task of an older application can write to it.

#[path = "phone_takeup/ancillary.rs"]
mod ancillary;
#[path = "../../../../crates/kr-controller/tests/net_support/mod.rs"]
mod net_support;
#[path = "phone_takeup/returned_drafts.rs"]
mod returned_drafts;
mod support;

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use companion_tauri::device::usefile::{Mark, UseState};
use companion_tauri::device::{HOSTS_DIRECTORY, Holding, UseRead};
use companion_tauri::state::testing::{ChoicePoint, Hold};
use companion_tauri::voice::{AppReach, Choice, HostReach};
use kr_client::pairing::candidate::{AttemptState, CandidateRoom, Stage};
use kr_client::pairing::checkpoint::PairingId;
use kr_client::pairing::link::IntroduceHold;
use kr_client::pairing::paired::{
    AttemptMode, PairedHost, PairedHosts, PendingAttempt, Resumable, StopOutcome,
};
use kr_crypto::keys::DeviceKeys;
use kr_crypto::store::{MemoryStore, SecretStore};
use kr_protocol::ids::{DeviceId, DeviceKeyRevision, GrantId, InvitationId};
use kr_protocol::invitation::{InviteEntry, InviteGrantKind};
use kr_protocol::rights::ActionRight;
use net_support::pairing::{self as calls, Signer};
use net_support::{Host, proposal};
use serde_json::json;
use support::{
    Companion, LinkControl, NoOwner, Phone, StubIntake, awaiting_under, pair, reference_for,
    unpaired_phone, unpaired_phone_controlled,
};
use tauri::Manager as _;

/// How long a choice that is under way is given to arrive at the pause before the case reads that
/// none is.
const QUIET: Duration = Duration::from_secs(1);

/// How many choices the case lets go before it reads what stands.
const SETTLE_ROUNDS: usize = 8;

/// How long a take-up that is owed is given once nothing stands in its way.
const TAKEN_WITHIN: Duration = Duration::from_secs(45);

/// The host in use, by the identity the host declares. The choice must be known: a case that waits
/// for an unknown choice reads `host_in_use` itself, so no `None` here passes for an unknown one.
fn in_use(companion: &Companion) -> Option<DeviceId> {
    companion
        .device()
        .host_in_use()
        .expect("the choice of host is known")
        .map(|host| host.host_device_id)
}

/// The identity `host` declares.
fn declared_by(host: &Host) -> DeviceId {
    host.network().pairing().identity().device_id
}

/// A live connection to the host on this machine, over the host's own socket, as the application
/// makes one.
async fn local_connection(host: &Host) -> companion_tauri::connection::Connection {
    let transport = kr_client::ipc::IpcTransport::connect_app(
        host.endpoint(),
        companion_tauri::connection::build_id().expect("a build identity"),
    )
    .await
    .expect("connects to the control endpoint");
    companion_tauri::connection::Connection::over(transport)
        .unwrap_or_else(|_| panic!("a connection over the control endpoint"))
}

/// Waits until a host is in use, for at most `within`.
async fn until_in_use(companion: &Companion, within: Duration) -> Option<DeviceId> {
    tokio::time::timeout(within, async {
        loop {
            // A choice that is unknown for now is no host in use yet.
            if let Some(host) = companion.device().host_in_use().ok().flatten() {
                return host.host_device_id;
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

/// Puts a file that no one can read as a list where the list of paired hosts is kept, and keeps the
/// real list beside it. The place is never empty, so a decision never reads an absent list, which
/// is an empty one and needs no retry.
fn spoil_the_list(list: &Path) -> std::path::PathBuf {
    let aside = list.with_file_name("hosts.aside");
    std::fs::copy(list, &aside).expect("the list is kept aside");
    std::fs::write(list, b"this is not a list").expect("the list is spoiled");
    aside
}

/// Puts the real list back over the spoiled one in one step.
fn mend_the_list(list: &Path, aside: &Path) {
    std::fs::rename(aside, list).expect("the list is back");
}

/// Asks the application to take up what its list holds now, and waits for the answer for at most
/// [`TAKEN_WITHIN`]: a take-up that does not end fails the case at its own bound.
async fn taken_up(companion: &Companion) {
    tokio::time::timeout(
        TAKEN_WITHIN,
        companion_tauri::hosts::take_up_now(companion.app.handle()),
    )
    .await
    .expect("the take-up ends within its bound");
}

/// Waits until one second has passed with no decision. It does not prove that no later decision
/// comes. Where a decision is reached in every one of the rounds the wait fails, and never ends as
/// if the choices were over.
async fn until_no_choice_is_under_way(companion: &Companion) {
    let state = companion.app.state::<companion_tauri::AppState>();
    let mut quiet = false;
    for _ in 0..SETTLE_ROUNDS {
        let mut hold = state.hold_the_choice_at(ChoicePoint::BeforeStart);
        if tokio::time::timeout(QUIET, hold.reached()).await.is_err() {
            quiet = true;
            break;
        }
        hold.release();
    }
    assert!(
        quiet,
        "a choice was under way in each of {SETTLE_ROUNDS} rounds of {QUIET:?}"
    );
    let handle = companion.app.handle().clone();
    tokio::time::timeout(
        TASK_ENDS_WITHIN,
        support::on_thread(move || {
            handle
                .state::<companion_tauri::AppState>()
                .under_the_choice_gate(|| ());
        }),
    )
    .await
    .expect("the gate is free within its bound once the choices are over")
    .expect("the gate is taken once the choices are over");
}

/// A decision that waits before the choice gate. The one task that decides is held in it, so no
/// decision runs, the retry of a failed one included, until [`HeldDecision::let_go`].
struct HeldDecision {
    hold: Hold,
    asked: tokio::task::JoinHandle<()>,
}

/// Holds the next decision before the choice gate, for a case whose decisions fail and are tried
/// again by themselves at the pace of the keeper's ladder. Such a retry comes at no moment that the
/// case can tell from a quiet second, and its settle step moves the choice, the keeper and the
/// session links under a baseline that is being read. The decision is asked for as a return asks,
/// which cuts the wait of a retry once, and it is the next one: every decision before it has ended
/// when this answers, and none runs until it is let go. The wait for it to reach the gate has its own
/// bound.
async fn decision_held(companion: &Companion) -> HeldDecision {
    let state = companion.app.state::<companion_tauri::AppState>();
    let mut hold = state.hold_the_choice_at(ChoicePoint::BeforeGate);
    let handle = companion.app.handle().clone();
    let asked = tokio::spawn(async move { companion_tauri::hosts::take_up_now(&handle).await });
    tokio::time::timeout(TAKEN_WITHIN, hold.reached())
        .await
        .expect("the decision that is asked for reaches the gate");
    HeldDecision { hold, asked }
}

impl HeldDecision {
    /// Lets the held decision go, and waits for it to end for at most [`TAKEN_WITHIN`].
    async fn let_go(self) {
        self.hold.release();
        tokio::time::timeout(TAKEN_WITHIN, self.asked)
            .await
            .expect("the held decision ends within its bound")
            .expect("the ask for the decision ran");
    }
}

/// The number of the choice in force, read inside the choice gate, so that no choice, forget or
/// settle step is half done in what it reads. The wait for the gate has its own bound.
async fn choice_under_the_gate(companion: &Companion) -> u64 {
    let handle = companion.app.handle().clone();
    tokio::time::timeout(
        TASK_ENDS_WITHIN,
        support::on_thread(move || {
            let state = handle.state::<companion_tauri::AppState>();
            state.under_the_choice_gate(|| state.contact_owner().stand().choice)
        }),
    )
    .await
    .expect("the gate is free within its bound")
    .expect("the number of the choice is read under the gate")
}

/// What the views of the choice said, each read after the one before it: the file, what the device
/// remembers of it, whether the choice is known, the number of the choice, whether the keeper's
/// task still runs, whether a connection is held, what the connection state says, the generation of
/// the session links, how many opened and ambient links stand, and the words.
#[derive(Debug)]
struct Views {
    file: UseRead,
    remembered: Option<PairingId>,
    known: bool,
    choice: u64,
    /// The keeper's own state, as the owner keeps it, and not a connection that is held.
    keeper: bool,
    /// A connection is held in the owner's slot.
    held: bool,
    connected: bool,
    links: u64,
    opened: usize,
    ambient: usize,
    words: String,
}

/// Reads the views one after another with no lock over them all. Two of them can differ in what
/// they say where a choice, a forget or a settle step comes between two reads: a case that needs
/// them to agree holds the decision that follows its act, as `after_a_choice` does, and a baseline
/// is compared with [`unmoved_since`] inside that hold. The `known` view reads the list of hosts
/// again, so a case that spoils the list reads its baseline after the spoil.
fn views_of(companion: &Companion) -> Views {
    let state = companion.app.state::<companion_tauri::AppState>();
    let stand = state.contact_owner().stand();
    let device = companion.device();
    Views {
        file: device.use_read(),
        remembered: device.remembered_in_use(),
        known: device.host_in_use().is_ok(),
        choice: stand.choice,
        keeper: state.contact_owner().keeper_runs_now(),
        held: stand.held.is_some(),
        connected: companion
            .call("connection_state", json!({}))
            .is_ok_and(|state| state["connected"] == true),
        links: state.paired_links().generation(),
        opened: state.paired_links().opened(),
        ambient: state.paired_links().ambient(),
        words: reason_of(companion),
    }
}

/// Fails where a choice, a forget or a settle step moved the choice, the keeper or the session links
/// between the read of `before` and now. A baseline that moved before the act is no baseline: the
/// case fails there and never passes on a move that the act did not make.
fn unmoved_since(before: &Views, now: &Views) {
    assert!(
        now.choice == before.choice
            && now.keeper == before.keeper
            && now.links == before.links
            && now.known == before.known,
        "a decision came between the baseline and the act: {before:?} then {now:?}"
    );
}

/// Starts a choice with `start` and answers what it told and what every view said the moment it
/// was told, before the decision that its end wakes can choose: that decision waits at the gate
/// until the hold that is answered is released. The choice itself is let through the gate once the
/// second hold stands. The baseline `before` is read again while the choice waits at the first
/// hold, and the case fails where the views moved since: the comparisons of the caller are made
/// against a baseline that stood.
async fn after_a_choice<T: Send + 'static>(
    companion: &Companion,
    before: &Views,
    start: impl FnOnce() -> tokio::task::JoinHandle<T>,
) -> (T, Views, Hold) {
    let state = companion.app.state::<companion_tauri::AppState>();
    let mut at_the_gate = state.hold_the_choice_at(ChoicePoint::BeforeGate);
    let choosing = start();
    tokio::time::timeout(TAKEN_WITHIN, at_the_gate.reached())
        .await
        .expect("the choice reaches the gate");
    unmoved_since(before, &views_of(companion));
    let later = state.hold_the_choice_at(ChoicePoint::BeforeGate);
    at_the_gate.release();
    let told = tokio::time::timeout(TAKEN_WITHIN, choosing)
        .await
        .expect("the choice is told within its bound")
        .expect("the choice's task ran");
    (told, views_of(companion), later)
}

/// A choice by hand of `reference`, as `after_a_choice` makes it.
async fn chosen_by_hand(
    companion: &Companion,
    before: &Views,
    reference: &str,
) -> (Result<serde_json::Value, serde_json::Value>, Views, Hold) {
    after_a_choice(companion, before, || {
        companion.start_call("hosts_use", json!({ "reference": reference }))
    })
    .await
}

/// A choice of `stale`, a record that is no longer the pairing that this computer holds with its
/// host, which the choice refuses before it writes anything; as `after_a_choice` makes it.
async fn refused_choice(
    companion: &Companion,
    before: &Views,
    stale: PairedHost,
) -> (bool, Views, Hold) {
    let handle = companion.app.handle().clone();
    after_a_choice(companion, before, move || {
        tokio::spawn(async move {
            companion_tauri::hosts::use_host(&handle, stale)
                .await
                .is_err()
        })
    })
    .await
}

/// A forget of `reference` with the decision that its end wakes held at the gate: answers what the
/// forget told, every view the moment it was told and the hold. The baseline `before` is read
/// again once the hold stands, and the case fails where the views moved since. The forget is waited
/// for at most [`TAKEN_WITHIN`].
async fn forgotten_by_hand(
    companion: &Companion,
    before: &Views,
    reference: &str,
) -> (Result<serde_json::Value, serde_json::Value>, Views, Hold) {
    let state = companion.app.state::<companion_tauri::AppState>();
    let later = state.hold_the_choice_at(ChoicePoint::BeforeGate);
    unmoved_since(before, &views_of(companion));
    let told = companion
        .call_within(
            "hosts_forget",
            json!({ "reference": reference }),
            TAKEN_WITHIN,
        )
        .await;
    (told, views_of(companion), later)
}

/// The record of a pairing with `host`, as a device that is not its owner makes it.
fn paired_with(host: &Host, name: &str) -> PairedHost {
    let identity = host.network().pairing().identity();
    PairedHost {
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
    }
}

/// Records `host` as a host this computer is paired with, as a device that is not its owner, in the
/// records under `data`, with no application running.
fn list_without_an_application(data: &Path, host: &Host, name: &str) -> PairedHost {
    let record = paired_with(host, name);
    PairedHosts::open(data.join(HOSTS_DIRECTORY))
        .expect("the records open")
        .record(record.clone())
        .expect("the host is recorded");
    record
}

/// A waiting attempt for the pairing `record`, as the attempt that made the pairing keeps it until
/// it clears its file: it names the host and the host's endpoint.
fn attempt_for(record: &PairedHost) -> PendingAttempt {
    PendingAttempt {
        mode: AttemptMode::Code,
        invitation_id: InvitationId::new(kr_ipc::new_uuid()),
        host_device_id: record.host_device_id,
        host_key_revision: record.host_key_revision,
        host_keys: record.host_keys,
        host_endpoint_id: record.host_endpoint_id,
        network_config: record.network_config.clone(),
        proposed_grant: record.proposed_grant.clone(),
        verification_value: "f3c146fd".to_owned(),
        value_confirmed: false,
        expires_at_ms: None,
        recover_until_ms: kr_ipc::now_ms().get() + 300_000,
        tries_left: None,
    }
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

/// A phone whose records stand in the folder `data`, started over them, once one second has passed
/// with no decision. The start's sources task tells the page where a code can be read from, and
/// that change wakes a decision at no moment the application promises: left alone, it reads the
/// records at whatever moment a case has reached. A case that writes the records directly (no
/// write of the store's own calls the decision) would have them taken by it, or would number an ask
/// against it. The wait does not prove that no later decision comes.
async fn phone_on(data: tempfile::TempDir, host: &Host) -> Phone {
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let room: Arc<dyn CandidateRoom> = Arc::new(host.room.clone());
    let paste = StubIntake::holding("", false);
    let companion = Companion::start(
        data.path(),
        support::parts(Arc::clone(&secrets), Arc::clone(&room)),
        Arc::new(NoOwner),
        Arc::clone(&paste) as Arc<dyn companion_tauri::pairing::IntakePlatform>,
    );
    until_no_choice_is_under_way(&companion).await;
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
    // A file that is no list stands where the list is kept before the application starts, so every
    // decision reads it and fails. The decisions that the start's own changes wake come at no
    // moment that the application promises, and one that read the list before it was spoiled would
    // take the pairing up.
    let file = data.path().join(HOSTS_DIRECTORY).join("hosts.json");
    let aside = spoil_the_list(&file);
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;

    taken_up(companion).await;
    // The helper expects a choice that is known, so the case asks the file and the memory
    // of the device themselves: nothing was written and nothing is remembered as in use.
    assert_eq!(
        companion.device().use_read(),
        UseRead::State(UseState::default()),
        "a list that cannot be read writes no choice"
    );
    assert_eq!(
        companion.device().remembered_in_use(),
        None,
        "a list that cannot be read chooses nothing"
    );

    mend_the_list(&file, &aside);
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

    let phone = phone_on(data, &host).await;
    taken_up(&phone.companion).await;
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

    let phone = phone_on(data, &older).await;
    let companion = &phone.companion;
    let state = companion.app.state::<companion_tauri::AppState>();
    // The start's own decision owes nothing, and has ended: the pairings arrive after it, so the
    // first decision that sees them is the one that waits at its start below, and the one that its
    // write wakes waits there after it. What the first writes is read before another decision can
    // repair it, in every order.
    until_no_choice_is_under_way(companion).await;
    let mut first = state.hold_the_choice_at(ChoicePoint::BeforeStart);
    let record_older = paired_with(&older, "Older");
    let device = companion.device();
    device
        .pairing()
        .hosts
        .record(record_older.clone())
        .expect("the older pairing arrives");
    device
        .pairing()
        .hosts
        .record(paired_with(&newer, "Newer"))
        .expect("the newer pairing arrives");
    let handle = companion.app.handle().clone();
    let asked = tokio::spawn(async move { companion_tauri::hosts::take_up_now(&handle).await });
    tokio::time::timeout(TAKEN_WITHIN, first.reached())
        .await
        .expect("a decision reaches its start");
    let next = state.hold_the_choice_at(ChoicePoint::BeforeStart);
    first.release();
    tokio::time::timeout(TAKEN_WITHIN, asked)
        .await
        .expect("the decision ends")
        .expect("the ask ends");
    assert_eq!(
        in_use(companion),
        Some(declared_by(&newer)),
        "the newer pairing is the one taken up"
    );
    assert!(
        is_seen(companion, &record_older),
        "the older pairing is seen by the write that takes the newer one"
    );
    next.release();

    let reference = reference_for(companion, &newer);
    companion
        .call("hosts_forget", json!({ "reference": reference }))
        .expect("the newer host is forgotten");
    taken_up(companion).await;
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

    // Take-up clears a choice that no longer names a listed host. Hold it
    // before the gate until we have checked the file that forget left.
    let state = companion.app.state::<companion_tauri::AppState>();
    let mut decision = state.hold_the_choice_at(ChoicePoint::BeforeGate);
    state.takeup().wake();
    tokio::time::timeout(TAKEN_WITHIN, decision.reached())
        .await
        .expect("take-up waits before the choice gate");
    let listed = listed_by(companion);
    assert_eq!(listed.len(), 2);
    assert!(
        listed
            .iter()
            .any(|host| host.host_device_id == declared_by(&second))
    );
    let chosen = listed
        .iter()
        .find(|host| host.host_device_id == declared_by(&first))
        .expect("the first host is listed");
    assert!(
        matches!(
            companion.device().use_read(),
            UseRead::State(file) if file.in_use == Some(Mark::of(&PairingId::of(chosen)))
        ),
        "the file names the first host before the forget"
    );
    companion
        .call_within(
            "hosts_forget",
            json!({ "reference": reference }),
            TAKEN_WITHIN,
        )
        .await
        .expect("the host in use is forgotten");
    assert_eq!(
        companion.device().use_read(),
        UseRead::State(UseState {
            in_use: None,
            seen: marks_of(&listed),
        }),
        "forget clears the saved choice and keeps both pairings seen before take-up runs"
    );
    decision.release();
    until_no_choice_is_under_way(companion).await;
    assert!(
        matches!(
            companion.device().use_read(),
            UseRead::State(state) if state.in_use.is_none()
        ),
        "the file no longer names the host that was left"
    );
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        in_use(companion),
        None,
        "the host that was left is not replaced by the other pairing"
    );
    first.stop().await;
    second.stop().await;
}

/// Keep the original link alive to test its permission even after the contact ends.
struct DraftAtForget {
    desk: Arc<companion_tauri::paired_drafts::Drafts>,
    paired: companion_tauri::open_transfers::Paired,
    path: std::path::PathBuf,
    bytes: Vec<u8>,
}

impl DraftAtForget {
    async fn seed(phone: &Phone, host: &Host) -> Self {
        assert!(until_connected(&phone.companion, TAKEN_WITHIN).await);
        let state = phone.companion.app.state::<companion_tauri::AppState>();
        let paired = state.paired().await.expect("the active pairing");
        let desk = state.paired_drafts();
        let session = kr_protocol::ids::SessionId::new(kr_ipc::new_uuid());
        // An unconfirmed revision prevents the ordinary reach sweep from ending this draft.
        desk.keep_for_test(
            &paired,
            session,
            &net_support::on_the_session(host, session),
            Some(kr_protocol::ids::DraftId::new(kr_ipc::new_uuid())),
            None,
        );
        let root = companion_tauri::open_transfers::kept_in(phone.data.path());
        let mut entries = std::fs::read_dir(root)
            .expect("open the test draft directory")
            .map(|entry| entry.expect("read a directory entry").path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "draft"));
        let path = entries.next().expect("a draft was stored");
        assert!(entries.next().is_none());
        let bytes = std::fs::read(&path).expect("the original draft");
        assert!(!bytes.is_empty());
        assert!(desk.may_publish_for_test(&paired));
        Self {
            desk,
            paired,
            path,
            bytes,
        }
    }

    fn preserved(&self, permitted: bool) {
        assert_eq!(
            self.desk.may_publish_for_test(&self.paired),
            permitted,
            "publication on the original link"
        );
        assert_eq!(
            std::fs::read(&self.path).expect("the draft remains"),
            self.bytes
        );
    }

    fn removed(&self) {
        assert!(
            !self.desk.may_publish_for_test(&self.paired),
            "a forgotten link cannot publish"
        );
        assert!(
            !self.path.try_exists().expect("check the original draft"),
            "the draft was left behind"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn simultaneous_forgets_for_one_pairing_remove_its_draft_once() {
    let owner = DeviceKeys::generate().expect("keys");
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
    // Both callers already resolved the reference before either reaches the gate.
    let current = listed_by(companion).pop().expect("the pairing");
    let ready = Arc::new(tokio::sync::Barrier::new(2));
    let start = || {
        let app = companion.app.handle().clone();
        let current = current.clone();
        let ready = Arc::clone(&ready);
        tokio::spawn(async move {
            ready.wait().await;
            companion_tauri::hosts::forget_host(&app, &current).await
        })
    };
    let first = start();
    let second = start();
    let (one, two) = tokio::time::timeout(TAKEN_WITHIN, async { tokio::join!(first, second) })
        .await
        .expect("both calls finish");
    let answers = [one.unwrap(), two.unwrap()];
    assert_eq!(answers.iter().filter(|answer| answer.is_ok()).count(), 1);
    let duplicate = answers
        .into_iter()
        .find_map(Result::err)
        .expect("the duplicate");
    assert!(duplicate.message.contains("this computer forgot the host."));
    assert!(listed_by(companion).is_empty());
    draft.removed();
    host.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forget_that_names_an_earlier_endpoint_keeps_the_current_pairing_and_draft() {
    let owner = DeviceKeys::generate().expect("keys");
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
    let current = listed_by(companion).pop().expect("a paired host");
    let mut stale = current.clone();
    let mut endpoint = *current.host_endpoint_id.as_bytes();
    endpoint[0] ^= 1;
    stale.host_endpoint_id = kr_protocol::scalars::EndpointKey::from_bytes(endpoint);
    assert_ne!(PairingId::of(&stale), PairingId::of(&current));
    let answered = tokio::time::timeout(
        TAKEN_WITHIN,
        companion_tauri::hosts::forget_host(companion.app.handle(), &stale),
    )
    .await
    .expect("the stale request finishes");
    assert!(
        answered.is_err(),
        "a stale pairing cannot forget the current one"
    );
    let after = listed_by(companion);
    assert_eq!(after.len(), 1);
    assert_eq!(PairingId::of(&after[0]), PairingId::of(&current));
    assert_eq!(in_use(companion), Some(current.host_device_id));
    let state = companion.app.state::<companion_tauri::AppState>();
    assert_eq!(
        state.paired().await.expect("the current connection").link,
        draft.paired.link
    );
    draft.preserved(true);
    host.stop().await;
}

/// A forget whose write of the records fails after the rename that removed the host is told when
/// the forgetting is done: the host is no longer listed and none is in use, so no connection is
/// brought back to it, and the failure says that the change is not confirmed saved.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forget_whose_records_fail_after_the_rename_is_told_and_brings_no_connection_back() {
    let owner = DeviceKeys::generate().expect("keys");
    let first = Host::start(&owner).await;
    let phone = unpaired_phone_controlled(&first, &LinkControl::new());
    let companion = &phone.companion;
    pair(&phone, &first, &owner, &[ActionRight::SessionView]).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&first)),
        "the host is taken up"
    );

    let draft = DraftAtForget::seed(&phone, &first).await;
    let reference = reference_for(companion, &first);
    let device = companion.device();
    let fault = device.pairing().hosts.fail_hosts_flush();
    let answered = companion.call("hosts_forget", json!({ "reference": reference }));
    drop(fault);
    assert!(
        answered.is_err(),
        "the failure that the records reported is told"
    );
    let Err(told) = answered else {
        return;
    };
    assert!(
        told["message"]
            .as_str()
            .is_some_and(|words| words.contains("this computer forgot the host.")
                && !words.contains("data for the host")
                && words.contains("The host may come back after a restart.")),
        "the failure says what the step read of the list (not listed) and that the host may come back, and says nothing of the data: {told}"
    );
    assert!(
        listed_by(companion).is_empty(),
        "the host is no longer listed"
    );
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        in_use(companion),
        None,
        "no connection is brought back to the host that was forgotten"
    );
    draft.removed();
    first.stop().await;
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
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;

    pair(&phone, &host, &owner, &[ActionRight::SessionView]).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        std::fs::read_to_string(&file).expect("the file stands"),
        "not a host",
        "a file that cannot be understood is an error, and no take-up writes over it"
    );
    assert!(
        companion.device().host_in_use().is_err(),
        "the choice is unknown, so nothing is taken in its place"
    );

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
    // Only this test settles the isolated records. A running phone can settle
    // while a file is damaged and remember the error after its repair.
    let data = tempfile::tempdir().expect("a directory");
    let device = companion_tauri::device::Device::with(
        data.path(),
        support::parts(Arc::new(MemoryStore::new()), Arc::new(host.room.clone())),
        || {},
    )
    .expect("the device opens");
    let file = data.path().join("command-host");

    assert_eq!(
        device.use_read(),
        UseRead::State(UseState::default()),
        "the first start of a fresh install wrote the file: no host in use and nothing seen"
    );
    device.settle(Holding::Nothing);
    assert!(matches!(device.host_in_use(), Ok(None)));
    std::fs::remove_file(&file).expect("the file is removed");
    assert_eq!(device.use_read(), UseRead::Absent);
    std::fs::write(&file, "not a host").expect("the file is written");
    assert!(matches!(device.use_read(), UseRead::Invalid(_)));
    device.settle(Holding::Nothing);
    assert!(device.host_in_use().is_err());
    std::fs::remove_file(&file).expect("the file is removed");
    std::fs::create_dir(&file).expect("a directory stands in its place");
    assert!(matches!(device.use_read(), UseRead::Unreadable(_)));
    device.settle(Holding::Nothing);
    assert!(device.host_in_use().is_err());
    std::fs::remove_dir(&file).expect("the place is free");
    the_first_start_wrote_its_file(data.path());
    assert_eq!(device.use_read(), UseRead::State(UseState::default()));
    assert!(
        device.host_in_use().is_err(),
        "restoring the file does not settle the choice"
    );
    device.settle(Holding::Nothing);
    assert!(
        device.host_in_use().expect("the records read").is_none(),
        "no host is in use before a pairing"
    );

    let phone = unpaired_phone_controlled(&host, &LinkControl::new());
    let companion = &phone.companion;
    let live = companion.device();
    assert_eq!(live.use_read(), UseRead::State(UseState::default()));
    assert!(live.host_in_use().expect("the records read").is_none());
    pair(&phone, &host, &owner, &[ActionRight::SessionView]).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host))
    );
    let UseRead::State(choice) = live.use_read() else {
        panic!("the phone did not save the choice after pairing");
    };
    let paired = live
        .host_in_use()
        .expect("a readable list")
        .expect("a host");
    let id = PairingId::of(&paired);
    assert_eq!(choice.in_use, Some(Mark::of(&id)));

    device.pairing().hosts.record(paired).expect("the pairing");
    std::fs::write(&file, choice.to_bytes()).expect("the saved choice");
    device.settle(Holding::Nothing);
    assert_eq!(device.remembered_in_use(), Some(id));
    let list = data.path().join(HOSTS_DIRECTORY).join("hosts.json");
    let aside = spoil_the_list(&list);
    assert!(
        device.host_in_use().is_err(),
        "a host in use whose records cannot be read is an error, not none"
    );
    mend_the_list(&list, &aside);
    let restored = device.host_in_use().expect("the records read");
    assert_eq!(restored.as_ref().map(PairingId::of), Some(id));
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

    let phone = phone_on(data, &host).await;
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

    let phone = phone_on(data, &host).await;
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

    let phone = phone_on(data, &older).await;
    let companion = &phone.companion;
    taken_up(companion).await;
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

/// A file in the new shape is not rewritten by the migration, whatever it holds. It names a host in
/// use, so a rewrite as an absent file is made (no host in use) would change its bytes and its
/// reading.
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
        in_use: Some(Mark::of(&PairingId::of(&listed[0]))),
        seen: marks_of(&listed),
    };
    let file = data.path().join("command-host");
    std::fs::write(&file, state.to_bytes()).expect("the file is written");

    let phone = phone_on(data, &host).await;
    until_no_choice_is_under_way(&phone.companion).await;
    assert_eq!(
        std::fs::read(&file).expect("the file stands"),
        state.to_bytes()
    );
    assert_eq!(
        in_use(&phone.companion),
        Some(declared_by(&host)),
        "the host the file names is in use"
    );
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
    let phone = phone_on(data, &host).await;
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
    let phone = phone_on(data, &host).await;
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

/// A file that could not be read when the application opened and can be read in the earlier form
/// later is migrated by the next decision: the choice does not stay unknown until a person acts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_file_that_could_not_be_read_at_the_start_and_is_of_the_earlier_form_later_is_migrated() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    list_without_an_application(data.path(), &host, "Studio");
    let file = data.path().join("command-host");
    std::fs::create_dir(&file).expect("a directory stands where the file is read");
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    assert!(
        matches!(companion.device().use_read(), UseRead::Unreadable(_)),
        "the file cannot be read at the start"
    );

    std::fs::remove_dir(&file).expect("the place is free");
    std::fs::write(&file, declared_by(&host).to_string())
        .expect("the file of the earlier build can be read now");
    taken_up(companion).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host)),
        "the host that the earlier build chose is in use without a person's act"
    );
    assert!(
        matches!(companion.device().use_read(), UseRead::State(_)),
        "the file is migrated to the shape this build reads"
    );
    host.stop().await;
}

/// On a computer whose choice is not known when the records open, the question the open asks says
/// that a decision is wanted, and a decision runs and tells that the file cannot be read. The test
/// application runs no open, so the open itself is not run here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_open_wants_a_decision_where_the_choice_cannot_be_read_and_a_decision_tells_so() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    list_without_an_application(data.path(), &host, "Studio");
    let file = data.path().join("command-host");
    std::fs::create_dir(&file).expect("a directory stands where the file is kept");
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;

    // The test application does not run the open that wakes the decision, so the open's own
    // question is asked here: where the choice cannot be read, a decision is wanted at the open.
    let state = companion.app.state::<companion_tauri::AppState>();
    assert!(
        companion_tauri::decides_at_the_open(&state),
        "a choice that the open could not read is decided once at the open"
    );
    let told = until_told(companion, "could not choose a computer", TAKEN_WITHIN).await;
    assert!(
        told.is_some(),
        "a decision ran and told that the file cannot be read"
    );
    host.stop().await;
}

/// On a computer whose choice is known when the records open, the open does not wake the decision.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_choice_that_is_known_at_the_open_does_not_wake_the_decision() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    let record = list_without_an_application(data.path(), &host, "Studio");
    let chosen = UseState {
        in_use: Some(Mark::of(&PairingId::of(&record))),
        seen: marks_of(std::slice::from_ref(&record)),
    };
    std::fs::write(data.path().join("command-host"), chosen.to_bytes()).expect("the file is made");
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;

    let state = companion.app.state::<companion_tauri::AppState>();
    assert!(
        !companion_tauri::decides_at_the_open(&state),
        "a known choice does not wake the decision at the open"
    );
    host.stop().await;
}

/// On a computer whose choice is known to be none when the records open, the open does not wake
/// the decision.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_known_absence_of_a_choice_at_the_open_does_not_wake_the_decision() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;

    let state = companion.app.state::<companion_tauri::AppState>();
    assert!(
        !companion_tauri::decides_at_the_open(&state),
        "a known absence of a choice does not wake the decision at the open"
    );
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
    let draft = DraftAtForget::seed(&phone, &host).await;
    let blocked = phone.data.path().join("command-host.new");
    std::fs::create_dir(&blocked).expect("the staged file's place is taken");

    let reference = reference_for(companion, &host);
    let refused = companion
        .call("hosts_forget", json!({ "reference": reference }))
        .expect_err("the forget is refused");
    assert!(
        refused["message"].as_str().is_some_and(|words| words
            .contains("did not finish forgetting the host: try again")
            && !words.contains("nothing was")
            && !words.contains("restart")),
        "the refusal says that it did not finish, as the step's read of the list shows: {refused}"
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

    draft.preserved(true);
    std::fs::remove_dir(&blocked).expect("the place is free");
    companion
        .call("hosts_forget", json!({ "reference": reference }))
        .expect("the forget goes through once the file can be written");
    assert_eq!(in_use(companion), None);
    draft.removed();
    host.stop().await;
}

/// A forget whose first write renamed the file into place and then failed to flush its folder
/// removes no record and does not write the file again: the file stands as the write left it, with
/// no host in use and the host still listed, and the failure says that the forget did not finish and
/// that the person can try again, with nothing of the file. Once the flush can be made the forget
/// goes through.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forget_whose_first_write_fails_at_the_flush_leaves_the_file_as_it_stands() {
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
    let kept = companion.device().use_read();
    assert!(
        matches!(&kept, UseRead::State(state) if state.in_use.is_some()),
        "the file names the host in use"
    );

    let reference = reference_for(companion, &host);
    let before = views_of(companion);
    assert!(
        before.connected && before.keeper,
        "the connection to the host in use is up"
    );
    let refused_flush = kr_flush::testing::refuse_flushes_of(phone.data.path());
    let (answered, after, decision) = forgotten_by_hand(companion, &before, &reference).await;
    drop(refused_flush);
    let refused = answered.expect_err("the forget is refused");
    assert!(
        refused["message"].as_str().is_some_and(|words| words
            .contains("did not finish forgetting the host: try again")
            && !words.contains("the file was written")
            && !words.contains("put back")
            && !words.contains("restart")),
        "the refusal says that the forget did not finish, and nothing of the file: {refused}"
    );
    assert!(
        matches!(
            (&kept, &after.file),
            (UseRead::State(earlier), UseRead::State(held))
                if held.in_use.is_none() && earlier.seen.is_subset(&held.seen)
        ),
        "the file stands as the write left it: no host in use, every pairing seen"
    );
    // Every view, read before the decision that the forget wakes can repair any of them.
    assert!(after.known, "the choice is known");
    assert_eq!(
        after.remembered, None,
        "what is remembered follows the file"
    );
    assert!(
        !after.keeper && !after.connected,
        "the connection to a host that the file no longer names is ended: {after:?}"
    );
    assert!(
        after.choice > before.choice,
        "the choice number moved, so a keeper that connects late is refused as stale"
    );
    assert!(
        after.links > before.links,
        "the session links were let go with the host"
    );
    assert!(
        !after.words.contains("is reaching"),
        "no words of the ended choice stand: {after:?}"
    );
    decision.release();
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        in_use(companion),
        None,
        "no decision takes the host again: it is seen"
    );
    assert_eq!(
        companion
            .device()
            .pairing()
            .hosts
            .list()
            .expect("the records")
            .len(),
        1,
        "the host stays listed"
    );

    companion
        .call("hosts_forget", json!({ "reference": reference }))
        .expect("the forget goes through once the folder can be flushed");
    assert_eq!(in_use(companion), None);
    host.stop().await;
}

/// A forget whose first write renamed the file into place and then failed to flush its folder says
/// that it did not finish, and a power loss can bring the earlier file back: the next start finds the
/// host chosen and listed, and takes it up again, as the file and the list say. The case copies the
/// earlier file, makes the forget fail, puts the earlier file back and starts the application again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forget_that_failed_at_the_flush_is_undone_by_the_earlier_file_and_the_next_start_takes_the_host_up()
 {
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
    let file = phone.data.path().join("command-host");
    let earlier = std::fs::read(&file).expect("the earlier file is kept");
    let reference = reference_for(companion, &host);
    let before = views_of(companion);

    let refused_flush = kr_flush::testing::refuse_flushes_of(phone.data.path());
    let (answered, after, decision) = forgotten_by_hand(companion, &before, &reference).await;
    drop(refused_flush);
    let refused = answered.expect_err("the forget is refused");
    assert!(
        refused["message"]
            .as_str()
            .is_some_and(|words| words.contains("did not finish forgetting the host: try again")),
        "the forget says that it did not finish: {refused}"
    );
    assert!(
        matches!(&after.file, UseRead::State(held) if held.in_use.is_none()),
        "the file stands as the write left it: {after:?}"
    );
    decision.release();
    until_no_choice_is_under_way(companion).await;
    assert_eq!(in_use(companion), None, "no host is in use");

    // A power loss brings the earlier file back; the application starts again over the folder.
    std::fs::write(&file, &earlier).expect("the earlier file is back");
    let second = started_again(&phone).await;
    assert_eq!(
        listed_by(&second).len(),
        1,
        "the host is listed at the next start"
    );
    assert_eq!(
        until_in_use(&second, TAKEN_WITHIN).await,
        Some(declared_by(&host)),
        "the next start finds the host chosen and listed, and takes it up"
    );
    until_no_choice_is_under_way(&second).await;
    assert!(
        until_connected(&second, TAKEN_WITHIN).await,
        "the connection to the host is up again"
    );
    host.stop().await;
}

/// A choice by hand whose write renamed the file into place and then failed to flush its folder is
/// refused, and the file is not written again: it stands as the write left it, with the new choice,
/// and the failure says that the choice did not finish and that the person can try again, with
/// nothing of the file. Once the flush can be made the choice is kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_choice_by_hand_whose_write_fails_at_the_flush_leaves_the_file_as_it_stands() {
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
    let kept = companion.device().use_read();
    assert!(
        matches!(&kept, UseRead::State(state) if state.in_use.is_some()),
        "the file names the host in use"
    );

    let reference = reference_for(companion, &second);
    assert!(
        until_connected(companion, TAKEN_WITHIN).await,
        "the connection to the first host is up"
    );
    let before = views_of(companion);
    let refused_flush = kr_flush::testing::refuse_flushes_of(phone.data.path());
    let (answered, after, decision) = chosen_by_hand(companion, &before, &reference).await;
    drop(refused_flush);
    let refused = answered.expect_err("the choice is refused");
    assert!(
        refused["message"].as_str().is_some_and(|words| words
            .contains("did not finish saving its choice of host: try again")
            && !words.contains("the file was written")
            && !words.contains("put back")),
        "the refusal says that the choice did not finish, and nothing of the file: {refused}"
    );
    let chosen = companion
        .device()
        .host_by_reference(&reference)
        .expect("the list is read")
        .expect("the second host is listed");
    assert!(
        matches!(
            &after.file,
            UseRead::State(held) if held.in_use == Some(Mark::of(&PairingId::of(&chosen)))
        ),
        "the file stands as the write left it: it names the second host"
    );
    // Every view, read before the decision that the choice wakes can repair any of them.
    assert!(after.known, "the choice is known");
    assert_eq!(
        after.remembered,
        Some(PairingId::of(&chosen)),
        "what is remembered follows the file"
    );
    assert!(
        !after.keeper && !after.connected,
        "the connection to the first host, which the file no longer names, is ended: {after:?}"
    );
    assert!(
        after.choice > before.choice,
        "the choice number moved, so a keeper that connects late is refused as stale"
    );
    assert!(
        after.links > before.links,
        "the session links were let go with the first host"
    );
    decision.release();
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&second)),
        "the decision takes up the host that the file names"
    );

    companion
        .call("hosts_use", json!({ "reference": reference }))
        .expect("the choice is kept once the folder can be flushed");
    assert_eq!(in_use(companion), Some(declared_by(&second)));
    first.stop().await;
    second.stop().await;
}

/// A choice by hand whose write fails before the rename leaves the file where it was, which is no
/// file: the device is still unsaved, and a pairing is still refused with the words of the failed
/// save. A choice whose write is told as one that renamed something would put the device on disk
/// without a file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_choice_by_hand_whose_write_renames_nothing_leaves_the_device_unsaved_and_a_pairing_refused()
 {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    list_without_an_application(data.path(), &host, "Studio");
    let blocked = data.path().join("command-host.new");
    std::fs::create_dir(&blocked).expect("the staged file's place is taken");
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    assert_eq!(companion.device().use_read(), UseRead::Absent);
    pasted_invitation_of(&phone, &host, &owner).await;
    until_no_choice_is_under_way(companion).await;

    companion
        .call_within(
            "hosts_use",
            json!({ "reference": reference_for(companion, &host) }),
            TAKEN_WITHIN,
        )
        .await
        .expect_err("the choice is refused: the file could not be written");
    assert_eq!(
        companion.device().use_read(),
        UseRead::Absent,
        "the write renamed nothing, so no file stands"
    );
    let refused = companion
        .call_within("pairing_start_read", json!({}), TAKEN_WITHIN)
        .await
        .expect_err("the start is refused while the file is not on disk");
    assert!(
        refused["message"]
            .as_str()
            .is_some_and(|words| words.contains("could not save its settings")),
        "the refusal says that the settings could not be saved: {refused}"
    );

    std::fs::remove_dir(&blocked).expect("the place is free");
    host.stop().await;
}

/// A choice by hand whose write renamed the file into place and then failed to flush its folder says
/// that it did not finish, and a power loss can bring the earlier file back: the next start finds the
/// first host chosen and listed, and takes it up, as the file and the list say. The case copies the
/// earlier file, makes the choice fail, puts the earlier file back and starts the application again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_choice_by_hand_that_failed_at_the_flush_is_undone_by_the_earlier_file_and_the_next_start_takes_the_first_host_up()
 {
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
    assert!(
        until_connected(companion, TAKEN_WITHIN).await,
        "the connection to the first host is up"
    );
    let file = phone.data.path().join("command-host");
    let earlier = std::fs::read(&file).expect("the earlier file is kept");
    let reference = reference_for(companion, &second);
    let before = views_of(companion);

    let refused_flush = kr_flush::testing::refuse_flushes_of(phone.data.path());
    let (answered, after, decision) = chosen_by_hand(companion, &before, &reference).await;
    drop(refused_flush);
    answered.expect_err("the choice is refused");
    let chosen = companion
        .device()
        .host_by_reference(&reference)
        .expect("the list is read")
        .expect("the second host is listed");
    assert!(
        matches!(
            &after.file,
            UseRead::State(held) if held.in_use == Some(Mark::of(&PairingId::of(&chosen)))
        ),
        "the file stands as the write left it: it names the second host"
    );
    decision.release();
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        in_use(companion),
        Some(declared_by(&second)),
        "the application follows the file that the write left"
    );

    // A power loss brings the earlier file back; the application starts again over the folder.
    std::fs::write(&file, &earlier).expect("the earlier file is back");
    let restarted = started_again(&phone).await;
    assert_eq!(
        until_in_use(&restarted, TAKEN_WITHIN).await,
        Some(declared_by(&first)),
        "the next start finds the first host chosen and listed, and takes it up"
    );
    until_no_choice_is_under_way(&restarted).await;
    assert!(
        until_connected(&restarted, TAKEN_WITHIN).await,
        "the connection to the first host is up again"
    );
    first.stop().await;
    second.stop().await;
}

/// A forget whose records fail after the rename and cannot be read again ends the connection and
/// tells the failure. The settle step then reads the file and the records, which read: the file
/// names none, so none is in use, and the next decision takes up no host.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forget_whose_records_cannot_be_read_again_ends_the_connection_and_leaves_none_in_use() {
    let owner = DeviceKeys::generate().expect("keys");
    let first = Host::start(&owner).await;
    let phone = unpaired_phone_controlled(&first, &LinkControl::new());
    let companion = &phone.companion;
    pair(&phone, &first, &owner, &[ActionRight::SessionView]).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&first)),
        "the host is taken up"
    );
    until_no_choice_is_under_way(companion).await;
    assert!(
        until_connected(companion, TAKEN_WITHIN).await,
        "the connection is up"
    );

    let draft = DraftAtForget::seed(&phone, &first).await;
    let reference = reference_for(companion, &first);
    let before = views_of(companion);
    let device = companion.device();
    let hosts = &device.pairing().hosts;
    let flush = hosts.fail_hosts_flush();
    let reread = hosts.fail_the_read_after_a_failed_write();
    let (answered, after, waiting) = forgotten_by_hand(companion, &before, &reference).await;
    drop(reread);
    drop(flush);
    assert!(answered.is_err(), "the failure is told");
    // The step's own reads succeed: the file names none and the records list no host.
    assert!(
        matches!(&after.file, UseRead::State(held) if held.in_use.is_none()),
        "the file names none: {after:?}"
    );
    assert!(after.known, "the choice is known: none is in use");
    assert_eq!(
        after.remembered, None,
        "what is remembered follows the file"
    );
    assert!(
        !after.keeper && !after.connected,
        "the connection is ended: {after:?}"
    );
    assert!(
        after.choice > before.choice,
        "the choice number moved, so a keeper that connects late is refused as stale"
    );
    assert!(
        after.links == before.links + 2,
        "the session links were let go with the host"
    );

    waiting.release();
    draft.removed();
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        in_use(companion),
        None,
        "no decision takes up the forgotten host"
    );
    first.stop().await;
}

/// A forget whose removal is not proved, and whose settle step still reads the host as listed, ends
/// the connection as it does for a removal that is proved, and the connection's state does not say
/// that the person forgot the host: the answer of the forget tells the person. The removal fails
/// before it writes anything, and the read after that failure fails too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unproved_forget_whose_read_still_lists_the_host_says_nothing_of_a_host_forgotten() {
    let owner = DeviceKeys::generate().expect("keys");
    let first = Host::start(&owner).await;
    let phone = unpaired_phone_controlled(&first, &LinkControl::new());
    let companion = &phone.companion;
    pair(&phone, &first, &owner, &[ActionRight::SessionView]).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&first)),
        "the host is taken up"
    );
    until_no_choice_is_under_way(companion).await;
    assert!(
        until_connected(companion, TAKEN_WITHIN).await,
        "the connection is up"
    );

    let draft = DraftAtForget::seed(&phone, &first).await;
    let reference = reference_for(companion, &first);
    let before = views_of(companion);
    let device = companion.device();
    let hosts = &device.pairing().hosts;
    let write = hosts.fail_hosts_write();
    let reread = hosts.fail_the_read_after_a_failed_write();
    let (answered, after, waiting) = forgotten_by_hand(companion, &before, &reference).await;
    drop(reread);
    drop(write);
    let told = answered.expect_err("the forget did not come to proof");
    assert!(
        told["message"]
            .as_str()
            .is_some_and(|words| words.contains("did not finish forgetting the host: try again.")),
        "the answer says that the step read the host as listed: {told}"
    );
    assert_eq!(
        listed_by(companion).len(),
        1,
        "the host is still listed: the removal did not write"
    );
    assert!(
        !after.keeper && !after.connected,
        "the connection is ended as for a removal that is proved: {after:?}"
    );
    assert!(
        after.choice > before.choice,
        "the choice number moved, so a keeper that connects late is refused as stale"
    );
    assert!(
        !after.words.contains("you forgot"),
        "the connection's state says nothing of a host that was forgotten: {}",
        after.words
    );

    draft.preserved(false);
    waiting.release();
    first.stop().await;
}

/// A choice by hand over a file that is invalid, whose write renames the file into place and fails
/// at the flush, is remembered as the file that stands holds it. The connection to the host that the
/// file named before, which it no longer names, is ended and its session links are let go before any
/// decision can choose.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_choice_by_hand_whose_flush_fails_over_an_invalid_file_is_remembered_as_the_file_holds_it()
 {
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
    assert!(
        until_connected(companion, TAKEN_WITHIN).await,
        "the connection to the first host is up"
    );
    std::fs::write(phone.data.path().join("command-host"), "not a host")
        .expect("the file is damaged");
    let before = views_of(companion);
    assert!(
        matches!(before.file, UseRead::Invalid(_)),
        "the file is invalid: {before:?}"
    );

    let reference = reference_for(companion, &second);
    let chosen = companion
        .device()
        .host_by_reference(&reference)
        .expect("the list is read")
        .expect("the second host is listed");
    let refused_flush = kr_flush::testing::refuse_flushes_of(phone.data.path());
    let (answered, after, decision) = chosen_by_hand(companion, &before, &reference).await;
    drop(refused_flush);
    answered.expect_err("the choice is refused");
    assert!(
        matches!(
            &after.file,
            UseRead::State(held) if held.in_use == Some(Mark::of(&PairingId::of(&chosen)))
        ),
        "the file that stands holds the choice: {after:?}"
    );
    assert!(after.known, "the choice is known");
    assert_eq!(
        after.remembered,
        Some(PairingId::of(&chosen)),
        "the remembered choice is the file's"
    );
    assert!(
        !after.keeper && !after.connected,
        "the connection to the first host is ended: {after:?}"
    );
    assert!(
        after.choice > before.choice,
        "the choice number moved, so a keeper that connects late is refused as stale"
    );
    assert!(
        after.links > before.links,
        "the session links were let go with the first host"
    );
    decision.release();
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&second)),
        "the decision takes up the host that the file names"
    );
    first.stop().await;
    second.stop().await;
}

/// A choice that is refused before it writes anything still ends the act in the settle step: a
/// connection to a host that the file does not name, as an earlier file that a power loss brought
/// back does not, ends, and nothing says that the connection stands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_choice_still_ends_the_connection_that_the_file_does_not_name() {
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
    let record = companion
        .device()
        .host_by_reference(&reference_for(companion, &host))
        .expect("the list is read")
        .expect("the host is listed");
    let UseRead::State(held) = companion.device().use_read() else {
        panic!("the file reads");
    };
    let none = UseState {
        in_use: None,
        seen: held.seen,
    };
    std::fs::write(phone.data.path().join("command-host"), none.to_bytes())
        .expect("the earlier file is back");
    let before = views_of(companion);
    assert!(before.connected && before.keeper, "{before:?}");

    let mut stale = record;
    stale.device_id = DeviceId::new(kr_ipc::new_uuid());
    let (refused, after, decision) = refused_choice(companion, &before, stale).await;
    assert!(refused, "the choice is refused");
    assert_eq!(
        after.file,
        UseRead::State(none),
        "a refused choice writes nothing"
    );
    assert!(after.known, "the choice is known");
    assert_eq!(
        after.remembered, None,
        "what is remembered follows the file"
    );
    assert!(
        !after.keeper && !after.connected,
        "the connection that the file does not name is ended: {after:?}"
    );
    assert!(
        after.choice > before.choice,
        "the choice number moved, so a keeper that connects late is refused as stale"
    );
    assert!(
        after.links > before.links,
        "the session links were let go with the host"
    );
    assert!(
        !after.words.contains("is reaching"),
        "no words of the ended choice stand: {after:?}"
    );
    decision.release();
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        in_use(companion),
        None,
        "no decision takes a host that the file does not name"
    );
    host.stop().await;
}

/// A choice whose keeper the settle step ends in the same hold lets the session links go a second
/// time where the memory named no pairing before the step: once with the choice, and once where the
/// step ends the keeper of a pairing that the file no longer names, though no pairing was left. The
/// file is damaged inside the choice, after its keeper began and before the step reads the file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_choice_whose_keeper_the_step_ends_lets_the_links_go_again_where_no_pairing_was_remembered()
 {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    let record = list_without_an_application(data.path(), &host, "Studio");
    let file = UseState {
        in_use: None,
        seen: marks_of(std::slice::from_ref(&record)),
    };
    std::fs::write(data.path().join("command-host"), file.to_bytes()).expect("the file is made");
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    let state = companion.app.state::<companion_tauri::AppState>();
    let reference = reference_for(companion, &host);
    let before = views_of(companion);
    assert!(
        before.known && before.remembered.is_none(),
        "the memory names no pairing before the choice: {before:?}"
    );

    let mut at_cleanup = state.hold_the_choice_at(ChoicePoint::BeforeCleanup);
    let choosing = companion.start_call("hosts_use", json!({ "reference": reference }));
    tokio::time::timeout(TAKEN_WITHIN, at_cleanup.reached())
        .await
        .expect("the choice reached the place where the earlier sessions are let go");
    std::fs::write(phone.data.path().join("command-host"), "not a host")
        .expect("the file is damaged");
    let later = state.hold_the_choice_at(ChoicePoint::BeforeGate);
    at_cleanup.release();
    let _told = tokio::time::timeout(TAKEN_WITHIN, choosing)
        .await
        .expect("the choice is told within its bound")
        .expect("the choice's call ends");

    let after = views_of(companion);
    assert!(
        !after.keeper,
        "the step ended the keeper of the host that the file no longer names: {after:?}"
    );
    assert!(
        after.links == before.links + 2,
        "the links were let go with the choice and again where the step ended its keeper: {before:?} then {after:?}"
    );
    later.release();
    host.stop().await;
}

/// The step compares pairings and never hosts: a connection for the earlier pairing of a host ends
/// when the file names the host's later pairing, though the host is the same. The first pairing is
/// made by the pairing flow, so that the host knows this device and the connection is really up; a
/// record that the host never issued is never reached.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_connection_for_the_earlier_pairing_of_a_host_ends_when_the_file_names_its_later_pairing()
{
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let phone = unpaired_phone_controlled(&host, &LinkControl::new());
    let companion = &phone.companion;
    pair(&phone, &host, &owner, &[ActionRight::SessionView]).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host)),
        "the first pairing is taken up"
    );
    until_no_choice_is_under_way(companion).await;
    assert!(
        until_connected(companion, TAKEN_WITHIN).await,
        "the connection for the first pairing is up"
    );
    let first = listed_by(companion)
        .pop()
        .expect("the first pairing is listed");
    let old = PairingId::of(&first);
    let state = companion.app.state::<companion_tauri::AppState>();
    assert!(
        state.contact_owner().keeps_pairing(&old),
        "a keeper runs for the first pairing"
    );

    // The host is paired with again, and the file names the later pairing, as a file written by
    // another process does.
    let mut again = first.clone();
    again.device_id = DeviceId::new(kr_ipc::new_uuid());
    let new = PairingId::of(&again);
    companion
        .device()
        .pairing()
        .hosts
        .record(again.clone())
        .expect("the host is paired with again");
    let later = UseState {
        in_use: Some(Mark::of(&new)),
        seen: marks_of(&[first, again.clone()]),
    };
    std::fs::write(phone.data.path().join("command-host"), later.to_bytes())
        .expect("the file names the later pairing");
    let before = views_of(companion);

    let mut stale = again;
    stale.device_id = DeviceId::new(kr_ipc::new_uuid());
    let (refused, after, decision) = refused_choice(companion, &before, stale).await;
    assert!(refused, "the choice is refused");
    assert_eq!(
        after.remembered,
        Some(new),
        "what is remembered is the pairing that the file names"
    );
    assert!(
        !state.contact_owner().keeps_pairing(&old),
        "the keeper of the earlier pairing is ended, though its host is the same"
    );
    assert!(
        !after.keeper && !after.connected,
        "the connection for the earlier pairing is ended: {after:?}"
    );
    assert!(
        after.choice > before.choice,
        "the choice number moved, so a keeper that connects late is refused as stale"
    );
    decision.release();
    host.stop().await;
}

/// A decision that moves the choice to the newest pairing of its host and cannot write the file
/// starts no keeper: the file names no listed pairing, so no dial reaches the host for the newer
/// pairing. A directory stands where the choice is staged, so the write fails before its rename
/// and the file is as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_to_the_newest_pairing_whose_write_fails_before_the_rename_starts_no_keeper() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let control = LinkControl::new();
    let phone = unpaired_phone_controlled(&host, &control);
    let companion = &phone.companion;
    pair(&phone, &host, &owner, &[ActionRight::SessionView]).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host)),
        "the first pairing is taken up"
    );
    until_no_choice_is_under_way(companion).await;
    assert!(
        until_connected(companion, TAKEN_WITHIN).await,
        "the connection for the first pairing is up"
    );
    let mut again = listed_by(companion)
        .pop()
        .expect("the first pairing is listed");
    again.device_id = DeviceId::new(kr_ipc::new_uuid());
    let new = PairingId::of(&again);
    let file = companion.device().use_read();
    let dialled = control.dialled();

    // The decision that the new pairing wakes reaches the point after the owner took the choice
    // only where it makes a keeper ready.
    let state = companion.app.state::<companion_tauri::AppState>();
    std::fs::create_dir(phone.data.path().join("command-host.new"))
        .expect("the staged file's place is taken");
    let mut made_ready = state.hold_the_choice_at(ChoicePoint::BeforeCleanup);
    companion
        .device()
        .pairing()
        .hosts
        .record(again)
        .expect("the host is paired with again");
    assert_eq!(
        listed_by(companion)
            .iter()
            .map(PairingId::of)
            .collect::<Vec<_>>(),
        [new],
        "the newer pairing replaces the first in the list"
    );
    let handle = companion.app.handle().clone();
    let asked = tokio::spawn(async move { companion_tauri::hosts::take_up_now(&handle).await });
    // The decision can only answer after it passes the point where a keeper would pause.
    let started = tokio::select! {
        biased;
        () = made_ready.reached() => true,
        result = asked => {
            result.expect("the decision's ask ran");
            false
        }
        () = tokio::time::sleep(TAKEN_WITHIN) => panic!("the decision did not finish"),
    };
    assert!(
        !started,
        "a keeper was made ready for the newer pairing whose choice could not be written"
    );
    assert!(
        tokio::time::timeout(QUIET, made_ready.reached())
            .await
            .is_err(),
        "a retry started a keeper despite the failed write"
    );
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        control.dialled(),
        dialled,
        "a dial reached the host after the write failed"
    );
    assert_eq!(
        companion.device().use_read(),
        file,
        "the failed write left the file as it was"
    );
    host.stop().await;
}

/// A list of hosts that cannot be read, where the step reads it, makes the choice not known and ends
/// the connection: nothing reads that as none, and no command is routed. The host in use comes back
/// with the list.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_list_that_cannot_be_read_at_the_step_ends_the_connection_and_leaves_the_choice_not_known()
 {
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
    let record = companion
        .device()
        .host_by_reference(&reference_for(companion, &host))
        .expect("the list is read")
        .expect("the host is listed");
    let list = phone.data.path().join(HOSTS_DIRECTORY).join("hosts.json");
    let aside = spoil_the_list(&list);
    // `known` reads the list again, so a spoiled list reads as not known with no decision made: the
    // baseline is read once the list is spoiled, and says that the keeper and the connection still
    // stand. A decision between the spoil and the baseline would end them, and fails here.
    let before = views_of(companion);
    assert!(
        before.keeper && before.held && before.connected && !before.known,
        "the connection stands over the spoiled list until a step reads it: {before:?}"
    );

    let mut stale = record;
    stale.device_id = DeviceId::new(kr_ipc::new_uuid());
    let (refused, after, decision) = refused_choice(companion, &before, stale).await;
    assert!(refused, "the choice is refused");
    assert!(
        !after.known && after.remembered.is_none(),
        "a list that cannot be read is not none: {after:?}"
    );
    assert!(
        !after.keeper && !after.connected,
        "the connection ends where nothing says which host is in use: {after:?}"
    );
    assert!(
        after.choice > before.choice,
        "the choice number moved, so a keeper that connects late is refused as stale"
    );
    assert!(
        after.links > before.links,
        "the session links were let go with the host"
    );
    let state = companion.app.state::<companion_tauri::AppState>();
    assert!(
        state.paired_context().is_err(),
        "no command is routed while the choice is not known"
    );

    mend_the_list(&list, &aside);
    decision.release();
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host)),
        "the host in use comes back with the list"
    );
    host.stop().await;
}

/// The step's own read is the one read that fails: a choice by hand has read the records and written
/// the file, and is held before its cleanup, when the list is spoiled. The step then cannot read the
/// list, so it ends the choice that the act itself made, the choice is not known, and no command is
/// routed; the host comes back with the list.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_list_that_fails_only_at_the_step_after_a_choice_ended_leaves_the_choice_not_known() {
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
    let state = companion.app.state::<companion_tauri::AppState>();
    let reference = reference_for(companion, &host);
    let list = phone.data.path().join(HOSTS_DIRECTORY).join("hosts.json");
    let before = views_of(companion);
    assert!(
        before.keeper && before.held && before.connected,
        "a keeper runs and holds the live connection before the act: {before:?}"
    );

    // The choice waits before the gate; the baseline is read again there, and the decision that its
    // end wakes is held from before the first hold is let go until the last assertion.
    let mut at_the_gate = state.hold_the_choice_at(ChoicePoint::BeforeGate);
    let choosing = companion.start_call("hosts_use", json!({ "reference": reference }));
    tokio::time::timeout(TAKEN_WITHIN, at_the_gate.reached())
        .await
        .expect("the choice reaches the gate");
    unmoved_since(&before, &views_of(companion));
    let mut cleanup = state.hold_the_choice_at(ChoicePoint::BeforeCleanup);
    let decision = state.hold_the_choice_at(ChoicePoint::BeforeGate);
    at_the_gate.release();
    tokio::time::timeout(TAKEN_WITHIN, cleanup.reached())
        .await
        .expect("the choice reaches its cleanup, having read and written what it needs");
    let aside = spoil_the_list(&list);
    cleanup.release();
    // What the call answers is not held: the step may have ended the choice that it made.
    let _ = tokio::time::timeout(TAKEN_WITHIN, choosing)
        .await
        .expect("the choice is told within its bound")
        .expect("the choice's task ran");
    let after = views_of(companion);
    assert!(
        !after.known && after.remembered.is_none(),
        "a list that cannot be read at the step is not none: {after:?}"
    );
    assert!(
        !after.keeper && !after.held && !after.connected,
        "the keeper ends and no connection stays where nothing says which host is in use: {after:?}"
    );
    assert!(
        after.choice > before.choice + 1,
        "the step ended the choice that the act made, after the act's own end of the earlier one: {} then {}",
        before.choice,
        after.choice
    );
    // The act's own choice lets the links go once; a second let-go is the step's.
    assert!(
        after.links >= before.links + 2,
        "the session links were let go by the act and again by the step: {} then {}",
        before.links,
        after.links
    );
    assert_eq!(
        (after.opened, after.ambient),
        (0, 0),
        "no link of the earlier host stands: {after:?}"
    );
    assert!(
        state.paired_context().is_err(),
        "no command is routed while the choice is not known"
    );

    mend_the_list(&list, &aside);
    decision.release();
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host)),
        "the host in use comes back with the list"
    );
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
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    taken_up(companion).await;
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
    taken_up(companion).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host)),
        "the new pairing is taken up"
    );
    until_no_choice_is_under_way(companion).await;
    let state = companion.app.state::<companion_tauri::AppState>();
    let chosen = state.contact_owner().stand().choice;
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        state.contact_owner().stand().choice,
        chosen,
        "a later decision chooses nothing again"
    );
    host.stop().await;
}

/// A pairing that was seen and then forgotten stays in what is seen, so a pairing that comes back
/// with the same three identities is not owed: of the two pairings listed only the other one is
/// owed, and it is taken.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forgotten_pairing_that_comes_back_with_the_same_identities_stays_seen_and_is_not_taken()
{
    let owner = DeviceKeys::generate().expect("keys");
    let a = Host::start(&owner).await;
    let b = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    let record_a = list_without_an_application(data.path(), &a, "A");
    let seen_a = UseState {
        in_use: None,
        seen: marks_of(std::slice::from_ref(&record_a)),
    };
    std::fs::write(data.path().join("command-host"), seen_a.to_bytes()).expect("the file is made");
    let phone = phone_on(data, &a).await;
    let companion = &phone.companion;
    let state = companion.app.state::<companion_tauri::AppState>();
    // The start's own decision has ended over the one pairing that is listed and seen: it took
    // nothing. B is listed after it, by a direct write that wakes no decision, so A (seen) and B (not
    // seen) are listed with none in use when the next decision reads the list, and only B is owed.
    let record_b = paired_with(&b, "B");
    companion
        .device()
        .pairing()
        .hosts
        .record(record_b.clone())
        .expect("B is listed");

    // The decision waits before the gate while A is forgotten and comes back.
    let mut waiting = state.hold_the_choice_at(ChoicePoint::BeforeGate);
    let handle = companion.app.handle().clone();
    let asked = tokio::spawn(async move { companion_tauri::hosts::take_up_now(&handle).await });
    tokio::time::timeout(TAKEN_WITHIN, waiting.reached())
        .await
        .expect("the decision reaches the gate");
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
    // The decision then waits at its start, and the next one that its write wakes waits there after
    // it: what the first writes is read before another decision can repair it.
    let mut at_start = state.hold_the_choice_at(ChoicePoint::BeforeStart);
    waiting.release();
    tokio::time::timeout(TAKEN_WITHIN, at_start.reached())
        .await
        .expect("the decision reaches its start");
    let next = state.hold_the_choice_at(ChoicePoint::BeforeStart);
    at_start.release();
    // The write is read by what stands, not by the end of the ask: the ask is answered by the
    // decision that begins after it, and where the start's own decision was still under way when
    // the ask was made that is the decision after this one, which waits at its start until `next`
    // is let go. The ask is joined after that.
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&b)),
        "the only pairing owed is taken, and the one that came back is not"
    );
    assert_eq!(
        companion.device().use_read(),
        UseRead::State(UseState {
            in_use: Some(Mark::of(&PairingId::of(&record_b))),
            seen: marks_of(&[record_b, record_a]),
        }),
        "the forgotten pairing stays seen beside the one that was taken"
    );
    next.release();
    tokio::time::timeout(TAKEN_WITHIN, asked)
        .await
        .expect("the decision ends")
        .expect("the ask ends");
    a.stop().await;
    b.stop().await;
}

/// A pairing that was seen leaves the list by a way that writes nothing to the file (the store
/// removes it, which only a case can do). The next decision keeps it in what was seen, so a host
/// that gives the same identities again is not taken by itself. A decision that does write, to take
/// a second pairing that is owed while the first is gone, keeps it in what it writes too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_seen_pairing_that_the_store_removed_stays_seen_and_is_not_taken_when_it_returns() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let other = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    let record = list_without_an_application(data.path(), &host, "Studio");
    let seen = UseState {
        in_use: None,
        seen: marks_of(std::slice::from_ref(&record)),
    };
    std::fs::write(data.path().join("command-host"), seen.to_bytes()).expect("the file is made");
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;

    companion
        .device()
        .pairing()
        .hosts
        .forget(declared_by(&host))
        .expect("the store removes the pairing");
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        companion.device().use_read(),
        UseRead::State(seen.clone()),
        "the decision kept the digest of the pairing that no record names"
    );

    // A second pairing arrives while the first is gone. It is owed, so the decision that takes it
    // writes the file, and what it writes still holds the digest of the first: a write that drops
    // the entries that no record names loses it here, where the decision above wrote nothing.
    let second = paired_with(&other, "Desk");
    companion
        .device()
        .pairing()
        .hosts
        .record(second.clone())
        .expect("a second pairing arrives while the first is gone");
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&other)),
        "the second pairing is owed and is taken"
    );
    let both_seen = UseState {
        in_use: Some(Mark::of(&PairingId::of(&second))),
        seen: marks_of(&[record.clone(), second]),
    };
    assert_eq!(
        companion.device().use_read(),
        UseRead::State(both_seen.clone()),
        "the write that took the second pairing kept the digest of the pairing that no record names"
    );

    companion
        .device()
        .pairing()
        .hosts
        .record(record)
        .expect("the first pairing is recorded again with the same identities");
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        companion.device().use_read(),
        UseRead::State(both_seen),
        "the pairing that came back is seen, so nothing is taken and the second host stays in use"
    );
    assert_eq!(
        in_use(companion),
        Some(declared_by(&other)),
        "the host in use is the second one"
    );
    host.stop().await;
    other.stop().await;
}

/// Whether the file that keeps the host in use holds the pairing `record` as seen.
fn is_seen(companion: &Companion, record: &PairedHost) -> bool {
    matches!(
        companion.device().use_read(),
        UseRead::State(state) if state.seen.contains(&Mark::of(&PairingId::of(record)))
    )
}

/// Waits until no attempt's file stands in the records of `companion`, for at most `within`.
async fn until_no_attempt_stands(companion: &Companion, within: Duration) -> bool {
    tokio::time::timeout(within, async {
        loop {
            if matches!(
                companion.device().pairing().hosts.waiting_attempt(),
                Ok(None)
            ) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .is_ok()
}

/// How long a task of the first application is given to end.
const TASK_ENDS_WITHIN: Duration = Duration::from_secs(10);

/// Waits until `task` is gone, for at most [`TASK_ENDS_WITHIN`].
async fn until_gone(task: tauri::async_runtime::JoinHandle<()>, name: &str) {
    let _ended = tokio::time::timeout(TASK_ENDS_WITHIN, task)
        .await
        .unwrap_or_else(|_| panic!("the {name} of the first application ended within its bound"));
}

/// Ends what runs in `companion` as the end of a process does: first the task that decides, so that
/// none begins; then the choice that is under way and the blocking task of the decision, which the
/// task that decides only waits for, and the task that keeps the connection. Each wait has a bound.
async fn ended(companion: &Companion) {
    let state = companion.app.state::<companion_tauri::AppState>();
    if let Some(task) = state.takeup().end_task() {
        until_gone(task, "decision task").await;
    }
    until_no_choice_is_under_way(companion).await;
    if let Some(task) = state.takeup().blocking_task() {
        until_gone(task, "decision's blocking task").await;
    }
    if let Some(task) = state.contact_owner().end_task() {
        until_gone(task, "keeper").await;
    }
}

/// The application started again over the records of `phone`, as a launch after the first
/// application ended: its decision task and its keeper are ended and joined first, so no task of
/// the first application stands beside the second.
async fn started_again(phone: &Phone) -> Companion {
    ended(&phone.companion).await;
    Companion::start(
        phone.data.path(),
        support::parts(Arc::clone(&phone.secrets), Arc::clone(&phone.room)),
        Arc::new(NoOwner),
        StubIntake::holding("", false),
    )
}

/// Ending the task that decides leaves the blocking part of a decision that is under way alive, and
/// the suite joins that part itself: it is gone once the choice that holds it is let go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_blocking_part_of_a_decision_outlives_the_task_that_waits_for_it_and_is_joined() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    let state = companion.app.state::<companion_tauri::AppState>();
    until_no_choice_is_under_way(companion).await;

    let mut hold = state.hold_the_choice_at(ChoicePoint::BeforeStart);
    state.takeup().wake();
    tokio::time::timeout(TAKEN_WITHIN, hold.reached())
        .await
        .expect("a decision reached the pause");
    let task = state
        .takeup()
        .end_task()
        .expect("the task that decides stands");
    until_gone(task, "decision task").await;
    let blocking = state
        .takeup()
        .blocking_task()
        .expect("the decision's blocking task is kept");
    assert!(
        !blocking.inner().is_finished(),
        "the blocking part outlives the task that waited for it"
    );

    hold.release();
    until_gone(blocking, "decision's blocking task").await;
    host.stop().await;
}

/// A forget ends the attempt that waits for the host, in the hold that removes the host's record:
/// a later start has no attempt to resume, so no record of a host that the person forgot comes
/// back, and nothing is taken up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forget_ends_the_attempt_that_waits_for_the_host() {
    let owner = DeviceKeys::generate().expect("keys");
    let kept = Host::start(&owner).await;
    let waited_for = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    let record_kept = list_without_an_application(data.path(), &kept, "Studio");
    let record_waited_for = list_without_an_application(data.path(), &waited_for, "Desk");
    let file = UseState {
        in_use: Some(Mark::of(&PairingId::of(&record_kept))),
        seen: marks_of(&[record_kept, record_waited_for.clone()]),
    };
    std::fs::write(data.path().join("command-host"), file.to_bytes()).expect("the file is made");
    let phone = phone_on(data, &kept).await;
    let companion = &phone.companion;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&kept)),
        "the first host is the one in use"
    );
    let device = companion.device();
    device
        .pairing()
        .hosts
        .keep_attempt(&attempt_for(&record_waited_for))
        .expect("an attempt waits for the second host");

    companion
        .call(
            "hosts_forget",
            json!({ "reference": reference_for(companion, &waited_for) }),
        )
        .expect("the second host is forgotten");
    assert!(
        matches!(device.pairing().hosts.waiting_attempt(), Ok(None)),
        "the forget ended the attempt that waited for the host"
    );
    companion
        .call(
            "hosts_forget",
            json!({ "reference": reference_for(companion, &kept) }),
        )
        .expect("the host in use is forgotten");
    assert_eq!(in_use(companion), None);

    let restarted = started_again(&phone).await;
    taken_up(&restarted).await;
    until_no_choice_is_under_way(&restarted).await;
    assert!(
        listed_by(&restarted).is_empty(),
        "no record of a forgotten host comes back"
    );
    assert_eq!(in_use(&restarted), None, "nothing is taken up");
    assert!(
        matches!(
            restarted.device().pairing().hosts.waiting_attempt(),
            Ok(None)
        ),
        "no attempt is left to resume"
    );
    kept.stop().await;
    waited_for.stop().await;
}

/// A forget whose removal of the waiting attempt cannot be flushed ends the attempt, removes the
/// record, and says that the host is forgotten and may come back after a restart. The file that
/// stands holds the host's mark, and the one record that stays listed is the host in use, which is
/// left as it is. The answer follows what the settle step read of the list, with the flush of the
/// records' folder refused. The case reads no clean-up of the desk, the transfers or the drafts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forget_whose_removal_of_the_waiting_attempt_cannot_be_flushed_says_the_host_may_come_back()
 {
    let owner = DeviceKeys::generate().expect("keys");
    let kept = Host::start(&owner).await;
    let waited_for = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    let record_kept = list_without_an_application(data.path(), &kept, "Studio");
    let record_waited_for = list_without_an_application(data.path(), &waited_for, "Desk");
    let file = UseState {
        in_use: Some(Mark::of(&PairingId::of(&record_kept))),
        seen: marks_of(&[record_kept, record_waited_for.clone()]),
    };
    std::fs::write(data.path().join("command-host"), file.to_bytes()).expect("the file is made");
    let phone = phone_on(data, &kept).await;
    let companion = &phone.companion;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&kept)),
        "the first host is the one in use"
    );
    until_no_choice_is_under_way(companion).await;
    let device = companion.device();
    device
        .pairing()
        .hosts
        .keep_attempt(&attempt_for(&record_waited_for))
        .expect("an attempt waits for the second host");
    let reference = reference_for(companion, &waited_for);

    let refused_flush =
        kr_flush::testing::refuse_flushes_of(phone.data.path().join(HOSTS_DIRECTORY));
    let told = companion.call("hosts_forget", json!({ "reference": reference }));
    drop(refused_flush);
    let refusal = told.expect_err("the forget could not prove its removal");
    assert!(
        refusal["message"].as_str().is_some_and(|words| words
            .contains("this computer forgot the host.")
            && !words.contains("data for the host")
            && words.contains("The host may come back after a restart.")
            && !words.contains("try again")),
        "the forget says that the host is forgotten and may come back, and says nothing of the data: {refusal}"
    );
    assert!(
        matches!(device.pairing().hosts.waiting_attempt(), Ok(None)),
        "the attempt that waited for the host is ended"
    );
    // The answer says that the host may come back, and is given only where the file holds the host's
    // mark, which no pairing made from the attempt can get past. The file is read as it stands.
    let records: serde_json::Value = serde_json::from_slice(
        &std::fs::read(phone.data.path().join(HOSTS_DIRECTORY).join("hosts.json"))
            .expect("the records are read"),
    )
    .expect("the records are a file of JSON");
    assert!(
        records["forgotten"]
            .as_array()
            .is_some_and(|marks| marks.contains(&json!(declared_by(&waited_for)))),
        "the file holds the mark of the host that was forgotten: {records}"
    );
    assert_eq!(
        listed_by(companion)
            .iter()
            .map(|record| record.host_device_id)
            .collect::<Vec<_>>(),
        [declared_by(&kept)],
        "the one record that stays listed is the host in use"
    );
    assert_eq!(
        in_use(companion),
        Some(declared_by(&kept)),
        "the host in use is left as it is"
    );
    kept.stop().await;
    waited_for.stop().await;
}

/// A direct invitation of `host` is read into the phone's pasted slot, as a person pastes it, and
/// no pairing starts. Says which invitation it is.
async fn pasted_invitation_of(phone: &Phone, host: &Host, owner: &DeviceKeys) -> InvitationId {
    let mut client = host.client().await;
    let invited = calls::invite_direct(
        host.environment_id,
        &mut client,
        InviteGrantKind::SessionInvitation,
        &proposal(&[ActionRight::SessionView]),
        &Signer::OwnerDevice(owner),
    )
    .await
    .expect("a direct invitation");
    let InviteEntry::Direct { qr_text } = &invited.entry else {
        panic!("a direct invitation");
    };
    phone.paste.copy(qr_text.as_str(), false);
    phone
        .companion
        .call("pairing_paste", json!({}))
        .expect("the invitation is read");
    invited.invitation_id
}

/// The owner of `host` withdraws `invitation`, which no pairing used, so that the host offers none
/// and can issue another: a host offers one invitation at a time.
async fn withdrawn(host: &Host, invitation: InvitationId) {
    let mut client = host.client().await;
    calls::cancel(host.environment_id, &mut client, invitation, false)
        .await
        .expect("the owner withdraws the invitation");
}

/// The change of pairing state can also wake a connection to the listed host. Keep that
/// connection back, but wait for the invited host's own dial, before it can reach the host.
async fn hold_invited_dial(
    companion: &Companion,
    control: &LinkControl,
    invited: &Host,
) -> IntroduceHold {
    control.hold();
    let dial = control.hold_next_introduce_of(&invited.network().endpoint_id());
    companion
        .call("pairing_start_read", json!({}))
        .expect("the attempt starts");
    tokio::time::timeout(TAKEN_WITHIN, async {
        while !dial.is_reached() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the invited host's dial reached the introduction");
    let state = companion.device().view().state;
    assert_eq!(
        state,
        AttemptState::Working {
            stage: Stage::ReachingHost,
        },
        "the attempt waits on the network before it keeps its file"
    );
    assert_eq!(control.surfaces_opened(), 0);
    match companion.device().pairing().hosts.waiting_attempt() {
        Ok(None) => {}
        Ok(Some(_)) => panic!("the attempt already stored a file while its dial was held"),
        Err(error) => panic!("the waiting attempt could not be read: {:?}", error.kind),
    }
    dial
}

/// A forget stops the attempt that waits on the network, and waits for its end: the computer that
/// the attempt was to pair with is not recorded, and a pairing that the person starts after the
/// forget is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forget_stops_an_attempt_that_waits_on_the_network_and_a_later_pairing_records() {
    let owner = DeviceKeys::generate().expect("keys");
    let listed = Host::start(&owner).await;
    let waited_for = Host::start(&owner).await;
    let control = LinkControl::new();
    let phone = unpaired_phone_controlled(&waited_for, &control);
    let companion = &phone.companion;
    // The start's own decision ends before the host is listed by a direct write.
    until_no_choice_is_under_way(companion).await;
    companion
        .device()
        .pairing()
        .hosts
        .record(paired_with(&listed, "Desk"))
        .expect("the first host is listed");

    let offered = pasted_invitation_of(&phone, &waited_for, &owner).await;
    let dial = hold_invited_dial(companion, &control, &waited_for).await;

    companion
        .call(
            "hosts_forget",
            json!({ "reference": reference_for(companion, &listed) }),
        )
        .expect("the first host is forgotten");
    assert!(
        matches!(companion.device().view().state, AttemptState::Idle),
        "the forget ended the attempt and waited for its end"
    );
    dial.release();
    control.stop_holding();
    control.release_all();
    tokio::time::sleep(QUIET).await;
    assert_eq!(
        control.surfaces_opened(),
        0,
        "the stopped dial never continued"
    );
    assert!(
        listed_by(companion).is_empty(),
        "no computer is recorded by the attempt that the forget stopped"
    );
    assert!(
        matches!(
            companion.device().pairing().hosts.waiting_attempt(),
            Ok(None)
        ),
        "the stopped attempt left no file"
    );

    // The invitation that the stopped attempt held is still on offer, and a host offers one at a
    // time: the owner withdraws it before the person starts the later pairing.
    withdrawn(&waited_for, offered).await;
    pair(&phone, &waited_for, &owner, &[ActionRight::SessionView]).await;
    assert_eq!(
        listed_by(companion)
            .iter()
            .map(|each| each.host_device_id)
            .collect::<Vec<_>>(),
        vec![declared_by(&waited_for)],
        "a pairing started after the forget records its computer"
    );
    listed.stop().await;
    waited_for.stop().await;
}

/// A forget whose stop of an attempt on the network cannot be proved durable does not go on. The
/// attempt has stored no file, so the stop flushes the records' folder to say that none stands, and
/// flushes it again when it clears: with the flush of that folder refused both are not proved, and
/// the stop is not protected. The forget is refused with the stop's own words and says nothing of a
/// host forgotten, the attempt has ended, and the host stays listed. A forget asked once the flush
/// works goes through, and a pairing that the person starts after it records its computer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forget_that_cannot_prove_the_stop_of_an_attempt_on_the_network_does_not_go_on() {
    let owner = DeviceKeys::generate().expect("keys");
    let listed = Host::start(&owner).await;
    let waited_for = Host::start(&owner).await;
    let control = LinkControl::new();
    let phone = unpaired_phone_controlled(&waited_for, &control);
    let companion = &phone.companion;
    // The start's own decision ends before the host is listed by a direct write.
    until_no_choice_is_under_way(companion).await;
    companion
        .device()
        .pairing()
        .hosts
        .record(paired_with(&listed, "Desk"))
        .expect("the first host is listed");

    let offered = pasted_invitation_of(&phone, &waited_for, &owner).await;
    let dial = hold_invited_dial(companion, &control, &waited_for).await;

    let refused_flush =
        kr_flush::testing::refuse_flushes_of(phone.data.path().join(HOSTS_DIRECTORY));
    let told = companion.call(
        "hosts_forget",
        json!({ "reference": reference_for(companion, &listed) }),
    );
    drop(refused_flush);
    let refusal = told.expect_err("the stop of the attempt could not be proved");
    let words = refusal["message"].as_str().unwrap_or_default();
    assert!(
        !words.contains("forgot the host") && !words.contains("data for the host is gone"),
        "a forget that did not go on says nothing of a host forgotten: {refusal}"
    );
    assert!(
        matches!(companion.device().view().state, AttemptState::Idle),
        "the stop ended the attempt"
    );
    dial.release();
    control.stop_holding();
    control.release_all();
    tokio::time::sleep(QUIET).await;
    assert_eq!(
        control.surfaces_opened(),
        0,
        "the stopped dial never continued"
    );
    assert_eq!(
        listed_by(companion)
            .iter()
            .map(|each| each.host_device_id)
            .collect::<Vec<_>>(),
        vec![declared_by(&listed)],
        "the host stays listed and the stopped attempt records no computer"
    );

    companion
        .call(
            "hosts_forget",
            json!({ "reference": reference_for(companion, &listed) }),
        )
        .expect("the host is forgotten once the flush works");
    assert!(
        listed_by(companion).is_empty(),
        "the host is forgotten by the forget that was asked again"
    );
    // The invitation that the stopped attempt held is still on offer, and a host offers one at a
    // time: the owner withdraws it before the person starts the later pairing.
    withdrawn(&waited_for, offered).await;
    pair(&phone, &waited_for, &owner, &[ActionRight::SessionView]).await;
    assert_eq!(
        listed_by(companion)
            .iter()
            .map(|each| each.host_device_id)
            .collect::<Vec<_>>(),
        vec![declared_by(&waited_for)],
        "a pairing started after the forget records its computer"
    );
    listed.stop().await;
    waited_for.stop().await;
}

async fn waiting_to_forget() -> (Phone, Host, Host, support::Awaiting) {
    let owner = DeviceKeys::generate().expect("keys");
    let listed = Host::start(&owner).await;
    let waited_for = Host::start(&owner).await;
    let phone = unpaired_phone(&waited_for);
    let companion = &phone.companion;
    // The start's own decision ends before the host is listed by a direct write.
    until_no_choice_is_under_way(companion).await;
    let device = companion.device();
    let hosts = &device.pairing().hosts;
    hosts
        .record(paired_with(&listed, "Desk"))
        .expect("the first host is listed");
    let awaiting = awaiting_under(
        &phone,
        &waited_for,
        &owner,
        proposal(&[ActionRight::SessionView]),
    )
    .await;
    assert!(
        matches!(hosts.waiting_attempt(), Ok(Some(_))),
        "the attempt has stored its file while it waits for the owner"
    );

    (phone, listed, waited_for, awaiting)
}

/// A forget over a stop whose first call proved its mark durable and whose second call found the
/// file marked and could not prove it again goes on: the mark of the first call protects the stop,
/// and a clear whose removal ran and whose proof failed is no reason to stop the forget.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forget_goes_on_over_a_stop_whose_first_mark_was_proved_and_whose_second_flush_fails() {
    let (phone, listed, waited_for, _awaiting) = waiting_to_forget().await;
    let companion = &phone.companion;
    let device = companion.device();
    let hosts = &device.pairing().hosts;
    let refused_flush = hosts.fail_folder_flush();
    let told = companion
        .call_within(
            "hosts_forget",
            json!({ "reference": reference_for(companion, &listed) }),
            TAKEN_WITHIN,
        )
        .await;
    drop(refused_flush);
    assert!(told.is_ok(), "a durable mark protects the stop: {told:?}");
    assert!(
        listed_by(companion).is_empty(),
        "the host is forgotten by the forget that went on"
    );
    assert!(
        matches!(companion.device().view().state, AttemptState::Idle),
        "the stop ended the attempt"
    );
    assert!(
        matches!(hosts.waiting_attempt(), Ok(None)),
        "the stopped attempt left no file"
    );
    listed.stop().await;
    waited_for.stop().await;
}

/// A forget over a stop whose first mark was refused and whose second call made the mark goes on: the
/// second call's durable mark protects the stop, though the proof of the clear that followed failed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forget_goes_on_over_a_stop_whose_second_mark_was_made_and_whose_clear_flush_fails() {
    let (phone, listed, waited_for, _awaiting) = waiting_to_forget().await;
    let companion = &phone.companion;
    let device = companion.device();
    let hosts = &device.pairing().hosts;
    hosts.fail_next_attempt_mark();
    let refused_flush = hosts.fail_folder_flush();
    let told = companion
        .call_within(
            "hosts_forget",
            json!({ "reference": reference_for(companion, &listed) }),
            TAKEN_WITHIN,
        )
        .await;
    drop(refused_flush);
    assert!(told.is_ok(), "a durable mark protects the stop: {told:?}");
    assert!(
        listed_by(companion).is_empty(),
        "the host is forgotten by the forget that went on"
    );
    assert!(
        matches!(companion.device().view().state, AttemptState::Idle),
        "the stop ended the attempt"
    );
    assert!(
        matches!(hosts.waiting_attempt(), Ok(None)),
        "the stopped attempt left no file"
    );
    listed.stop().await;
    waited_for.stop().await;
}

/// A start is refused while a forget is under way, from the moment it has stopped the attempt until
/// it has written, and is allowed again once it has.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_is_refused_while_a_forget_is_under_way_and_allowed_when_it_is_done() {
    let owner = DeviceKeys::generate().expect("keys");
    let listed = Host::start(&owner).await;
    let other = Host::start(&owner).await;
    let phone = unpaired_phone(&other);
    let companion = &phone.companion;
    // The start's own decision ends before the host is listed by a direct write.
    until_no_choice_is_under_way(companion).await;
    companion
        .device()
        .pairing()
        .hosts
        .record(paired_with(&listed, "Desk"))
        .expect("the host is listed");
    let _offered = pasted_invitation_of(&phone, &other, &owner).await;

    // The order that a forget takes, held here: no attempt runs, so it is given at once. A start is
    // refused while it stands, and a request that the device admits is no longer refused for the
    // forget once it is let go. Neither takes the invitation that is held.
    let order = companion
        .device()
        .order_forget()
        .await
        .expect("no attempt runs, so the order is given");
    let refused = companion.call("pairing_start_read", json!({}));
    assert!(
        refused
            .as_ref()
            .is_err_and(|refusal| refusal.to_string().contains("is being forgotten")),
        "a start is refused while the order of a forget stands: {refused:?}"
    );
    drop(order);
    let admitted = companion.call("pairing_set_origin", json!({ "origin": "no scheme here" }));
    assert!(
        admitted
            .as_ref()
            .is_err_and(|refusal| !refusal.to_string().contains("is being forgotten")),
        "a request is not refused for the forget once its order is let go: {admitted:?}"
    );

    // The choice gate is held, so the forget stops at it after it has taken its place.
    let (gate_taken, taken) = tokio::sync::oneshot::channel::<()>();
    let (let_go, waiting) = std::sync::mpsc::channel::<()>();
    let handle = companion.app.handle().clone();
    let holder = support::on_thread(move || {
        handle
            .state::<companion_tauri::AppState>()
            .under_the_choice_gate(|| {
                let _ = gate_taken.send(());
                // The hold lasts through the case's own polls and is let go by the case; its own
                // bound is longer than every wait that stands under it, and it is finite.
                let _ = waiting.recv_timeout(TAKEN_WITHIN * 2);
            });
    });
    tokio::time::timeout(TAKEN_WITHIN, taken)
        .await
        .expect("the gate is taken")
        .expect("the holder says so");
    let forgetting = companion.start_call(
        "hosts_forget",
        json!({ "reference": reference_for(companion, &listed) }),
    );
    // The forget has taken its place when the device refuses a change of the service for it. The
    // change asked for here names no origin, so a request that the device admits before that fails
    // and changes nothing: a start asked for in its place would be admitted and would take the
    // invitation that is held.
    let under_way = tokio::time::timeout(TAKEN_WITHIN, async {
        loop {
            match companion.call("pairing_set_origin", json!({ "origin": "no scheme here" })) {
                Err(refusal) if refusal.to_string().contains("is being forgotten") => return,
                _ => tokio::time::sleep(Duration::from_millis(25)).await,
            }
        }
    })
    .await;
    assert!(under_way.is_ok(), "the forget takes its place");
    let refused = companion.call("pairing_start_read", json!({}));
    assert!(
        refused
            .as_ref()
            .is_err_and(|refusal| refusal.to_string().contains("is being forgotten")),
        "a start is refused while the forget is under way: {refused:?}"
    );
    let Err(refused) = refused else {
        return;
    };
    assert!(
        listed_by(companion).len() == 1 && refused.to_string().contains("try again"),
        "the host is still listed while the forget waits: {refused}"
    );

    let_go.send(()).expect("the holder is waiting");
    tokio::time::timeout(TAKEN_WITHIN, forgetting)
        .await
        .expect("the forget ends")
        .expect("the call ends")
        .expect("the host is forgotten");
    holder.await.expect("the holder ends");
    assert!(listed_by(companion).is_empty(), "the host is forgotten");
    // The invitation was held through the forget, since no start took it, so the start that is
    // allowed now takes it and begins an attempt.
    companion
        .call("pairing_start_read", json!({}))
        .expect("a start is allowed once the forget is done");
    companion
        .call("pairing_stop", json!({}))
        .expect("the attempt that the start began is stopped");
    listed.stop().await;
    other.stop().await;
}

/// A forget still excludes changes of service when it writes the choice file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forget_holds_its_order_through_the_choice_write() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let phone = unpaired_phone(&host);
    let companion = &phone.companion;
    let device = companion.device();
    let origin = json!({ "origin": "no scheme here" });
    let before = companion
        .call_within("pairing_set_origin", origin.clone(), TAKEN_WITHIN)
        .await
        .expect_err("the origin is invalid");
    assert_eq!(before["code"], "INVALID_ARGUMENT");

    // Only forget can reach act_if while take-up waits outside the gate.
    // Both holds release their waiting threads if the case drops them.
    let state = companion.app.state::<companion_tauri::AppState>();
    let mut decision = state.hold_the_choice_at(ChoicePoint::BeforeGate);
    state.takeup().wake();
    tokio::time::timeout(TAKEN_WITHIN, decision.reached())
        .await
        .expect("take-up reaches the gate");
    let paired = paired_with(&host, "Desk");
    let reference = companion_tauri::device::hosts::reference_of(&paired);
    let seen = marks_of(std::slice::from_ref(&paired));
    let hosts = &device.pairing().hosts;
    hosts.record(paired).expect("the host is listed");
    assert_eq!(device.use_read(), UseRead::State(UseState::default()));

    let write = hosts.hold_act_if();
    let forgetting = companion.start_call("hosts_forget", json!({ "reference": reference }));
    assert!(
        tokio::task::block_in_place(|| write.wait_reached(TAKEN_WITHIN)),
        "forget reaches the write that marks the new pairing seen"
    );
    let during = companion
        .call_within("pairing_set_origin", origin.clone(), TAKEN_WITHIN)
        .await
        .expect_err("the change of service is refused");
    assert_eq!(listed_by(companion).len(), 1);
    assert_eq!(device.use_read(), UseRead::State(UseState::default()));
    write.release();
    tokio::time::timeout(TAKEN_WITHIN, forgetting)
        .await
        .expect("the forget finishes")
        .expect("the call ran")
        .expect("the host is forgotten");
    let saved = device.use_read();
    decision.release();

    assert_eq!(
        during["code"], "PERMISSION_DENIED",
        "forget must refuse the change before origin validation"
    );
    assert_eq!(
        during["message"],
        "a host is being forgotten: try again when that is done"
    );
    assert_eq!(saved, UseRead::State(UseState { in_use: None, seen }));
    assert!(listed_by(companion).is_empty());
    let after = companion
        .call_within("pairing_set_origin", origin, TAKEN_WITHIN)
        .await
        .expect_err("the origin is invalid");
    assert_eq!(after, before, "the order ends with the forget");
    host.stop().await;
}

/// A forget whose attempt does not end within the bound fails: the host stays listed, and the
/// attempt is stopped. The attempt is held inside a write of the records, where an abort cannot
/// reach it, and a forget that is asked once it has been let go succeeds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forget_that_the_attempt_keeps_waiting_fails_and_keeps_the_host_listed() {
    let owner = DeviceKeys::generate().expect("keys");
    let listed = Host::start(&owner).await;
    let waited_for = Host::start(&owner).await;
    let phone = unpaired_phone(&waited_for);
    let companion = &phone.companion;
    // The start's own decision ends before the host is listed by a direct write.
    until_no_choice_is_under_way(companion).await;
    companion
        .device()
        .pairing()
        .hosts
        .record(paired_with(&listed, "Desk"))
        .expect("the host is listed");
    let awaiting = awaiting_under(
        &phone,
        &waited_for,
        &owner,
        proposal(&[ActionRight::SessionView]),
    )
    .await;
    let held = companion
        .device()
        .pairing()
        .hosts
        .hold_before_attempt_write();
    awaiting.approved_without_waiting(&waited_for, &owner).await;
    assert!(
        tokio::task::block_in_place(|| held.wait_reached(TAKEN_WITHIN)),
        "the attempt reached its next write of the records"
    );

    companion
        .device()
        .bound_the_forget_wait(Duration::from_millis(300));
    let reference = reference_for(companion, &listed);
    let answered = companion.call("hosts_forget", json!({ "reference": reference }));
    assert!(
        answered.is_err(),
        "the attempt does not end within the bound"
    );
    let Err(refusal) = answered else {
        return;
    };
    assert!(
        refusal
            .to_string()
            .contains("Could not forget yet: a pairing is still stopping. Try again."),
        "the forget says why: {refusal}"
    );
    assert!(
        listed_by(companion)
            .iter()
            .any(|each| each.host_device_id == declared_by(&listed)),
        "the host stays listed"
    );

    held.release();
    companion.device().bound_the_forget_wait(TASK_ENDS_WITHIN);
    companion
        .call("hosts_forget", json!({ "reference": reference }))
        .expect("the host is forgotten once the attempt has ended");
    assert!(
        !listed_by(companion)
            .iter()
            .any(|each| each.host_device_id == declared_by(&listed)),
        "the host is gone"
    );
    listed.stop().await;
    waited_for.stop().await;
}

/// A launch takes up no attempt of a computer that the person forgot, where the forget could not
/// read the attempt's file: the pairing is one that the host committed, so a launch that took the
/// attempt up would dial the host and record it again. The launch ends the attempt with no dial,
/// and no record of the computer is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_ends_the_attempt_of_a_computer_that_was_forgotten_unread_and_dials_nothing() {
    let owner = DeviceKeys::generate().expect("keys");
    let waited_for = Host::start(&owner).await;
    let phone = unpaired_phone(&waited_for);
    let companion = &phone.companion;
    let awaiting = awaiting_under(
        &phone,
        &waited_for,
        &owner,
        proposal(&[ActionRight::SessionView]),
    )
    .await;
    let device = companion.device();
    let hosts = &device.pairing().hosts;
    let held = hosts.hold_before_attempt_write();
    awaiting.approved_without_waiting(&waited_for, &owner).await;
    assert!(
        tokio::task::block_in_place(|| held.wait_reached(TAKEN_WITHIN)),
        "the attempt of the committed pairing reached its next write of the records"
    );

    // The forget finds the attempt's file unreadable for a moment, so it marks the computer and
    // leaves the file, which reads again at the next launch.
    let Ok(Some(pending)) = hosts.waiting_attempt() else {
        panic!("the attempt waits for its file to be written");
    };
    let file = hosts.directory().join("attempt.json");
    let readable = std::fs::read(&file).expect("the attempt's file");
    std::fs::write(&file, b"this is not an attempt").expect("a file that cannot be read");
    hosts
        .forget_if(pending.host_device_id, DeviceId::new(kr_ipc::new_uuid()))
        .expect("the forget answers");
    std::fs::write(&file, readable).expect("the file reads again");

    // The first application ends before the second starts, as a process does: its decision task,
    // its choice and its keeper are ended and joined. Only its attempt's task stays, held inside a
    // call that an abort cannot reach, which the case lets go of at its end; the mark that the
    // forget wrote refuses its record, and it never reaches the second application's dial count.
    ended(companion).await;
    let control = LinkControl::new();
    let mut parts = support::parts(Arc::clone(&phone.secrets), Arc::clone(&phone.room));
    support::govern(&mut parts, &control);
    let second = Companion::start(
        phone.data.path(),
        parts,
        Arc::new(NoOwner),
        StubIntake::holding("", false),
    );
    assert!(
        until_no_attempt_stands(&second, TAKEN_WITHIN).await,
        "the launch ended the attempt of the forgotten computer"
    );
    assert_eq!(
        control.dialled() + control.asked(),
        0,
        "the launch connected to nothing"
    );
    assert!(
        matches!(second.device().view().state, AttemptState::Idle),
        "the launch took nothing up"
    );
    assert!(
        listed_by(&second).is_empty(),
        "the computer is not recorded"
    );

    held.release();
    companion
        .call("pairing_stop", json!({}))
        .expect("the stop ends the first attempt");
    assert!(
        listed_by(companion).is_empty(),
        "the task that was held records nothing once it goes on"
    );
    waited_for.stop().await;
}

/// A start after the attempt of a computer that the person forgot has ended by itself finds nothing
/// to take up: the attempt's write is refused by the mark of the forget, its run clears its file and
/// records nothing, and the application that starts next dials nothing and lists no computer. The
/// first application's attempt task is joined before the second starts, as the end of a process
/// leaves no task of it behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_launch_after_the_attempt_of_a_computer_that_was_forgotten_unread_has_ended_finds_nothing()
 {
    let owner = DeviceKeys::generate().expect("keys");
    let waited_for = Host::start(&owner).await;
    let phone = unpaired_phone(&waited_for);
    let companion = &phone.companion;
    let awaiting = awaiting_under(
        &phone,
        &waited_for,
        &owner,
        proposal(&[ActionRight::SessionView]),
    )
    .await;
    let device = companion.device();
    let hosts = &device.pairing().hosts;
    let held = hosts.hold_before_attempt_write();
    awaiting.approved_without_waiting(&waited_for, &owner).await;
    assert!(
        tokio::task::block_in_place(|| held.wait_reached(TAKEN_WITHIN)),
        "the attempt of the committed pairing reached its next write of the records"
    );

    // The forget finds the attempt's file unreadable for a moment, so it marks the computer and
    // leaves the file, which reads again afterwards.
    let Ok(Some(pending)) = hosts.waiting_attempt() else {
        panic!("the attempt waits for its file to be written");
    };
    let file = hosts.directory().join("attempt.json");
    let readable = std::fs::read(&file).expect("the attempt's file");
    std::fs::write(&file, b"this is not an attempt").expect("a file that cannot be read");
    hosts
        .forget_if(pending.host_device_id, DeviceId::new(kr_ipc::new_uuid()))
        .expect("the forget answers");
    std::fs::write(&file, readable).expect("the file reads again");

    // The attempt goes on and ends by itself: nothing aborts it.
    let attempt = device
        .take_attempt_task()
        .expect("the task that runs the attempt stands");
    held.release();
    assert!(
        tokio::time::timeout(TASK_ENDS_WITHIN, attempt)
            .await
            .is_ok_and(|joined| joined.is_ok()),
        "the attempt of the forgotten computer ended by itself within its bound"
    );
    assert!(
        listed_by(companion).is_empty(),
        "the attempt of the forgotten computer recorded nothing"
    );
    assert!(
        matches!(hosts.waiting_attempt(), Ok(None)),
        "the attempt's run cleared its file"
    );

    ended(companion).await;
    let control = LinkControl::new();
    let mut parts = support::parts(Arc::clone(&phone.secrets), Arc::clone(&phone.room));
    support::govern(&mut parts, &control);
    let second = Companion::start(
        phone.data.path(),
        parts,
        Arc::new(NoOwner),
        StubIntake::holding("", false),
    );
    assert!(
        until_no_attempt_stands(&second, TAKEN_WITHIN).await,
        "the launch found no attempt to take up"
    );
    assert_eq!(
        control.dialled() + control.asked(),
        0,
        "the launch connected to nothing"
    );
    assert!(
        matches!(second.device().view().state, AttemptState::Idle),
        "the launch took nothing up"
    );
    assert!(
        listed_by(&second).is_empty(),
        "the computer is not recorded"
    );
    waited_for.stop().await;
}

/// A pairing whose attempt still stands is not owed: a decision that is asked for while the attempt
/// waits takes nothing, and the pairing is taken, once, when the attempt has cleared its file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pairing_whose_attempt_still_stands_is_taken_once_its_file_is_cleared() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    let device = companion.device();
    let records = &device.pairing().hosts;
    let record = paired_with(&host, "Studio");
    let attempt = attempt_for(&record);
    records
        .keep_attempt(&attempt)
        .expect("the attempt waits for its owner");
    records.record(record).expect("the pairing is recorded");

    for _ in 0..2 {
        taken_up(companion).await;
    }
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        in_use(companion),
        None,
        "a pairing whose attempt stands is not taken"
    );
    assert_eq!(
        companion.device().use_read(),
        UseRead::State(UseState {
            in_use: None,
            seen: BTreeSet::new(),
        }),
        "and it is not seen: it is still to be taken"
    );

    records
        .clear_attempt_of(&attempt.key())
        .expect("the attempt clears its file");
    taken_up(companion).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host)),
        "the pairing is taken once its attempt has cleared its file"
    );
    until_no_choice_is_under_way(companion).await;
    let state = companion.app.state::<companion_tauri::AppState>();
    let chosen = state.contact_owner().stand().choice;
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        state.contact_owner().stand().choice,
        chosen,
        "a later decision chooses nothing again"
    );
    host.stop().await;
}

/// A stop after the pairing's first write sees the pairing before it clears the stopped file, so no
/// decision and no later start takes a pairing that the person stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_after_the_first_write_takes_nothing_in_any_decision_or_start() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    let device = companion.device();
    let records = &device.pairing().hosts;
    let record = paired_with(&host, "Studio");
    records
        .keep_attempt(&attempt_for(&record))
        .expect("the attempt waits for its owner");
    records
        .record(record.clone())
        .expect("the pairing is recorded");

    companion
        .call("pairing_stop", json!({}))
        .expect("the stop ends the attempt");
    assert!(
        matches!(records.waiting_attempt(), Ok(None)),
        "the stop cleared the file"
    );
    assert!(is_seen(companion, &record), "its pairing is seen");
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(in_use(companion), None, "no decision takes the pairing");

    let restarted = started_again(&phone).await;
    taken_up(&restarted).await;
    until_no_choice_is_under_way(&restarted).await;
    assert_eq!(in_use(&restarted), None, "no start takes the pairing");
    host.stop().await;
}

/// A stop whose write fails keeps the stopped file and is refused: a pairing under a stopped file is
/// not owed, and the next start does the same two steps, so it takes nothing either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_whose_write_fails_keeps_the_stopped_file_and_is_refused() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    let device = companion.device();
    let records = &device.pairing().hosts;
    let record = paired_with(&host, "Studio");
    records
        .keep_attempt(&attempt_for(&record))
        .expect("the attempt waits for its owner");
    records
        .record(record.clone())
        .expect("the pairing is recorded");
    let blocked = phone.data.path().join("command-host.new");
    std::fs::create_dir(&blocked).expect("the staged file's place is taken");

    let refused = companion
        .call("pairing_stop", json!({}))
        .expect_err("the stop is refused");
    assert!(
        refused["message"].as_str().is_some_and(|words| words
            .contains("did not finish saving that the pairing was stopped")
            && !words.contains("try again")),
        "the refusal says that the stop did not finish and promises no retry: {refused}"
    );
    assert!(
        matches!(records.resumable_attempt(), Resumable::Stopped),
        "the stopped file stands"
    );
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        in_use(companion),
        None,
        "a pairing under a stopped file is not taken"
    );

    std::fs::remove_dir(&blocked).expect("the place is free");
    let restarted = started_again(&phone).await;
    assert!(
        until_no_attempt_stands(&restarted, TAKEN_WITHIN).await,
        "the start ends the stopped attempt"
    );
    taken_up(&restarted).await;
    until_no_choice_is_under_way(&restarted).await;
    assert!(is_seen(&restarted, &record), "its pairing is seen");
    assert_eq!(in_use(&restarted), None, "the start takes nothing");
    host.stop().await;
}

/// A stop whose mark the store refuses still sees the pairing before it clears the file, so no
/// decision takes the pairing that the person stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_whose_mark_is_refused_sees_the_pairing_before_it_clears_the_file() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    let device = companion.device();
    let records = &device.pairing().hosts;
    let record = paired_with(&host, "Studio");
    records
        .keep_attempt(&attempt_for(&record))
        .expect("the attempt waits for its owner");
    records
        .record(record.clone())
        .expect("the pairing is recorded");

    let fault = records.fail_attempt_mark();
    companion
        .call("pairing_stop", json!({}))
        .expect("a refused mark does not hold the stop back");
    drop(fault);
    assert!(
        matches!(records.waiting_attempt(), Ok(None)),
        "the stop cleared the file"
    );
    assert!(is_seen(companion, &record), "its pairing is seen");
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(in_use(companion), None, "no decision takes the pairing");
    host.stop().await;
}

/// A stop whose mark the store refuses and whose seen write fails is refused and clears nothing:
/// the attempt's file stands, the pairing under it is not taken, and once the cause is gone the
/// stop goes through.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_whose_mark_and_seen_write_fail_is_refused_and_goes_through_once_they_can() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    let device = companion.device();
    let records = &device.pairing().hosts;
    let record = paired_with(&host, "Studio");
    records
        .keep_attempt(&attempt_for(&record))
        .expect("the attempt waits for its owner");
    records
        .record(record.clone())
        .expect("the pairing is recorded");
    let blocked = phone.data.path().join("command-host.new");
    std::fs::create_dir(&blocked).expect("the staged file's place is taken");

    let fault = records.fail_attempt_mark();
    let refused = companion
        .call("pairing_stop", json!({}))
        .expect_err("the stop is refused");
    drop(fault);
    assert!(
        refused["message"].as_str().is_some_and(|words| words
            .contains("did not finish saving that the pairing was stopped")
            && !words.contains("try again")),
        "the refusal says that the stop did not finish and promises no retry: {refused}"
    );
    assert!(
        matches!(records.waiting_attempt(), Ok(Some(_))),
        "nothing was cleared"
    );
    assert!(!is_seen(companion, &record), "the pairing is not seen");
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        in_use(companion),
        None,
        "the pairing under the attempt is not taken"
    );

    std::fs::remove_dir(&blocked).expect("the place is free");
    companion
        .call("pairing_stop", json!({}))
        .expect("the stop goes through once the writes can be made");
    assert!(
        matches!(records.waiting_attempt(), Ok(None)),
        "the stop cleared the file"
    );
    assert!(is_seen(companion, &record), "its pairing is seen");
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(in_use(companion), None, "no decision takes the pairing");
    host.stop().await;
}

/// An attempt file that cannot be read names no pairing, so a stop sees every listed pairing before
/// it clears the file: no decision takes up the pairing that the attempt recorded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_over_an_attempt_that_cannot_be_read_sees_every_listed_pairing() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    let device = companion.device();
    let records = &device.pairing().hosts;
    let record = paired_with(&host, "Studio");
    records
        .record(record.clone())
        .expect("the pairing is recorded");
    std::fs::write(
        phone.data.path().join(HOSTS_DIRECTORY).join("attempt.json"),
        b"this is not an attempt",
    )
    .expect("the attempt's file is spoiled");
    assert!(
        records.waiting_attempt().is_err(),
        "the attempt cannot be read"
    );

    companion
        .call("pairing_stop", json!({}))
        .expect("the stop goes through");
    assert!(
        matches!(records.waiting_attempt(), Ok(None)),
        "the stop cleared the file"
    );
    assert!(is_seen(companion, &record), "its pairing is seen");
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(in_use(companion), None, "no decision takes the pairing");
    host.stop().await;
}

/// A stop whose first mark the store refuses makes the mark again once the attempt's task has ended:
/// when the seen write then fails, the file stands marked, so a restart before the next stop ends
/// the attempt and does not take it up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_whose_first_mark_is_refused_marks_the_file_again_before_its_seen_write_fails() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    let device = companion.device();
    let records = &device.pairing().hosts;
    let record = paired_with(&host, "Studio");
    records
        .keep_attempt(&attempt_for(&record))
        .expect("the attempt waits for its owner");
    records
        .record(record.clone())
        .expect("the pairing is recorded");
    let blocked = phone.data.path().join("command-host.new");
    std::fs::create_dir(&blocked).expect("the staged file's place is taken");

    records.fail_next_attempt_mark();
    companion
        .call("pairing_stop", json!({}))
        .expect_err("the stop is refused: the seen write fails");
    assert!(
        matches!(records.resumable_attempt(), Resumable::Stopped),
        "the file is marked, so a restart does not take the attempt up"
    );
    assert!(!is_seen(companion, &record), "the pairing is not seen");

    std::fs::remove_dir(&blocked).expect("the place is free");
    companion
        .call("pairing_stop", json!({}))
        .expect("the stop goes through once the write can be made");
    assert!(
        matches!(records.waiting_attempt(), Ok(None)),
        "the stop cleared the file"
    );
    assert!(is_seen(companion, &record), "its pairing is seen");
    host.stop().await;
}

/// A stop whose first read of the attempt fails reads it again, and sees a pairing that was recorded
/// meanwhile before it clears the file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_that_first_finds_the_attempt_unreadable_sees_the_pairing_written_after_it() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    let device = companion.device();
    let records = &device.pairing().hosts;
    let record = paired_with(&host, "Studio");
    std::fs::write(
        phone.data.path().join(HOSTS_DIRECTORY).join("attempt.json"),
        b"this is not an attempt",
    )
    .expect("the attempt's file is spoiled");
    assert!(
        records.waiting_attempt().is_err(),
        "the attempt cannot be read"
    );
    let marked = records.hold_after_stop_mark();

    let stopping = companion.start_call("pairing_stop", json!({}));
    assert!(
        tokio::task::block_in_place(|| marked.wait_reached(TAKEN_WITHIN)),
        "the stop made its first read of the attempt"
    );
    records
        .keep_attempt(&attempt_for(&record))
        .expect("the attempt is written");
    records
        .record(record.clone())
        .expect("the pairing is recorded");
    marked.release();

    tokio::time::timeout(TAKEN_WITHIN, stopping)
        .await
        .expect("the stop ends")
        .expect("the call ends")
        .expect("the stop goes through");
    assert!(
        matches!(records.waiting_attempt(), Ok(None)),
        "the stop cleared the file"
    );
    assert!(is_seen(companion, &record), "its pairing is seen");
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(in_use(companion), None, "no decision takes the pairing");
    host.stop().await;
}

/// A stop whose first read finds no attempt file and whose second read finds an attempt that took
/// the file between the two sees the pairing that second attempt names: the first read names no
/// key, and the decision that follows takes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_that_first_finds_no_attempt_sees_the_pairing_of_the_attempt_that_took_the_file_after()
 {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    let device = companion.device();
    let records = &device.pairing().hosts;
    let record = paired_with(&host, "Studio");
    assert!(
        matches!(records.waiting_attempt(), Ok(None)),
        "no attempt file stands at the first read"
    );
    let marked = records.hold_after_stop_mark();

    let stopping = companion.start_call("pairing_stop", json!({}));
    assert!(
        tokio::task::block_in_place(|| marked.wait_reached(TAKEN_WITHIN)),
        "the stop made its first read of the attempt"
    );
    records
        .keep_attempt(&attempt_for(&record))
        .expect("the attempt is written");
    records
        .record(record.clone())
        .expect("the pairing is recorded");
    marked.release();

    tokio::time::timeout(TAKEN_WITHIN, stopping)
        .await
        .expect("the stop ends")
        .expect("the call ends")
        .expect("the stop goes through");
    assert!(
        matches!(records.waiting_attempt(), Ok(None)),
        "the stop cleared the file"
    );
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        companion.device().use_read(),
        UseRead::State(UseState {
            in_use: None,
            seen: marks_of(&[record]),
        }),
        "the stop saw the pairing that the second read names, so no decision takes it"
    );
    host.stop().await;
}

/// A phone whose list holds two pairings and sees neither: `named` with the host that an attempt
/// waits for, and `unnamed` with another host that no attempt names.
struct TwoPairings {
    phone: Phone,
    waited_for: Host,
    other: Host,
    named: PairedHost,
    unnamed: PairedHost,
}

/// Makes the phone of [`TwoPairings`], with no host in use.
async fn two_pairings(owner: &DeviceKeys) -> TwoPairings {
    let waited_for = Host::start(owner).await;
    let other = Host::start(owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    let phone = phone_on(data, &waited_for).await;
    let named = paired_with(&waited_for, "Studio");
    let unnamed = paired_with(&other, "Desk");
    let device = phone.companion.device();
    let records = &device.pairing().hosts;
    records
        .record(named.clone())
        .expect("the first pairing is recorded");
    records
        .record(unnamed.clone())
        .expect("the second pairing is recorded");
    TwoPairings {
        phone,
        waited_for,
        other,
        named,
        unnamed,
    }
}

/// A stop whose first read marks the attempt and whose second read finds the file unreadable has no
/// key from the second read, so it sees every listed pairing before it clears the file: the pairing
/// of a host that no attempt names is seen too, and the decision that follows takes neither.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_whose_second_read_finds_the_attempt_unreadable_sees_every_listed_pairing() {
    let owner = DeviceKeys::generate().expect("keys");
    let two = two_pairings(&owner).await;
    let companion = &two.phone.companion;
    let device = companion.device();
    let records = &device.pairing().hosts;
    records
        .keep_attempt(&attempt_for(&two.named))
        .expect("the attempt waits for its owner");
    let marked = records.hold_after_stop_mark();

    let stopping = companion.start_call("pairing_stop", json!({}));
    assert!(
        tokio::task::block_in_place(|| marked.wait_reached(TAKEN_WITHIN)),
        "the stop marked the attempt at its first read"
    );
    std::fs::write(
        two.phone
            .data
            .path()
            .join(HOSTS_DIRECTORY)
            .join("attempt.json"),
        b"this is not an attempt",
    )
    .expect("the attempt's file is spoiled");
    assert!(
        records.waiting_attempt().is_err(),
        "the attempt cannot be read"
    );
    marked.release();
    tokio::time::timeout(TAKEN_WITHIN, stopping)
        .await
        .expect("the stop ends")
        .expect("the call ends")
        .expect("the stop goes through");
    assert!(
        matches!(records.waiting_attempt(), Ok(None)),
        "the stop cleared the file"
    );

    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        companion.device().use_read(),
        UseRead::State(UseState {
            in_use: None,
            seen: marks_of(&[two.named, two.unnamed]),
        }),
        "the stop saw every listed pairing, so the decision that follows takes neither"
    );
    two.waited_for.stop().await;
    two.other.stop().await;
}

/// A stop whose first read finds the attempt unreadable sees every listed pairing, though its second
/// read names one: the pairing of a host that no attempt names is seen too, and the decision that
/// follows takes neither.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_whose_first_read_finds_the_attempt_unreadable_sees_every_pairing_the_second_does_not_name()
 {
    let owner = DeviceKeys::generate().expect("keys");
    let two = two_pairings(&owner).await;
    let companion = &two.phone.companion;
    let device = companion.device();
    let records = &device.pairing().hosts;
    std::fs::write(
        two.phone
            .data
            .path()
            .join(HOSTS_DIRECTORY)
            .join("attempt.json"),
        b"this is not an attempt",
    )
    .expect("the attempt's file is spoiled");
    assert!(
        records.waiting_attempt().is_err(),
        "the attempt cannot be read"
    );
    let marked = records.hold_after_stop_mark();

    let stopping = companion.start_call("pairing_stop", json!({}));
    assert!(
        tokio::task::block_in_place(|| marked.wait_reached(TAKEN_WITHIN)),
        "the stop made its first read of the attempt"
    );
    records
        .keep_attempt(&attempt_for(&two.named))
        .expect("an attempt that names one pairing takes the file");
    marked.release();
    tokio::time::timeout(TAKEN_WITHIN, stopping)
        .await
        .expect("the stop ends")
        .expect("the call ends")
        .expect("the stop goes through");
    assert!(
        matches!(records.waiting_attempt(), Ok(None)),
        "the stop cleared the file"
    );

    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        companion.device().use_read(),
        UseRead::State(UseState {
            in_use: None,
            seen: marks_of(&[two.named, two.unnamed]),
        }),
        "the stop saw every listed pairing, so the decision that follows takes neither"
    );
    two.waited_for.stop().await;
    two.other.stop().await;
}

/// A stop whose seen write renamed the choice file into place and then failed to flush its folder is
/// retried while the flush is still refused: the retry finds the pairing seen, flushes the folder
/// again before it clears the attempt, and is refused too, so the attempt stands until a flush goes
/// through.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_retried_stop_flushes_the_folder_of_the_choice_file_before_it_clears_the_attempt() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    let device = companion.device();
    let records = &device.pairing().hosts;
    let record = paired_with(&host, "Studio");
    records
        .keep_attempt(&attempt_for(&record))
        .expect("the attempt waits for its owner");
    records
        .record(record.clone())
        .expect("the pairing is recorded");

    let refused = kr_flush::testing::refuse_flushes_of(phone.data.path());
    companion
        .call("pairing_stop", json!({}))
        .expect_err("the first stop is refused: the flush of the folder fails");
    assert!(
        is_seen(companion, &record),
        "the file was renamed into place all the same"
    );
    assert!(
        matches!(records.waiting_attempt(), Ok(Some(_))),
        "the attempt stands"
    );
    companion
        .call("pairing_stop", json!({}))
        .expect_err("the retry flushes the folder again and is refused");
    assert!(
        matches!(records.waiting_attempt(), Ok(Some(_))),
        "the attempt still stands"
    );

    drop(refused);
    companion
        .call("pairing_stop", json!({}))
        .expect("the stop goes through once the folder can be flushed");
    assert!(
        matches!(records.waiting_attempt(), Ok(None)),
        "the stop cleared the file"
    );
    host.stop().await;
}

/// The store's mark of a stop stands after the attempt's own clear: a decision that the case asks for
/// after both finds a pairing under a stopped file, which is not owed, and takes nothing. The case
/// calls the store's mark, not the stop command, and runs the decision after the two calls.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_decision_after_the_stop_mark_and_the_attempts_clear_takes_nothing() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    let device = companion.device();
    let records = &device.pairing().hosts;
    let record = paired_with(&host, "Studio");
    let attempt = attempt_for(&record);
    records
        .keep_attempt(&attempt)
        .expect("the attempt waits for its owner");
    records
        .record(record.clone())
        .expect("the pairing is recorded");
    assert!(
        matches!(records.mark_stopped(), StopOutcome::Marked(key) if key == attempt.key()),
        "the stop marks the attempt's file"
    );
    records
        .clear_attempt_of(&attempt.key())
        .expect("the attempt's own clear is let through");
    assert!(
        matches!(records.resumable_attempt(), Resumable::Stopped),
        "the mark stands after the attempt's clear"
    );

    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(in_use(companion), None, "the decision takes nothing");
    host.stop().await;
}

/// A phone that has host `kept` in use and host `other` listed and seen, and an attempt that waits
/// for host `stopped`, whose pairing is recorded: the state in which a stop writes the file.
struct BeforeAStop {
    phone: Phone,
    kept: Host,
    other: Host,
    stopped: Host,
}

/// Makes the phone of [`BeforeAStop`], with `kept` taken up.
async fn before_a_stop(owner: &DeviceKeys) -> BeforeAStop {
    let kept = Host::start(owner).await;
    let other = Host::start(owner).await;
    let stopped = Host::start(owner).await;
    let data = tempfile::tempdir().expect("a directory");
    let record_kept = list_without_an_application(data.path(), &kept, "Studio");
    let record_other = list_without_an_application(data.path(), &other, "Desk");
    let file = UseState {
        in_use: Some(Mark::of(&PairingId::of(&record_kept))),
        seen: marks_of(&[record_kept, record_other]),
    };
    std::fs::write(data.path().join("command-host"), file.to_bytes()).expect("the file is made");
    let phone = phone_on(data, &kept).await;
    assert_eq!(
        until_in_use(&phone.companion, TAKEN_WITHIN).await,
        Some(declared_by(&kept)),
        "the first host is the one in use"
    );
    until_no_choice_is_under_way(&phone.companion).await;
    let record_stopped = paired_with(&stopped, "Dock");
    let device = phone.companion.device();
    device
        .pairing()
        .hosts
        .keep_attempt(&attempt_for(&record_stopped))
        .expect("the attempt waits for its owner");
    device
        .pairing()
        .hosts
        .record(record_stopped)
        .expect("the pairing is recorded");
    BeforeAStop {
        phone,
        kept,
        other,
        stopped,
    }
}

/// A stop that finds the file of the earlier form migrates it first: the host the person chose stays
/// in use, every listed pairing is seen, and no decision takes another host.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_over_a_use_file_of_the_earlier_form_keeps_the_choice_and_owes_no_other_host() {
    let owner = DeviceKeys::generate().expect("keys");
    let before = before_a_stop(&owner).await;
    let companion = &before.phone.companion;
    std::fs::write(
        before.phone.data.path().join("command-host"),
        declared_by(&before.kept).to_string(),
    )
    .expect("the file of the earlier build is written");

    let stop = companion.call("pairing_stop", json!({}));
    assert!(
        stop.is_ok(),
        "a stop over a file of the earlier form ends the attempt: {stop:?}"
    );
    let listed = listed_by(companion);
    let kept = listed
        .iter()
        .find(|each| each.host_device_id == declared_by(&before.kept))
        .expect("the chosen host is listed");
    assert_eq!(
        companion.device().use_read(),
        UseRead::State(UseState {
            in_use: Some(Mark::of(&PairingId::of(kept))),
            seen: marks_of(&listed),
        }),
        "the file is migrated and the stop applied: the choice stands and every pairing is seen"
    );
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        companion.device().use_read(),
        UseRead::State(UseState {
            in_use: Some(Mark::of(&PairingId::of(kept))),
            seen: marks_of(&listed),
        }),
        "no decision changes the file: the choice stands and every pairing stays seen"
    );
    assert_eq!(
        in_use(companion),
        Some(declared_by(&before.kept)),
        "no decision takes another host"
    );
    before.kept.stop().await;
    before.other.stop().await;
    before.stopped.stop().await;
}

/// A stop that finds a damaged file replaces it as an absent file is made: nothing in use and every
/// listed pairing seen, so no decision takes a host that the person did not choose.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_over_a_damaged_use_file_sees_every_pairing_and_no_decision_takes_a_host() {
    let owner = DeviceKeys::generate().expect("keys");
    let before = before_a_stop(&owner).await;
    let companion = &before.phone.companion;
    std::fs::write(before.phone.data.path().join("command-host"), "not a host")
        .expect("the file is damaged");

    companion
        .call("pairing_stop", json!({}))
        .expect("the stop ends the attempt");
    let listed = listed_by(companion);
    assert_eq!(
        companion.device().use_read(),
        UseRead::State(UseState {
            in_use: None,
            seen: marks_of(&listed),
        }),
        "the damaged file is replaced: nothing in use and every pairing seen"
    );
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        companion.device().use_read(),
        UseRead::State(UseState {
            in_use: None,
            seen: marks_of(&listed),
        }),
        "no decision changes the file: no host is in use and every pairing stays seen"
    );
    assert_eq!(in_use(companion), None, "no decision takes a host");
    before.kept.stop().await;
    before.other.stop().await;
    before.stopped.stop().await;
}

/// The stop's step ends the keeper of a host that the file no longer names. The file is damaged under
/// a running keeper, and the stop replaces it as an absent file is made (none in use, every pairing
/// seen): the step that ends the stop reads that, ends the keeper, moves the choice number and the
/// generation of the session links, and takes the keeper's words away, before any decision can take
/// a host; and the choice is known to be none. The records of the hosts are made with the records'
/// own functions, so the keeper tries the host and holds no connection: the case reads no
/// connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_over_a_damaged_use_file_ends_the_keeper_of_the_host_that_the_file_no_longer_names()
{
    let owner = DeviceKeys::generate().expect("keys");
    let before = before_a_stop(&owner).await;
    let companion = &before.phone.companion;
    let state = companion.app.state::<companion_tauri::AppState>();
    let held = listed_by(companion)
        .into_iter()
        .find(|each| each.host_device_id == declared_by(&before.kept))
        .expect("the chosen host is listed");
    let id = PairingId::of(&held);
    assert!(
        state.contact_owner().keeps_pairing(&id),
        "a keeper tries the host in use"
    );
    // The decision that the stop's end wakes is held before the file is damaged and the baseline is
    // read, and it is held through every assertion.
    let later = state.hold_the_choice_at(ChoicePoint::BeforeGate);
    std::fs::write(before.phone.data.path().join("command-host"), "not a host")
        .expect("the file is damaged");
    let at = views_of(companion);
    assert!(
        at.keeper,
        "the keeper of the host in use runs before the stop: {at:?}"
    );
    let stopped = companion.call("pairing_stop", json!({}));
    let after = views_of(companion);
    assert!(
        !after.keeper,
        "no keeper runs once the stop's step has read the file: {after:?}"
    );
    assert!(stopped.is_ok(), "the stop ends the attempt: {stopped:?}");
    assert_eq!(
        after.file,
        UseRead::State(UseState {
            in_use: None,
            seen: marks_of(&listed_by(companion)),
        }),
        "the damaged file is replaced: nothing in use and every pairing seen"
    );
    assert_eq!(
        after.remembered, None,
        "what is remembered follows the file"
    );
    assert!(after.known, "the choice is known: none");
    assert!(
        !state.contact_owner().keeps_pairing(&id),
        "the keeper of the host that the file does not name is ended"
    );
    assert!(
        after.choice > at.choice,
        "the choice number moved, so a keeper that connects late is refused as stale"
    );
    assert!(
        after.links > at.links,
        "the session links were let go with the host"
    );
    assert!(
        !after.words.contains("is reaching"),
        "no words of the ended choice stand: {after:?}"
    );
    later.release();
    until_no_choice_is_under_way(companion).await;
    assert_eq!(in_use(companion), None, "no decision takes a host");
    before.kept.stop().await;
    before.other.stop().await;
    before.stopped.stop().await;
}

/// The words of the connection's state that say why no connection is held, or none.
fn reason_of(companion: &Companion) -> String {
    companion
        .call("connection_state", json!({}))
        .expect("the connection's state")["reason"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// Waits until the connection's words hold `needle`, for at most `within`, and answers them.
async fn until_told(companion: &Companion, needle: &str, within: Duration) -> Option<String> {
    tokio::time::timeout(within, async {
        loop {
            let words = reason_of(companion);
            if words.contains(needle) {
                return words;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .ok()
}

/// The words that stand while no host is in use and none was tried.
const NOT_REACHED_YET: &str = "this application has not reached a host yet";

/// A list of hosts that cannot be read is told in the connection's state with a retry, and the
/// words go once the list can be read and the pairing is taken up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_list_that_cannot_be_read_is_told_and_the_words_go_once_the_pairing_is_taken() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    list_without_an_application(data.path(), &host, "Studio");
    let file = data.path().join(HOSTS_DIRECTORY).join("hosts.json");
    let aside = spoil_the_list(&file);
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;

    taken_up(companion).await;
    let told = until_told(companion, "could not choose a computer", QUIET).await;
    assert!(
        told.is_some(),
        "the connection's state says that the list cannot be read"
    );
    let words = told.unwrap_or_default();
    assert!(
        words.ends_with(" and will try again by itself."),
        "a retry is named: {words}"
    );

    mend_the_list(&file, &aside);
    taken_up(companion).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host)),
        "the pairing is taken up once the list can be read"
    );
    assert!(
        !reason_of(companion).contains("will try again"),
        "a choice takes the words away"
    );
    host.stop().await;
}

/// A file that keeps the choice and holds what no build wrote is told, with the next step and no
/// retry, and a choice by hand takes the words away.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_damaged_choice_file_is_told_with_the_next_step_and_a_choice_by_hand_takes_it_away() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    list_without_an_application(data.path(), &host, "Studio");
    std::fs::write(data.path().join("command-host"), "not a host").expect("the file is written");
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;

    taken_up(companion).await;
    let words = until_told(companion, "saved choice of computer is damaged", QUIET)
        .await
        .expect("the connection's state says that the file is damaged");
    assert!(
        words.ends_with("pick the computer in your list to use it.") && !words.contains("again"),
        "the next step is named and no retry: {words}"
    );

    let reference = reference_for(companion, &host);
    companion
        .call("hosts_use", json!({ "reference": reference }))
        .expect("a choice by hand is kept");
    assert!(
        !reason_of(companion).contains("pick the computer in your list"),
        "a choice takes the words away"
    );
    host.stop().await;
}

/// A choice by hand over a damaged file whose write renames the file into place and fails at the
/// flush takes the words of the damaged file away: the step reads the file that stands as one that
/// reads, which it did not before, and no decision has told anything since.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_choice_by_hand_that_fails_at_the_flush_takes_the_damaged_sentence_away() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    list_without_an_application(data.path(), &host, "Studio");
    std::fs::write(data.path().join("command-host"), "not a host").expect("the file is written");
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    taken_up(companion).await;
    until_told(companion, "saved choice of computer is damaged", QUIET)
        .await
        .expect("the connection's state says that the file is damaged");
    // The damaged file keeps every decision failing, and a failed decision is tried again by
    // itself: the next one is held before the gate until the act has been read.
    let held = decision_held(companion).await;

    let before = views_of(companion);
    let reference = reference_for(companion, &host);
    let refused_flush = kr_flush::testing::refuse_flushes_of(phone.data.path());
    let (answered, after, decision) = chosen_by_hand(companion, &before, &reference).await;
    drop(refused_flush);
    answered.expect_err("the choice could not be kept");
    assert!(
        after.known,
        "the step read the file that stands as one that reads: {after:?}"
    );
    assert!(
        !after.words.contains("saved choice of computer is damaged"),
        "the sentence over a file that reads is gone: {}",
        after.words
    );
    decision.release();
    held.let_go().await;
    host.stop().await;
}

/// A forget over a damaged file whose first write replaces the file and whose removal of the host
/// then fails takes the words of the damaged file away, as the choice by hand does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forget_that_fails_over_a_damaged_file_takes_the_damaged_sentence_away() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    list_without_an_application(data.path(), &host, "Studio");
    std::fs::write(data.path().join("command-host"), "not a host").expect("the file is written");
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    taken_up(companion).await;
    until_told(companion, "saved choice of computer is damaged", QUIET)
        .await
        .expect("the connection's state says that the file is damaged");
    // The damaged file keeps every decision failing, and a failed decision is tried again by
    // itself: the next one is held before the gate until the act has been read.
    let held = decision_held(companion).await;

    let before = views_of(companion);
    let reference = reference_for(companion, &host);
    let device = companion.device();
    let write = device.pairing().hosts.fail_hosts_write();
    let (answered, after, waiting) = forgotten_by_hand(companion, &before, &reference).await;
    drop(write);
    answered.expect_err("the forget did not finish");
    assert!(
        after.known,
        "the step read the file that the forget wrote as one that reads: {after:?}"
    );
    assert!(
        !after.words.contains("saved choice of computer is damaged"),
        "the sentence over a file that reads is gone: {}",
        after.words
    );
    waiting.release();
    held.let_go().await;
    host.stop().await;
}

/// A file that keeps the choice and cannot be read is told with a retry, and once the pass finds
/// that nothing is owed the words that stood before come back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unreadable_choice_file_is_told_and_the_words_go_when_nothing_is_owed() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    list_without_an_application(data.path(), &host, "Studio");
    let file = data.path().join("command-host");
    std::fs::create_dir(&file).expect("a directory stands where the file is kept");
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;

    taken_up(companion).await;
    let words = until_told(companion, "could not choose a computer", QUIET)
        .await
        .expect("the connection's state says that the file cannot be read");
    assert!(
        words.ends_with(" and will try again by itself."),
        "a retry is named: {words}"
    );

    std::fs::remove_dir(&file).expect("the place is free");
    taken_up(companion).await;
    assert_eq!(
        reason_of(companion),
        NOT_REACHED_YET,
        "an absent file where a host is listed owes nothing, and the words that stood come back"
    );
    assert_eq!(in_use(companion), None);
    host.stop().await;
}

/// A pairing that is owed, whose choice could not be written, is told in a sentence that names no
/// host, and the words go once the choice is kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pairing_whose_choice_could_not_be_saved_is_told_with_no_host_named() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    list_without_an_application(data.path(), &host, "Studio");
    let blocked = data.path().join("command-host.new");
    std::fs::create_dir(&blocked).expect("the staged file's place is taken");
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;

    taken_up(companion).await;
    let words = until_told(
        companion,
        " could not choose a computer and will try again by itself.",
        QUIET,
    )
    .await
    .expect("the connection's state says that no computer was chosen");
    assert!(
        !words.contains("Studio"),
        "the sentence names no host and says nothing of what stands: {words}"
    );
    assert_eq!(in_use(companion), None);

    std::fs::remove_dir(&blocked).expect("the place is free");
    taken_up(companion).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host)),
        "the pairing is taken up once the choice can be kept"
    );
    assert!(
        !reason_of(companion).contains("could not choose a computer"),
        "a choice takes the words away"
    );
    host.stop().await;
}

/// An automatic choice whose write renamed the file into place and then failed to flush its folder:
/// the decision starts no keeper and says that it could not choose a computer, and the step reads the
/// file as it stands. The file names the pairing, so what the device remembers names it too, and no
/// view names another host. The decision that the change of the memory wakes takes the pairing up,
/// since the file holds it, and writes nothing again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_decision_whose_write_fails_at_the_flush_leaves_the_file_and_the_memory_naming_the_pairing()
 {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    let state = companion.app.state::<companion_tauri::AppState>();
    // The pairing is listed by a direct write that wakes no decision, so the decision that is asked
    // for owes it.
    let record = paired_with(&host, "Studio");
    let id = PairingId::of(&record);
    companion
        .device()
        .pairing()
        .hosts
        .record(record)
        .expect("the host is listed");

    let mut waiting = state.hold_the_choice_at(ChoicePoint::BeforeGate);
    let handle = companion.app.handle().clone();
    let asked = tokio::spawn(async move { companion_tauri::hosts::take_up_now(&handle).await });
    tokio::time::timeout(TAKEN_WITHIN, waiting.reached())
        .await
        .expect("the decision reaches the gate");
    // The decision that the step's change of the memory wakes waits at the gate behind it: every
    // view is read before it can repair any of them.
    let later = state.hold_the_choice_at(ChoicePoint::BeforeGate);
    let refused_flush = kr_flush::testing::refuse_flushes_of(phone.data.path());
    waiting.release();
    tokio::time::timeout(TAKEN_WITHIN, asked)
        .await
        .expect("the decision ends within its bound")
        .expect("the decision's ask ran");
    let after = views_of(companion);
    drop(refused_flush);

    assert!(
        matches!(
            &after.file,
            UseRead::State(held)
                if held.in_use == Some(Mark::of(&id)) && held.seen.contains(&Mark::of(&id))
        ),
        "the file stands as the write left it: it names the pairing and has seen it: {after:?}"
    );
    assert!(after.known, "the choice is known");
    assert_eq!(
        after.remembered,
        Some(id),
        "what is remembered follows the file"
    );
    assert!(
        !after.keeper && !state.contact_owner().keeps_pairing(&id),
        "the decision whose write was not proved starts no keeper: {after:?}"
    );
    assert!(
        after.words.contains("could not choose a computer"),
        "the decision says that it could not choose a computer: {}",
        after.words
    );

    later.release();
    tokio::time::timeout(TAKEN_WITHIN, async {
        while !state.contact_owner().keeps_pairing(&id) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the next decision takes up the pairing that the file names");
    until_no_choice_is_under_way(companion).await;
    assert!(
        matches!(
            companion.device().use_read(),
            UseRead::State(held) if held.in_use == Some(Mark::of(&id))
        ),
        "the file still names the pairing"
    );
    host.stop().await;
}

/// Settings that could not be written are told with a retry, and the words go once they are.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn settings_that_could_not_be_saved_are_told_and_the_words_go_once_they_are() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    let blocked = data.path().join("command-host.new");
    std::fs::create_dir(&blocked).expect("the staged file's place is taken");
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;

    taken_up(companion).await;
    let words = until_told(companion, "could not choose a computer", QUIET)
        .await
        .expect("the connection's state says that no computer was chosen");
    assert!(
        words.ends_with(" and will try again by itself."),
        "a retry is named: {words}"
    );

    std::fs::remove_dir(&blocked).expect("the place is free");
    taken_up(companion).await;
    assert_eq!(reason_of(companion), NOT_REACHED_YET);
    host.stop().await;
}

/// A file of the earlier form that cannot be brought up to date because the list cannot be read is
/// told as that: the list, not the settings, could not be read. The words go once the list can be
/// read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_migration_that_cannot_read_the_list_says_so_and_the_words_go_once_it_can() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    list_without_an_application(data.path(), &host, "Studio");
    let list = data.path().join(HOSTS_DIRECTORY).join("hosts.json");
    let aside = spoil_the_list(&list);
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    assert_eq!(
        companion.device().use_read(),
        UseRead::Absent,
        "the file was not written: the list could not be read"
    );

    taken_up(companion).await;
    let words = until_told(companion, "could not choose a computer", QUIET)
        .await
        .expect("the connection's state says that no computer was chosen");
    assert!(
        words.ends_with(" and will try again by itself."),
        "a retry is named: {words}"
    );

    mend_the_list(&list, &aside);
    taken_up(companion).await;
    assert_eq!(
        companion.device().use_read(),
        UseRead::State(UseState {
            in_use: None,
            seen: marks_of(&listed_by(companion)),
        }),
        "the file is written once the list can be read"
    );
    assert_eq!(reason_of(companion), NOT_REACHED_YET);
    host.stop().await;
}

/// An attempt that cannot be read is told with a retry, and the pairing is taken up once it can.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_last_pairing_that_cannot_be_read_is_told_and_the_words_go_once_it_can() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    list_without_an_application(data.path(), &host, "Studio");
    let attempt = data.path().join(HOSTS_DIRECTORY).join("attempt.json");
    std::fs::write(&attempt, "not an attempt").expect("the file is written");
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;

    taken_up(companion).await;
    let words = until_told(companion, "could not choose a computer", QUIET)
        .await
        .expect("the connection's state says that no computer was chosen");
    assert!(
        words.ends_with(" and will try again by itself."),
        "a retry is named: {words}"
    );
    assert_eq!(in_use(companion), None);

    std::fs::remove_file(&attempt).expect("the file is gone");
    taken_up(companion).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host)),
        "the pairing is taken up once the attempt can be read"
    );
    assert!(
        !tells_a_failed_decision(&reason_of(companion)),
        "a choice takes the words away"
    );
    host.stop().await;
}

/// A settle that changes nothing calls no callback: the pairing that the file names, settled again,
/// is told to nobody, and a change of the file is told once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn settling_what_is_already_settled_tells_nobody() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{OnceLock, Weak};

    use companion_tauri::device::Device;

    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    let record = list_without_an_application(data.path(), &host, "Studio");
    let id = PairingId::of(&record);
    let file = UseState {
        in_use: Some(Mark::of(&id)),
        seen: marks_of(&[record]),
    };
    std::fs::write(data.path().join("command-host"), file.to_bytes()).expect("the file is made");
    let capture = Arc::new(support::Capture::default());
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let room: Arc<dyn CandidateRoom> = Arc::new(host.room.clone());
    // Only settle can call the hook here. Count calls before publication so
    // suppression of duplicate views cannot hide an extra wake-up.
    let held: Arc<OnceLock<Weak<Device>>> = Arc::new(OnceLock::new());
    let callbacks = Arc::new(AtomicUsize::new(0));
    let device = Device::with(data.path(), support::parts(secrets, room), {
        let held = Arc::clone(&held);
        let callbacks = Arc::clone(&callbacks);
        let capture = Arc::clone(&capture);
        move || {
            callbacks.fetch_add(1, Ordering::SeqCst);
            let device = held.get().and_then(Weak::upgrade).expect("a live device");
            device.publish_view(|view| {
                capture.keep(&view);
                true
            });
        }
    })
    .expect("the device opens");
    assert!(held.set(Arc::downgrade(&device)).is_ok());

    // The first settle names the pairing that the file names.
    device.settle(Holding::Nothing);
    assert_eq!(device.remembered_in_use(), Some(id));
    let before = capture.len();
    assert_eq!(before, 1, "the first settle publishes the pairing");
    assert_eq!(callbacks.load(Ordering::SeqCst), before);

    device.settle(Holding::Nothing);
    device.settle(Holding::Nothing);
    assert_eq!(
        capture.len(),
        before,
        "the pairing that is settled already is told to nobody"
    );
    assert_eq!(callbacks.load(Ordering::SeqCst), before);
    let none = UseState {
        in_use: None,
        seen: file.seen,
    };
    std::fs::write(data.path().join("command-host"), none.to_bytes()).expect("the file is made");
    device.settle(Holding::Nothing);
    assert_eq!(capture.len(), before + 1, "a change is told once");
    assert_eq!(callbacks.load(Ordering::SeqCst), before + 1);
    assert_eq!(device.remembered_in_use(), None);
    device.settle(Holding::Nothing);
    assert_eq!(capture.len(), before + 1, "and not again");
    assert_eq!(callbacks.load(Ordering::SeqCst), before + 1);
    host.stop().await;
}

/// A list of hosts that cannot be read says nothing about the host in use: no command goes to a host
/// then, the read is an error and not none, and the host in use comes back with the list.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_list_that_cannot_be_read_gives_no_host_to_a_command_and_the_host_returns_with_it() {
    let owner = DeviceKeys::generate().expect("keys");
    let dead = Host::start(&owner).await;
    let live = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    let record = list_without_an_application(data.path(), &dead, "Studio");
    let file = UseState {
        in_use: Some(Mark::of(&PairingId::of(&record))),
        seen: marks_of(&[record]),
    };
    std::fs::write(data.path().join("command-host"), file.to_bytes()).expect("the file is made");
    dead.stop().await;
    let phone = phone_on(data, &live).await;
    let companion = &phone.companion;
    let state = companion.app.state::<companion_tauri::AppState>();
    assert!(
        state
            .paired_context()
            .is_ok_and(|context| context.is_some()),
        "the host in use is the host that a command goes to"
    );

    let list = phone.data.path().join(HOSTS_DIRECTORY).join("hosts.json");
    let aside = spoil_the_list(&list);
    assert!(
        companion.device().host_in_use().is_err(),
        "a list that cannot be read is an error, not none"
    );
    assert!(
        state.paired_context().is_err(),
        "no command goes to a host or to this machine while the list cannot be read"
    );

    mend_the_list(&list, &aside);
    assert!(
        state
            .paired_context()
            .is_ok_and(|context| context.is_some()),
        "the host in use comes back with the list"
    );
    live.stop().await;
}

/// A choice that could not be read when the application opened is unknown, which is not none: the
/// host in use and the context of a command are errors, a command that would have gone to this
/// machine's worker is refused with the failure, and the host is in use once a decision has read the
/// list.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_choice_that_could_not_be_read_at_the_start_is_unknown_and_no_route_is_opened() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    let record = list_without_an_application(data.path(), &host, "Studio");
    let file = UseState {
        in_use: Some(Mark::of(&PairingId::of(&record))),
        seen: marks_of(&[record]),
    };
    std::fs::write(data.path().join("command-host"), file.to_bytes()).expect("the file is made");
    let list = data.path().join(HOSTS_DIRECTORY).join("hosts.json");
    let aside = spoil_the_list(&list);
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    let state = companion.app.state::<companion_tauri::AppState>();

    assert!(
        companion.device().host_in_use().is_err(),
        "the host in use is unknown, not none"
    );
    assert!(
        state.paired_context().is_err(),
        "the context of a command is an error, not none"
    );
    let refused = companion
        .call(
            "session_images",
            json!({
                "params": {
                    "session_id": "00000000-0000-4000-8000-000000000001",
                    "after": null
                },
                "opening": "screen",
            }),
        )
        .expect_err("the command is refused");
    assert!(
        refused["message"].as_str().is_some_and(|words| {
            words.contains("StoreFailed")
                && !words.contains("listed by a host this device is paired with")
        }),
        "the refusal is the failure of the read, not the words of a computer with no host: {refused}"
    );

    mend_the_list(&list, &aside);
    taken_up(companion).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host)),
        "the host is in use once a decision has read the list"
    );
    host.stop().await;
}

/// A saved choice that cannot be understood leaves the host in use unknown, not none: no command
/// goes to this machine's worker, and a choice by hand makes the host known.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_damaged_choice_file_leaves_the_host_unknown_until_a_choice_by_hand() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    list_without_an_application(data.path(), &host, "Studio");
    std::fs::write(data.path().join("command-host"), "not a host").expect("the file is damaged");
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    let state = companion.app.state::<companion_tauri::AppState>();

    assert!(
        companion.device().host_in_use().is_err(),
        "the host in use is unknown, not none"
    );
    assert!(
        state.paired_context().is_err(),
        "the context of a command is an error, not none"
    );

    companion
        .call(
            "hosts_use",
            json!({ "reference": reference_for(companion, &host) }),
        )
        .expect("a choice by hand is kept");
    assert_eq!(in_use(companion), Some(declared_by(&host)));
    assert!(
        state
            .paired_context()
            .is_ok_and(|context| context.is_some()),
        "the choice is known"
    );
    host.stop().await;
}

/// A failed decision never says what a keeper that tries has not: a host in use that is not reached
/// keeps the words of its own try, and the decision chooses nothing. A decision that fails over an
/// attempt that cannot be read leaves the file and the list as they are, so the settle step still
/// names the pairing that the keeper tries. A file that keeps the choice and is damaged is another
/// case: the step ends the keeper (the choice is not known), no keeper tries, and the decision's
/// words are then true and stand.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_words_of_a_failed_decision_never_stand_over_a_keeper_that_tries() {
    let owner = DeviceKeys::generate().expect("keys");
    let dead = Host::start(&owner).await;
    let live = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    let record = list_without_an_application(data.path(), &dead, "Studio");
    let id = PairingId::of(&record);
    let file = UseState {
        in_use: Some(Mark::of(&id)),
        seen: marks_of(&[record]),
    };
    std::fs::write(data.path().join("command-host"), file.to_bytes()).expect("the file is made");
    dead.stop().await;
    let phone = phone_on(data, &live).await;
    let companion = &phone.companion;

    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    let state = companion.app.state::<companion_tauri::AppState>();
    assert!(
        state.contact_owner().keeps_pairing(&id),
        "a keeper tries the host in use"
    );
    let chosen = state.contact_owner().stand().choice;
    let attempt = phone.data.path().join(HOSTS_DIRECTORY).join("attempt.json");
    std::fs::write(&attempt, "not an attempt").expect("the attempt file is damaged");
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;

    assert!(
        !tells_a_failed_decision(&reason_of(companion)),
        "the keeper's own words stand: {}",
        reason_of(companion)
    );
    assert_eq!(
        state.contact_owner().stand().choice,
        chosen,
        "the decision chose nothing"
    );
    assert!(
        state.contact_owner().keeps_pairing(&id),
        "the keeper that tries stands: the file and the list still name its pairing"
    );

    // The file that keeps the choice is damaged: the choice is not known, the keeper ends with the
    // choice, and the decision's words stand over no keeper.
    std::fs::remove_file(&attempt).expect("the attempt file is gone");
    std::fs::write(phone.data.path().join("command-host"), "not a host")
        .expect("the file is damaged");
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;

    assert!(
        companion.device().host_in_use().is_err(),
        "the choice is not known while the file is damaged"
    );
    assert!(
        !state.contact_owner().keeps_pairing(&id),
        "no keeper tries a host that the file does not name"
    );
    assert!(
        state.contact_owner().stand().choice > chosen,
        "the choice ended through the owner"
    );
    assert!(
        reason_of(companion).contains("pick the computer in your list"),
        "the decision's words stand over no keeper: {}",
        reason_of(companion)
    );
    live.stop().await;
}

/// Two decisions asked for at once start one keeper: they are made one after the other, and the
/// second finds the keeper that the first started.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_decisions_asked_for_at_once_start_one_keeper() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    companion
        .device()
        .pairing()
        .hosts
        .record(paired_with(&host, "Studio"))
        .expect("the host is listed");
    let before = choice_under_the_gate(companion).await;

    let (first, second) = (
        companion.app.handle().clone(),
        companion.app.handle().clone(),
    );
    let asked = tokio::time::timeout(TAKEN_WITHIN, async {
        tokio::join!(
            companion_tauri::hosts::take_up_now(&first),
            companion_tauri::hosts::take_up_now(&second)
        )
    })
    .await;
    assert!(asked.is_ok(), "both asks are answered");
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host))
    );
    until_no_choice_is_under_way(companion).await;
    let made = choice_under_the_gate(companion).await - before;
    assert_eq!(
        made, 1,
        "exactly one keeper was made for the two decisions: {made}"
    );
    host.stop().await;
}

/// A host that is paired with again while its keeper runs is reached by a keeper of the new
/// pairing, and the old pairing's keeper is let go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_paired_with_again_while_its_keeper_runs_gets_a_keeper_of_the_new_pairing() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    let first = list_without_an_application(data.path(), &host, "Studio");
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    taken_up(companion).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host))
    );
    until_no_choice_is_under_way(companion).await;
    let state = companion.app.state::<companion_tauri::AppState>();
    let owner_of_the_choice = Arc::clone(state.contact_owner());
    let old = PairingId::of(&first);
    assert!(
        owner_of_the_choice.keeps_pairing(&old),
        "a keeper runs for the first pairing"
    );
    let chosen = owner_of_the_choice.stand().choice;

    let mut again = first;
    again.device_id = DeviceId::new(kr_ipc::new_uuid());
    let new = PairingId::of(&again);
    companion
        .device()
        .pairing()
        .hosts
        .record(again)
        .expect("the host is paired with again");
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert!(
        owner_of_the_choice.keeps_pairing(&new),
        "a keeper runs for the new pairing"
    );
    assert!(
        !owner_of_the_choice.keeps_pairing(&old),
        "the old pairing's keeper is let go"
    );
    assert_eq!(
        owner_of_the_choice.stand().choice,
        chosen + 1,
        "one choice made the change"
    );
    host.stop().await;
}

/// A host in use that is paired with again stays in use when another host's pairing is owed in the
/// same decision: the saved choice names a pairing that is no longer listed, the host's newest
/// pairing takes the choice's place, and the other host's pairing is seen and not taken.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_paired_with_again_stays_in_use_while_another_hosts_pairing_is_owed() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let other = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    let first = list_without_an_application(data.path(), &host, "Studio");
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    taken_up(companion).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host)),
        "the first pairing is taken up"
    );
    until_no_choice_is_under_way(companion).await;

    let mut again = first.clone();
    again.device_id = DeviceId::new(kr_ipc::new_uuid());
    let new = PairingId::of(&again);
    let owed = paired_with(&other, "Desk");
    let owed_mark = Mark::of(&PairingId::of(&owed));
    companion
        .device()
        .pairing()
        .hosts
        .record(again)
        .expect("the host is paired with again");
    companion
        .device()
        .pairing()
        .hosts
        .record(owed)
        .expect("the other host is paired with");
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;

    assert_eq!(
        in_use(companion),
        Some(declared_by(&host)),
        "the host in use stays in use and the other host's pairing is not taken"
    );
    match companion.device().use_read() {
        UseRead::State(state) => {
            assert_eq!(
                state.in_use,
                Some(Mark::of(&new)),
                "the saved choice names the new pairing of the host in use"
            );
            assert!(
                state.seen.contains(&Mark::of(&new)) && state.seen.contains(&owed_mark),
                "both pairings are seen"
            );
        }
        _ => panic!("the file holds a state"),
    }
    host.stop().await;
    other.stop().await;
}

/// A keeper that has recorded its end is not a keeper that runs, though its task does not read as
/// finished yet: a decision that runs in between starts the keeper again, and the restart is not
/// lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_decision_that_runs_after_a_keeper_recorded_its_end_starts_the_keeper_again() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    let record = list_without_an_application(data.path(), &host, "Studio");
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    taken_up(companion).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host))
    );
    until_no_choice_is_under_way(companion).await;
    let state = companion.app.state::<companion_tauri::AppState>();
    let owner_of_the_choice = Arc::clone(state.contact_owner());
    let id = PairingId::of(&record);
    assert!(
        owner_of_the_choice.keeps_pairing(&id),
        "a keeper runs for the pairing"
    );
    let chosen = owner_of_the_choice.stand().choice;

    owner_of_the_choice.keeper_ended(chosen);
    assert!(
        !owner_of_the_choice.keeps_pairing(&id),
        "the recorded end says that no keeper runs, whatever its task reads as"
    );
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        owner_of_the_choice.stand().choice,
        chosen + 1,
        "the decision started the keeper again"
    );
    assert!(
        owner_of_the_choice.keeps_pairing(&id),
        "a keeper runs for the pairing again"
    );
    host.stop().await;
}

/// A keeper that is ended records its end before it wakes the decision: where the wake is made, the
/// choice in force is not kept, so the decision that the wake gives starts the keeper again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_keeper_that_is_ended_records_its_end_before_the_wake_and_a_new_keeper_follows() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    let record = list_without_an_application(data.path(), &host, "Studio");
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    taken_up(companion).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host))
    );
    until_no_choice_is_under_way(companion).await;
    let state = companion.app.state::<companion_tauri::AppState>();
    let owner_of_the_choice = Arc::clone(state.contact_owner());
    let id = PairingId::of(&record);
    assert!(
        owner_of_the_choice.keeps_pairing(&id),
        "a keeper runs for the pairing"
    );
    let chosen = owner_of_the_choice.stand().choice;
    let kept_at_the_wake = Arc::new(std::sync::Mutex::new(Vec::new()));
    {
        let owner_of_the_choice = Arc::clone(&owner_of_the_choice);
        let kept_at_the_wake = Arc::clone(&kept_at_the_wake);
        state.takeup().run_at_wake(move || {
            kept_at_the_wake
                .lock()
                .expect("the list of what was read")
                .push(owner_of_the_choice.keeps_pairing(&id));
        });
    }

    // The task stays in the choice's record, as one that ends by itself does, so the record reads
    // it as running until the end is recorded.
    assert!(owner_of_the_choice.abort_task(), "the keeper's task stands");
    tokio::time::timeout(TAKEN_WITHIN, async {
        while kept_at_the_wake
            .lock()
            .expect("the list of what was read")
            .is_empty()
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the keeper's end woke the decision");
    assert_eq!(
        kept_at_the_wake
            .lock()
            .expect("the list of what was read")
            .first(),
        Some(&false),
        "the end is recorded where the decision is woken"
    );
    tokio::time::timeout(TAKEN_WITHIN, async {
        while !owner_of_the_choice.keeps_pairing(&id) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the decision that the wake gives starts a keeper again");
    assert_eq!(
        owner_of_the_choice.stand().choice,
        chosen + 1,
        "one choice made the new keeper"
    );
    host.stop().await;
}

/// A host that is paired with again after its connection stood stays in use: the new pairing
/// replaces the old in the saved choice, and the next start takes it up. Both pairings are made by
/// the pairing flow, the owner approving each, and the connection is up before the first one is
/// ended. A host takes no pairing from an endpoint that it still holds one for, so the owner ends
/// the first pairing at the host, and the flow refuses a host that the records still list, so the
/// case removes the first record from the store, which no product path does, before the second
/// pairing begins.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_paired_with_again_after_its_first_pairing_was_ended_stays_in_use_and_is_taken_up_at_the_next_start()
 {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let phone = unpaired_phone_controlled(&host, &LinkControl::new());
    let companion = &phone.companion;
    pair(&phone, &host, &owner, &[ActionRight::SessionView]).await;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host)),
        "the first pairing is taken up"
    );
    until_no_choice_is_under_way(companion).await;
    assert!(
        until_connected(companion, TAKEN_WITHIN).await,
        "the connection is up"
    );

    let first = listed_by(companion)
        .pop()
        .expect("the first pairing is listed");
    tokio::time::timeout(TAKEN_WITHIN, host.network().revoke_device(first.device_id))
        .await
        .expect("the host ends the first pairing within the bound")
        .expect("the owner ends the first pairing at the host");
    companion
        .device()
        .pairing()
        .hosts
        .forget(declared_by(&host))
        .expect("the store removes the first pairing");
    pair(&phone, &host, &owner, &[ActionRight::SessionView]).await;
    let again = listed_by(companion)
        .pop()
        .expect("the second pairing is listed");
    assert_ne!(
        again.device_id, first.device_id,
        "the host gave this device another identity"
    );
    let new = PairingId::of(&again);
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;

    let held = companion
        .device()
        .host_in_use()
        .expect("the records read")
        .expect("the host is still in use");
    assert_eq!(
        PairingId::of(&held),
        new,
        "the new pairing is the one in use"
    );
    match companion.device().use_read() {
        UseRead::State(state) => {
            assert_eq!(
                state.in_use,
                Some(Mark::of(&new)),
                "the saved choice names the new pairing"
            );
            assert!(
                state.seen.contains(&Mark::of(&new)),
                "the new pairing is seen"
            );
        }
        _ => panic!("the file holds a state"),
    }

    let restarted = started_again(&phone).await;
    taken_up(&restarted).await;
    assert_eq!(
        until_in_use(&restarted, TAKEN_WITHIN).await,
        Some(declared_by(&host)),
        "the next start takes the host up"
    );
    let taken = restarted
        .device()
        .host_in_use()
        .expect("the records read")
        .expect("a host is in use");
    assert_eq!(PairingId::of(&taken), new, "it is the new pairing");
    host.stop().await;
}

/// A computer that reaches its own host takes no pairing that arrives: the pairing is seen, so a
/// computer whose own host goes down later never takes one that it refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_computer_that_reaches_its_own_host_sees_a_pairing_that_arrives_and_takes_none() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    let state = companion.app.state::<companion_tauri::AppState>();
    drop(state.contact_owner().choose(
        &companion_tauri::contact::Target::Local,
        "the host on this machine",
    ));
    let chosen = state.contact_owner().stand().choice;

    let record = paired_with(&host, "Studio");
    companion
        .device()
        .pairing()
        .hosts
        .record(record.clone())
        .expect("a pairing arrives");
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert!(is_seen(companion, &record), "the pairing is seen");
    assert_eq!(in_use(companion), None, "none is taken");
    assert_eq!(
        state.contact_owner().stand().choice,
        chosen,
        "no choice was made"
    );
    host.stop().await;
}

/// A host in use that the file names, on a computer that reaches its own host over a live
/// connection, starts no keeper, and the connection to its own host stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_computer_that_reaches_its_own_host_starts_no_keeper_for_a_stored_host() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    let record = list_without_an_application(data.path(), &host, "Studio");
    let file = UseState {
        in_use: Some(Mark::of(&PairingId::of(&record))),
        seen: marks_of(std::slice::from_ref(&record)),
    };
    std::fs::write(data.path().join("command-host"), file.to_bytes()).expect("the file is made");
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    let state = companion.app.state::<companion_tauri::AppState>();
    drop(state.contact_owner().choose(
        &companion_tauri::contact::Target::Local,
        "the host on this machine",
    ));
    state.connected(local_connection(&host).await);
    let chosen = state.contact_owner().stand().choice;
    let before = views_of(companion);
    assert!(
        before.held && before.connected && state.contact_owner().keeps_own_host(),
        "the connection to the host on this machine is up before the decision: {before:?}"
    );

    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert!(
        !state.contact_owner().keeps_pairing(&PairingId::of(&record)),
        "no keeper runs for the stored host"
    );
    assert_eq!(
        state.contact_owner().stand().choice,
        chosen,
        "no choice was made"
    );
    let after = views_of(companion);
    assert!(
        state.contact_owner().keeps_own_host() && after.held && after.connected,
        "the host on this machine stays the choice and stays connected after the decision and its settle step: {after:?}"
    );
    host.stop().await;
}

/// A forget leaves the pairing seen, so a decision that reads the earlier records back, as a power
/// loss brings them, owes nothing and takes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn records_that_come_back_after_a_forget_owe_nothing_because_the_pairing_stays_seen() {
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
    let record = listed_by(companion).remove(0);
    let list = phone.data.path().join(HOSTS_DIRECTORY).join("hosts.json");
    let earlier = list.with_file_name("hosts.earlier");
    std::fs::copy(&list, &earlier).expect("the records are kept aside");

    companion
        .call(
            "hosts_forget",
            json!({ "reference": reference_for(companion, &host) }),
        )
        .expect("the host is forgotten");
    until_no_choice_is_under_way(companion).await;
    assert!(
        is_seen(companion, &record),
        "the file keeps the digest of the pairing that was forgotten"
    );
    std::fs::copy(&earlier, &list).expect("the earlier records are back");
    assert_eq!(
        listed_by(companion).len(),
        1,
        "the host is listed again, as after a power loss"
    );

    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    let after = views_of(companion);
    assert_eq!(
        in_use(companion),
        None,
        "a pairing that was seen is not owed again: {after:?}"
    );
    assert!(
        !after.keeper && !after.connected,
        "no connection is made: {after:?}"
    );
    host.stop().await;
}

/// A choice that names no listed pairing is written as none, and a pairing that comes back is not
/// taken by it: the file no longer names it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_choice_that_names_no_listed_pairing_is_cleared_and_the_pairing_that_returns_is_not_taken()
 {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    let record = list_without_an_application(data.path(), &host, "Studio");
    let file = UseState {
        in_use: Some(Mark::of(&PairingId::of(&record))),
        seen: marks_of(std::slice::from_ref(&record)),
    };
    std::fs::write(data.path().join("command-host"), file.to_bytes()).expect("the file is made");
    PairedHosts::open(data.path().join(HOSTS_DIRECTORY))
        .expect("the records open")
        .forget(declared_by(&host))
        .expect("the store removes the pairing");
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;

    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert!(
        matches!(
            companion.device().use_read(),
            UseRead::State(held) if held.in_use.is_none() && held.seen.contains(&Mark::of(&PairingId::of(&record)))
        ),
        "the dangling choice is written as none, and the pairing stays seen"
    );

    companion
        .device()
        .pairing()
        .hosts
        .record(record)
        .expect("the pairing comes back");
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    let after = views_of(companion);
    assert_eq!(
        in_use(companion),
        None,
        "no decision takes the pairing that came back: {after:?}"
    );
    assert!(!after.keeper, "no keeper runs: {after:?}");
    host.stop().await;
}

/// A forget over a file that holds the state already flushes the folder of the file before the
/// records change rely on it: where the flush fails the forget is refused and the host stays listed,
/// and once the flush works the forget goes through.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forget_over_a_file_that_holds_the_state_already_flushes_its_folder_first() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    let record = list_without_an_application(data.path(), &host, "Studio");
    let file = UseState {
        in_use: None,
        seen: marks_of(std::slice::from_ref(&record)),
    };
    std::fs::write(data.path().join("command-host"), file.to_bytes()).expect("the file is made");
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    let reference = reference_for(companion, &host);

    let refused_flush = kr_flush::testing::refuse_flushes_of(phone.data.path());
    let refused = companion.call("hosts_forget", json!({ "reference": reference }));
    drop(refused_flush);
    let refusal = refused.expect_err("a file that may not be durable is not relied on");
    assert!(
        !refusal["message"]
            .as_str()
            .unwrap_or_default()
            .contains("Nothing was written"),
        "the answer says nothing of what was written: {refusal}"
    );
    assert_eq!(
        listed_by(companion).len(),
        1,
        "the host stays listed where the flush failed"
    );

    companion
        .call("hosts_forget", json!({ "reference": reference }))
        .expect("the forget goes through once the folder can be flushed");
    assert!(
        listed_by(companion).is_empty(),
        "the host is forgotten once the flush works"
    );
    host.stop().await;
}

/// A device with no application state has not read its saved choice until the settle step runs: it
/// is not known, which is not none, and the step then says what the file and the records say.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_with_no_application_state_does_not_know_its_choice_until_the_step_runs() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    let capture = Arc::new(support::Capture::default());
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let room: Arc<dyn CandidateRoom> = Arc::new(host.room.clone());
    let device = support::device(data.path(), secrets, room, &capture);

    assert!(
        device.host_in_use().is_err(),
        "a choice that no step has read is not none"
    );
    assert_eq!(device.remembered_in_use(), None);
    device.settle(Holding::Nothing);
    assert!(
        matches!(device.host_in_use(), Ok(None)),
        "once the step has read the file, none is in use"
    );
    host.stop().await;
}

/// Whether `words` are the sentence of a decision that could not choose a computer: the one that
/// the cases leave hidden under a keeper that tries.
fn tells_a_failed_decision(words: &str) -> bool {
    words.contains("choose a computer")
}

/// The one function that ends a choice takes the words that belong to it. A decision that failed
/// while a keeper tried leaves its sentence hidden; once the step ends that choice and no host is in
/// use, the sentence does not come out of hiding.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_step_that_ends_a_choice_takes_the_hidden_sentence_of_a_failed_decision_with_it() {
    let owner = DeviceKeys::generate().expect("keys");
    let dead = Host::start(&owner).await;
    let live = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    let record = list_without_an_application(data.path(), &dead, "Studio");
    let id = PairingId::of(&record);
    let named = UseState {
        in_use: Some(Mark::of(&id)),
        seen: marks_of(std::slice::from_ref(&record)),
    };
    std::fs::write(data.path().join("command-host"), named.to_bytes()).expect("the file is made");
    dead.stop().await;
    let phone = phone_on(data, &live).await;
    let companion = &phone.companion;
    let state = companion.app.state::<companion_tauri::AppState>();

    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert!(
        state.contact_owner().keeps_pairing(&id),
        "a keeper tries the host in use"
    );
    let attempt = phone.data.path().join(HOSTS_DIRECTORY).join("attempt.json");
    std::fs::write(&attempt, "not an attempt").expect("the attempt file is damaged");
    taken_up(companion).await;
    // The damaged attempt keeps every decision failing, and a failed decision is tried again by
    // itself: the next one is held before the gate until the act has been read, so that no retry
    // runs its settle step inside the baseline or the views after the act.
    let held = decision_held(companion).await;
    assert!(
        state
            .contact_owner()
            .stored_takeup_words()
            .is_some_and(|words| tells_a_failed_decision(&words)),
        "the decision stored its sentence under the keeper that tries"
    );
    assert!(
        !tells_a_failed_decision(&reason_of(companion)),
        "the sentence of the decision is hidden while a keeper tries: {}",
        reason_of(companion)
    );

    // The earlier file that names none is back, and a refused choice runs the step that ends the
    // keeper; the decision that is held waits at the gate while the views are read, and the
    // decision that the end wakes comes after it.
    let none = UseState {
        in_use: None,
        seen: marks_of(std::slice::from_ref(&record)),
    };
    std::fs::write(phone.data.path().join("command-host"), none.to_bytes())
        .expect("the earlier file is back");
    let before = views_of(companion);
    assert!(
        before.keeper && !before.held,
        "the keeper of the host that does not answer runs and holds no connection: {before:?}"
    );
    let mut stale = record;
    stale.device_id = DeviceId::new(kr_ipc::new_uuid());
    let (refused, after, decision) = refused_choice(companion, &before, stale).await;
    assert!(refused, "the choice is refused");
    assert!(
        !after.keeper && after.remembered.is_none(),
        "the step ended the keeper that the file does not name: {after:?}"
    );
    assert!(
        !tells_a_failed_decision(&after.words),
        "the sentence of the ended choice is gone with it: {after:?}"
    );
    assert!(
        state.contact_owner().stored_takeup_words().is_none(),
        "the stored sentence of the ended choice is taken away, not only hidden"
    );
    decision.release();
    held.let_go().await;
    until_no_choice_is_under_way(companion).await;
    live.stop().await;
}

/// A choice that is not known is not none for the inbox: the visit says that it cannot tell, and no
/// empty list passes for the inboxes of hosts that were not visited.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_inbox_visit_over_a_choice_that_is_not_known_is_refused_and_not_empty() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    list_without_an_application(data.path(), &host, "Studio");
    std::fs::write(data.path().join("command-host"), "not a host").expect("the file is damaged");
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    assert!(
        companion.device().host_in_use().is_err(),
        "the choice is not known while the file is damaged"
    );

    let visited = companion.call("inbox_hosts", json!({}));
    let refusal = match visited {
        Err(refusal) => refusal,
        Ok(answer) => {
            panic!("a visit over a choice that is not known is answered, not refused: {answer:?}")
        }
    };
    assert!(
        refusal["message"]
            .as_str()
            .is_some_and(|words| words.contains("could not read its saved choice of host")),
        "the refusal says that the saved choice could not be read, as the memory words it: {refusal}"
    );
    host.stop().await;
}

/// A stop whose first mark is refused names the attempt that it read. The task that ends clears its
/// own file, so the second read finds none; the pairing of the attempt that the first read named is
/// seen all the same, before the stop answers. A decision that the case then asks for takes nothing:
/// the file still names no host in use, so a stop that saw nothing cannot pass for one that did,
/// whether or not a decision took the pairing between the stop and the first read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_whose_first_mark_is_refused_sees_the_pairing_though_the_second_read_finds_no_file()
{
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    let device = companion.device();
    let records = &device.pairing().hosts;
    let record = paired_with(&host, "Studio");
    records
        .keep_attempt(&attempt_for(&record))
        .expect("the attempt waits for its owner");
    records
        .record(record.clone())
        .expect("the pairing is recorded");
    records.fail_next_attempt_mark();
    let marked = records.hold_after_stop_mark();

    let stopping = companion.start_call("pairing_stop", json!({}));
    assert!(
        tokio::task::block_in_place(|| marked.wait_reached(TAKEN_WITHIN)),
        "the stop made its first read of the attempt"
    );
    records
        .clear_attempt()
        .expect("the task of the attempt cleared its own file");
    marked.release();
    let _ = tokio::time::timeout(TAKEN_WITHIN, stopping)
        .await
        .expect("the stop ends")
        .expect("the call ends");

    assert!(
        is_seen(companion, &record),
        "the pairing of the attempt that the first read named is seen"
    );
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        companion.device().use_read(),
        UseRead::State(UseState {
            in_use: None,
            seen: marks_of(std::slice::from_ref(&record)),
        }),
        "the stop saw the pairing, so the decision that follows takes nothing"
    );
    host.stop().await;
}

/// A stop whose first mark is durable keeps that attempt's host in what it sees, and reads the file
/// again after the task has ended: a newer attempt that took the marked file in between is marked,
/// and its pairing is seen too, before the stop clears the file. A decision that the case then asks
/// for takes neither pairing: the file names no host in use and holds both as seen, so a stop that
/// saw only one of the two cannot pass for one that saw both, whether or not a decision took the
/// other pairing between the stop and the first read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_sees_the_pairing_it_marked_and_the_pairing_of_the_attempt_that_replaced_it() {
    let owner = DeviceKeys::generate().expect("keys");
    let first = Host::start(&owner).await;
    let second = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    the_first_start_wrote_its_file(data.path());
    let phone = phone_on(data, &first).await;
    let companion = &phone.companion;
    let device = companion.device();
    let records = &device.pairing().hosts;
    let earlier = paired_with(&first, "Studio");
    let later = paired_with(&second, "Office");
    records
        .keep_attempt(&attempt_for(&earlier))
        .expect("the attempt waits for its owner");
    records
        .record(earlier.clone())
        .expect("the first pairing is recorded");
    records
        .record(later.clone())
        .expect("the second pairing is recorded");
    let marked = records.hold_after_stop_mark();

    let stopping = companion.start_call("pairing_stop", json!({}));
    assert!(
        tokio::task::block_in_place(|| marked.wait_reached(TAKEN_WITHIN)),
        "the stop marked the first attempt"
    );
    records
        .keep_attempt(&attempt_for(&later))
        .expect("a newer attempt takes the marked file");
    marked.release();
    let _ = tokio::time::timeout(TAKEN_WITHIN, stopping)
        .await
        .expect("the stop ends")
        .expect("the call ends");

    assert!(
        is_seen(companion, &earlier),
        "the pairing of the attempt that the first mark named is seen"
    );
    assert!(
        is_seen(companion, &later),
        "the pairing of the attempt that stood at the second read is seen"
    );
    taken_up(companion).await;
    until_no_choice_is_under_way(companion).await;
    assert_eq!(
        companion.device().use_read(),
        UseRead::State(UseState {
            in_use: None,
            seen: marks_of(&[earlier, later]),
        }),
        "the stop saw both pairings, so the decision that follows takes neither"
    );
    assert!(
        !matches!(records.resumable_attempt(), Resumable::Attempt(_)),
        "no attempt stands that a launch would take up"
    );
    first.stop().await;
    second.stop().await;
}

/// The voice call's reader of the choice answers 'another' only where the choice names another
/// host, 'not another' where it names the call's own host or none, and 'not known' where the choice
/// cannot be read: a call is ended by 'another' alone, so 'not known' ends none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_voice_reader_tells_a_choice_that_is_not_known_from_none_and_from_another_host() {
    let owner = DeviceKeys::generate().expect("keys");
    let studio = Host::start(&owner).await;
    let desk = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    let record_studio = list_without_an_application(data.path(), &studio, "Studio");
    let record_desk = list_without_an_application(data.path(), &desk, "Desk");
    let file = UseState {
        in_use: Some(Mark::of(&PairingId::of(&record_studio))),
        seen: marks_of(&[record_studio.clone(), record_desk.clone()]),
    };
    std::fs::write(data.path().join("command-host"), file.to_bytes()).expect("the file is made");
    let phone = phone_on(data, &studio).await;
    let companion = &phone.companion;
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&studio)),
        "the first host is the one in use"
    );
    let reach = AppReach::new(companion.app.handle().clone());

    assert_eq!(
        reach.another_host_in_use(&record_desk),
        Choice::Another,
        "a call of the second host is another host's while the first is in use"
    );
    assert_eq!(
        reach.another_host_in_use(&record_studio),
        Choice::NotAnother,
        "a call of the host in use is not another's"
    );

    companion
        .call(
            "hosts_forget",
            json!({ "reference": reference_for(companion, &studio) }),
        )
        .expect("the host in use is forgotten");
    assert!(
        matches!(companion.device().host_in_use(), Ok(None)),
        "no host is in use and that is known"
    );
    assert_eq!(
        reach.another_host_in_use(&record_desk),
        Choice::NotAnother,
        "none in use is not another host and is not 'not known'"
    );

    std::fs::write(phone.data.path().join("command-host"), "not a host")
        .expect("the file is damaged");
    taken_up(companion).await;
    assert!(
        companion.device().host_in_use().is_err(),
        "the choice is not known while the file is damaged"
    );
    assert_eq!(
        reach.another_host_in_use(&record_desk),
        Choice::Unknown,
        "a choice that cannot be read is neither another host nor none"
    );
    studio.stop().await;
    desk.stop().await;
}

/// The pairing view says apart a list of hosts that was not read, a choice that is not known and a
/// choice that is none: each is a member of the view, and an unread list gives no row while an
/// unknown choice marks none.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_pairing_view_says_apart_a_list_not_read_a_choice_not_known_and_none() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    let record = list_without_an_application(data.path(), &host, "Studio");
    let none = UseState {
        in_use: None,
        seen: marks_of(&[record]),
    };
    std::fs::write(data.path().join("command-host"), none.to_bytes()).expect("the file is made");
    let list = data.path().join(HOSTS_DIRECTORY).join("hosts.json");
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    let view = || {
        companion
            .call("pairing_view", json!({}))
            .expect("the pairing screen")
    };
    assert!(
        matches!(companion.device().host_in_use(), Ok(None)),
        "the choice is known to be none"
    );

    let whole = view();
    assert_eq!(whole["hosts_known"], true, "{whole}");
    assert_eq!(whole["in_use_known"], true, "none in use is known: {whole}");
    assert_eq!(whole["hosts"].as_array().map(Vec::len), Some(1), "{whole}");
    assert_eq!(whole["hosts"][0]["in_use"], false, "{whole}");

    let aside = spoil_the_list(&list);
    let unread = view();
    assert_eq!(unread["hosts_known"], false, "{unread}");
    assert_eq!(
        unread["hosts"].as_array().map(Vec::len),
        Some(0),
        "an unread list gives no row: {unread}"
    );
    assert_eq!(
        unread["in_use_known"], true,
        "an unread list does not make the choice unknown: {unread}"
    );
    mend_the_list(&list, &aside);

    std::fs::write(phone.data.path().join("command-host"), "not a host")
        .expect("the file is damaged");
    taken_up(companion).await;
    let unknown = view();
    assert_eq!(unknown["in_use_known"], false, "{unknown}");
    assert_eq!(
        unknown["hosts_known"], true,
        "an unknown choice does not make the list unread: {unknown}"
    );
    assert_eq!(
        unknown["hosts"].as_array().map(Vec::len),
        Some(1),
        "{unknown}"
    );
    assert_eq!(
        unknown["hosts"][0]["in_use"], false,
        "no row is marked in use while the choice is not known: {unknown}"
    );
    host.stop().await;
}

/// A reference that names a listed host, over a list that cannot be read now, is refused as a
/// failure to read, and never as a host that this computer is not paired with: `hosts_use` and
/// `hosts_forget` leave the list and the choice as they were, and the same reference names the host
/// once the list is back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reference_over_a_list_that_cannot_be_read_is_a_failed_read_and_not_an_unknown_host() {
    let owner = DeviceKeys::generate().expect("keys");
    let host = Host::start(&owner).await;
    let data = tempfile::tempdir().expect("a directory");
    let record = list_without_an_application(data.path(), &host, "Studio");
    let none = UseState {
        in_use: None,
        seen: marks_of(&[record]),
    };
    std::fs::write(data.path().join("command-host"), none.to_bytes()).expect("the file is made");
    let list = data.path().join(HOSTS_DIRECTORY).join("hosts.json");
    let phone = phone_on(data, &host).await;
    let companion = &phone.companion;
    let reference = reference_for(companion, &host);

    let aside = spoil_the_list(&list);
    for command in ["hosts_use", "hosts_forget"] {
        let refused = companion
            .call(command, json!({ "reference": reference }))
            .expect_err("a list that cannot be read names no host");
        assert_eq!(
            refused["code"], "RESOURCE_UNAVAILABLE",
            "{command}: an unread list is a failed read: {refused}"
        );
        assert!(
            refused["message"]
                .as_str()
                .is_some_and(|words| !words.contains("not paired with that host")),
            "{command}: an unread list does not say that the host is not paired: {refused}"
        );
    }
    mend_the_list(&list, &aside);
    assert_eq!(
        listed_by(companion).len(),
        1,
        "the refused references forgot nothing"
    );
    assert_eq!(
        in_use(companion),
        None,
        "the refused reference chose nothing"
    );

    companion
        .call("hosts_use", json!({ "reference": reference }))
        .expect("the same reference names the host once the list is read");
    assert_eq!(
        until_in_use(companion, TAKEN_WITHIN).await,
        Some(declared_by(&host)),
        "the host is the one in use"
    );
    host.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mark_on_an_earlier_attempt_does_not_protect_a_replacement() {
    let (phone, listed, waited_for, _awaiting) = waiting_to_forget().await;
    let companion = &phone.companion;
    let device = companion.device();
    let hosts = &device.pairing().hosts;
    let marked = hosts.hold_after_stop_mark();
    let call = companion.start_call(
        "hosts_forget",
        json!({"reference":reference_for(companion,&listed)}),
    );
    assert!(tokio::task::block_in_place(
        || marked.wait_reached(TAKEN_WITHIN)
    ));
    let replacement = attempt_for(&paired_with(&waited_for, "other"));
    hosts
        .keep_attempt(&replacement)
        .expect("the new attempt replaces the marked file");
    hosts.fail_next_attempt_mark();
    let flush = hosts.fail_folder_flush();
    marked.release();
    let told = tokio::time::timeout(TAKEN_WITHIN, call)
        .await
        .expect("the forget answered")
        .expect("the call ran");
    drop(flush);
    assert!(
        told.is_err(),
        "the earlier mark protected a different attempt: {told:?}"
    );
    assert_eq!(listed_by(companion).len(), 1);
    assert!(matches!(hosts.waiting_attempt(), Ok(None)));
    listed.stop().await;
    waited_for.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unreadable_attempt_on_either_read_includes_every_pairing_in_the_stop() {
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum OtherRead {
        Absent,
        MarkFailed,
        FlushFailed,
    }
    for unread_first in [false, true] {
        for other in [
            OtherRead::Absent,
            OtherRead::MarkFailed,
            OtherRead::FlushFailed,
        ] {
            let owner = DeviceKeys::generate().expect("keys");
            let two = two_pairings(&owner).await;
            let companion = &two.phone.companion;
            let device = companion.device();
            let records = &device.pairing().hosts;
            let file = two
                .phone
                .data
                .path()
                .join(HOSTS_DIRECTORY)
                .join("attempt.json");
            let prepare = |unread: bool| {
                if unread {
                    std::fs::write(&file, b"unreadable").expect("a damaged file");
                } else if other == OtherRead::MarkFailed {
                    records
                        .keep_attempt(&attempt_for(&two.named))
                        .expect("a readable file");
                    records.fail_next_attempt_mark();
                } else if file.exists() {
                    std::fs::remove_file(&file).expect("an absent file");
                }
            };
            prepare(unread_first);
            let first_fault = (!unread_first && other == OtherRead::FlushFailed)
                .then(|| records.fail_folder_flush());
            let held = records.hold_after_stop_mark();
            let stopping = companion.start_call("pairing_stop", json!({}));
            assert!(tokio::task::block_in_place(
                || held.wait_reached(TAKEN_WITHIN)
            ));
            drop(first_fault);
            prepare(!unread_first);
            let second_fault = (unread_first && other == OtherRead::FlushFailed)
                .then(|| records.fail_folder_flush());
            held.release();
            let told = tokio::time::timeout(TAKEN_WITHIN, stopping)
                .await
                .expect("stop answered")
                .expect("call ran");
            // A failed flush at the second read also prevents proof of the clear.
            assert_eq!(
                told.is_err(),
                second_fault.is_some(),
                "{unread_first} {other:?}: {told:?}"
            );
            drop(second_fault);
            assert!(matches!(records.waiting_attempt(), Ok(None)));
            assert_eq!(
                device.use_read(),
                UseRead::State(UseState {
                    in_use: None,
                    seen: marks_of(&[two.named, two.unnamed])
                })
            );
            two.waited_for.stop().await;
            two.other.stop().await;
        }
    }
}
