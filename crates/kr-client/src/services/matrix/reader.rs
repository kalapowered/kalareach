//! The reader of the signed release matrix: the task that fetches the published matrix, keeps the
//! newest accepted copy in a file, and gives the managed relay lease service its gate.
//!
//! The reader is made so that a host and a companion can read the same published document against
//! the same pinned keys, and what differs between them is passed in: the clock the reader waits by
//! ([`Pace`]), the wall clock it stamps a copy with and the owner whose life it follows
//! ([`Wall`]), and what is done with what a read found ([`Seen`]).
//!
//! # When
//!
//! When the reader is made, the kept copy is loaded and verified, so a skew it holds gates the first
//! lease request before the first read ends. [`MatrixReader::run`] then reads at once on a task and
//! never waits for the read, every [`PERIOD`] with up to ten per cent of jitter after an accepted
//! read, after a failed read at [`RETRIES`] and then at the period. A caller that needs a read now
//! asks [`MatrixReader::read`]. One read runs at a time and a read does not begin within a minute of
//! the last, so a caller that asks while the task reads shares that read. A read is never gated.
//!
//! # What a read that is not accepted does
//!
//! Nothing to the gate. A reply that is not accepted, an older or conflicting revision and a service
//! that does not answer leave the held verified copy deciding, or, with none held, the built-in
//! compatible tier, which is no gate at all. What the last read met is kept ([`Observed`]) for
//! whoever reports it.
//!
//! # How long the task lives
//!
//! Before each read the task asks its wall source. A source that gives nothing ends the task. What
//! the source gives is held through the read and the write of the kept copy, and let go before the
//! task waits, so an owner that goes away is never kept alive across a wait, and one that is
//! reading is never cut off in the middle of it.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kr_protocol::hello::PackageVersion;
use kr_protocol::service::GatewayOrigin;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::record::File;
use super::{HeldMatrix, Pins, Refusal, ReleaseGate, RouteError, Unread, View, fetch};
use crate::services::ServiceHttp;

/// How long the matrix is read and kept between two reads when nothing failed.
pub const PERIOD: Duration = Duration::from_secs(6 * 60 * 60);

/// How long to wait after the first failed read, and after the second. Later failures wait the
/// period.
pub const RETRIES: [Duration; 2] = [Duration::from_secs(15 * 60), Duration::from_secs(60 * 60)];

/// A read does not begin within this long of the last.
const AT_MOST_ONE_READ_EVERY: Duration = Duration::from_secs(60);

/// What the reader waits by, and what it counts a minute against.
///
/// `sleep` has the signature of a timer's own sleep and an implementation returns its timer's future
/// as it is, not one made in an `async` block: a timer that records a wait when it is asked for it
/// (a held timer in a test) records it when `sleep` is called, which is before the reader counts
/// the pass, and a block that is not polled yet would record it after.
pub trait Pace: Send + Sync {
    /// A wait of `duration`.
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;

    /// The time a minute between two reads is counted from.
    fn now(&self) -> Instant;
}

/// The pace of a reader that waits by the clock: tokio's timer and the monotonic clock.
///
/// The monotonic clock stops while a device sleeps on some systems, so a wait counts awake time
/// only; a caller that must read after a long absence asks [`MatrixReader::read`] when it is back.
#[derive(Clone, Copy, Debug, Default)]
pub struct RealPace;

impl Pace for RealPace {
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(tokio::time::sleep(duration))
    }

    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// What a wall source gives for one read: the time of day and what the read keeps alive.
pub struct Wall {
    /// The time of day in milliseconds since the Unix epoch, which a copy that is accepted is
    /// stamped with.
    now_ms: u64,
    /// Held until the read and the write of its copy end, then dropped.
    _held: Box<dyn Send>,
}

