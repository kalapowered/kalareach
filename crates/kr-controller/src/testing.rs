//! How this crate's tests, and the suites of the crates above it, start a daemon.
//!
//! Compiled for this crate's own tests and with the `testing` feature, which no build this product
//! ships enables.

use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;

use crate::quiet::Timer;

use crate::error::{ControllerError, Result};

/// Checks paired program fixtures through their private root in a namespace without a root UID.
///
/// # Panics
///
/// The directory must be private and the controller must have no earlier override.
#[cfg(all(unix, feature = "testing", debug_assertions))]
pub fn set_program_root(
    controller: &crate::service::Controller,
    root: &kr_ipc::testing::PrivateTempDir,
) {
    controller
        .catalogue()
        .program_walk
        .set(crate::catalogue::agent_programs::Walk::fixture(root))
        .expect("one program root per controller");
}

/// Runs `body` while no task of `controller` is between its two readings of the clocks.
///
/// The daemon reads the continuous clock and then the wall clock to decide whether the wall clock
/// went backwards, in tasks of its own and at moments a test does not choose. A suite that moves
/// the clocks it gave the daemon moves them in `body`: a reading is then taken wholly before the
/// move or wholly after it, and never pairs the continuous clock as it was with the wall clock as
/// it is, which the host would record as a clock that went backwards.
pub fn while_no_reader_of_the_clocks_reads<T>(
    controller: &crate::service::Controller,
    body: impl FnOnce() -> T,
) -> T {
    controller
        .lifetimes()
        .clock_trust()
        .while_no_reader_reads(body)
}

tokio::task_local! {
    /// Where the account service stands for the daemon being started in this task.
    static ACCOUNT_ORIGIN: String;
}

/// Runs `start` so that the daemon it starts signs in at the account service standing at `origin`
/// instead of the managed one.
///
/// The managed service's origin is fixed, because the browser signs in there and a code is
/// redeemable nowhere else. A suite that stands its own service up gives the daemon that service's
/// origin here, for the length of one start.
pub async fn with_account_origin<F: Future>(origin: Option<String>, start: F) -> F::Output {
    match origin {
        Some(origin) => ACCOUNT_ORIGIN.scope(origin, start).await,
        None => start.await,
    }
}

tokio::task_local! {
    /// The keys the signed release matrix is verified against, for the daemon being started in
    /// this task.
    static RELEASE_MATRIX_PINS: kr_client::services::matrix::Pins;
}

/// Runs `start` so that the daemon it starts verifies the signed release matrix against `pins` in
/// place of the key this build pins.
///
/// The production key's private half is not here, so a suite that serves a matrix signs it with a
/// key of its own and has the daemon pin that key for the length of one start. A shipped build has
/// no way to change its pin.
pub async fn with_release_matrix_pins<F: Future>(
    pins: kr_client::services::matrix::Pins,
    start: F,
) -> F::Output {
    RELEASE_MATRIX_PINS.scope(pins, start).await
}

/// The keys a suite gave the start in progress, when it did.
pub(crate) fn release_matrix_pins() -> Option<kr_client::services::matrix::Pins> {
    RELEASE_MATRIX_PINS.try_with(Clone::clone).ok()
}

tokio::task_local! {
    /// How long the check of the proxy and the wait between two re-checks last, for the daemon
    /// being started in this task.
    static PROXY_LOGIN_TIMING: crate::service::net::proxy_login::Timing;
}

/// Runs `start` so that the daemon it starts checks its proxy under `timing` in place of the
/// product's ten seconds and sixty seconds.
///
/// The check and the wait between two re-checks run in real time. A suite about them gives short
/// ones; a suite about something else gives a deadline longer than its own bound on a wait.
pub async fn with_proxy_login_timing<F: Future>(
    timing: crate::service::net::proxy_login::Timing,
    start: F,
) -> F::Output {
    PROXY_LOGIN_TIMING.scope(timing, start).await
}

/// The timing a suite gave the start in progress, when it did.
pub(crate) fn proxy_login_timing() -> Option<crate::service::net::proxy_login::Timing> {
    PROXY_LOGIN_TIMING.try_with(Clone::clone).ok()
}

