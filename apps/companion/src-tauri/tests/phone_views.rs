//! What the phone's views say of a read that did not run or could not tell: the pairing view says
//! apart a choice that no settle step has read from one that a read could not tell, a view is sent
//! when a list of hosts is read again while the choice file's own words stand, a read by a second
//! reader does not stop that view, two publications that cross leave the record equal to the last
//! view sent, and the owner's view says whether its last cycle read the list of hosts.
//!
//! The device and the owner are this crate's own, made from the parts a test gives, with no
//! application around them: nothing here runs a task that tells the page on its own.

#[path = "../../../../crates/kr-controller/tests/net_support/mod.rs"]
mod net_support;
mod support;

use std::path::Path;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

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
    let held: Arc<OnceLock<std::sync::Weak<Device>>> = Arc::new(OnceLock::new());
    let (seen, kept) = (Arc::clone(capture), Arc::clone(&held));
    let device = Device::with(data, support::parts(secrets, Arc::new(NoRoom)), move || {
        if let Some(device) = kept.get().and_then(std::sync::Weak::upgrade) {
            device.publish_view(|view| {
                seen.keep(&view);
                true
            });
        }
    })
    .expect("the device opens");
    let _ = held.set(Arc::downgrade(&device));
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

/// A read by a second reader between two settle steps does not stop the event: the reader finds the
/// list read again while the page was last sent that it was not, and the page is sent a view then,
/// so the second step has nothing left to send. The answer to a read records nothing, and a read
/// that finds what the page was sent sends nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_between_two_steps_does_not_stop_the_event_of_a_known_member_that_changed() {
    let data = tempfile::tempdir().expect("a directory");
    let capture = Arc::new(support::Capture::default());
    let device = device_in(data.path(), &capture);
    std::fs::write(data.path().join("command-host"), DAMAGED_CHOICE).expect("the file is damaged");
    spoil_the_list(data.path());

    device.settle(Holding::Nothing);
    assert_eq!(
        device.published_known(),
        Some((false, false)),
        "the first step sent the view of a list not read and a choice not known"
    );

    let sent = capture.len();
    let same = device.read_view();
    assert!(!same.hosts_known, "the list still cannot be read");
    assert_eq!(
        capture.len(),
        sent,
        "a read that finds what the page was sent sends nothing"
    );

    mend_the_list(data.path());
    let answer = device.read_view();
    assert!(answer.hosts_known, "the second reader reads the list");
    assert_eq!(
        capture.len(),
        sent + 1,
        "the page was last sent that the list was not read, and the reader's answer did not reach it"
    );
    let told = last_sent(&capture);
    assert_eq!(
        told["hosts_known"], true,
        "the view sent after the read says that the list was read: {told}"
    );
    assert_eq!(
        device.published_known(),
        Some((true, false)),
        "the record names the view that was sent last"
    );

    device.settle(Holding::Nothing);
    assert_eq!(
        capture.len(),
        sent + 1,
        "the second step reads what the page was sent and sends nothing"
    );
}

/// Waits until the thread of `handle` has ended, for at most `bound`, and answers whether it did.
fn ended_within(handle: &std::thread::JoinHandle<()>, bound: Duration) -> bool {
    let until = Instant::now() + bound;
    while !handle.is_finished() {
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

/// The local callbacks run in build order. IPC delivery is outside this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_publications_keep_the_last_local_send_in_the_record() {
    for readable_first in [true, false] {
        let data = tempfile::tempdir().expect("a directory");
        let device = device_in(data.path(), &Arc::new(support::Capture::default()));
        if !readable_first {
            spoil_the_list(data.path());
        }
        let sent: Arc<Mutex<Vec<bool>>> = Arc::new(Mutex::new(Vec::new()));
        let (entered, entered_rx) = mpsc::channel::<()>();
        let (release, release_rx) = mpsc::channel::<()>();
        let first = {
            let (device, sent) = (Arc::clone(&device), Arc::clone(&sent));
            std::thread::spawn(move || {
                device.publish_view(|view| {
                    entered.send(()).expect("the test waits for the first send");
                    release_rx
                        .recv_timeout(support::WATCHDOG)
                        .expect("the test lets the first send go");
                    sent.lock().expect("the sends").push(view.hosts_known);
                    true
                });
            })
        };
        entered_rx
            .recv_timeout(support::WATCHDOG)
            .expect("the first publication reaches its send");

        if readable_first {
            spoil_the_list(data.path());
        } else {
            mend_the_list(data.path());
        }
        let (waits, builds) = device.publication_counts();
        let second = {
            let (device, sent) = (Arc::clone(&device), Arc::clone(&sent));
            std::thread::spawn(move || {
                device.publish_view(|view| {
                    sent.lock().expect("the sends").push(view.hosts_known);
                    true
                });
            })
        };
        let until = Instant::now() + support::WATCHDOG / 2;
        while device.publication_counts().0 == waits
            && !second.is_finished()
            && Instant::now() < until
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        let during = device.publication_counts();
        release.send(()).expect("the first send waits");
        assert_eq!(
            during,
            (waits + 1, builds),
            "the other publisher met the lock before building"
        );
        assert!(
            ended_within(&first, support::WATCHDOG),
            "the first publication did not end"
        );
        assert!(
            ended_within(&second, support::WATCHDOG),
            "the second publication did not end"
        );
        first.join().expect("the first publication ended well");
        second.join().expect("the second publication ended well");

        assert_eq!(
            *sent.lock().expect("the sends"),
            vec![readable_first, !readable_first],
            "the views were sent in the order they were built"
        );
        assert_eq!(
            device.published_known(),
            Some((!readable_first, false)),
            "the record names the view that was sent last"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_publication_compares_the_whole_view_and_retries_a_failed_send() {
    let data = tempfile::tempdir().expect("a directory");
    let capture = Arc::new(support::Capture::default());
    let device = device_in(data.path(), &capture);
    let mut calls = 0;
    device.publish_view(|_| {
        calls += 1;
        false
    });
    assert_eq!(device.published_known(), None);
    device.publish_view(|_| {
        calls += 1;
        true
    });
    device.publish_view(|_| {
        calls += 1;
        true
    });
    assert_eq!(calls, 2);
    std::fs::write(data.path().join("command-host"), DAMAGED_CHOICE).expect("damage the choice");
    device.settle(Holding::Nothing);
    assert_eq!(
        capture.len(),
        1,
        "settled changed with both known flags unchanged"
    );
    assert_eq!(last_sent(&capture)["in_use_settled"], true);
    spoil_the_list(data.path());
    device.publish_view(|_| false);
    assert_eq!(device.published_known(), None);
    device.settle(Holding::Nothing);
    assert_eq!(
        capture.len(),
        1,
        "the settle from a failed send must not wake itself"
    );
    assert!(!device.read_view().hosts_known);
    assert_eq!(
        capture.len(),
        2,
        "a fresh read retried the unsuccessful send"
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
/// hook records the value once at each change.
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
    let held: Arc<OnceLock<std::sync::Weak<Owner>>> = Arc::new(OnceLock::new());
    let (calls, kept) = (Arc::clone(&told), Arc::clone(&held));
    let owner = Owner::with_rates(device, Arc::new(support::NoOwner), rates, move || {
        if let Some(owner) = kept.get().and_then(std::sync::Weak::upgrade) {
            calls
                .lock()
                .expect("the calls")
                .push(owner.view().hosts_known);
        }
    });
    let _ = held.set(Arc::downgrade(&owner));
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
