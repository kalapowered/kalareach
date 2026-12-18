//! What a suite that starts a control daemon owes the machine when a test ends.
//!
//! A test's own path closes the sessions it made, and each worker ends with its session. A test
//! that fails part way through never reaches its closes, and a worker is deliberately not a child
//! of the daemon that asked for it: it outlives that daemon, the test and the test's host tree, and
//! runs its shell until the machine restarts. So the tree a test holds ends, before it goes, every
//! worker its daemon started, whichever way the test ended.
//!
//! Two rules make that complete and make it touch nothing else.
//!
//! Nothing starts after the count. A daemon that runs inside the test launches through the tree's
//! own supervisor, which the teardown closes before it looks: a launch already under way finishes
//! first, and none begins afterwards. A daemon that runs as a process of its own is ended by its
//! harness before the tree is dropped.
//!
//! Nothing is signalled by a number the test does not hold. A worker is asked to close its session
//! through its own endpoint and ends itself; a job is removed by its service manager; and a signal
//! goes only to a process this test process started and has not collected, whose number nothing
//! else can be given until it is collected. A worker that none of these reaches is reported, and
//! the tree is kept rather than removed from under it.
//!
//! What was started is read from two places: what the tree's supervisor launched, and the daemon's
//! registry, whose launch records hold the process identity of everything it started, whatever
//! became of the reservation afterwards, and whose worker table holds the workers that reported
//! themselves ready. The registry is read without writing to it, both in one read transaction.
//!
//! Every job registered for the tree goes before the tree does, whoever registered it: a job its
//! service manager keeps outlives the test, and once the tree is gone it names a program nothing
//! can find. A launchd job is known by its definition, which is written into the jobs directory of
//! one of the tree's environments, and a systemd unit by the directory it runs in, which is inside
//! the tree. A job still registered once the tree has tried to remove it fails the test, and the
//! tree is kept. A job registered for anything else is never looked at.
//!
//! Suites in other crates include this module by its path rather than keep a copy of their own.

#![allow(
    dead_code,
    reason = "each suite that includes this module uses the part of it that it needs"
)]

use std::io::Write as _;
use std::ops::Deref;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use kr_controller::supervision::{
    LaunchOutcome, Readiness, ServiceLaunch, WorkerLaunch, WorkerSupervisor,
};
use kr_ipc::identity::{ProcessState, process_state};
use kr_ipc::paths::EnvironmentPaths;
use kr_ipc::testing::TempHost;
use kr_protocol::identity::{ProcessStartIdentity, ProcessStartSource};

/// How long a launch the registry records as under way is given to record what it started, and how
/// long each signal is given.
const PATIENCE: Duration = Duration::from_secs(5);

/// How long one call to the platform's own tools, one request to a worker, or one launch already
/// under way when the teardown begins may take.
const TOOL_BOUND: Duration = Duration::from_secs(10);

/// How long the workers asked to close are given, all together, to answer: a connection, a proof
/// of identity and the close itself, each within [`TOOL_BOUND`], and a margin.
const ASKING_BOUND: Duration = Duration::from_secs(35);

/// How long the teardown waits for a descriptor to name each worker of its tree that is still
/// running. A daemon opens its link to a worker for up to two seconds before it writes the
/// worker's descriptor, and the write waits for the disk twice, which a loaded machine stretches
/// to seconds; this is five times the first and as long as one request to a worker is given.
const DESCRIPTOR_BOUND: Duration = TOOL_BOUND;

/// The descriptor directories of the environments whose teardown has read it and found a running
/// worker of its tree that no descriptor named, with what wakes a case that waits for that.
static UNNAMED_WORKERS: (Mutex<Vec<std::path::PathBuf>>, Condvar) =
    (Mutex::new(Vec::new()), Condvar::new());