tokio::task_local! {
    /// What the platform's proxy settings hold, for the daemon being started in this task.
    static PLATFORM_SETTINGS: Arc<dyn crate::service::net::platform_proxy::PlatformSettings>;
}

/// Runs `start` so that the daemon it starts reads the proxy its machine names from `settings`
/// instead of from the platform's own store.
///
/// The settings answer with the plain data a real store gives, so a suite that scripts them
/// reaches the same interpretation, refusals and closure as a daemon on a machine that holds them.
pub async fn with_platform_settings<F: Future>(
    settings: Arc<dyn crate::service::net::platform_proxy::PlatformSettings>,
    start: F,
) -> F::Output {
    PLATFORM_SETTINGS.scope(settings, start).await
}

/// The settings a suite gave the start in progress, when it did.
pub(crate) fn platform_settings()
-> Option<Arc<dyn crate::service::net::platform_proxy::PlatformSettings>> {
    PLATFORM_SETTINGS.try_with(Arc::clone).ok()
}

tokio::task_local! {
    /// The bound a brokered Git read is given, for the daemon being started in this task.
    static GIT_READ_BOUND: Duration;
}

/// Runs `start` so that the daemon it starts ends a brokered Git read at `bound`, in place of the
/// minute the project service gives one.
///
/// The service's own bound is its choice of how long a wedged Git child is waited for. A suite that
/// is about something other than that choice should not end because a loaded machine did not run a
/// Git child for a minute: it gives the daemon a bound that only ends a child that never finishes,
/// and a child that finishes is answered whenever it does.
pub async fn with_git_read_bound<F: Future>(bound: Duration, start: F) -> F::Output {
    GIT_READ_BOUND.scope(bound, start).await
}

/// A Git read bound that only ends a child that never finishes.
///
/// The one a suite that is about something other than the project service's own bound gives its
/// daemons through [`with_git_read_bound`]: a read that finishes is answered whenever it does.
pub const HUNG_GIT_READ: Duration = Duration::from_secs(600);

/// The environment variable, in milliseconds, that gives a daemon a suite runs as a program of its
/// own the bound of [`with_git_read_bound`], which no task of the suite starts.
pub const GIT_READ_BOUND_VARIABLE: &str = "KR_TEST_GIT_READ_BOUND_MS";

/// The bound a suite gave the Git reads of the daemon being started, when it did.
pub(crate) fn git_read_bound() -> Option<Duration> {
    GIT_READ_BOUND.try_with(|bound| *bound).ok().or_else(|| {
        let milliseconds = std::env::var(GIT_READ_BOUND_VARIABLE).ok()?.parse().ok()?;
        Some(Duration::from_millis(milliseconds))
    })
}

tokio::task_local! {
    /// The deadlines the client of the authority feed is made with, for the daemon being started
    /// in this task.
    static FEED_DEADLINES_OF_THE_START: kr_client::services::HttpDeadlines;
}

/// Runs `start` so that the daemon it starts makes its exchanges with the authority feed under
/// `deadlines` in place of [`crate::authority_feed::FEED_DEADLINES`].
///
/// The client's deadlines run in real time. A suite that is not about them gives its daemons
/// deadlines longer than its own bound on a wait, so that a machine that stalls a case while a
/// request is in flight does not make the client give the request up; a suite about them gives
/// short ones of its own.
pub async fn with_feed_deadlines<F: Future>(
    deadlines: kr_client::services::HttpDeadlines,
    start: F,
) -> F::Output {
    FEED_DEADLINES_OF_THE_START.scope(deadlines, start).await
}

/// The deadlines a suite gave the feed's client of the daemon being started, when it did.
pub(crate) fn feed_deadlines() -> Option<kr_client::services::HttpDeadlines> {
    FEED_DEADLINES_OF_THE_START
        .try_with(|deadlines| *deadlines)
        .ok()
}

tokio::task_local! {
    /// How the daemon being started in this task waits for the effect of a mutation a paired
    /// device sends.
    static EFFECT_WAIT_OF_THE_START: EffectWait;
}

