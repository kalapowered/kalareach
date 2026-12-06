//! The host reading the signed release matrix.
//!
//! The managed service publishes which client builds it is meant to work with, signed, and this
//! build pins the key ([`kr_client::services::matrix`]). The daemon reads the matrix, keeps the
//! newest accepted copy, and answers two questions from it: what `kr doctor` says of this build,
//! and whether the managed relay lease service is asked for a new lease
//! ([`kr_client::services::matrix::ReleaseGate`]). A build the verified matrix lists no tier for is
//! refused a new lease with the route error; nothing else on the host is touched: no session, worker,
//! grant or pairing, no direct or self-hosted route, no refill of a lease the host holds, no
//! revocation, no update.
//!
//! The reading itself is the client library's reader ([`kr_client::services::matrix::reader`]),
//! which a companion can use as well. This module gives it the daemon's timer, ties its task to the
//! life of the daemon, writes what it finds to standard error and answers `kr doctor`.
//!
//! # The kept copy
//!
//! The newest accepted copy is kept in `release-matrix.json` in the state directory
//! ([`kr_client::services::matrix::record`]). The file has no version and no manifest lists it, so
//! it is a leaf that the update check never reads: a damaged file can never refuse an update or a
//! rollback.
//!
//! # Where the host reads
//!
//! Only when `relay.origin` is the managed service, because the pin is the managed service's: a
//! self-hosted deployment publishes a matrix under its own key, which this build does not trust.
//! Any other origin, and a host that selects none, reads nothing, has no gate and says so. A build
//! with the `testing` feature never reads the managed origin itself, only an origin a suite moved
//! it to.
//!
//! # When
//!
//! When the daemon starts (the kept copy is loaded and verified first, so a held skew gates the first
//! lease request and the check has an answer before the first read ends; the read itself runs on a
//! task and start never waits for it), every [`PERIOD`] with up to ten per cent of jitter, after a
//! failed read at [`RETRIES`] and then at the period, and when `kr doctor` runs and the held copy is
//! older than [`STALE_AFTER`] or there is none, bounded to [`DOCTOR_READ_BOUND`] in all. One read
//! runs at a time and a read does not begin within a minute of the last, so a doctor that asks while
//! the runtime reads shares that read. The read is never gated.
//!
//! # What a read that is not accepted does
//!
//! Nothing to the gate. A reply that is not accepted, an older or conflicting revision and a service
//! that does not answer leave the held verified copy deciding, or, with none held, the built-in
//! compatible tier, which is no gate at all. The check says what happened and that the host asks
//! again by itself.
//!
//! [`PERIOD`]: kr_client::services::matrix::reader::PERIOD
//! [`RETRIES`]: kr_client::services::matrix::reader::RETRIES

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kr_client::services::matrix::reader::{MatrixReader, Pace, Parts, Report, Seen, Wall};
use kr_client::services::matrix::{
    self, Alternative, Pins, Refusal, ReleaseGate, Unread, Verdict, View,
};
use kr_client::services::{HttpDeadlines, HttpService, ServiceHttp, managed_response_limits};
use kr_protocol::hello::PackageVersion;
use kr_protocol::hostinfo::export::Sentence;
use kr_protocol::hostinfo::{DoctorCheck, DoctorStatus};
use kr_protocol::service::GatewayOrigin;

use crate::config::{Outbound, Started};
use crate::quiet::Timer;
use crate::service::Controller;

/// How old the held copy is when `kr doctor` reads again.
pub const STALE_AFTER: Duration = Duration::from_secs(15 * 60);

/// The longest `kr doctor` waits for a read, a wait for a read already in progress included.
pub const DOCTOR_READ_BOUND: Duration = Duration::from_secs(5);

/// The deadlines of the exchange: the matrix is a few kilobytes.
const DEADLINES: HttpDeadlines = HttpDeadlines {
    connect: Duration::from_secs(5),
    read: Duration::from_secs(10),
    total: Duration::from_secs(20),
};

/// The managed service's origin, for the build that is running.
///
/// A build with the `testing` feature has none unless a suite moved the account service, so that no
/// suite reaches the real service by leaving `relay.origin` at the managed origin.
#[cfg(not(any(test, feature = "testing")))]
#[must_use]
pub(crate) fn managed_origin() -> Option<String> {
    Some(kr_client::services::account::ACCOUNT_ORIGIN.to_owned())
}