/// Waits, for at most `within`, until the teardown of the tree that owns `environment` has read its
/// descriptors and found a running worker that none of them names, and says whether it has. A case
/// that holds a descriptor back and gives it later uses this to give it only once the teardown has
/// looked, however late on a loaded machine that is.
pub fn wait_until_a_worker_is_found_unnamed(
    environment: &EnvironmentPaths,
    within: Duration,
) -> bool {
    let directory = environment.descriptors_dir();
    let deadline = Instant::now() + within;
    let mut found = UNNAMED_WORKERS
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    while !found.contains(&directory) {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        found = UNNAMED_WORKERS
            .1
            .wait_timeout(found, left)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
    true
}

/// A host tree whose daemon's workers are ended before the tree goes, however the test ended.
///
/// It is the tree a test would otherwise hold, and reads as one. A tree in which something the
/// daemon started cannot be established as ended is kept, and where it is is printed: a live
/// worker reading a directory removed underneath it is a worse state to leave the machine in than
/// a directory to remove.
pub struct Tree {
    launches: Arc<Launches>,
    /// Whether the tree's end removes the jobs registered for it with the service manager. A tree
    /// made by [`Tree::without_service_manager`] never calls one.
    service_manager: bool,
    // Declared last: the directory is removed after every field above has let go of its files.
    tree: Option<TempHost>,
}

/// What the tree's own supervisor has started, whether it may start anything more, and how many of
/// its launches are under way.
#[derive(Debug, Default)]
struct Launches {
    state: Mutex<LaunchState>,
    /// Signalled whenever a launch finishes.
    finished: Condvar,
}

#[derive(Debug, Default)]
struct LaunchState {
    closed: bool,
    under_way: usize,
    started: Vec<ProcessStartIdentity>,
    /// Why something that shares the tree's life asked for it to be kept.
    held: Vec<String>,
}

impl Launches {
    fn lock(&self) -> MutexGuard<'_, LaunchState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Admits no launch from here on, waits at most [`TOOL_BOUND`] for the ones already admitted to
    /// finish, and returns what was started and how many are still under way.
    fn close(&self) -> (Vec<ProcessStartIdentity>, usize, Vec<String>) {
        let mut state = self.lock();
        state.closed = true;
        let deadline = Instant::now() + TOOL_BOUND;
        while state.under_way > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            state = match self.finished.wait_timeout(state, left) {
                Ok((state, _)) => state,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
        (
            std::mem::take(&mut state.started),
            state.under_way,
            std::mem::take(&mut state.held),
        )
    }
}

/// Keeps the tree it came from, for something that shares the tree's life and cannot establish
/// that its own part has ended, such as a daemon running as a process of its own.
#[derive(Clone, Debug)]
pub struct Holder(Arc<Launches>);

impl Holder {
    /// Keeps the tree when it is dropped, saying why.
    pub fn hold(&self, why: String) {
        self.0.lock().held.push(why);
    }
}

impl Tree {
    /// Creates a fresh tree under the platform's temporary directory.
    pub fn create() -> Self {
        Self {
            tree: Some(TempHost::create()),
            launches: Arc::default(),
            service_manager: true,
        }
    }

    /// Makes this tree end without calling the service manager: its end still closes the
    /// daemon's workers and reports what it could not end, but it neither lists nor removes any
    /// job. For a case that starts no job of its own and must reach no manager of the account.
    #[must_use]
    pub fn without_service_manager(mut self) -> Self {
        self.service_manager = false;
        self
    }

    /// Creates a fresh tree whose state root is the tree's directory `state_name`.
    pub fn create_with_state_name(state_name: &str) -> Self {
        Self {
            tree: Some(TempHost::create_with_state_name(
                &std::env::temp_dir(),
                state_name,
            )),
            launches: Arc::default(),
            service_manager: true,
        }
    }

    /// Something that can keep this tree when it is dropped.
    pub fn holder(&self) -> Holder {
        Holder(Arc::clone(&self.launches))
    }

    /// Keeps this tree when it is dropped, saying why.
    pub fn hold(&self, why: String) {
        self.holder().hold(why);
    }

    /// The supervisor a daemon running inside this test launches through: `inner`, which the
    /// tree's teardown closes to new launches before it counts what was started.
    pub fn supervisor(&self, inner: Box<dyn WorkerSupervisor>) -> Box<dyn WorkerSupervisor> {
        Box::new(Closable {
            inner,
            launches: Arc::clone(&self.launches),
        })
    }
}

impl Deref for Tree {
    type Target = TempHost;

    fn deref(&self) -> &TempHost {
        self.tree
            .as_ref()
            .expect("the tree is held until it is dropped")
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let Some(tree) = self.tree.take() else {
            return;
        };
        // From here the tree's supervisor starts nothing, and a launch it had already admitted is
        // waited for, within a bound, so what it started is counted.
        let (launched, under_way, held) = self.launches.close();
        let mut unresolved = held;
        if under_way > 0 {
            unresolved.push(format!(
                "{under_way} launches were still under way {TOOL_BOUND:?} after this host was closed \
                 to new ones"
            ));
        }
        unresolved.extend(end_what_the_daemon_started(&tree.environment(), launched));
        // Then every job registered for the tree. A worker still inside one did not complete its
        // own closure, is reported above, and is ended by its service manager as the job goes.
        let jobs_left = if self.service_manager {
            remove_jobs(&tree)
        } else {
            Vec::new()
        };
        if unresolved.is_empty() && jobs_left.is_empty() {
            return;
        }
        // Kept first, so nothing the lines below do can let the tree go.
        let root = tree.root().to_path_buf();
        std::mem::forget(tree);
        for what in &unresolved {
            say(format_args!(
                "could not establish that what this test started has ended: {what}"
            ));
        }
        for job in &jobs_left {
            say(format_args!(
                "a job registered for this test is still registered: {job}"
            ));
        }
        say(format_args!(
            "the host tree has been kept at {}",
            root.display()
        ));
        // What is left outlives the test, so the test fails: a job still registered, and anything
        // this test started that could not be established as ended (a worker still running when its
        // closure was waited for, a registry that could not be read, a launch that named no
        // process). One already failing has said so, and a second panic would end the whole run
        // instead. Where the teardown is what fails, the failure says all that the lines above
        // said, so that what the test left is in the failure's own output, under the test's name,
        // and not only among the lines other tests write to the same error output.
        if !std::thread::panicking() {
            let mut left = Vec::new();
            if !jobs_left.is_empty() {
                left.push(format!(
                    "{} jobs registered with the service manager: {}",
                    jobs_left.len(),
                    jobs_left.join("; ")
                ));
            }
            if !unresolved.is_empty() {
                left.push(format!(
                    "{} things it started that could not be established as ended: {}",
                    unresolved.len(),
                    unresolved.join("; ")
                ));
            }
            panic!(
                "this test left {}; the host tree has been kept at {}",
                left.join(", and "),
                root.display()
            );
        }
    }
}

/// `inner`, closed to new launches once the tree's teardown has begun.
#[derive(Debug)]
struct Closable {
    inner: Box<dyn WorkerSupervisor>,
    launches: Arc<Launches>,
}

impl Closable {
    fn launch(&self, start: impl FnOnce() -> LaunchOutcome) -> LaunchOutcome {
        // Admitted under the lock, so a launch either counts as under way before the teardown
        // closes this, or is refused.
        {
            let mut state = self.launches.lock();
            if state.closed {
                return LaunchOutcome::NotStarted {
                    detail: "this host's teardown has begun, so it starts nothing".to_owned(),
                };
            }
            state.under_way += 1;
        }
        let outcome = start();
        let mut state = self.launches.lock();
        state.under_way -= 1;
        match &outcome {
            LaunchOutcome::Started(identity) => state.started.push(identity.clone()),
            LaunchOutcome::Uncertain { pid: Some(pid), .. } => {
                if let Ok(identity) = kr_ipc::identity::process_start_identity(*pid) {
                    state.started.push(identity);
                }
            }
            _ => {}
        }
        self.launches.finished.notify_all();
        outcome
    }
}

impl WorkerSupervisor for Closable {
    fn start(&self, launch: &WorkerLaunch) -> LaunchOutcome {
        self.launch(|| self.inner.start(launch))
    }

    fn start_service(&self, launch: &ServiceLaunch) -> LaunchOutcome {
        self.launch(|| self.inner.start_service(launch))
    }

    fn describe(&self) -> &'static str {
        self.inner.describe()
    }

    fn readiness(&self) -> Readiness {
        self.inner.readiness()
    }
}

/// Ends every process the daemon of `environment` started that is still running, `launched` among
/// them, and returns what it could not establish as ended.
pub fn end_what_the_daemon_started(
    environment: &EnvironmentPaths,
    launched: Vec<ProcessStartIdentity>,
) -> Vec<String> {
    let mut unresolved = Vec::new();

    // What was started. A launch recorded as under way records its process within moments, so the
    // registry is read again, within a bound, until none is.
    let settle_by = Instant::now() + PATIENCE;
    let recorded = loop {
        match recorded(environment) {
            Ok(recorded) if recorded.in_flight > 0 && Instant::now() < settle_by => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Ok(recorded) => break recorded,
            Err(error) => {
                unresolved.push(error);
                break Recorded::default();
            }
        }
    };
    if recorded.in_flight > 0 {
        unresolved.push(format!(
            "{} launch records name no process yet, so what they started cannot be found",
            recorded.in_flight
        ));
    }
    let mut started = recorded.started;
    started.sort();
    started.dedup_by(|later, earlier| later.0 == earlier.0);
    // The registry's name for a process says which session it served, so a launch the registry
    // recorded keeps that name.
    for identity in launched {
        if !started.iter().any(|(known, _)| *known == identity) {
            let what = format!(
                "the process {} this host's supervisor started",
                identity.pid.get()
            );
            started.push((identity, what));
        }
    }

    // Every worker still running is asked, through its own endpoint, to close its session, and is
    // given the whole of the worker's own closure to do it: the bounds the worker holds itself to,
    // one after the other, and a margin for a busy machine. The wait ends as soon as the kernel
    // says the worker has ended; the limit only says when to give up on one that does not. A worker
    // closing its own session ends what it started, which no other way of ending it establishes.
    started.retain(|(identity, _)| running_or_unknown(identity));
    let mut asked = Asked::default();
    let closure = kr_worker::runtime::CLOSURE_BOUND + TOOL_BOUND;
    if !started.is_empty() {
        for (_, what) in &started {
            say(format_args!(
                "ending {what}, which this test started and did not close"
            ));
        }
        asked = ask_to_close(environment, &started);
        wait_for_the_end(&mut started, closure);
    }

    if started.is_empty() {
        return unresolved;
    }

    // What is still running did not complete its own closure. A signal goes only to this test
    // process's own child, and a worker ended by a signal or by launchd may leave what it started
    // behind, so each one leaves the tree kept.
    for (identity, what) in &started {
        let answer = match asked
            .workers
            .iter()
            .find(|(known, _)| known == identity)
            .map(|(_, outcome)| outcome)
        {
            Some(Outcome::Accepted) => "accepted its close".to_owned(),
            Some(Outcome::Failed(failure)) => format!("did not accept a close ({failure})"),
            Some(Outcome::NoAnswer(why)) => {
                format!("was handed to the asking and no answer came ({why})")
            }
            Some(Outcome::NotAsked(why)) => format!("was not asked to close ({why})"),
            None => format!("was not asked to close ({})", asked.not_asked),
        };
        unresolved.push(format!(
            "{what} {answer} and was still running {closure:?} later"
        ));
    }
    #[cfg(unix)]
    {
        let mut children: Vec<_> = started
            .into_iter()
            .filter(|(identity, _)| is_own_child(identity))
            .collect();
        for signal in ["-TERM", "-KILL"] {
            if children.is_empty() {
                break;
            }
            for (identity, what) in &children {
                if let Err(error) = signal_child(identity, signal) {
                    say(format_args!("signalling {what}: {error}"));
                }
            }
            wait_for_the_end(&mut children, PATIENCE);
        }
        unresolved.extend(
            children
                .into_iter()
                .map(|(_, what)| format!("{what} was signalled and has not ended")),
        );
    }
    unresolved
}

/// Waits at most `bound` for the kernel to say that each process has ended, and keeps the ones it
/// has not said so of.
fn wait_for_the_end(following: &mut Vec<(ProcessStartIdentity, String)>, bound: Duration) {
    let deadline = Instant::now() + bound;
    loop {
        following.retain(|(identity, _)| running_or_unknown(identity));
        if following.is_empty() || Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// What the registry says was started, and how many launches have yet to say.
#[derive(Default)]
struct Recorded {
    /// Every process identity the daemon recorded, with what it was for.
    started: Vec<(ProcessStartIdentity, String)>,
    /// Reservations reserved or spawned with no process identity recorded yet.
    in_flight: usize,
}

/// Reads the registry through a connection that cannot write, both answers in one read
/// transaction, and waits at most [`PATIENCE`] for a writer to finish.
fn recorded(environment: &EnvironmentPaths) -> Result<Recorded, String> {
    let database = environment.registry_database();
    if !database.exists() {
        // No daemon ever ran on this tree, so nothing was started.
        return Ok(Recorded::default());
    }
    let unreadable =
        |error: rusqlite::Error| format!("this host's registry could not be read: {error}");
    let mut connection = rusqlite::Connection::open_with_flags(
        &database,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(unreadable)?;
    connection.busy_timeout(PATIENCE).map_err(unreadable)?;
    // One snapshot for both questions: a launch that records its process between them is either
    // in both answers' world or in neither's.
    let transaction = connection.transaction().map_err(unreadable)?;
    let mut started = Vec::new();
    {
        let mut statement = transaction
            .prepare(
                "SELECT launcher_pid, launcher_source, launcher_start, lower(hex(session_id))
                 FROM reservations WHERE launcher_pid IS NOT NULL
                 UNION ALL
                 SELECT process_pid, process_source, process_start, lower(hex(session_id))
                 FROM workers",
            )
            .map_err(unreadable)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .map_err(unreadable)?;
        for row in rows {
            let (pid, source, start, session) = row.map_err(unreadable)?;
            let known: ProcessStartSource = serde_json::from_value(serde_json::Value::String(
                source.clone(),
            ))
            .map_err(|_| {
                format!(
                    "a recorded process identity names a source this build does not know: {source}"
                )
            })?;
            let identity = ProcessStartIdentity::new(
                u64::try_from(pid).unwrap_or_default(),
                known,
                u64::try_from(start).unwrap_or_default(),
            );
            started.push((identity, format!("the worker of session {session}")));
        }
    }
    let in_flight: i64 = transaction
        .query_row(
            "SELECT count(*) FROM reservations
             WHERE phase IN ('reserved', 'spawned') AND launcher_pid IS NULL",
            [],
            |row| row.get(0),
        )
        .map_err(unreadable)?;
    Ok(Recorded {
        started,
        in_flight: usize::try_from(in_flight).unwrap_or_default(),
    })
}

/// Whether the kernel says the recorded process is still running, or will not say.
fn running_or_unknown(identity: &ProcessStartIdentity) -> bool {
    !matches!(process_state(identity), ProcessState::Ended)
}

/// How asking the workers of an environment to close ended.
#[derive(Default)]
pub struct Asked {
    /// Each worker that had a running, readable descriptor, with how asking it ended.
    pub workers: Vec<(ProcessStartIdentity, Outcome)>,
    /// What to say of a worker that is not among `workers`: it was not asked.
    pub not_asked: String,
}

/// How asking one worker to close ended.
#[derive(Clone)]
pub enum Outcome {
    /// The worker accepted the close.
    Accepted,
    /// The worker was asked and did not accept: the step that failed, how, and how long each step
    /// took.
    Failed(String),
    /// The worker was handed to the asking and no answer came, and why.
    NoAnswer(String),
    /// The worker was not asked, and why.
    NotAsked(String),
}

/// What asking the workers of one environment left, shared between the thread that asks and the
/// one that waits, so that an answer that has come is not lost when the waiting ends.
type Answers = Arc<Mutex<Vec<(ProcessStartIdentity, Outcome)>>>;

/// What one reading of the descriptor directory held.
#[derive(Default)]
struct Scan {
    /// The descriptors of workers that are running, or that the kernel will not say have ended.
    workers: Vec<kr_protocol::worker::WorkerDescriptor>,
    /// How many readable descriptors named a worker that had ended.
    ended: usize,
    /// The files that could not be read, each with why.
    unreadable: Vec<String>,
}

impl Scan {
    /// What to say of a worker that is not among this reading's `workers`, and why the waiting for
    /// one ended.
    fn account(&self, why: &str) -> String {
        let mut account = format!(
            "{why}; readable descriptors of workers that had ended: {}",
            self.ended
        );
        if !self.unreadable.is_empty() {
            account.push_str(&format!(
                ", and {} could not be read ({})",
                self.unreadable.len(),
                self.unreadable.join("; ")
            ));
        }
        account
    }
}

/// Asks every running worker that published a descriptor in this environment to close its session,
/// through its own endpoint, and says how each one answered.
///
/// A daemon names a worker in its registry before it writes the worker's descriptor: it first opens
/// its own link to the worker, which can wait seconds, and then writes the file, which waits for
/// the disk twice. A test that ends in between has a worker that is running and recorded and that
/// no descriptor names yet. So the descriptors are read again, for at most [`DESCRIPTOR_BOUND`],
/// until a readable one names each of the `started` workers that is still running, and only then
/// are the workers asked. A worker no descriptor names by then is not asked, and says so. A reading
/// that fails after one that succeeded ends the waiting: the workers the last good reading named
/// are asked, and the failure is part of what is said of the others.
///
/// Each worker is first made to prove that it is the one its descriptor names, so a request reaches
/// no process but that worker, which then ends itself: nothing here names a process by its number.
/// The workers are asked together, on a runtime on a thread of its own because this runs inside a
/// drop, and none of it is waited for longer than [`ASKING_BOUND`].
pub fn ask_to_close(
    environment: &EnvironmentPaths,
    started: &[(ProcessStartIdentity, String)],
) -> Asked {
    let deadline = Instant::now() + DESCRIPTOR_BOUND;
    let mut last: Option<Scan> = None;
    let (workers, not_asked) = loop {
        let entries = match kr_ipc::descriptor::read_all(environment) {
            Ok(entries) => entries,
            Err(error) => {
                // A listing that fails after one that succeeded loses nothing: the workers the
                // last listing named are asked, and no more is waited for.
                let Some(scan) = last else {
                    return Asked {
                        not_asked: format!(
                            "the descriptors of this environment could not be listed: {error}"
                        ),
                        ..Asked::default()
                    };
                };
                let why = format!(
                    "the descriptors of this environment could not be listed again ({error}), so the workers the last listing named were asked and no other was waited for"
                );
                let account = scan.account(&why);
                break (scan.workers, account);
            }
        };
        let mut scan = Scan::default();
        for entry in entries {
            match entry.descriptor {
                Err(error) => scan
                    .unreadable
                    .push(format!("{}: {error}", entry.path.display())),
                Ok(descriptor) if running_or_unknown(&descriptor.process_start_identity) => {
                    scan.workers.push(descriptor);
                }
                Ok(_) => scan.ended += 1,
            }
        }
        let unnamed = started.iter().any(|(identity, _)| {
            running_or_unknown(identity)
                && !scan
                    .workers
                    .iter()
                    .any(|worker| worker.process_start_identity == *identity)
        });
        if unnamed {
            UNNAMED_WORKERS
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(environment.descriptors_dir());
            UNNAMED_WORKERS.1.notify_all();
        }
        if !unnamed || Instant::now() >= deadline {
            let why = format!(
                "no readable descriptor of a running worker named it within {DESCRIPTOR_BOUND:?}"
            );
            let account = scan.account(&why);
            break (scan.workers, account);
        }
        last = Some(scan);
        std::thread::sleep(Duration::from_millis(50));
    };
    if workers.is_empty() {
        return Asked {
            not_asked,
            ..Asked::default()
        };
    }
    let handed: Vec<_> = workers
        .iter()
        .map(|worker| worker.process_start_identity.clone())
        .collect();
    let environment_id = environment.environment_id();
    let answers = Answers::default();
    let (ended_asking, asking_ended) = std::sync::mpsc::channel();
    let kept = Arc::clone(&answers);
    let asking = std::thread::Builder::new()
        .name("asking workers to close".to_owned())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    let _ = ended_asking.send(Err(format!(
                        "the runtime that asks could not be built: {error}"
                    )));
                    return;
                }
            };
            runtime.block_on(async move {
                let mut asks = tokio::task::JoinSet::new();
                for worker in workers {
                    let identity = worker.process_start_identity.clone();
                    let kept = Arc::clone(&kept);
                    asks.spawn(async move {
                        let outcome = match close_steps(&worker, environment_id).await {
                            Ok(()) => Outcome::Accepted,
                            Err(failure) => Outcome::Failed(failure),
                        };
                        kept.lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push((identity, outcome));
                    });
                }
                while asks.join_next().await.is_some() {}
            });
            let _ = ended_asking.send(Ok(()));
            // A request stuck where no timeout reaches it is left behind rather than waited for.
            runtime.shutdown_timeout(Duration::from_secs(1));
        });
    let not_asked_at_all = |why: String| -> Asked {
        say(format_args!(
            "the workers could not be asked to close: {why}"
        ));
        Asked {
            workers: handed
                .iter()
                .map(|identity| (identity.clone(), Outcome::NotAsked(why.clone())))
                .collect(),
            not_asked: not_asked.clone(),
        }
    };
    if let Err(error) = asking {
        return not_asked_at_all(format!(
            "the thread that asks could not be started: {error}"
        ));
    }
    let unanswered = match asking_ended.recv_timeout(ASKING_BOUND) {
        Ok(Ok(())) => Outcome::NoAnswer("its ask ended without an answer".to_owned()),
        Ok(Err(why)) => return not_asked_at_all(why),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            let had_not_answered =
                format!("the workers asked to close had not all answered within {ASKING_BOUND:?}");
            say(format_args!("{had_not_answered}"));
            Outcome::NoAnswer(had_not_answered)
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            let why = "the thread that asks ended without saying how".to_owned();
            say(format_args!(
                "the workers could not be asked to close: {why}"
            ));
            Outcome::NoAnswer(why)
        }
    };
    let mut workers = std::mem::take(&mut *answers.lock().unwrap_or_else(PoisonError::into_inner));
    for identity in handed {
        if !workers.iter().any(|(known, _)| *known == identity) {
            workers.push((identity, unanswered.clone()));
        }
    }
    Asked { workers, not_asked }
}