/// How a daemon waits for the effect of a mutation a paired device sends before it answers that
/// the outcome is unknown: for how long, and by which timer.
///
/// The daemon's own wait is its choice of how long a caller is kept waiting. A suite that is about
/// something other than that choice should not end because a loaded machine took longer than the
/// wait to run a Git child or to write a file: it gives the daemon a long wait ([`Self::after`]),
/// and an effect that finishes inside it is answered whenever it does. A suite about the wait
/// holds the timer it is counted by ([`Self::held_by`]), so that the wait ends when the suite lets
/// it and no clock decides which of the effect and the wait comes first.
#[derive(Clone, Debug)]
pub struct EffectWait {
    bound: Duration,
    timer: Arc<dyn Timer>,
    told: Option<Told>,
}

/// The events of a suite and of the daemon it starts, in the order they happened: each place is
/// taken from one counter, so a place taken after another is a later event whichever task took it.
#[derive(Clone, Debug, Default)]
pub struct EventOrder(Arc<AtomicU64>);

impl EventOrder {
    /// A new order, with no event taken yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes the next place in the order, the first being 1.
    #[must_use]
    pub fn next(&self) -> u64 {
        self.0.fetch_add(1, Ordering::SeqCst) + 1
    }
}

/// The places in an [`EventOrder`] at which a daemon was about to answer that an outcome is unknown
/// because its wait for the effect had ended.
#[derive(Clone, Debug)]
struct Told {
    order: EventOrder,
    places: Arc<Mutex<Vec<u64>>>,
}

impl EffectWait {
    /// A wait of `bound` on the machine's clock.
    #[must_use]
    pub fn after(bound: Duration) -> Self {
        Self {
            bound,
            timer: Arc::new(crate::quiet::RealTimer),
            told: None,
        }
    }

    /// The wait a shipped daemon has, [`crate::service::net::dispatch::EFFECT_WAIT`], counted by
    /// `timer`: it ends when `timer` lets the wait it was asked for end.
    #[must_use]
    pub fn held_by(timer: Arc<dyn Timer>) -> Self {
        Self {
            bound: crate::service::net::dispatch::EFFECT_WAIT,
            timer,
            told: None,
        }
    }

    /// As this wait, taking a place in `order` each time the daemon is about to answer that the
    /// outcome is unknown because the wait ended ([`Self::told_at`]). The daemon takes it after the
    /// wait has ended and before it writes the answer, so the place says when the daemon decided
    /// to answer, and not when a suite came to read the answer. A suite that holds the wait with a
    /// timer that numbers its ends in the same order ([`HeldTimer::held_in`]) can tell a daemon
    /// that answered after the wait ended from one that stopped waiting without it.
    #[must_use]
    pub fn telling_in(mut self, order: EventOrder) -> Self {
        self.told = Some(Told {
            order,
            places: Arc::default(),
        });
        self
    }

    /// The places at which the daemon was about to tell a caller that the outcome is unknown
    /// because its wait had ended, in the order it was. The daemon takes each before it writes
    /// the answer, so a place stays when the answer never reaches the caller.
    ///
    /// # Panics
    ///
    /// Panics when this wait was not given an order by [`Self::telling_in`].
    #[must_use]
    pub fn told_at(&self) -> Vec<u64> {
        self.told
            .as_ref()
            .expect("a wait that numbers its answers")
            .places
            .lock()
            .expect("the places")
            .clone()
    }

    /// Notes that the daemon is about to tell a caller the outcome is unknown.
    pub(crate) fn note_told(&self) {
        if let Some(told) = &self.told {
            told.places
                .lock()
                .expect("the places")
                .push(told.order.next());
        }
    }

    /// Waits for `effect`, and returns what it settled as, or `None` when the wait ended first.
    /// An effect that has settled counts before a wait that has ended, as it does in the shipped
    /// daemon's timeout.
    pub(crate) async fn within<F: Future>(&self, effect: F) -> Option<F::Output> {
        tokio::select! {
            biased;
            settled = effect => Some(settled),
            () = self.timer.sleep(self.bound) => None,
        }
    }
}

/// Runs `start` so that the daemon it starts waits as `wait` says for the effect of a mutation a
/// paired device sends, in place of
/// [`crate::service::net::dispatch::EFFECT_WAIT`] on the machine's clock.
pub async fn with_effect_wait<F: Future>(wait: EffectWait, start: F) -> F::Output {
    EFFECT_WAIT_OF_THE_START.scope(wait, start).await
}