/// The origin a suite stood the account service at, or nothing.
#[cfg(any(test, feature = "testing"))]
#[must_use]
pub(crate) fn managed_origin() -> Option<String> {
    crate::testing::account_origin()
}

/// Whether `origin`, a relay's, is the managed service's own: the one comparison that both the
/// start, which reads the matrix only then, and the doctor, which says why it does not when the
/// route is closed, make. False when no managed origin exists.
#[must_use]
pub(crate) fn names_the_managed_relay(origin: Option<&str>) -> bool {
    let (Some(origin), Some(managed)) = (origin, managed_origin()) else {
        return false;
    };
    match (GatewayOrigin::new(origin), GatewayOrigin::new(&managed)) {
        (Ok(origin), Ok(managed)) => origin.as_str() == managed.as_str(),
        _ => false,
    }
}

/// The keys the matrix is verified against: this build's pin, or the one a suite gave the start.
#[cfg(not(any(test, feature = "testing")))]
fn pins() -> Pins {
    Pins::production()
}

#[cfg(any(test, feature = "testing"))]
fn pins() -> Pins {
    crate::testing::release_matrix_pins().unwrap_or_else(Pins::production)
}

/// The host's reader of the signed release matrix: the client library's reader, waiting by the
/// daemon's timer, living as long as the daemon, and reporting to standard error.
pub struct ReleaseMatrixRuntime {
    reader: MatrixReader,
    timer: Arc<dyn Timer>,
}

impl std::fmt::Debug for ReleaseMatrixRuntime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ReleaseMatrixRuntime")
            .field("origin", &self.reader.origin().as_str())
            .finish_non_exhaustive()
    }
}

/// The daemon's timer, as the pace the reader waits by.
///
/// `sleep` returns the timer's own future and not one made here: a held timer records a wait when
/// it is asked for it, and the reader asks for the wait before it counts the pass.
struct DaemonPace(Arc<dyn Timer>);

impl Pace for DaemonPace {
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        self.0.sleep(duration)
    }

    fn now(&self) -> Instant {
        self.0.now()
    }
}

/// What the reader asks before each read: `owner` is held weakly, upgraded for each read, and the
/// [`Wall`] it gives holds that upgrade until the read and the write of its copy end. Once nothing
/// else holds `owner` it gives nothing, and the reader's task ends.
fn held_for_a_read<T: Send + Sync + 'static>(
    owner: &Arc<T>,
    now_ms: fn(&T) -> u64,
) -> impl Fn() -> Option<Wall> + Send + Sync + 'static {
    let owner = Arc::downgrade(owner);
    move || {
        let owner = owner.upgrade()?;
        Some(Wall::new(now_ms(&owner), owner))
    }
}

impl ReleaseMatrixRuntime {
    /// The reader for a host whose configuration selects the managed relay service, or nothing:
    /// any other origin, and a host that selects none, reads no matrix.
    ///
    /// The kept copy is loaded and verified here, so a held skew is known before anything is sent.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::ControllerError::NotConfigured`] when the transport to the managed
    /// service cannot be built, which is a fault in this machine's TLS configuration.
    pub fn for_host(
        started: &Started,
        state_dir: &Path,
        outbound: &Outbound,
        timer: Arc<dyn Timer>,
    ) -> crate::error::Result<Option<Self>> {
        let relay = started.served().relay.origin();
        if !names_the_managed_relay(relay) {
            return Ok(None);
        }
        let Some(Ok(relay)) = relay.map(GatewayOrigin::new) else {
            return Ok(None);
        };
        let http: Arc<dyn ServiceHttp> = Arc::new(
            HttpService::through(
                relay.clone(),
                DEADLINES,
                managed_response_limits(),
                outbound.proxy()?,
            )
            .map_err(|error| {
                crate::error::ControllerError::NotConfigured(format!(
                    "{} in this host's configuration document ({}) names a service no transport \
                     reaches: {error}",
                    kr_protocol::hostinfo::configuration::RELAY_ORIGIN.key,
                    kr_protocol::hostinfo::configuration::FILE_NAME,
                ))
            })?,
        );
        Ok(Some(Self::new(
            relay,
            http,
            pins(),
            kr_protocol::hello::PACKAGE_VERSION,
            started.served().network.relay_only(),
            state_dir,
            timer,
        )))
    }

