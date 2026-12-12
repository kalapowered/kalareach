//! What the phone's views say of a read that did not run or could not tell: the pairing view says
//! apart a choice that no settle step has read from one that a read could not tell, a view is sent
//! when a list of hosts is read again while the choice file's own words stand, and the owner's view
//! says whether its last cycle read the list of hosts.
//!
//! The device and the owner are this crate's own, made from the parts a test gives, with no
//! application around them: nothing here runs a task that tells the page on its own.

#[path = "../../../../crates/kr-controller/tests/net_support/mod.rs"]
mod net_support;
mod support;

use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use companion_tauri::acquisition::Rates;
use companion_tauri::device::{Device, HOSTS_DIRECTORY, Holding};
use companion_tauri::owner::Owner;
use kr_client::pairing::BoxFuture;
use kr_client::pairing::candidate::CandidateRoom;
use kr_client::pairing::room::{RoomError, RoomSocket};
use kr_crypto::store::{MemoryStore, SecretStore};
use kr_protocol::pairing::{Locator, RendezvousOrigin};

/// A room that serves nothing: nothing here pairs.
struct NoRoom;

impl CandidateRoom for NoRoom {
    fn open<'a>(
        &'a self,
        origin: &'a RendezvousOrigin,
        _locator: &'a Locator,
    ) -> BoxFuture<'a, Result<RoomSocket, RoomError>> {
        Box::pin(async move {
            Err(RoomError::Unreachable {
                origin: origin.as_str().to_owned(),
                reason: "a test room that serves nothing".to_owned(),
            })
        })
    }
}

/// A file that no one can read as the choice of host: the settle step cannot tell which host is in
/// use from it.
const DAMAGED_CHOICE: &str = "not a host";

/// A choice file that names no host in use and nothing seen.
const NO_HOST_IN_USE: &str = r#"{"version":1,"in_use":null,"seen":[]}"#;

/// A device on a folder of its own, whose every change `capture` keeps as the view that the page
/// is sent. It is not started, so nothing tells the page but the settle step.
fn device_in(data: &Path, capture: &Arc<support::Capture>) -> Arc<Device> {
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let held: Arc<OnceLock<Arc<Device>>> = Arc::new(OnceLock::new());
    let (seen, kept) = (Arc::clone(capture), Arc::clone(&held));
    let device = Device::with(data, support::parts(secrets, Arc::new(NoRoom)), move || {
        if let Some(device) = kept.get() {
            seen.keep(&device.sent_view());
        }
    })
    .expect("the device opens");
    let _ = held.set(Arc::clone(&device));
    device
}

/// The place of the list of paired hosts.
fn list_of(data: &Path) -> std::path::PathBuf {
    data.join(HOSTS_DIRECTORY).join("hosts.json")
}

/// Puts a file that no one can read as a list where the list of paired hosts is kept.
fn spoil_the_list(data: &Path) {
    let list = list_of(data);
    std::fs::create_dir_all(list.parent().expect("the list has a folder"))
        .expect("the folder of the list stands");
    std::fs::write(list, b"this is not a list").expect("the list is spoiled");
}

/// Takes the spoiled list away: an absent list is a list that holds no host, and it can be read.
fn mend_the_list(data: &Path) {
    std::fs::remove_file(list_of(data)).expect("the spoiled list is taken away");
}

/// The last view that the page was sent, as the page would read it.
fn last_sent(capture: &support::Capture) -> serde_json::Value {
    let texts = capture.texts();
    let last = texts.last();
    assert!(last.is_some(), "the page was sent no view");
    serde_json::from_str(last.expect("a view was sent")).expect("a view is JSON")
}

/// The pairing view says that no read ran before the first settle step, and a read that could not
/// tell afterwards: `in_use_known` is false in both, and only `in_use_settled` says which.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_pairing_view_says_that_no_read_ran_before_the_first_settle_step() {
    let data = tempfile::tempdir().expect("a directory");
    let device = device_in(data.path(), &Arc::new(support::Capture::default()));

    let before = device.view();
    assert!(
        !before.in_use_settled,
        "no settle step has run, so no read of the choice has"
    );
    assert!(
        !before.in_use_known,
        "the choice is not known before the first settle step"
    );

    std::fs::write(data.path().join("command-host"), DAMAGED_CHOICE).expect("the file is damaged");
    device.settle(Holding::Nothing);
    let unread = device.view();
    assert!(
        unread.in_use_settled,
        "a settle step has run, so the choice was read"
    );
    assert!(
        !unread.in_use_known,
        "the read of a damaged file could not tell which host is in use"
    );

    std::fs::write(data.path().join("command-host"), NO_HOST_IN_USE).expect("the file is mended");
    device.settle(Holding::Nothing);
    let told = device.view();
    assert!(told.in_use_settled, "a settle step has run");
    assert!(
        told.in_use_known,
        "the read of a file that names none says that none is in use"
    );
}