/// Asks one worker to close its session, once it has proved it is the worker its descriptor names.
///
/// A worker that did not accept is described by the step that failed (connect, verify or close),
/// what happened there (an error with its words, a refusal with its code, or the limit of
/// [`TOOL_BOUND`] running out) and how long each step took.
pub async fn ask_one_to_close(
    worker: kr_protocol::worker::WorkerDescriptor,
    environment_id: kr_protocol::ids::EnvironmentId,
) -> Result<(), String> {
    close_steps(&worker, environment_id).await
}

/// The three steps of asking a worker to close, each given at most [`TOOL_BOUND`].
async fn close_steps(
    worker: &kr_protocol::worker::WorkerDescriptor,
    environment_id: kr_protocol::ids::EnvironmentId,
) -> Result<(), String> {
    let mut spent: Vec<(&'static str, Duration)> = Vec::new();
    close_steps_timed(worker, environment_id, &mut spent)
        .await
        .map_err(|(step, what)| {
            let mut failure = format!("the {step} step ended with {what}");
            if !spent.is_empty() {
                let timings: Vec<_> = spent
                    .iter()
                    .map(|(name, took)| format!("{name} {:.1}ms", took.as_secs_f64() * 1000.0))
                    .collect();
                failure.push_str(&format!("; steps took: {}", timings.join(", ")));
            }
            failure
        })
}

/// [`close_steps`], with the time each step took added to `spent`. A failure names its step and what
/// happened there.
async fn close_steps_timed(
    worker: &kr_protocol::worker::WorkerDescriptor,
    environment_id: kr_protocol::ids::EnvironmentId,
    spent: &mut Vec<(&'static str, Duration)>,
) -> Result<(), (&'static str, String)> {
    let endpoint = kr_ipc::paths::Endpoint::from_path(worker.endpoint.clone())
        .map_err(|error| ("connect", format!("an unusable endpoint: {error}")))?;
    let build = kr_protocol::ids::BuildId::new("kr-test/0")
        .map_err(|error| ("connect", format!("an unusable build name: {error}")))?;
    let mut client = within_bound("connect", spent, async {
        kr_ipc::client::LocalClient::connect(
            &endpoint,
            kr_protocol::local::LocalClientKind::Cli,
            build,
        )
        .await
        .map_err(|error| format!("an error: {error}"))
    })
    .await?;
    within_bound("verify", spent, async {
        client
            .verify_worker(worker)
            .await
            .map(|_| ())
            .map_err(|error| format!("an error: {error}"))
    })
    .await?;
    within_bound("close", spent, async {
        let answer = client
            .mutate(
                kr_protocol::method::Method::SessionClose,
                kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
                kr_protocol::envelope::ActionTarget {
                    environment_id,
                    session_id: kr_protocol::scalars::Nullable::some(worker.session_id),
                    session_epoch: kr_protocol::scalars::Nullable::some(worker.session_epoch),
                    application_instance_id: kr_protocol::scalars::Nullable::null(),
                    agent_binding_revision: kr_protocol::scalars::Nullable::null(),
                },
                &kr_protocol::session::SessionCloseParams {
                    session_id: worker.session_id,
                },
            )
            .await;
        match answer {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(refused)) => Err(format!(
                "a refusal with code {}: {}",
                refused.code, refused.message
            )),
            Err(error) => Err(format!("an error: {error}")),
        }
    })
    .await
}

/// Runs one step of asking a worker to close for at most [`TOOL_BOUND`], and records how long it
/// took. The step's name goes with a failure, whether the step failed or the limit ran out.
async fn within_bound<T>(
    step: &'static str,
    spent: &mut Vec<(&'static str, Duration)>,
    attempt: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, (&'static str, String)> {
    let began = tokio::time::Instant::now();
    let outcome = tokio::time::timeout(TOOL_BOUND, attempt).await;
    spent.push((step, began.elapsed()));
    match outcome {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(what)) => Err((step, what)),
        Err(_) => Err((step, format!("the limit of {TOOL_BOUND:?} running out"))),
    }
}

/// Whether the recorded process is this test process's own child, which it has not collected.
///
/// The parent is asked first. A child keeps its number until its parent collects it, and the tests
/// never collect their daemons' workers, so a number established as a child's cannot come to name
/// anything else before the signal; the identity is then checked to be the one recorded.
#[cfg(unix)]
fn is_own_child(identity: &ProcessStartIdentity) -> bool {
    let Ok(parent) = run_bounded_output(
        Command::new("/bin/ps")
            .args(["-o", "ppid=", "-p"])
            .arg(identity.pid.get().to_string()),
    ) else {
        return false;
    };
    parent.trim().parse::<u32>().ok() == Some(std::process::id())
        && matches!(process_state(identity), ProcessState::Running)
}

/// Sends `signal` to one of this test process's own children.
#[cfg(unix)]
fn signal_child(identity: &ProcessStartIdentity, signal: &str) -> Result<(), String> {
    let status = run_bounded(
        Command::new("/bin/kill")
            .arg(signal)
            .arg(identity.pid.get().to_string()),
    )?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("kill {signal} answered {status}"))
    }
}

