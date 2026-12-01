//! The shared reader of the signed release matrix, over a held pace and a folder of its own: what it
//! reads when it starts, what it keeps, what its gate decides, and how long its task lives.
//!
//! KR-REQ-17.46: client, relay and discovery compatibility are explicit in the signed release
//! matrix, and unsupported skew returns a route error. A host that stays up reads the published
//! document through this reader, and a companion that is opened can read it the same way, so what is
//! held here is its own part: the first read is made when the reader starts, the newest accepted
//! copy is kept in a file, the gate closes only for a skew a verified copy found, and the task
//! follows the owner its wall source stands for. The managed service is the stand-in, signing the
//! matrix with a key the test makes and the reader is given to pin; every wait the reader asks for
//! is held by the test.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kr_client::services::matrix::reader::{MatrixReader, Observed, Pace, Parts, Seen, Wall};
use kr_client::services::matrix::{self, Pins, Refusal, Unread, record};
use kr_client::services::{ServiceFuture, ServiceHeader, ServiceHttp, ServiceHttpAnswer};
use kr_crypto::keys::AuthorisationKeyPair;
use kr_protocol::hello::{PACKAGE_VERSION, PackageVersion};
use kr_protocol::service::GatewayOrigin;
use kr_service_stand_in::{ServiceWeb, signed_release_matrix};
use serde_json::{Value, json};
use tokio::sync::{Notify, watch};

/// The time of day the wall source gives each read.
const NOW_MS: u64 = 1_700_000_000_000;

fn this_build() -> PackageVersion {
    PackageVersion::new(0, 79, 0)
}

/// A matrix whose two tiers both list the clients from 0.70.0 up to `highest`.
fn listing(revision: &str, highest: &str) -> Value {
    let tier = |id: &str, compatible: bool| {
        json!({
            "id": id,
            "compatible": compatible,
            "note": "",
            "client": { "minimum": "0.70.0", "maximum": highest },
            "relay": { "minimum": "1.2.0", "maximum": "1.2.99" },
            "discovery": { "minimum": "1.2.0", "maximum": "1.2.99" },
        })
    };
    json!({
        "schemaVersion": 1,
        "revision": revision,
        "issuedAt": "2026-10-27",
        "installedClientWindowDays": 90,
        "alternatives": ["direct", "self-hosted-relay", "self-hosted-discovery"],
        "tiers": [tier("compatible", true), tier("current", false)],
    })
}

/// A matrix that lists this build (0.79.0).
fn supporting(revision: &str) -> Value {
    listing(revision, "0.79.99")
}

/// A matrix that lists nothing at 0.79.
fn skewing(revision: &str) -> Value {
    listing(revision, "0.78.99")
}

/// A pace that holds every wait until the test lets it go, and records each one when it is asked for.
struct HeldPace {
    waits: Mutex<Vec<Duration>>,
    released: watch::Sender<u64>,
}

impl HeldPace {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            waits: Mutex::new(Vec::new()),
            released: watch::channel(0).0,
        })
    }

    fn waits(&self) -> Vec<Duration> {
        self.waits.lock().expect("the waits").clone()
    }

    /// Ends every wait that is held.
    fn release(&self) {
        self.released.send_modify(|released| *released += 1);
    }
}

impl Pace for HeldPace {
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        self.waits.lock().expect("the waits").push(duration);
        let mut released = self.released.subscribe();
        Box::pin(async move {
            let _ = released.changed().await;
        })
    }

    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// The stand-in's transport, which holds the read of the matrix after it began until the test lets
/// it go, and says when the answer was given to the reader.
#[derive(Debug)]
struct HeldRead {
    inner: Arc<ServiceWeb>,
    begun: Notify,
    release: Notify,
    answered: Notify,
}

impl HeldRead {
    fn of(inner: &Arc<ServiceWeb>) -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::clone(inner),
            begun: Notify::new(),
            release: Notify::new(),
            answered: Notify::new(),
        })
    }
}