/// A list that is read again while the choice file's own words stand changes no memory, and the
/// page is sent a view all the same; so is a list that can no longer be read. A step that changes
/// nothing sends nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_view_is_sent_when_a_known_member_changes_while_the_choice_file_stays_damaged() {
    let data = tempfile::tempdir().expect("a directory");
    let capture = Arc::new(support::Capture::default());
    let device = device_in(data.path(), &capture);
    std::fs::write(data.path().join("command-host"), DAMAGED_CHOICE).expect("the file is damaged");
    spoil_the_list(data.path());

    device.settle(Holding::Nothing);
    let first = last_sent(&capture);
    assert_eq!(
        first["hosts_known"], false,
        "the list was not read: {first}"
    );
    assert_eq!(
        first["in_use_known"], false,
        "the file was damaged: {first}"
    );

    mend_the_list(data.path());
    let sent = capture.len();
    device.settle(Holding::Nothing);
    assert!(
        capture.len() > sent,
        "the list is read again and the page was sent no view"
    );
    let again = last_sent(&capture);
    assert_eq!(
        again["hosts_known"], true,
        "the view says that the list was read: {again}"
    );
    assert_eq!(
        again["in_use_known"], false,
        "the choice file is still damaged: {again}"
    );

    let sent = capture.len();
    device.settle(Holding::Nothing);
    assert_eq!(
        capture.len(),
        sent,
        "a step that reads what it read before sends nothing"
    );

    spoil_the_list(data.path());
    device.settle(Holding::Nothing);
    assert!(
        capture.len() > sent,
        "the list can no longer be read and the page was sent no view"
    );
    let lost = last_sent(&capture);
    assert_eq!(
        lost["hosts_known"], false,
        "the view says that the list was not read: {lost}"
    );
}

/// Waits until the owner's view says `wanted` of its last cycle's read, for at most the suite's
/// watchdog, and answers whether it did.
async fn until_hosts_known(owner: &Owner, wanted: bool) -> bool {
    tokio::time::timeout(support::WATCHDOG, async {
        loop {
            if owner.view().hosts_known == wanted {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .is_ok()
}

/// Waits until the owner's hook was called `calls` times, for at most the suite's watchdog, and
/// answers whether it was.
async fn until_told(told: &Mutex<Vec<bool>>, calls: usize) -> bool {
    tokio::time::timeout(support::WATCHDOG, async {
        loop {
            if told.lock().expect("the calls").len() >= calls {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .is_ok()
}

/// The owner's view says that its cycle did not read the list of hosts: before the first cycle, and
/// at each cycle whose read failed. It says that the list was read again once a cycle reads it. The
/// page is told once at each of those changes, and what the owner's view says when it is told is
/// what the page then holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_owners_view_says_whether_its_last_cycle_read_the_list_of_hosts() {
    let data = tempfile::tempdir().expect("a directory");
    let device = device_in(data.path(), &Arc::new(support::Capture::default()));
    let rates = Rates {
        visit_every: Duration::from_millis(50),
        ..Rates::PRODUCT
    };
    // Each call of the hook keeps `hosts_known` as the owner's view then says it.
    let told: Arc<Mutex<Vec<bool>>> = Arc::new(Mutex::new(Vec::new()));
    let held: Arc<OnceLock<Arc<Owner>>> = Arc::new(OnceLock::new());
    let (calls, kept) = (Arc::clone(&told), Arc::clone(&held));
    let owner = Owner::with_rates(device, Arc::new(support::NoOwner), rates, move || {
        if let Some(owner) = kept.get() {
            calls
                .lock()
                .expect("the calls")
                .push(owner.view().hosts_known);
        }
    });
    let _ = held.set(Arc::clone(&owner));
    assert!(
        !owner.view().hosts_known,
        "no cycle has run, so no list was read"
    );

    owner.start();
    assert!(
        until_hosts_known(&owner, true).await,
        "a cycle that reads the list says so"
    );
    assert!(
        until_told(&told, 1).await,
        "the page was not told that the list was read"
    );
    assert_eq!(
        *told.lock().expect("the calls"),
        vec![true],
        "one call, made once the list was read"
    );

    spoil_the_list(data.path());
    assert!(
        until_hosts_known(&owner, false).await,
        "a cycle that cannot read the list says so"
    );
    assert!(
        until_told(&told, 2).await,
        "the page was not told that the list was not read"
    );
    assert_eq!(
        *told.lock().expect("the calls"),
        vec![true, false],
        "one call more, made once the list was not read"
    );

    mend_the_list(data.path());
    assert!(
        until_hosts_known(&owner, true).await,
        "a cycle that reads the list again says so"
    );
    assert!(
        until_told(&told, 3).await,
        "the page was not told that the list was read again"
    );
    assert_eq!(
        *told.lock().expect("the calls"),
        vec![true, false, true],
        "one call more, made once the list was read again"
    );
}