    /// A reader of the matrix at `origin`. Nothing runs and nothing is sent until [`Self::run`].
    #[must_use]
    pub fn new(
        origin: GatewayOrigin,
        http: Arc<dyn ServiceHttp>,
        pins: Pins,
        build: PackageVersion,
        relay_only: bool,
        state_dir: &Path,
        timer: Arc<dyn Timer>,
    ) -> Self {
        let logged = Mutex::new(None);
        let reader = MatrixReader::new(
            Parts {
                origin,
                http,
                pins,
                build,
                relay_only,
                pace: Arc::new(DaemonPace(Arc::clone(&timer))),
                seen: Arc::new(move |seen| log_a_change(&logged, seen)),
            },
            state_dir,
        );
        Self { reader, timer }
    }

    /// What the managed relay lease service asks before it sends a request for a new lease.
    #[must_use]
    pub fn gate(&self) -> Arc<ReleaseGate> {
        self.reader.gate()
    }

    /// Starts the reader for a daemon. It does nothing the second time, and the first read begins
    /// at once on a task: the daemon never waits for it.
    ///
    /// The task holds the daemon through each read and the write of its copy and lets go before it
    /// waits, so a daemon that is stopping is never cut off in the middle of a read, and the task
    /// ends at its next turn once nothing else holds the daemon.
    pub fn run(&self, controller: &Arc<Controller>) {
        self.reader
            .run(held_for_a_read(controller, Controller::wall_now_ms));
    }

    /// A count that changes each time the reader begins to wait between two reads.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn passes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.reader.passes()
    }

    /// What `kr doctor` says of this build against the matrix. When the held copy is older than
    /// [`STALE_AFTER`], or there is none, it first asks for a read and waits for it at most
    /// [`DOCTOR_READ_BOUND`]; a read that fails or does not finish never fails the doctor, and it
    /// does not move the schedule of the reads the runtime makes.
    pub async fn doctor_check(&self, controller: &Controller) -> DoctorCheck {
        let now_ms = controller.wall_now_ms();
        let stale = self.reader.view().is_none_or(|view| {
            now_ms.saturating_sub(view.fetched_at_ms)
                >= u64::try_from(STALE_AFTER.as_millis()).unwrap_or(u64::MAX)
        });
        if stale {
            tokio::select! {
                _ = self.reader.read(now_ms) => {}
                () = self.timer.sleep(DOCTOR_READ_BOUND) => {}
            }
        }
        self.compose(now_ms)
    }

    /// The check, from what is held and what the reads have seen.
    fn compose(&self, now_ms: u64) -> DoctorCheck {
        let Report {
            view,
            observed,
            closed,
        } = self.reader.report();
        let (status, detail, remedy) = compose(
            view,
            observed.unread,
            observed.refused,
            observed.save_failed,
            now_ms,
            &closed,
        );
        DoctorCheck::new(
            "release-matrix",
            "This build against the release matrix",
            status,
            detail,
            remedy,
        )
    }

    /// What `kr doctor` says of a host that reads no matrix: one whose relay is not the managed
    /// service, or one whose route is closed (`closed`, given only when the document's relay is
    /// the managed service).
    #[must_use]
    pub fn unconfigured_check(
        closed: Option<&crate::service::net::platform_proxy::Closed>,
    ) -> DoctorCheck {
        if let Some(closed) = closed {
            return closed.unreached_check(
                "release-matrix",
                "This build against the release matrix",
                "the release matrix this host's configuration selects is not read, ",
                ", so it asks no tier of this build until it starts again with a setting it can use",
            );
        }
        DoctorCheck::new(
            "release-matrix",
            "This build against the release matrix",
            DoctorStatus::NotApplicable,
            Sentence::new().stated(
                "relay.origin does not name the managed service, so this host reads no release \
                 matrix and asks no tier of this build",
            ),
            None,
        )
    }
}