impl ServiceHttp for HeldRead {
    fn post_json<'a>(
        &'a self,
        url: &'a str,
        body: &'a [u8],
        headers: &'a [ServiceHeader<'a>],
    ) -> ServiceFuture<'a, ServiceHttpAnswer> {
        self.inner.post_json(url, body, headers)
    }

    fn get_json<'a>(
        &'a self,
        url: &'a str,
        headers: &'a [ServiceHeader<'a>],
    ) -> ServiceFuture<'a, ServiceHttpAnswer> {
        Box::pin(async move {
            self.begun.notify_one();
            self.release.notified().await;
            let answer = self.inner.get_json(url, headers).await;
            self.answered.notify_one();
            answer
        })
    }
}

/// What a wall source did: how often it was asked, and when the task that held it let it go.
struct Source {
    asked: Arc<AtomicUsize>,
    /// Ends when the task drops the source, which is when the task ends, or at once when the reader
    /// takes no source. Asking again after it ended answers again.
    gone: watch::Receiver<()>,
}

/// A wall source that gives the time of day, with nothing to keep alive, for its first `reads` asks
/// and nothing after.
fn source_for(reads: usize) -> (impl Fn() -> Option<Wall> + Send + Sync + 'static, Source) {
    let asked = Arc::new(AtomicUsize::new(0));
    let (gone_sender, gone) = watch::channel(());
    let counted = Arc::clone(&asked);
    let source = move || {
        let _held_until_the_source_goes = &gone_sender;
        let before = counted.fetch_add(1, Ordering::SeqCst);
        (before < reads).then(|| Wall::new(NOW_MS, ()))
    };
    (source, Source { asked, gone })
}