/// Runs one of the platform's own tools to its end, for no longer than [`TOOL_BOUND`], and says
/// how it ended.
fn run_bounded(command: &mut Command) -> Result<ExitStatus, String> {
    command.stdout(Stdio::null());
    finish_bounded(command).map(|(status, _)| status)
}

/// Runs one of the platform's own tools to its end, for no longer than [`TOOL_BOUND`], and returns
/// what it printed when it succeeded.
fn run_bounded_output(command: &mut Command) -> Result<String, String> {
    run_bounded_output_within(command, TOOL_BOUND)
}

/// Runs one of the platform's own tools to its end, for no longer than `bound`, and returns what it
/// printed when it succeeded.
fn run_bounded_output_within(command: &mut Command, bound: Duration) -> Result<String, String> {
    command.stdout(Stdio::piped());
    let (status, printed) = finish_bounded_within(command, bound)?;
    if status.success() {
        Ok(printed)
    } else {
        Err(format!("{command:?} answered {status}"))
    }
}

fn finish_bounded(command: &mut Command) -> Result<(ExitStatus, String), String> {
    finish_bounded_within(command, TOOL_BOUND)
}

fn finish_bounded_within(
    command: &mut Command,
    bound: Duration,
) -> Result<(ExitStatus, String), String> {
    let mut child = command
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("{command:?} could not be started: {error}"))?;
    // What it prints is read while it runs: a tool that fills its pipe waits for a reader before it
    // can end, and one read only afterwards would be reported as not finishing. A tool ended below
    // closes its pipe, which ends the reading as well.
    let printed = child.stdout.take().map(|mut stdout| {
        let (read, printed) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = std::io::Read::read_to_string(&mut stdout, &mut text);
            let _ = read.send(text);
        });
        printed
    });
    let deadline = Instant::now() + bound;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                // Read to its end once the pipe closes, which is when the tool ends unless
                // something it started still holds the pipe; that is waited for until the bound,
                // or for [`PATIENCE`] where less of it is left.
                let left = deadline.saturating_duration_since(Instant::now());
                let printed = printed
                    .and_then(|printed| printed.recv_timeout(left.max(PATIENCE)).ok())
                    .unwrap_or_default();
                return Ok((status, printed));
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let failed = end_and_collect(&mut child);
                return Err(format!(
                    "{command:?} did not finish within {bound:?}{failed}"
                ));
            }
            // This process's own child, so it is ended and collected here too.
            Err(error) => {
                let failed = end_and_collect(&mut child);
                return Err(format!(
                    "{command:?} could not be waited for: {error}{failed}"
                ));
            }
        }
    }
}