impl Wall {
    /// The time of day, and `held`, which stays alive until the read it is for has ended.
    #[must_use]
    pub fn new(now_ms: u64, held: impl Send + 'static) -> Self {
        Self {
            now_ms,
            _held: Box::new(held),
        }
    }
}

/// What the last reads met, for whoever reports on the reader.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Observed {
    /// Why the last read did not read the service, when it did not.
    pub unread: Option<Unread>,
    /// Why the last reply was not accepted, when it was not.
    pub refused: Option<Refusal>,
    /// Whether the kept copy could not be written.
    pub save_failed: bool,
}

/// What a report on the reader is made of: the held copy, what the last reads met, and the route
/// error the gate gives. It is not one snapshot; see [`MatrixReader::report`].
pub struct Report {
    /// What the held copy says of this build.
    pub view: Option<View>,
    /// What the last reads met.
    pub observed: Observed,
    /// The route error, when the gate is closed.
    pub closed: Option<RouteError>,
}

/// What the reader holds and has met at the end of a read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seen {
    /// What the held copy says of this build.
    pub view: Option<View>,
    /// What the last reads met.
    pub observed: Observed,
}

/// What a read did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    /// A reply was accepted.
    Accepted,
    /// The service did not answer, or the reply was not accepted.
    Missed,
    /// The last read began less than a minute ago, so none was made.
    TooSoon,
}

/// Everything a reader is made from, but the folder that keeps its copy.
pub struct Parts {
    /// The managed service's origin.
    pub origin: GatewayOrigin,
    /// The transport to it.
    pub http: Arc<dyn ServiceHttp>,
    /// The keys the matrix is verified against.
    pub pins: Pins,
    /// The package version of this build.
    pub build: PackageVersion,
    /// Whether the route error names no direct path, because the host is set to use only the relay.
    pub relay_only: bool,
    /// What the reader waits by.
    pub pace: Arc<dyn Pace>,
    /// Called at the end of each read, before the next one begins, with what the reader then
    /// holds and has met.
    pub seen: Arc<dyn Fn(&Seen) + Send + Sync>,
}

/// What the task asks before each read.
type WallSource = Box<dyn Fn() -> Option<Wall> + Send + Sync>;

/// What the reader shares with its task.
struct Shared {
    held: HeldMatrix,
    origin: GatewayOrigin,
    http: Arc<dyn ServiceHttp>,
    pins: Pins,
    build: PackageVersion,
    relay_only: bool,
    file: Arc<File>,
    pace: Arc<dyn Pace>,
    seen: Arc<dyn Fn(&Seen) + Send + Sync>,
    /// One read at a time; holds when the last one began.
    reading: tokio::sync::Mutex<Option<Instant>>,
    passes: watch::Sender<u64>,
    observed: Mutex<Observed>,
    /// Given by [`MatrixReader::run`] and taken by the task when it starts, so that the source lives
    /// and ends with the task.
    wall: Mutex<Option<WallSource>>,
}

impl Shared {
    fn observed(&self) -> std::sync::MutexGuard<'_, Observed> {
        self.observed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Reads the matrix once, unless one began within the last minute. Callers share it: whoever
    /// asks while a read is in progress waits for it, and finds the last one recent.
    async fn read(&self, now_ms: u64) -> Outcome {
        let mut began = self.reading.lock().await;
        let now = self.pace.now();
        if began.is_some_and(|began| now.saturating_duration_since(began) < AT_MOST_ONE_READ_EVERY)
        {
            return Outcome::TooSoon;
        }
        *began = Some(now);
        let outcome = match fetch(&*self.http, &self.origin).await {
            Err(unread) => {
                self.observed().unread = Some(unread);
                Outcome::Missed
            }
            Ok(body) => {
                self.observed().unread = None;
                match self
                    .held
                    .accept(&self.pins, self.origin.as_str(), self.build, now_ms, &body)
                {
                    Ok(update) => {
                        self.observed().refused = None;
                        let file = Arc::clone(&self.file);
                        let saved = update.saved;
                        let written = tokio::task::spawn_blocking(move || file.write(&saved))
                            .await
                            .is_ok_and(|written| written.is_ok());
                        self.observed().save_failed = !written;
                        Outcome::Accepted
                    }
                    Err(refusal) => {
                        self.observed().refused = Some(refusal);
                        Outcome::Missed
                    }
                }
            }
        };
        let seen = Seen {
            view: self.held.view(self.origin.as_str(), self.build),
            observed: *self.observed(),
        };
        (self.seen)(&seen);
        outcome
    }
}