/// A long effect wait, ten minutes.
///
/// The one a suite that is about something other than the daemon's own wait gives its daemons
/// through [`with_effect_wait`] and [`EffectWait::after`], as an allowance for a loaded machine: an
/// effect that finishes inside it is answered whenever it does, and one that does not is told the
/// outcome is unknown, as in the field.
pub const HUNG_EFFECT: Duration = Duration::from_secs(600);

/// The wait a suite gave the daemon being started for an effect, when it did.
pub(crate) fn effect_wait() -> Option<EffectWait> {
    EFFECT_WAIT_OF_THE_START.try_with(Clone::clone).ok()
}

/// The environment variable that stands the account service at an origin for a daemon a suite
/// runs as a program of its own, which no task of the suite starts.
pub const ACCOUNT_ORIGIN_VARIABLE: &str = "KR_TEST_ACCOUNT_ORIGIN";

/// The origin a suite stood the account service at for the start in progress, when it did.
pub(crate) fn account_origin() -> Option<String> {
    ACCOUNT_ORIGIN
        .try_with(Clone::clone)
        .ok()
        .or_else(|| std::env::var(ACCOUNT_ORIGIN_VARIABLE).ok())
}

/// How long a start is given to take over an environment that is still held.
///
/// A daemon lets go of its environment once nothing of it is left, and its own tasks can hold it
/// for a moment after a suite has let it go: they keep a weak reference and upgrade it to act,
/// which a count of the daemon's references does not see. A daemon a suite killed lets go when its
/// process has ended and the kernel has closed the lock it held. A start can therefore find the
/// environment held. That is a liveness condition: what a suite asserts is that the start takes
/// the environment over, not how soon the holder lets go.
///
/// The environment's lock is not the only thing a daemon's tasks can hold after the suite has let
/// it go. A pass of the delivery runtime holds the runtime, and the attention store's claim with
/// it, for as long as the pass runs, and the daemon's lock can be free by then.
pub const ENVIRONMENT_HANDOVER_DEADLINE: Duration = Duration::from_secs(120);

/// The time a platform command is given in this process, in milliseconds, when a suite chose it;
/// zero while none has.
static PLATFORM_COMMANDS_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Gives the platform commands this process's daemons run (`podman`, `wsl.exe`) `limit` in place of
/// the bound the product holds them to, until the returned guard is dropped.
///
/// That bound is what ends a runtime that has stopped answering. A suite whose subject is something
/// else, and whose runtime is only slow because the machine it runs on is busy, waits for the
/// runtime's answer and lets this limit end only a runtime that has hung. The limit is the
/// process's, so a case that holds it keeps the guard for as long as it runs and the cases beside
/// it in the same process see the product's bound again once it has ended.
#[must_use = "the limit is lifted when the guard is dropped"]
pub fn hold_platform_commands_to(limit: Duration) -> PlatformCommandsHeld {
    let held = u64::try_from(limit.as_millis()).unwrap_or(u64::MAX).max(1);
    PlatformCommandsHeld {
        before: PLATFORM_COMMANDS_MS.swap(held, Ordering::Relaxed),
    }
}

/// What [`hold_platform_commands_to`] holds; the limit before it is back when this is dropped.
#[derive(Debug)]
pub struct PlatformCommandsHeld {
    before: u64,
}

impl Drop for PlatformCommandsHeld {
    fn drop(&mut self) {
        PLATFORM_COMMANDS_MS.store(self.before, Ordering::Relaxed);
    }
}

/// The limit a suite chose for the platform commands, if it did.
pub(crate) fn platform_commands_limit() -> Option<Duration> {
    match PLATFORM_COMMANDS_MS.load(Ordering::Relaxed) {
        0 => None,
        milliseconds => Some(Duration::from_millis(milliseconds)),
    }
}

/// What a test runs once, right after the first stop it supplied an answer to.
type AfterRefusal = Box<dyn FnOnce() + Send>;

/// An answer a test supplies for the stop of one process.
struct Supplied {
    identity: kr_protocol::identity::ProcessStartIdentity,
    /// Whether the answer is "this host could not take a hold on it" the first time only, and
    /// the platform's own after, instead of the kernel's refusal every time.
    unsafe_once: bool,
    then: Option<AfterRefusal>,
}