/// Writes one line to standard error when what the host holds or has seen changes.
fn log_a_change(logged: &Mutex<Option<String>>, seen: &Seen) {
    let Seen { view, observed } = seen;
    let (unread, refused) = (observed.unread, observed.refused);
    let line = match (view, unread, refused) {
        (Some(view), unread, refused) if view.gates() => {
            let latest = match (unread, refused) {
                (Some(unread), _) => format!("; the last read failed ({unread:?})"),
                (None, Some(refusal)) => {
                    format!("; the last published matrix was not accepted ({refusal:?})")
                }
                (None, None) => String::new(),
            };
            format!("this build is outside every tier of the signed release matrix{latest}")
        }
        (_, Some(unread), _) => format!("the release matrix was not read ({unread:?})"),
        (_, None, Some(Refusal::Older)) => {
            "the service served a release matrix older than the one held".to_owned()
        }
        (_, None, Some(refusal)) => {
            format!("a published release matrix was not accepted ({refusal:?})")
        }
        (Some(_), None, None) => "the release matrix serves this build".to_owned(),
        (None, None, None) => return,
    };
    let mut logged = logged.lock().unwrap_or_else(PoisonError::into_inner);
    if logged.as_deref() != Some(line.as_str()) {
        eprintln!("kr-controller: {line}");
        *logged = Some(line);
    }
}

fn age(now_ms: u64, view: &View) -> Sentence {
    Sentence::new()
        .stated("revision ")
        .number(view.revision)
        .stated(", read ")
        .number(now_ms.saturating_sub(view.fetched_at_ms) / 1000)
        .stated(" seconds ago")
}

fn why_unread(unread: Unread) -> Sentence {
    match unread {
        Unread::Unreachable => Sentence::new()
            .stated("the service did not answer, or answered with more than a matrix is"),
        Unread::NoMatrix => Sentence::new().stated("the service publishes no matrix"),
        Unread::Refused(status) => Sentence::new()
            .stated("the service answered with status ")
            .number(u64::from(status)),
    }
}

fn why_refused(refusal: Refusal) -> &'static str {
    match refusal {
        Refusal::Unreadable => "it is not one document of a shape this build reads",
        Refusal::NewerSchema => "it is of a schema newer than this build reads",
        Refusal::Malformed => "it breaks a rule of its own",
        Refusal::Revision => "its revision is not a counter",
        Refusal::Signature => {
            "its signature does not verify under the key this build pins, which may mean a wrong \
             key or a field this build does not know"
        }
        Refusal::Older => "it is older than the copy held",
        Refusal::Conflicts => "it has the revision of the copy held over other signed content",
        Refusal::BelowFirst => "its revision is below the first revision this build reads",
    }
}