/// Ends one of this process's own children that it has not collected, and collects it within
/// [`PATIENCE`]; returns what of that failed, as text to add to a reason, or nothing.
fn end_and_collect(child: &mut std::process::Child) -> String {
    let mut failed = String::new();
    if let Err(error) = child.kill() {
        failed.push_str(&format!("; ending it failed: {error}"));
    }
    let deadline = Instant::now() + PATIENCE;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return failed,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                failed.push_str(&format!(
                    "; it was still running {PATIENCE:?} after it was ended"
                ));
                return failed;
            }
            Err(error) => {
                failed.push_str(&format!("; collecting it failed: {error}"));
                return failed;
            }
        }
    }
}

/// Writes one line to the test's error output. A write that fails is no reason to stop a teardown.
fn say(line: std::fmt::Arguments<'_>) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

/// Removes every launchd job whose definition is in the jobs directory of one of `tree`'s
/// environments from each of this user's domains that has it loaded, and returns each job that is
/// still loaded afterwards or that could not be established as removed.
///
/// A job the daemon bootstrapped can stay loaded after its worker has ended, and a test that starts
/// its workers through launchd would then leave one behind on every run. Every environment in the
/// tree is looked at, not only the one it was created with, and each definition is named after its
/// job's label. Removing a job ends the process in it, which launchd does as the process's parent.
#[cfg(target_os = "macos")]
fn remove_jobs(tree: &TempHost) -> Vec<String> {
    let mut left = Vec::new();
    let environments = tree.paths().state_root().join("environments");
    for environment in listed(&environments, &mut left) {
        if !environment.is_dir() {
            continue;
        }
        for definition in listed(&environment.join("jobs"), &mut left) {
            if definition
                .extension()
                .is_none_or(|extension| extension != "plist")
            {
                continue;
            }
            let Some(label) = definition.file_stem().and_then(|stem| stem.to_str()) else {
                left.push(format!("{} names no label", definition.display()));
                continue;
            };
            left.extend(remove_launchd_job(label));
        }
    }
    left
}

/// Removes the launchd job `label` from each of this user's domains that has it loaded, and says
/// where it is still loaded afterwards or could not be established as removed.
#[cfg(target_os = "macos")]
fn remove_launchd_job(label: &str) -> Vec<String> {
    let mut left = Vec::new();
    let uid = kr_ipc::paths::current_uid();
    for domain in [format!("gui/{uid}"), format!("user/{uid}")] {
        let target = format!("{domain}/{label}");
        match loaded(&target) {
            Ok(false) => continue,
            Ok(true) => {}
            Err(error) => {
                left.push(error);
                continue;
            }
        }
        let removal = run_bounded(&mut kr_ipc::testing::account_launchd::command(&[
            "bootout", &target,
        ]));
        match loaded(&target) {
            Ok(false) => {}
            Ok(true) => left.push(format!(
                "the launchd job {target} is still loaded after its removal ({removal:?})"
            )),
            Err(error) => left.push(error),
        }
    }
    left
}

/// Returns the entries of `directory`, none where it does not exist, and says in `left` what could
/// not be read: a definition that cannot be listed is a job that cannot be established as removed.
#[cfg(target_os = "macos")]
fn listed(directory: &std::path::Path, left: &mut Vec<String>) -> Vec<std::path::PathBuf> {
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            left.push(format!(
                "{} could not be listed: {error}",
                directory.display()
            ));
            return Vec::new();
        }
    };
    let mut paths = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => paths.push(entry.path()),
            Err(error) => left.push(format!(
                "an entry of {} could not be read: {error}",
                directory.display()
            )),
        }
    }
    paths
}