/// The stops a test has supplied an answer for.
static SUPPLIED_STOPS: std::sync::Mutex<Vec<Supplied>> = std::sync::Mutex::new(Vec::new());

/// Makes the stop of one recorded process answer "operation not permitted", as the kernel does for
/// a process that belongs to another account. Every other stop is the platform's own.
///
/// A test cannot make a real process of its own refuse a signal without an account it does not
/// have, and what the cleanup does with a process it cannot stop is the thing under test: the
/// survivor stays a real running process, and the refusal is the only part supplied.
pub fn refuse_stopping(identity: kr_protocol::identity::ProcessStartIdentity) {
    refuse_stopping_then(identity, || {});
}

/// [`refuse_stopping`], and `then` runs once right after the first refusal: a process that is
/// refused a stop and ends on its own afterwards, as one does that the platform will not let this
/// host signal.
pub fn refuse_stopping_then(
    identity: kr_protocol::identity::ProcessStartIdentity,
    then: impl FnOnce() + Send + 'static,
) {
    SUPPLIED_STOPS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(Supplied {
            identity,
            unsafe_once: false,
            then: Some(Box::new(then)),
        });
}

/// Makes the first stop of one recorded process answer that this host could not take a hold on
/// it, as a platform does that cannot describe the process at that moment. Every later stop of it
/// is the platform's own.
pub fn fail_taking_a_hold_once(identity: kr_protocol::identity::ProcessStartIdentity) {
    SUPPLIED_STOPS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(Supplied {
            identity,
            unsafe_once: true,
            then: None,
        });
}

/// The answer a test has supplied for the stop of this process, if it has.
pub(crate) fn supplied_stop(
    identity: &kr_protocol::identity::ProcessStartIdentity,
) -> Option<kr_ipc::identity::Stopped> {
    let (answer, then) = {
        let mut stops = SUPPLIED_STOPS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let position = stops
            .iter()
            .position(|supplied| supplied.identity == *identity)?;
        if stops[position].unsafe_once {
            stops.remove(position);
            (
                kr_ipc::identity::Stopped::Unsafe("no hold could be taken".to_owned()),
                None,
            )
        } else {
            (
                kr_ipc::identity::Stopped::Refused("Operation not permitted".to_owned()),
                stops[position].then.take(),
            )
        }
    };
    if let Some(then) = then {
        then();
    }
    Some(answer)
}

/// One `backup.enable` call as the daemon received it.
struct TappedEnable {
    /// The parameters, as canonical bytes.
    params: Vec<u8>,
    /// The lifetime the call asked for.
    lifetime: kr_protocol::scalars::DurationMs,
}

/// The `backup.enable` calls a suite asked to read, by environment. An environment is present once
/// a suite asked.
static ENABLE_TAPS: std::sync::Mutex<
    std::collections::BTreeMap<kr_protocol::ids::EnvironmentId, Vec<TappedEnable>>,
> = std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Has the daemon of `environment` keep the parameters of every `backup.enable` call it receives
/// from now on, for [`tapped_backup_enable`].
///
/// What the setup command keeps from the daemon is the claim under test: the call carries nothing
/// that opens a backup. Only the bytes that reached the daemon show it.
pub fn tap_backup_enable(environment: kr_protocol::ids::EnvironmentId) {
    ENABLE_TAPS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(environment)
        .or_default();
}

/// The parameters of the `backup.enable` calls the daemon of `environment` has received since
/// [`tap_backup_enable`], oldest first, each as the canonical bytes that arrived.
#[must_use]
pub fn tapped_backup_enable(environment: kr_protocol::ids::EnvironmentId) -> Vec<Vec<u8>> {
    ENABLE_TAPS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&environment)
        .map(|calls| calls.iter().map(|call| call.params.clone()).collect())
        .unwrap_or_default()
}

/// The lifetime each of the `backup.enable` calls the daemon of `environment` has received since
/// [`tap_backup_enable`] asked for, oldest first.
#[must_use]
pub fn tapped_backup_enable_lifetimes(
    environment: kr_protocol::ids::EnvironmentId,
) -> Vec<kr_protocol::scalars::DurationMs> {
    ENABLE_TAPS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&environment)
        .map(|calls| calls.iter().map(|call| call.lifetime).collect())
        .unwrap_or_default()
}