/// The reader of the signed release matrix.
pub struct MatrixReader {
    shared: Arc<Shared>,
    task: Mutex<Option<JoinHandle<()>>>,
}

crate::debug_as_name!(MatrixReader);

impl MatrixReader {
    /// A reader of the matrix at `parts.origin`, keeping its copy in `state_dir`. Nothing runs and
    /// nothing is sent until [`Self::run`].
    ///
    /// The kept copy is loaded and verified here, so a held skew is known before anything is sent.
    /// A copy that does not verify under the pins is no copy.
    #[must_use]
    pub fn new(parts: Parts, state_dir: &Path) -> Self {
        let Parts {
            origin,
            http,
            pins,
            build,
            relay_only,
            pace,
            seen,
        } = parts;
        let file = Arc::new(File::in_dir(state_dir));
        let held = HeldMatrix::none();
        if let Some(saved) = file.load() {
            let _ = held.restore(&pins, &saved);
        }
        Self {
            shared: Arc::new(Shared {
                held,
                origin,
                http,
                pins,
                build,
                relay_only,
                file,
                pace,
                seen,
                reading: tokio::sync::Mutex::new(None),
                passes: watch::channel(0).0,
                observed: Mutex::default(),
                wall: Mutex::new(None),
            }),
            task: Mutex::new(None),
        }
    }

    /// The origin the reader reads from.
    #[must_use]
    pub fn origin(&self) -> &GatewayOrigin {
        &self.shared.origin
    }

    /// What the managed relay lease service asks before it sends a request for a new lease.
    #[must_use]
    pub fn gate(&self) -> Arc<ReleaseGate> {
        Arc::new(ReleaseGate::new(
            self.shared.held.clone(),
            self.shared.origin.clone(),
            self.shared.build,
            self.shared.relay_only,
        ))
    }

    /// What the held copy says of this build, when it was read from this reader's origin.
    #[must_use]
    pub fn view(&self) -> Option<View> {
        self.shared
            .held
            .view(self.shared.origin.as_str(), self.shared.build)
    }

    /// The held copy, what the last reads met and the gate's route error, as one report.
    ///
    /// What the reads met is copied under the lock that a read takes to record it, and the lock is
    /// held while the held copy and the gate are read, so no read changes it within one report.
    /// A read clears the failure of the one before it, under that lock, before it accepts a copy,
    /// so a failure that a report carries beside a closed gate is the failure of the last read that
    /// recorded one, and not of an earlier read.
    ///
    /// The report is not one snapshot, though. A read accepts a copy without that lock, and the
    /// held copy is read twice, once for the view and once for the gate, each time under its own
    /// lock. A copy accepted between the two reads pairs the old view with the new gate, and a read
    /// clears its refusal only after it accepts a copy, so a report between the two carries the
    /// refusal of the read before beside the gate of the new copy.
    #[must_use]
    pub fn report(&self) -> Report {
        self.report_after(|| {})
    }

    /// [`Self::report`], calling `after_the_lock` once the lock on what the reads met is held and
    /// before the held copy is read, and, in a build for tests, again after the held copy is read.
    fn report_after(&self, mut after_the_lock: impl FnMut()) -> Report {
        let observed = self.shared.observed();
        after_the_lock();
        let (origin, build) = (self.shared.origin.as_str(), self.shared.build);
        let view = self.shared.held.view(origin, build);
        let closed = self
            .shared
            .held
            .route_error(origin, build, self.shared.relay_only);
        #[cfg(any(test, feature = "testing"))]
        after_the_lock();
        Report {
            view,
            closed,
            observed: *observed,
        }
    }