/// The status, the detail and the remedy of the check.
fn compose(
    view: Option<View>,
    unread: Option<Unread>,
    refused: Option<Refusal>,
    save_failed: bool,
    now_ms: u64,
    gated: &Option<matrix::RouteError>,
) -> (DoctorStatus, Sentence, Option<&'static str>) {
    let held = match &view {
        Some(view) => Sentence::new()
            .stated("the copy held, ")
            .sentence(&age(now_ms, view))
            .stated(", still decides"),
        None => Sentence::new().stated("no copy is held, so no tier is asked of this build"),
    };
    let saved = if save_failed {
        "; the copy could not be saved, so it is read again after a restart"
    } else {
        ""
    };

    if let (Some(view), Some(error)) = (&view, gated) {
        let mut paths = Sentence::new();
        for (position, alternative) in error.alternatives().iter().enumerate() {
            paths = paths
                .stated(if position == 0 { "" } else { ", " })
                .stated(Alternative::sentence(*alternative));
        }
        let detail = Sentence::new()
            .stated("this build is outside every tier of the signed release matrix (")
            .sentence(&age(now_ms, view))
            .stated(
                "); this host asks the managed relay service for no new lease and no pairing \
                 admission, and a lease it holds keeps being refilled; no session, worker or \
                 grant is stopped",
            )
            .stated(if error.alternatives().is_empty() {
                ""
            } else {
                "; paths that work once set up: "
            })
            .sentence(&paths);
        // The copy held decides, and what the last read met is said beside it: a service that no
        // longer answers, or serves a matrix this build does not accept, is why a corrected matrix
        // has not reopened the gate.
        let detail = match (unread, refused) {
            (Some(unread), _) => detail
                .stated("; the last read of the matrix failed: ")
                .sentence(&why_unread(unread)),
            (None, Some(refusal)) => detail
                .stated("; the last published matrix was not accepted: ")
                .stated(why_refused(refusal)),
            (None, None) => detail,
        }
        .stated(saved);
        return (
            DoctorStatus::Warning,
            detail,
            Some(
                "Update KalaReach on this host, or use one of those paths. If the matrix was \
                 corrected and this still shows, delete release-matrix.json in the state \
                 directory and restart the daemon.",
            ),
        );
    }

    if let Some(unread) = unread {
        return (
            DoctorStatus::Warning,
            Sentence::new()
                .stated("the signed release matrix could not be read: ")
                .sentence(&why_unread(unread))
                .stated("; ")
                .sentence(&held)
                .stated(saved),
            Some("This host asks again by itself."),
        );
    }
    if let Some(refusal) = refused.filter(|refusal| *refusal != Refusal::Older) {
        return (
            DoctorStatus::Warning,
            Sentence::new()
                .stated("a published release matrix was not accepted: ")
                .stated(why_refused(refusal))
                .stated("; ")
                .sentence(&held)
                .stated(saved),
            Some(if refusal == Refusal::NewerSchema {
                "Update KalaReach on this host. This host asks again by itself."
            } else {
                "This host asks again by itself."
            }),
        );
    }

    let detail = match view {
        None => {
            Sentence::new().stated("the signed release matrix has not been read for this build yet")
        }
        Some(view) if view.verdict == Verdict::Skew => Sentence::new().stated(
            "the signed release matrix has not been read for this build yet; the copy an \
                 earlier build read lists no tier for this build, and nothing is acted on until \
                 a read for this build says so",
        ),
        Some(view) => {
            let tier = match view.verdict {
                Verdict::Served { compatible: true } => {
                    "this build is served by the compatible tier of the signed release matrix ("
                }
                _ => {
                    "this build is served by a later tier of the signed release matrix, and the \
                     compatible tier does not cover it ("
                }
            };
            Sentence::new()
                .stated(tier)
                .sentence(&age(now_ms, &view))
                .stated(")")
        }
    };
    (DoctorStatus::Ok, detail.stated(saved), None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::HeldTimer;

    /// KR-REQ-17.46: the pace asks the timer for its wait when `sleep` is called, before anything
    /// polls the wait it returns. The reader asks for its wait before it counts the pass, and a
    /// held timer must have the wait by then.
    #[test]
    fn the_daemons_pace_asks_the_timer_for_its_wait_when_it_is_asked_for() {
        let timer = HeldTimer::held();
        let pace = DaemonPace(Arc::clone(&timer) as Arc<dyn Timer>);
        let wait = Duration::from_secs(90);
        let sleeping = pace.sleep(wait);
        assert_eq!(
            timer.asked_for(),
            vec![wait],
            "the wait is asked for before anything polls it"
        );
        drop(sleeping);
    }

    /// KR-REQ-17.46: the source the reader asks before each read holds its owner weakly between
    /// reads, holds it through a read until the wall it gave is dropped, and gives nothing once
    /// nothing else holds it.
    ///
    /// The owner is the case's own, so no other task holds it, no count depends on a timer, and the
    /// case waits for nothing.
    #[test]
    fn a_read_holds_its_owner_and_the_source_holds_nothing_between_reads() {
        let owner = Arc::new(41_u64);
        let source = held_for_a_read(&owner, |owner| *owner + 1);
        assert_eq!(
            Arc::strong_count(&owner),
            1,
            "the source holds its owner weakly"
        );

        let wall = source().expect("an owner that lives gives a wall");
        assert_eq!(Arc::strong_count(&owner), 2, "a read holds its owner");
        drop(wall);
        assert_eq!(
            Arc::strong_count(&owner),
            1,
            "the read lets go of its owner when it ends"
        );

        drop(owner);
        assert!(
            source().is_none(),
            "an owner that nothing holds gives no wall, and the reader's task ends"
        );
    }
}