/// Keeps the parameters of a `backup.enable` call when a suite asked to see them.
pub(crate) fn note_backup_enable(
    environment: kr_protocol::ids::EnvironmentId,
    mutation: &kr_protocol::envelope::MutationRequest,
) {
    if let Some(kept) = ENABLE_TAPS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get_mut(&environment)
    {
        kept.push(TappedEnable {
            params: kr_cbor::encode(mutation.params.as_value()),
            lifetime: mutation.requested_ttl_ms,
        });
    }
}

/// How long a start waits before it tries again.
const RETRY_INTERVAL: Duration = Duration::from_millis(20);

/// How long a start waits before it tries again when the attention store is held. An attempt that
/// meets the environment's lock held does nothing before it finds that out; one that meets the
/// store held has taken the lock and done durable work first, so it is made less often.
const STORE_RETRY_INTERVAL: Duration = Duration::from_millis(250);

/// Whether a start failed because the attention store is held by this very process: a daemon this
/// process let go whose delivery runtime has not ended yet keeps the store's claim.
fn the_attention_store_is_held_by_this_process(error: &ControllerError) -> bool {
    let ControllerError::RegistryUnavailable { detail } = error else {
        return false;
    };
    let held = kr_attention::Error::StoreHeld {
        process: u64::from(std::process::id()),
    };
    detail.contains(&held.to_string())
}

/// Starts a daemon with `start`, and again while the environment is held, or its attention store
/// is held by a daemon of this process that was let go, until [`ENVIRONMENT_HANDOVER_DEADLINE`]
/// has passed since the first attempt.
///
/// A claim on the store that its holder could not delete stays for as long as the process lives,
/// and no wait ends that: the deadline ends it, and the last failure is returned.
///
/// # Errors
///
/// Returns the first failure that is not the environment or its attention store being held as
/// soon as it happens, and what held it once the deadline has passed.
pub async fn taken_over<T, F, S>(mut start: F) -> Result<T>
where
    F: FnMut() -> S,
    S: Future<Output = Result<T>>,
{
    let begun = std::time::Instant::now();
    loop {
        let wait = match start().await {
            Err(ControllerError::AlreadyRunning { .. })
                if begun.elapsed() < ENVIRONMENT_HANDOVER_DEADLINE =>
            {
                RETRY_INTERVAL
            }
            Err(error)
                if the_attention_store_is_held_by_this_process(&error)
                    && begun.elapsed() < ENVIRONMENT_HANDOVER_DEADLINE =>
            {
                STORE_RETRY_INTERVAL
            }
            outcome => return outcome,
        };
        tokio::time::sleep(wait).await;
    }
}

/// The wait between two passes of a carrier, held by the test.
///
/// Each wait the daemon asks for is recorded with its length and goes on only when the test
/// releases it, or at once once the test lets the timer run by itself. A timer that runs by itself
/// releases the waits it already holds as well, because the daemon may have asked for one the test
/// has not looked at.
///
/// The clock a delay the service named is counted against stands still too, until the test moves
/// it, so what is left of a delay is exactly what the test made it, however long the test takes.
#[derive(Debug)]
pub struct HeldTimer {
    automatic: AtomicBool,
    waits: Mutex<Vec<Held>>,
    asked: Notify,
    now: Mutex<std::time::Instant>,
    /// The time of day, which stands still until the test moves it.
    unix_ms: Mutex<u64>,
    /// The order the waits that ended are placed in, when the test gave one.
    order: Option<EventOrder>,
    /// The places at which a wait ended because the test released it.
    ended: Mutex<Vec<u64>>,
}

impl Default for HeldTimer {
    fn default() -> Self {
        Self {
            automatic: AtomicBool::new(false),
            waits: Mutex::default(),
            asked: Notify::new(),
            now: Mutex::new(std::time::Instant::now()),
            unix_ms: Mutex::new(kr_ipc::now_ms().get()),
            order: None,
            ended: Mutex::default(),
        }
    }
}