/// The units this host starts a job as: its labels, `kr-worker-<reservation>` and
/// `kr-plugin-host-<reservation>`, as systemd names a service.
#[cfg(target_os = "linux")]
const JOB_LABEL_PATTERNS: [&str; 2] = ["kr-worker-*.service", "kr-plugin-host-*.service"];

/// Stops every systemd user unit with a label this host gives a job whose working directory is
/// inside `tree`, clears what the manager keeps of it, and returns each unit that is still loaded
/// afterwards or that could not be established as gone.
#[cfg(target_os = "linux")]
fn remove_jobs(tree: &TempHost) -> Vec<String> {
    remove_units_under(tree.root())
}

/// [`remove_jobs`] for a tree named by its root, for a harness that holds the root and not the
/// tree: stops each unit of the user's service manager that runs inside `root`, however its start
/// was recorded, and returns each unit that is still loaded afterwards or that could not be
/// established as gone.
#[cfg(target_os = "linux")]
pub fn remove_units_under(root: &std::path::Path) -> Vec<String> {
    remove_units_through(root, std::path::Path::new("systemctl"), MANAGER_HUNG_AFTER)
}

/// How long the user manager is given to answer a question about its units, however often it is
/// asked, before it is taken for a manager that does not answer.
///
/// The manager of a machine that runs many tests holds every unit they started, and answers a
/// question about them late and then answers; a late answer says nothing about the units. A
/// question is therefore given what is left of this to finish in, and asked again when it fails;
/// it ends only for a manager that is hung.
#[cfg(target_os = "linux")]
const MANAGER_HUNG_AFTER: Duration = Duration::from_secs(60);