/// The stand-in, the signer of its matrix, the reader's folder and its pace.
struct Rig {
    web: Arc<ServiceWeb>,
    key: AuthorisationKeyPair,
    folder: tempfile::TempDir,
    pace: Arc<HeldPace>,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Rig {
    fn publishing(matrix: &Value) -> Self {
        let web = Arc::new(ServiceWeb::new());
        let key = AuthorisationKeyPair::generate().expect("a key pair");
        web.publish_release_matrix(
            &serde_json::to_vec(&signed_release_matrix(matrix, &key)).expect("a reply"),
        );
        Self {
            web,
            key,
            folder: tempfile::tempdir().expect("a folder"),
            pace: HeldPace::new(),
            seen: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn reader(&self, http: Arc<dyn ServiceHttp>) -> MatrixReader {
        let seen = Arc::clone(&self.seen);
        MatrixReader::new(
            Parts {
                origin: GatewayOrigin::new(self.web.origin()).expect("an origin"),
                http,
                pins: Pins::of(vec![*self.key.public()]),
                build: this_build(),
                relay_only: false,
                pace: Arc::clone(&self.pace) as _,
                seen: Arc::new(move |now| seen.lock().expect("what was seen").push(*now)),
            },
            self.folder.path(),
        )
    }

    fn kept_file(&self) -> PathBuf {
        self.folder.path().join(record::FILE_NAME)
    }
}

/// KR-REQ-17.46: the reader reads when it starts, keeps what it accepted in the file, and closes its
/// gate for a skew that the verified copy it read found, and for no other.
#[tokio::test]
async fn the_reader_reads_when_it_starts_keeps_the_copy_and_closes_the_gate_for_a_skew_it_found() {
    for (published, closes) in [(skewing("7"), true), (supporting("7"), false)] {
        let rig = Rig::publishing(&published);
        let reader = rig.reader(Arc::clone(&rig.web) as _);
        let mut passes = reader.passes();
        let (wall, mut source) = source_for(1);
        reader.run(wall);
        // The first read ends and the reader asks to wait, or the reader is gone.
        tokio::select! {
            _ = passes.changed() => {}
            _ = source.gone.changed() => {}
        }
        assert_eq!(
            rig.web.requests_to(matrix::PATH),
            1,
            "closes {closes}: the matrix was read once, when the reader started"
        );
        assert!(
            rig.kept_file().is_file(),
            "closes {closes}: the accepted copy is in the folder"
        );
        assert_eq!(
            reader.gate().closed().is_some(),
            closes,
            "the gate follows the copy that was read"
        );
        let seen = rig.seen.lock().expect("what was seen").clone();
        assert_eq!(
            seen.len(),
            1,
            "closes {closes}: the end of the read was reported once"
        );
        assert_eq!(
            seen.first()
                .and_then(|seen| seen.view)
                .map(|view| view.gates()),
            Some(closes),
            "closes {closes}: the report carries the copy that decides"
        );
    }
}

/// KR-REQ-17.46: the reader lives as long as its wall source gives something. A source that gives
/// nothing ends the task, and a reader that runs does nothing the second time.
#[tokio::test]
async fn the_reader_ends_when_its_wall_source_says_none() {
    let rig = Rig::publishing(&supporting("7"));
    let reader = rig.reader(Arc::clone(&rig.web) as _);
    let mut passes = reader.passes();
    let (wall, mut source) = source_for(1);
    reader.run(wall);
    tokio::select! {
        _ = passes.changed() => {}
        _ = source.gone.changed() => {}
    }
    assert_eq!(
        source.asked.load(Ordering::SeqCst),
        1,
        "the source is asked once, before the first read"
    );

    rig.pace.release();
    // The next turn: the source is asked again and the task ends, or the reader waits again.
    tokio::select! {
        _ = passes.changed() => {}
        _ = source.gone.changed() => {}
    }
    assert!(
        source.gone.has_changed().is_err(),
        "the task ended at the next turn: it dropped its source"
    );
    assert_eq!(
        source.asked.load(Ordering::SeqCst),
        2,
        "the source was asked again at the next turn and said none"
    );
    assert_eq!(
        rig.web.requests_to(matrix::PATH),
        1,
        "nothing is read after the source said none"
    );

    let (second, mut second_source) = source_for(0);
    reader.run(second);
    let _ = second_source.gone.changed().await;
    assert_eq!(
        second_source.asked.load(Ordering::SeqCst),
        0,
        "a second run does not start a task"
    );
}

/// What the owner saw of the world when it was dropped.
#[derive(Debug, PartialEq, Eq)]
struct Dropped {
    file_kept: bool,
    waits_asked: usize,
}

/// The owner a wall source stands for: the daemon, in the host. It records what was true when the
/// last reference to it went.
struct Owner {
    kept: PathBuf,
    pace: Arc<HeldPace>,
    dropped: Arc<Mutex<Option<Dropped>>>,
}

impl Drop for Owner {
    fn drop(&mut self) {
        // A failed assertion elsewhere in the case poisons this lock; dropping must not panic again.
        *self.dropped.lock().unwrap_or_else(PoisonError::into_inner) = Some(Dropped {
            file_kept: self.kept.is_file(),
            waits_asked: self.pace.waits().len(),
        });
    }
}

/// KR-REQ-17.46: what the wall source gave is held through the read and the write of its copy, so
/// that an owner that is going away is not gone in the middle of one, and let go before the reader
/// waits, so that the reader does not keep it alive across a wait. At the next turn the source finds
/// the owner gone and the task ends.
#[tokio::test]
async fn the_reader_holds_its_owner_through_a_read_and_its_write_and_lets_go_before_it_waits() {
    let rig = Rig::publishing(&supporting("7"));
    let held = HeldRead::of(&rig.web);
    let reader = rig.reader(Arc::clone(&held) as _);
    let mut passes = reader.passes();

    let dropped = Arc::new(Mutex::new(None));
    let owner = Arc::new(Owner {
        kept: rig.kept_file(),
        pace: Arc::clone(&rig.pace),
        dropped: Arc::clone(&dropped),
    });
    let weak = Arc::downgrade(&owner);
    let (gone_sender, mut gone) = watch::channel(());
    reader.run(move || {
        let _held_until_the_source_goes = &gone_sender;
        let owner = weak.upgrade()?;
        Some(Wall::new(NOW_MS, owner))
    });

    // The task is in the middle of a read, or the reader is gone.
    tokio::select! {
        () = held.begun.notified() => {}
        _ = gone.changed() => {}
    }
    let weak = Arc::downgrade(&owner);
    drop(owner);
    assert_eq!(
        weak.strong_count(),
        1,
        "the task holds what its source gave while it reads"
    );

    held.release.notify_one();
    tokio::select! {
        _ = passes.changed() => {}
        _ = gone.changed() => {}
    }
    assert_eq!(
        dropped.lock().expect("what was seen").take(),
        Some(Dropped {
            file_kept: true,
            waits_asked: 0,
        }),
        "the last reference goes after the copy is written and before the reader asks to wait"
    );

    rig.pace.release();
    // The next turn: the source finds its owner gone and the task ends, or the reader waits again.
    tokio::select! {
        _ = passes.changed() => {}
        _ = gone.changed() => {}
    }
    assert!(
        gone.has_changed().is_err(),
        "the task ended at the next turn: its source found the owner gone"
    );
    assert_eq!(
        rig.web.requests_to(matrix::PATH),
        1,
        "nothing was read at the next turn"
    );
}

/// KR-REQ-17.46: the owner is held until the write of the copy is done, and not only until the
/// write is started. The test takes the one thread that blocking work runs on, so the write cannot
/// begin: the reader has its answer and the owner is alive, with no file, until the test lets the
/// thread go.
#[test]
fn the_owner_is_held_while_its_copy_waits_to_be_written() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .expect("a runtime");
    runtime.block_on(async {
        let rig = Rig::publishing(&supporting("7"));
        let held = HeldRead::of(&rig.web);
        let reader = rig.reader(Arc::clone(&held) as _);
        let mut passes = reader.passes();

        let (taken, is_taken) = tokio::sync::oneshot::channel();
        let (let_go, waiting) = std::sync::mpsc::channel::<()>();
        let blocker = tokio::task::spawn_blocking(move || {
            let _ = taken.send(());
            let _ = waiting.recv();
        });
        is_taken
            .await
            .expect("the thread of blocking work is taken");

        let dropped = Arc::new(Mutex::new(None));
        let owner = Arc::new(Owner {
            kept: rig.kept_file(),
            pace: Arc::clone(&rig.pace),
            dropped: Arc::clone(&dropped),
        });
        let weak = Arc::downgrade(&owner);
        let (gone_sender, mut gone) = watch::channel(());
        reader.run(move || {
            let _held_until_the_source_goes = &gone_sender;
            let owner = weak.upgrade()?;
            Some(Wall::new(NOW_MS, owner))
        });
        tokio::select! {
            () = held.begun.notified() => {}
            _ = gone.changed() => {}
        }
        let weak = Arc::downgrade(&owner);
        drop(owner);

        // The reader runs on this thread: once the answer is given it goes on until it can go no
        // further, which is the write that waits for the thread of blocking work.
        held.release.notify_one();
        held.answered.notified().await;
        assert_eq!(
            weak.strong_count(),
            1,
            "the reader holds the owner while its copy waits to be written"
        );
        assert!(
            dropped.lock().expect("what was seen").is_none() && !rig.kept_file().is_file(),
            "the copy is not written and the owner is not gone"
        );
        assert!(
            rig.pace.waits().is_empty() && !passes.has_changed().expect("the reader runs"),
            "the reader does not ask to wait before the copy is written"
        );

        let_go.send(()).expect("the thread is waiting");
        blocker.await.expect("the thread is let go");
        tokio::select! {
            _ = passes.changed() => {}
            _ = gone.changed() => {}
        }
        assert_eq!(
            dropped.lock().expect("what was seen").take(),
            Some(Dropped {
                file_kept: true,
                waits_asked: 0,
            }),
            "the owner goes after the copy is written and before the reader asks to wait"
        );
    });
}

/// KR-REQ-17.46: the end of a read reports what the read met: that the service did not give a
/// matrix, or that what it gave was not accepted. The host writes its line from this.
#[tokio::test]
async fn the_end_of_a_read_reports_what_it_met_whether_it_failed_or_was_refused() {
    let stranger = AuthorisationKeyPair::generate().expect("a key pair");
    for (withdrawn, met) in [
        (
            true,
            Observed {
                unread: Some(Unread::NoMatrix),
                ..Observed::default()
            },
        ),
        (
            false,
            Observed {
                refused: Some(Refusal::Signature),
                ..Observed::default()
            },
        ),
    ] {
        let rig = Rig::publishing(&supporting("7"));
        if withdrawn {
            rig.web.withdraw_release_matrix();
        } else {
            rig.web.publish_release_matrix(
                &serde_json::to_vec(&signed_release_matrix(&supporting("7"), &stranger))
                    .expect("a reply"),
            );
        }
        let reader = rig.reader(Arc::clone(&rig.web) as _);
        let mut passes = reader.passes();
        let (wall, mut source) = source_for(1);
        reader.run(wall);
        tokio::select! {
            _ = passes.changed() => {}
            _ = source.gone.changed() => {}
        }
        let seen = rig.seen.lock().expect("what was seen").clone();
        assert_eq!(
            seen.iter().map(|seen| seen.observed).collect::<Vec<_>>(),
            [met],
            "withdrawn {withdrawn}: the end of the read carries what it met"
        );
    }
}

/// The copy of a matrix that a build read and kept, signed by `key`.
fn kept_by_this_build(
    published: &Value,
    key: &AuthorisationKeyPair,
    origin: &str,
) -> matrix::Saved {
    let body = serde_json::to_vec(&signed_release_matrix(published, key)).expect("a reply");
    matrix::HeldMatrix::none()
        .accept(
            &Pins::of(vec![*key.public()]),
            origin,
            this_build(),
            NOW_MS,
            &body,
        )
        .expect("an accepted reply")
        .saved
}

/// KR-REQ-17.46: the kept copy is loaded and verified when the reader is made, so a skew it holds
/// gates the first request before anything is read, and a copy that does not verify under the pins
/// is no copy: a damaged or foreign file never stops a call.
#[test]
fn the_kept_copy_gates_the_first_request_only_when_it_verifies() {
    let own = Rig::publishing(&supporting("7"));
    let origin = own.web.origin().to_owned();
    let kept = record::File::in_dir(own.folder.path());
    kept.write(&kept_by_this_build(&skewing("7"), &own.key, &origin))
        .expect("the copy is kept");
    let reader = own.reader(Arc::clone(&own.web) as _);
    assert!(
        reader.gate().closed().is_some(),
        "a skew that the kept copy holds and that verifies gates before any read"
    );
    assert_eq!(
        own.web.requests_to(matrix::PATH),
        0,
        "nothing was read to know it"
    );

    let stranger = AuthorisationKeyPair::generate().expect("a key pair");
    let foreign = Rig::publishing(&supporting("7"));
    let foreign_origin = foreign.web.origin().to_owned();
    record::File::in_dir(foreign.folder.path())
        .write(&kept_by_this_build(
            &skewing("7"),
            &stranger,
            &foreign_origin,
        ))
        .expect("the copy is kept");
    let reader = foreign.reader(Arc::clone(&foreign.web) as _);
    assert!(
        reader.gate().closed().is_none(),
        "a kept copy signed by a key that is not pinned is no copy, and gates nothing"
    );
    assert!(reader.view().is_none(), "it is not held as one either");
}

/// KR-REQ-17.46: the report that `kr doctor` is made from carries the held copy, what the last read
/// met and the route error of the gate together: a skew that a verified copy holds still gates after
/// a read that failed, and the report says why that read failed.
#[tokio::test]
async fn the_report_carries_the_held_skew_the_gate_and_the_failure_of_the_last_read_together() {
    let rig = Rig::publishing(&supporting("7"));
    let origin = rig.web.origin().to_owned();
    record::File::in_dir(rig.folder.path())
        .write(&kept_by_this_build(&skewing("7"), &rig.key, &origin))
        .expect("the copy is kept");
    rig.web.withdraw_release_matrix();
    let reader = rig.reader(Arc::clone(&rig.web) as _);
    let report = reader.report();
    assert!(
        report.view.is_some_and(|view| view.gates()) && report.closed.is_some(),
        "the kept skew decides before any read"
    );
    assert_eq!(report.observed, Observed::default(), "nothing was read yet");

    let mut passes = reader.passes();
    let (wall, mut source) = source_for(1);
    reader.run(wall);
    tokio::select! {
        _ = passes.changed() => {}
        _ = source.gone.changed() => {}
    }
    let report = reader.report();
    assert!(
        report.view.is_some_and(|view| view.gates()) && report.closed.is_some(),
        "a read that failed leaves the held skew deciding"
    );
    assert_eq!(
        report.observed.unread,
        Some(Unread::NoMatrix),
        "and the report says what the read met"
    );
    assert_eq!(report.observed.refused, None);
}

/// KR-REQ-17.46: the lock on what the reads met is held each time a report runs its pause, and it
/// is let go when the report ends. A read records what it met under the same lock, so a report that
/// let go of the lock early would let a read record while the report is still reading.
///
/// The report pauses at two points: after it takes the lock and before it reads the held copy, and
/// after it has read the held copy. The case shows that the lock is held at both. It does not show
/// where the held copy is read: a report that reads the held copy before it takes the lock, and
/// pauses after, passes it.
#[test]
fn a_report_holds_the_lock_on_what_the_reads_met_until_it_has_read_the_held_copy() {
    let rig = Rig::publishing(&supporting("7"));
    let reader = rig.reader(Arc::clone(&rig.web) as _);
    assert!(
        !reader.observed_lock_is_held(),
        "nothing holds the lock outside a report"
    );

    let mut held_by_the_report = Vec::new();
    let report = reader.report_pausing(|| held_by_the_report.push(reader.observed_lock_is_held()));
    assert_eq!(
        held_by_the_report,
        [true, true],
        "the lock is held each time the report runs its pause, at both of its points"
    );
    assert_eq!(report.observed, Observed::default());
    assert!(
        !reader.observed_lock_is_held(),
        "the report lets go of the lock when it ends"
    );
}

/// KR-REQ-17.46: the file never holds a copy the reader then refuses to read. The largest reply the
/// transport reads, made of the bytes JSON writes longest, is written and read back, so an accepted
/// revision is not lost at the next start.
#[test]
fn the_largest_reply_the_transport_reads_is_kept_and_read_back() {
    let directory = tempfile::tempdir().expect("a directory");
    let file = record::File::in_dir(directory.path());
    let saved = matrix::Saved {
        origin: "https://reach.kala.to".to_owned(),
        read_by: PACKAGE_VERSION.to_string(),
        fetched_at_ms: 7,
        body: "\u{1}".repeat(usize::try_from(matrix::MAX_ANSWER_BYTES).expect("a size")),
    };
    file.write(&saved).expect("the copy is written");
    assert!(file.load().is_some_and(|loaded| loaded == saved));
}

/// KR-REQ-04.19: the kept copy is read by the one reader of what a service said, so a text that
/// names one member twice, in any object of it, is no copy, and a member this build does not know
/// is still ignored.
#[test]
fn a_kept_copy_that_names_a_member_twice_is_no_copy() {
    let directory = tempfile::tempdir().expect("a directory");
    let file = record::File::in_dir(directory.path());
    let kept = |unknown: &str| {
        format!(
            r#"{{"origin":"https://reach.kala.to","read_by":"1.0.0","fetched_at_ms":7,"body":"x","later":{unknown}}}"#
        )
    };
    std::fs::write(
        directory.path().join(record::FILE_NAME),
        kept(r#"{"a":1,"b":[{"c":2}]}"#),
    )
    .expect("a file");
    assert!(
        file.load().is_some_and(|loaded| loaded.fetched_at_ms == 7),
        "a member this build does not know is ignored"
    );

    std::fs::write(
        directory.path().join(record::FILE_NAME),
        kept(r#"{"a":1,"b":[{"c":2,"c":3}]}"#),
    )
    .expect("a file");
    assert!(
        file.load().is_none(),
        "an object inside a member this build does not know names one member twice"
    );
}