/// One wait the daemon asked for.
#[derive(Debug)]
struct Held {
    duration: Duration,
    release: Arc<Notify>,
    /// Whether the test has taken it from [`HeldTimer::next_wait`].
    taken: bool,
}

impl Timer for HeldTimer {
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        // The flag and the list are read and changed under one lock, so a wait is either released
        // by the test or held for it, never both missed.
        let mut waits = self.waits.lock().expect("the waits");
        if self.automatic.load(Ordering::SeqCst) {
            return Box::pin(tokio::task::yield_now());
        }
        let release = Arc::new(Notify::new());
        waits.push(Held {
            duration,
            release: Arc::clone(&release),
            taken: false,
        });
        drop(waits);
        self.asked.notify_one();
        Box::pin(async move {
            release.notified().await;
            self.note_ended();
        })
    }

    fn now(&self) -> std::time::Instant {
        *self.now.lock().expect("the clock")
    }

    fn unix_ms(&self) -> u64 {
        *self.unix_ms.lock().expect("the time of day")
    }
}

impl HeldTimer {
    /// Moves the time of day on by `by`.
    pub fn advance_day(&self, by: Duration) {
        let mut now = self.unix_ms.lock().expect("the time of day");
        *now = now.saturating_add(u64::try_from(by.as_millis()).unwrap_or(u64::MAX));
    }

    /// A timer that lets every wait end at once.
    pub fn automatic() -> Arc<Self> {
        let timer = Arc::new(Self::default());
        timer.automatic.store(true, Ordering::SeqCst);
        timer
    }

    /// A timer that holds every wait until the test releases it.
    pub fn held() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// As [`Self::held`], taking a place in `order` when a wait the test released ends
    /// ([`Self::ended_at`]).
    pub fn held_in(order: EventOrder) -> Arc<Self> {
        Arc::new(Self {
            order: Some(order),
            ..Self::default()
        })
    }

    /// The places at which a wait ended because the test released it, in the order they did. A
    /// wait whose future was dropped before the release never ends, so it takes none: a daemon that
    /// stops waiting without waiting for the timer leaves no place here.
    ///
    /// # Panics
    ///
    /// Panics when this timer was not given an order by [`Self::held_in`].
    #[must_use]
    pub fn ended_at(&self) -> Vec<u64> {
        assert!(self.order.is_some(), "a timer that numbers its waits");
        self.ended.lock().expect("the ended waits").clone()
    }

    fn note_ended(&self) {
        if let Some(order) = &self.order {
            self.ended
                .lock()
                .expect("the ended waits")
                .push(order.next());
        }
    }

    /// The next wait the daemon asked for that the test has not looked at, with the means to let
    /// it end.
    pub async fn next_wait(&self) -> (Duration, Arc<Notify>) {
        loop {
            let asked = self.asked.notified();
            if let Some(held) = self
                .waits
                .lock()
                .expect("the waits")
                .iter_mut()
                .find(|held| !held.taken)
            {
                held.taken = true;
                return (held.duration, Arc::clone(&held.release));
            }
            asked.await;
        }
    }

    /// The next wait the daemon asked for that is shorter than `bound` and that the test has not
    /// looked at, with the means to let it end: what a suite reads to learn that the daemon backs
    /// off after a failure, whatever longer waits it also holds.
    pub async fn next_wait_under(&self, bound: Duration) -> (Duration, Arc<Notify>) {
        loop {
            let asked = self.asked.notified();
            if let Some(held) = self
                .waits
                .lock()
                .expect("the waits")
                .iter_mut()
                .find(|held| !held.taken && held.duration < bound)
            {
                held.taken = true;
                return (held.duration, Arc::clone(&held.release));
            }
            asked.await;
        }
    }

    /// Moves the clock a delay is counted against.
    pub fn advance(&self, by: Duration) {
        *self.now.lock().expect("the clock") += by;
    }

    /// Every wait the daemon has asked for so far.
    pub fn asked_for(&self) -> Vec<Duration> {
        self.waits
            .lock()
            .expect("the waits")
            .iter()
            .map(|held| held.duration)
            .collect()
    }