/// What `ask` answers, where `ask` is given what is left of `give_up_after` to finish in, and never
/// less than [`TOOL_BOUND`], asked again after a short pause for as long as it fails and time is
/// left, and the last failure when none is.
#[cfg(target_os = "linux")]
fn asked_again_until_answered(
    give_up_after: Duration,
    mut ask: impl FnMut(Duration) -> Result<String, String>,
) -> Result<String, String> {
    let deadline = Instant::now() + give_up_after;
    loop {
        match ask(deadline
            .saturating_duration_since(Instant::now())
            .max(TOOL_BOUND))
        {
            Ok(answer) => return Ok(answer),
            Err(error) if Instant::now() >= deadline => return Err(error),
            Err(_) => std::thread::sleep(Duration::from_millis(250)),
        }
    }
}

/// What `ask` answers, where `ask` is given what is left until `deadline` to finish in, with no
/// minimum, asked again after a short pause for as long as it fails and time is left. When no time
/// is left it is not asked, and the answer is the last failure, or that the time was used up.
///
/// For a question that is asked of many units one after another, which share one allowance: a
/// minimum for each would let every unit asked after the allowance has gone cost the minimum again.
#[cfg(target_os = "linux")]
fn asked_until(
    deadline: Instant,
    mut ask: impl FnMut(Duration) -> Result<String, String>,
) -> Result<String, String> {
    let mut last = "the time given for these questions was used up before it was asked".to_owned();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(last);
        }
        match ask(left) {
            Ok(answer) => return Ok(answer),
            Err(error) => last = error,
        }
        std::thread::sleep(
            Duration::from_millis(250).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

/// Does what [`remove_jobs`] does, for the user manager's units: lists them and stops those that
/// run inside the tree through `systemctl`, and returns each unit still loaded afterwards, each
/// question the manager did not answer and each unit file that could not be read.
///
/// A transient unit is collected once its process has ended, but one whose process is still
/// running outlives the test and the tree its program was in. A unit is this tree's when the
/// directory it runs in is inside the tree, which the host sets for every job it starts; a unit
/// that runs anywhere else is never touched. An account with no user manager running has no unit
/// to remove, and that is read from where every user manager listens, its private socket in the
/// runtime directory, rather than from a question that fails: a manager that is there and does not
/// answer for `give_up_after` leaves every unit it may hold not established as gone. A question
/// the manager answers late is waited for, one it fails is asked again, and a unit that is still
/// loaded when `give_up_after` has passed is left.
#[cfg(target_os = "linux")]
pub fn remove_units_through(
    root: &std::path::Path,
    systemctl: &std::path::Path,
    give_up_after: Duration,
) -> Vec<String> {
    let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") else {
        return Vec::new();
    };
    remove_units_in(
        std::path::Path::new(&runtime),
        root,
        systemctl,
        give_up_after,
    )
}