    /// [`Self::report`], calling `after_the_lock` twice, for a case that looks at the lock at both
    /// points: after the report takes the lock and before it reads the held copy, and after it has
    /// read the held copy. The closure runs with the lock held. A closure that takes the lock
    /// again, calls [`Self::report`] or waits for a read to record never returns: it deadlocks or
    /// panics. A closure that panics poisons the lock, which the reader recovers from.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn report_pausing(&self, after_the_lock: impl FnMut()) -> Report {
        self.report_after(after_the_lock)
    }

    /// Whether the lock on what the reads met is held at this moment, by a report or by a read.
    /// When the lock is free, this takes it for an instant.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn observed_lock_is_held(&self) -> bool {
        matches!(
            self.shared.observed.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        )
    }

    /// Starts the reader on a task. It does nothing the second time, and the first read begins at
    /// once on the task: the caller never waits for it.
    ///
    /// `wall` is asked before each read. A source that gives nothing ends the task; what it gives is
    /// held through the read and its write and dropped before the task waits.
    ///
    /// The source must hold the owner it follows weakly, and upgrade it for each read. A source
    /// that holds the owner strongly makes a cycle when the owner holds this reader: the owner never
    /// goes, so the source never gives nothing, and the owner, the reader and the task never end.
    pub fn run(&self, wall: impl Fn() -> Option<Wall> + Send + Sync + 'static) {
        let mut task = self.task.lock().unwrap_or_else(PoisonError::into_inner);
        if task.is_some() {
            return;
        }
        *self
            .shared
            .wall
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Box::new(wall));
        *task = Some(tokio::spawn(drive(Arc::clone(&self.shared))));
    }

    /// Reads the matrix once, as the task does, unless a read began within the last minute, and
    /// waits for it. It does not move the schedule of the reads the task makes.
    pub async fn read(&self, now_ms: u64) {
        self.shared.read(now_ms).await;
    }

    /// A count that changes each time the task begins to wait between two reads.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn passes(&self) -> watch::Receiver<u64> {
        self.shared.passes.subscribe()
    }
}

impl Drop for MatrixReader {
    fn drop(&mut self) {
        if let Some(task) = self
            .task
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            task.abort();
        }
    }
}

/// What the task does for as long as its wall source gives something.
async fn drive(shared: Arc<Shared>) {
    let source = shared
        .wall
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    let Some(source) = source else {
        return;
    };
    let mut missed = 0_usize;
    loop {
        let Some(wall) = source() else {
            return;
        };
        let wait = match shared.read(wall.now_ms).await {
            Outcome::Accepted => {
                missed = 0;
                jittered(PERIOD)
            }
            Outcome::TooSoon => AT_MOST_ONE_READ_EVERY,
            Outcome::Missed => {
                let wait = RETRIES
                    .get(missed)
                    .copied()
                    .unwrap_or_else(|| jittered(PERIOD));
                missed += 1;
                wait
            }
        };
        drop(wall);
        // The wait is asked for before the pass is counted, so whoever sees the count change finds
        // the reader waiting.
        let sleeping = shared.pace.sleep(wait);
        shared.passes.send_modify(|passes| *passes += 1);
        sleeping.await;
    }
}

/// `period` and up to ten per cent more, so that hosts started together do not read together.
fn jittered(period: Duration) -> Duration {
    let span = u64::try_from(period.as_millis() / 10)
        .unwrap_or(0)
        .saturating_add(1);
    let extra = kr_transport::random::fresh_u64().map_or(0, |value| value % span);
    period.saturating_add(Duration::from_millis(extra))
}