    /// Lets every wait held now end, and holds those to come.
    pub fn release_held(&self) {
        for held in self.waits.lock().expect("the waits").iter() {
            held.release.notify_one();
        }
    }

    /// Lets every wait, those held and those to come, end at once.
    pub fn run_by_itself(&self) {
        let waits = self.waits.lock().expect("the waits");
        self.automatic.store(true, Ordering::SeqCst);
        for held in waits.iter() {
            held.release.notify_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::Controller;
    use crate::service::net::tests::setup;
    use crate::singleton::SingletonLock;

    /// A start that meets its environment held waits, and takes the environment over once the
    /// holder lets go.
    ///
    /// The holder is this test's own, and it lets go the first time the start waits. A daemon takes
    /// the environment's lock before it waits for anything, so that is after the first attempt met
    /// the environment held, and nothing here depends on timing. The control is the same start
    /// without the wait, which meets the environment held and fails.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_start_takes_the_environment_over_once_its_holder_lets_go() {
        let temp = kr_ipc::testing::TempHost::create();
        let environment = temp.environment();
        let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
        let lock = SingletonLock::acquire(&environment.singleton_lock(), temp.environment_id())
            .expect("this test holds the environment");

        let Err(ControllerError::AlreadyRunning { .. }) =
            Controller::start(setup(&temp, boot.clone())).await
        else {
            panic!("a start without the wait meets the environment held and fails");
        };

        let attempts = std::cell::Cell::new(0_u32);
        let mut holder = Some(lock);
        let mut start = std::pin::pin!(taken_over(|| {
            attempts.set(attempts.get() + 1);
            Controller::start(setup(&temp, boot.clone()))
        }));
        let started = std::future::poll_fn(|context| {
            let polled = start.as_mut().poll(context);
            if polled.is_pending() {
                holder = None;
            }
            polled
        })
        .await;
        let controller = started.expect("the start takes the environment over once it is let go");
        assert!(holder.is_none(), "the start waited before it took over");
        assert!(
            attempts.get() >= 2,
            "the start met the environment held and tried again: {} attempts",
            attempts.get()
        );
        drop(controller);
    }

    /// A start that meets the environment's attention store held by a daemon of this process that
    /// was let go waits, and takes the store over once that daemon has ended. The environment's
    /// lock is free throughout: the holder is only the store's claim.
    ///
    /// The holder is this test's own, and it lets go when the second attempt begins. The control is
    /// the same start without the wait, which meets the store held and fails.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_start_takes_the_attention_store_over_once_the_daemon_that_holds_it_has_ended() {
        let temp = kr_ipc::testing::TempHost::create();
        let environment = temp.environment();
        let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
        let store = crate::attention::AttentionModule::open(&environment, boot.clone())
            .expect("this test holds the attention store");

        let Err(refused) = Controller::start(setup(&temp, boot.clone())).await else {
            panic!("a start without the wait meets the store held and fails");
        };
        assert!(
            the_attention_store_is_held_by_this_process(&refused),
            "the start was refused for the store held by this process: {refused}"
        );

        let attempts = std::cell::Cell::new(0_u32);
        let holder = std::cell::RefCell::new(Some(store));
        let controller = taken_over(|| {
            attempts.set(attempts.get() + 1);
            // The holder lets go when the second attempt begins, which is after the first has met
            // the store held and the start has waited.
            if attempts.get() > 1 {
                holder.borrow_mut().take();
            }
            Controller::start(setup(&temp, boot.clone()))
        })
        .await
        .expect("the start takes the store over once it is let go");
        assert!(
            holder.borrow().is_none(),
            "the start waited before it took over"
        );
        assert_eq!(
            attempts.get(),
            2,
            "the start met the store held, waited, and took it over"
        );
        drop(controller);
    }

    /// The control: a start on an environment nothing holds starts on its first attempt.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_start_with_nothing_held_starts_on_its_first_attempt() {
        let temp = kr_ipc::testing::TempHost::create();
        let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
        let attempts = std::cell::Cell::new(0_u32);
        let controller = taken_over(|| {
            attempts.set(attempts.get() + 1);
            Controller::start(setup(&temp, boot.clone()))
        })
        .await
        .expect("the daemon starts");
        assert_eq!(attempts.get(), 1);
        drop(controller);
    }
}