/// [`remove_units_through`], for the user manager that keeps its private socket and its transient
/// unit files in the runtime directory `runtime`.
#[cfg(target_os = "linux")]
pub fn remove_units_in(
    runtime: &std::path::Path,
    root: &std::path::Path,
    systemctl: &std::path::Path,
    give_up_after: Duration,
) -> Vec<String> {
    let mut left = Vec::new();
    if !runtime.join("systemd/private").exists() {
        return left;
    }
    let manager = || {
        let mut command = Command::new(systemctl);
        command.arg("--user");
        command
    };
    let listed = match asked_again_until_answered(give_up_after, |bound| {
        run_bounded_output_within(
            manager()
                .args([
                    "list-units",
                    "--all",
                    "--plain",
                    "--no-legend",
                    "--type=service",
                ])
                .args(JOB_LABEL_PATTERNS),
            bound,
        )
    }) {
        Ok(listed) => listed,
        Err(error) => {
            left.push(format!(
                "the user manager's units could not be listed: {error}"
            ));
            return left;
        }
    };
    // The time the questions about units with no file share, counted from the end of the list: a
    // list that was slow to answer does not take it from them.
    let asking_until = Instant::now() + give_up_after;
    // The tree as it was named and as the kernel resolves it, since a daemon may hand a unit
    // either spelling.
    let roots: Vec<std::path::PathBuf> = [Some(root.to_path_buf()), root.canonicalize().ok()]
        .into_iter()
        .flatten()
        .collect();
    let inside_the_tree = |directory: &str| {
        !directory.is_empty()
            && roots
                .iter()
                .any(|root| std::path::Path::new(directory).starts_with(root))
    };
    // Where each unit runs is read from the file the manager keeps for it, and not asked of the
    // manager: `systemctl show` of many units has the manager build every property of each of them,
    // which is about four milliseconds of its one thread for each unit it holds (a call over 130
    // units took 0.65 to 0.75 s of the machine's whole user manager). Asked at the end of every
    // test, of every unit every test on the machine has started and not yet ended, that keeps the
    // manager busy for half a second at each test's end, and a launch waits behind the questions.
    // A unit with no file is one a start of this host did not make, or one the manager collected
    // after the list was read; the manager is asked about that one unit alone (about ten
    // milliseconds), because a manager that keeps its files somewhere else than the runtime
    // directory would otherwise make every unit read as one of no file, and the teardown would pass
    // with the tree's units running. A file that cannot be read says nothing about the unit, which
    // is counted as not established.
    let transient = runtime.join("systemd/transient");
    for unit in listed
        .lines()
        .filter_map(|line| line.split_whitespace().next())
    {
        match std::fs::read_to_string(transient.join(unit)) {
            Ok(file) => {
                // A unit file writes a `%` twice, since a single one starts a specifier.
                let directory = file
                    .lines()
                    .find_map(|line| line.strip_prefix("WorkingDirectory="))
                    .map(|value| value.replace("%%", "%"));
                if !directory.as_deref().is_some_and(inside_the_tree) {
                    continue;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // Late answers are waited for and a failed one is asked again, so that a slow manager
                // does not make the teardown blame a unit that was collected after the list was
                // read. All of these questions share the time left of one allowance, and none is
                // asked, or given more than what is left, after it has gone: a manager that answers
                // none of them costs the teardown no more than the allowance and the call that was
                // under way, and each unit not asked about is counted as not established.
                match asked_until(asking_until, |bound| {
                    run_bounded_output_within(
                        manager().args(["show", "--property=WorkingDirectory", "--value", unit]),
                        bound,
                    )
                }) {
                    Ok(directory) if !inside_the_tree(directory.trim()) => continue,
                    Ok(_) => left.push(format!(
                        "the systemd unit {unit} runs in this tree and has no file in {}, where \
                         this teardown reads where a unit runs from",
                        transient.display()
                    )),
                    Err(error) => {
                        left.push(format!(
                            "where the systemd unit {unit} runs could not be asked: {error}"
                        ));
                        continue;
                    }
                }
            }
            Err(error) => {
                left.push(format!(
                    "where the systemd unit {unit} runs could not be read: {error}"
                ));
                continue;
            }
        }
        // Stopping the unit ends the process in it, which the manager does as its parent, and a
        // unit that failed is kept listed until it is reset.
        let stopped = run_bounded(manager().args(["stop", unit]));
        let reset = run_bounded(manager().args(["reset-failed", unit]));
        match unit_gone(&manager, unit, give_up_after) {
            Ok(true) => {}
            Ok(false) => left.push(format!(
                "the systemd unit {unit} is still loaded after it was stopped ({stopped:?}) and \
                 reset ({reset:?})"
            )),
            Err(error) => left.push(error),
        }
    }
    left
}

/// Whether the user manager `manager` asks no longer has `unit`, given `give_up_after` to collect it,
/// or why that could not be established.
///
/// A question that starts just before the time is up is still given [`TOOL_BOUND`], and an answer
/// that the unit is not there counts whenever it comes.
#[cfg(target_os = "linux")]
fn unit_gone(
    manager: &dyn Fn() -> Command,
    unit: &str,
    give_up_after: Duration,
) -> Result<bool, String> {
    let deadline = Instant::now() + give_up_after;
    loop {
        let state = asked_again_until_answered(
            deadline.saturating_duration_since(Instant::now()),
            |bound| {
                run_bounded_output_within(
                    manager().args(["show", "--property=LoadState", "--value", unit]),
                    bound,
                )
            },
        )?;
        if state.trim() == "not-found" {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Only launchd and systemd keep a job of this kind, so elsewhere there is nothing to remove.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn remove_jobs(_tree: &TempHost) -> Vec<String> {
    Vec::new()
}

/// Whether launchd has `target` loaded: yes, no, or why that could not be established. launchd
/// answers 113 for a job a domain does not have, and 112 for a domain that is not there, such as
/// the graphical domain of a user who is not logged in, which has nothing loaded in it.
#[cfg(target_os = "macos")]
fn loaded(target: &str) -> Result<bool, String> {
    const NO_SUCH_DOMAIN: i32 = 112;
    const NOT_LOADED: i32 = 113;
    let status = run_bounded(&mut kr_ipc::testing::account_launchd::command(&[
        "print", target,
    ]))?;
    match status.code() {
        Some(0) => Ok(true),
        Some(NO_SUCH_DOMAIN | NOT_LOADED) => Ok(false),
        _ => Err(format!(
            "launchctl could not say whether {target} is loaded: {status}"
        )),
    }
}
