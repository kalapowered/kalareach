//! Starting a worker through the platform's own service manager.
//!
//! A worker's lifetime must not belong to the control daemon. If it did, restarting the daemon
//! would close every session, which is the one thing section 2 forbids outright. So the daemon
//! asks the platform to start the worker and then lets go of it:
//!
//! | Platform | How the worker is started | Where its identity comes from |
//! | --- | --- | --- |
//! | macOS | a per-session launchd job, bootstrapped into the domain the profile names and started once with `launchctl kickstart -p`; or nothing, where launchd confirmed no domain | the kickstart output's process identifier, then `proc_pidinfo` |
//! | Linux with systemd | a transient user *service*, `systemd-run --user --unit=... --collect -p Type=exec -p Restart=no` | `systemctl --user show -p MainPID`, then `/proc/<pid>/stat` |
//! | Linux without systemd and other Unix | a detached launch: a worker leads a session of its own, a plain service a process group of its own, and each is reparented when the daemon exits | the spawned child's identifier, then `/proc` or `proc_pidinfo` |
//! | Windows | a process the environment's scheduled task's starter creates, in the user's logon session and outside every job this daemon runs in ([`windows`]) | the identity the starter read from the handle that created it |
//!
//! On a Mac a shipped build never starts a worker or the plugin runtime as an ordinary child of the
//! daemon, because a child keeps the daemon's launch context whatever environment it is given. When
//! the daemon starts it asks launchd about this user's graphical domain and background domain at
//! once, reading each answer by the exit code of `launchctl print` alone. Where either is there,
//! the supervisor is launchd, and each launch is a bootstrap into the domain it names: that
//! bootstrap is the question, so a login that appeared since the daemon started is used at once,
//! and one that has gone is a failed bootstrap and not a start somewhere else. Where neither is
//! confirmed, because both are absent or an answer is missing, `NoLaunchdDomain` is the
//! supervisor: it starts nothing, the doctor's `supervisor` check fails, and it names `kr host
//! restart`, since the daemon chooses once. The one detached start left on a Mac is the held
//! `testing` build's, which no shipped build compiles.
//!
//! On Windows the daemon creates nothing itself. It hands each launch to the starter of the
//! environment's scheduled task, which creates the process in the user's logon session, so the
//! process is in none of the daemon's jobs however they are nested, ends with the user's sign-out,
//! and has the user's own environment as the Task Scheduler builds it, plus the launch's own
//! variables, rather than the daemon's. A host whose environment has no such task starts nothing,
//! says which step registers it, and reports it in the daemon's doctor check ([`Readiness`]).
//!
//! `kickstart -p` and not `-k`: the second would restart a job that is already running, which for
//! a session worker would mean killing a live shell to start another one.
//!
//! What a process says on its standard error is kept on every Unix path: a launchd job and a
//! detached process write it to the job's diagnostics file in the owner-only jobs directory, and a
//! transient unit's goes to the user's journal.
//!
//! launchd keeps a job loaded after its process has exited, until something removes it. So a
//! worker's job is removed once the worker has ended, by [`retire_worker_job`]: when a closure is
//! recorded and the kernel then says the worker's process has gone, and, for every worker job this
//! environment still has defined, when the daemon starts. The plugin runtime's job is looked at
//! again when the launcher retires it and at the next launch of the plugin runtime; the daemon's
//! start does not sweep it. Both domains are looked at, and the answer is exact about what is left:
//! after `Gone` there is no job in either domain and no definition where a definition existed; a
//! job with no definition here is not one this host loaded, and reads `Gone` without a look. After
//! `Unsettled` the cleanup may be partly done: a job removed from one domain stays removed, and
//! the definition stays so that the next look finds what is left. A job whose process is still
//! running is never removed, because removing it would end that process. The other supervisors
//! leave no job of this kind behind: a systemd transient service is started with `--collect`, so
//! the manager drops it once its process has ended, whether that process succeeded or failed, and
//! the fallback supervisor defines no job at all.
//!
//! The identity the launcher reports is recorded against the reservation before the worker
//! connects, and the rendezvous compares it with the connecting peer. That is what stops another
//! process from claiming a reservation it was not started for.
//!
//! The profile decides the login context, not only the environment. A desktop-bound worker is
//! started in the graphical login session, and a headless one is started outside it: on macOS in
//! the background domain rather than the graphical one, and refused where launchd confirmed no
//! domain. On Windows a headless worker is in the same logon session, on a desktop of its own, made
//! on that logon's window station for processes that show nothing, rather than on the interactive
//! desktop. The fallback supervisor, on Linux without systemd and other Unix, has no domains to
//! choose between, so a worker it starts is in whatever login context this daemon is in, and a
//! headless worker there has the environment stripped rather than a login context of its own.
//!
//! # Services that are not workers
//!
//! A session worker is not the only thing whose lifetime must not belong to the daemon. The plugin
//! runtime is another: a component fault must not reach a session, and a daemon restart must not
//! invalidate every rich binding on the host. So the platform paths above are expressed over
//! [`ServiceLaunch`], which is a label, a program, an argument vector and somewhere to write a job
//! definition, and a worker launch is one of those with a worker's arguments in it. Everything a
//! worker gets from being its own job, a service gets the same way. A service that belongs to no
//! login session is started in the graphical domain and loads under no session type of its own;
//! only a worker names one, because only a worker has a profile.
//!
//! On macOS a service asks launchd at each launch, not once at daemon start: the graphical domain
//! when it answered, with no session type; otherwise the background domain, with `Background`
//! written into its definition, which launchd requires of a job loaded there; otherwise it is not
//! started.

use std::path::{Path, PathBuf};

use kr_protocol::identity::{ProcessStartIdentity, WorkerProfile};
use kr_protocol::worker::ReservationId;

use kr_shell_integration::host::terminal::{self, Selection, TerminalUnavailable};

use crate::error::{ControllerError, Result};

#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
pub(crate) mod domains;
pub mod windows;

#[cfg(target_os = "macos")]
pub use domains::{
    NO_DOMAIN_ABSENT, NO_DOMAIN_DESCRIPTION, NO_DOMAIN_REMEDY, NO_DOMAIN_UNANSWERED,
    NoLaunchdDomain,
};

/// What a worker needs to be told through its job definition.
///
/// Every field here is non-secret. The shell, the creator's environment and the controller's
/// public key travel over the rendezvous channel instead, after the worker has proved itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerLaunch {
    /// The reservation the worker was started for.
    pub reservation_id: ReservationId,
    /// The session the reservation allocated.
    pub session_id: kr_protocol::ids::SessionId,
    /// The environment the session belongs to.
    pub environment_id: kr_protocol::ids::EnvironmentId,
    /// The local alias, which also names the worker's endpoint.
    pub display_number: kr_protocol::session::DisplayNumber,
    /// The worker executable.
    pub program: PathBuf,
    /// The controller's owner-only rendezvous socket.
    pub rendezvous: PathBuf,
    /// The per-user runtime directory.
    pub runtime_directory: PathBuf,
    /// The per-user state directory.
    pub state_directory: PathBuf,
    /// Where a generated job definition is written.
    pub jobs_directory: PathBuf,
    /// The directory the worker process runs in.
    ///
    /// Set explicitly on every platform. A worker started through a service manager would
    /// otherwise run in whatever directory that manager happens to be in, and one started by this
    /// daemon directly would run in the daemon's, which is the directory of whoever started the
    /// daemon. Neither is a directory the worker has any claim on, and either can be a volume the
    /// person at the machine expects to be able to unmount.
    pub working_directory: PathBuf,
    /// The selected desktop's own environment, for a platform that does not place a job in a
    /// login session by itself.
    ///
    /// Empty for a headless worker, and empty on the platforms whose service manager puts a
    /// per-user job in the login session that started it. On Linux it carries the graphical
    /// session's display, compositor socket, display authority and message bus, because a user
    /// service manager started at boot has none of them and a worker that inherited nothing would
    /// fail at the first desktop tool it ran.
    pub desktop_environment: Vec<(String, String)>,
    /// How long the worker's execution context lasts.
    ///
    /// It decides which login context the worker is started in, which is a different thing from
    /// which variables it is given: a headless worker that was started inside the graphical login
    /// would have that login's access whatever its environment said.
    pub profile: WorkerProfile,
}

impl WorkerLaunch {
    /// Returns the argument vector the worker is started with.
    ///
    /// Nothing here is a secret, and nothing is assembled by interpolating text into a command
    /// line: the vector is passed as a vector.
    #[must_use]
    pub fn arguments(&self) -> Vec<String> {
        vec![
            "--reservation".to_owned(),
            self.reservation_id.to_string(),
            "--session".to_owned(),
            self.session_id.to_string(),
            "--environment".to_owned(),
            self.environment_id.to_string(),
            "--display".to_owned(),
            self.display_number.to_string(),
            "--rendezvous".to_owned(),
            self.rendezvous.display().to_string(),
            "--runtime-dir".to_owned(),
            self.runtime_directory.display().to_string(),
            "--state-dir".to_owned(),
            self.state_directory.display().to_string(),
        ]
    }

    /// Returns the job label a per-session service uses.
    #[must_use]
    pub fn label(&self) -> String {
        worker_label(self.reservation_id)
    }

    /// Returns this launch as the job description a supervisor starts.
    #[must_use]
    pub fn service(&self) -> ServiceLaunch {
        ServiceLaunch {
            label: self.label(),
            program: self.program.clone(),
            arguments: self.arguments(),
            jobs_directory: self.jobs_directory.clone(),
            working_directory: self.working_directory.clone(),
        }
    }
}

/// What any service needs to be told through its job definition.
///
/// A label to find the job by, a program, the argument vector it is started with, and somewhere to
/// write a generated job definition. Nothing here is a secret: a process that has to prove who it
/// is generates its own key and presents a signature, rather than being handed one through a job
/// definition that the platform may log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceLaunch {
    /// The job label.
    pub label: String,
    /// The executable.
    pub program: PathBuf,
    /// The arguments, passed as a vector rather than interpolated into a command line.
    pub arguments: Vec<String>,
    /// Where a generated job definition is written.
    pub jobs_directory: PathBuf,
    /// The directory the process runs in.
    ///
    /// Set explicitly on every platform, for every service and not only for workers: a process
    /// started through a service manager would otherwise run in whatever directory that manager
    /// happens to be in, and one started by this daemon directly would run in the daemon's, which
    /// is the directory of whoever started the daemon. Neither is a directory the process has any
    /// claim on, and either can be a volume the person at the machine expects to be able to
    /// unmount.
    pub working_directory: PathBuf,
}

/// Returns the job label the worker started for `reservation_id` runs under.
#[must_use]
pub fn worker_label(reservation_id: ReservationId) -> String {
    format!("kr-worker-{reservation_id}")
}

/// Where the definition of the job labelled `label` is written.
fn job_definition(jobs_directory: &Path, label: &str) -> PathBuf {
    jobs_directory.join(format!("{label}.plist"))
}

/// Where the process of the job labelled `label` writes its standard error.
///
/// A process that fails before it has a connection, or refuses something it can say nowhere else,
/// has no other place to say why: it has no terminal, and no journal yet. This file is that place,
/// in the owner-only jobs directory, and it stays after the job has gone so a person can read it.
#[cfg(unix)]
fn job_diagnostics(jobs_directory: &Path, label: &str) -> PathBuf {
    jobs_directory.join(format!("{label}.diagnostics"))
}

/// What removing an ended worker's job found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobRetirement {
    /// Nothing of the job is left: the service manager no longer has it, and its definition has
    /// gone with it. A job this environment never defined, or never loaded, ends here too.
    Gone,
    /// The job's process is still running, so the job was left exactly as it was.
    StillRunning,
    /// What the service manager holds could not be established, or the removal did not take. The
    /// cleanup may be partly done: a job already removed from one domain stays removed, and the
    /// definition is kept, so the next look finds whatever is left.
    Unsettled(String),
}

/// Returns the reservation of every worker job this environment has a definition for.
///
/// A definition is written before its job is loaded and removed only once the job has gone, so
/// this is every worker job this environment may still have loaded. A file whose name is not a
/// worker job definition, spelt exactly as this host writes one, is not listed: this host does not
/// remove what it did not write.
#[must_use]
pub fn defined_worker_jobs(jobs_directory: &Path) -> Vec<ReservationId> {
    let Ok(entries) = std::fs::read_dir(jobs_directory) else {
        return Vec::new();
    };
    let mut defined: Vec<ReservationId> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let label = name.to_str()?.strip_suffix(".plist")?;
            let reservation_id: ReservationId = label.strip_prefix("kr-worker-")?.parse().ok()?;
            (worker_label(reservation_id) == label).then_some(reservation_id)
        })
        .collect();
    defined.sort();
    defined
}

/// Whether this environment has a definition for the job of the worker started for
/// `reservation_id`.
#[must_use]
pub fn defines_worker_job(jobs_directory: &Path, reservation_id: ReservationId) -> bool {
    std::fs::symlink_metadata(job_definition(
        jobs_directory,
        &worker_label(reservation_id),
    ))
    .is_ok()
}

/// Removes what the service manager keeps of a worker's job, once that job's process has ended.
///
/// [`retire_service_job`] for the job of the worker started for `reservation_id`.
#[must_use]
pub fn retire_worker_job(jobs_directory: &Path, reservation_id: ReservationId) -> JobRetirement {
    retire_service_job(jobs_directory, &worker_label(reservation_id))
}

/// Removes what the service manager keeps of one service's job, once that job's process has ended.
///
/// launchd keeps a job loaded after its process exits until something removes it, so without
/// this every session, and every plugin host, would leave one behind for as long as the machine
/// runs. A job whose process is still running is left exactly as it is: removing it would end that
/// process, and a service is ended by its own closure, never by taking its job away. Only a job this
/// environment defined is looked at, under a label this host gives one, and only the job itself and
/// its definition are removed; the diagnostics the job wrote stay where a person can read them.
///
/// The labels this host gives a job are a worker's, `kr-worker-<reservation>`, and a plugin
/// host's, `kr-plugin-host-<reservation>`, each spelt exactly as this host spells it. Any other
/// label is refused rather than looked at, so a file somebody else put in the jobs directory never
/// has a job of that name taken away.
///
/// Only launchd keeps a job of this kind, so on every other platform there is nothing to remove.
#[must_use]
pub fn retire_service_job(jobs_directory: &Path, label: &str) -> JobRetirement {
    if !is_service_label(label) {
        return JobRetirement::Unsettled(format!(
            "{label} is not a label this host gives a job, so it is left alone"
        ));
    }
    #[cfg(target_os = "macos")]
    {
        LaunchdSupervisor::retire(jobs_directory, label)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = jobs_directory;
        JobRetirement::Gone
    }
}

/// The start of each label this host gives a job, before the reservation it was started for.
const SERVICE_LABEL_PREFIXES: [&str; 2] = ["kr-worker-", "kr-plugin-host-"];

/// Whether `label` is one this host gives a job, spelt exactly as this host spells it.
fn is_service_label(label: &str) -> bool {
    SERVICE_LABEL_PREFIXES.iter().any(|prefix| {
        label
            .strip_prefix(prefix)
            .and_then(|reservation| reservation.parse::<ReservationId>().ok())
            .is_some_and(|reservation_id| format!("{prefix}{reservation_id}") == label)
    })
}

/// What asking the platform to start a worker produced.
///
/// The difference between the last two matters more than it looks. "Nothing started" releases the
/// reservation's slot and resolves it for good. "Something may be running" does neither: the host
/// has no evidence that a process is not out there holding a session, so the reservation keeps its
/// slot until something settles the question. Collapsing the two would let a failure that happened
/// *after* a successful spawn free a slot the spawn still occupies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchOutcome {
    /// The worker started and the kernel described it.
    Started(ProcessStartIdentity),
    /// Nothing was started.
    NotStarted {
        /// What went wrong.
        detail: String,
    },
    /// A process may be running, and this host cannot say whether it is.
    Uncertain {
        /// What went wrong.
        detail: String,
        /// The process identifier the launcher reported, when it reported one.
        pid: Option<u32>,
    },
}

impl LaunchOutcome {
    /// Renders the outcome as the failure a caller is given.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn failure(&self) -> Option<ControllerError> {
        match self {
            Self::Started(_) => None,
            Self::NotStarted { detail } | Self::Uncertain { detail, .. } => {
                Some(ControllerError::supervision(detail.clone()))
            }
        }
    }
}

/// Whether a supervisor can start anything now.
///
/// Both texts are written in this source: they reach a diagnostic check, and text a platform
/// reported would be sending that text out of this host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Readiness {
    /// It can.
    Ready,
    /// It cannot, what was found and what a person does about it.
    Unavailable {
        /// What was found.
        found: &'static str,
        /// What to do about it.
        remedy: &'static str,
    },
}

/// How this host starts things whose lifetime must not belong to the daemon.
pub trait WorkerSupervisor: Send + Sync + std::fmt::Debug {
    /// Starts a worker and says what happened.
    fn start(&self, launch: &WorkerLaunch) -> LaunchOutcome;

    /// Names this supervisor for diagnostics.
    ///
    /// Words written in this source. The name reaches a diagnostic check and a paired device's
    /// answer about what a logout does here, so a supervisor that composed it from something the
    /// platform reported would be sending that text out of this host.
    fn describe(&self) -> &'static str;

    /// Says whether this supervisor can start a worker now.
    ///
    /// A supervisor that depends on something a person sets up, as the Windows one depends on the
    /// environment's scheduled task, says so here, so that a daemon that cannot start a worker is
    /// not reported as one that can. It may ask the platform, so a caller does not hold a thread
    /// the daemon's other tasks run on while it waits (`blocking_start`). The default is ready.
    fn readiness(&self) -> Readiness {
        Readiness::Ready
    }

    /// Starts a service that is not a worker, and says what happened.
    ///
    /// The plugin runtime is the first of these: a component fault must not reach a session, and a
    /// daemon restart must not invalidate every rich binding on the host, so it is its own job for
    /// the same reasons a worker is.
    ///
    /// The default refuses by name. A supervisor that can start a worker can start a service, and
    /// the three platform supervisors below do; one that cannot says so rather than pretending to
    /// have started something.
    fn start_service(&self, launch: &ServiceLaunch) -> LaunchOutcome {
        LaunchOutcome::NotStarted {
            detail: format!("{} does not start {}", self.describe(), launch.label),
        }
    }
}

/// Runs `start`, a call to a supervisor that blocks on the platform's service manager, without
/// holding a thread the daemon's other tasks run on.
///
/// A service manager can take seconds to answer, and on a machine busy starting processes
/// longer. The runtime hands the thread's other tasks to its peers while this one waits, so a
/// launch in step does not stop a request, a timer or a worker's rendezvous from being served. A
/// current-thread runtime, which no daemon here is, has no peer to hand them to and starts where
/// it stands.
pub(crate) fn blocking_start<T>(start: impl FnOnce() -> T) -> T {
    if tokio::runtime::Handle::try_current()
        .is_ok_and(|handle| handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
    {
        tokio::task::block_in_place(start)
    } else {
        start()
    }
}

/// Chooses the supervisor this host can actually use.
///
/// The choice is made by asking the platform, not by assuming it: a Linux host without systemd has
/// no user manager to ask, and a macOS host is asked about both of this user's launchd domains at
/// once. launchd is the supervisor where either answered that it is there; where neither did, the
/// supervisor is `NoLaunchdDomain`, which starts nothing and says so. A Mac never gets a detached
/// process from this function in a shipped build.
///
/// Windows has no choice to make: every worker and every service is created by the starter of the
/// environment's scheduled task, so that none is ever in a job this daemon runs in. That supervisor
/// is built for one environment and for the program its task runs, `daemon`: this installation's
/// `kr-controller`, which is also what a test passes for the `kr-controller` it built. Neither
/// argument is read elsewhere.
///
/// A build with the `testing` feature on macOS chooses the detached process, before it reads
/// anything of launchd, when the run did not ask for the account's own launchd, and whenever the run
/// is held to a stand-in service manager, whether it asked or not. That is the test exception: no
/// shipped build has the feature, and no other macOS path returns a detached process.
#[must_use]
pub fn detect(
    environment: &kr_ipc::paths::EnvironmentPaths,
    daemon: &Path,
) -> Box<dyn WorkerSupervisor> {
    #[cfg(all(feature = "testing", target_os = "macos"))]
    {
        if !kr_ipc::testing::account_launchd::asked() || kr_ipc::testing::manager_stand_in::held() {
            return fallback(environment, daemon);
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (environment, daemon);
        macos_supervisor(LAUNCHCTL)
    }
    #[cfg(target_os = "linux")]
    {
        if SystemdSupervisor::available() {
            return Box::new(SystemdSupervisor::new());
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        fallback(environment, daemon)
    }
}

/// The macOS supervisor for what the program `launchctl` says of this user's two domains: launchd,
/// or the supervisor that refuses every launch. A case names a program of its own, which stands in
/// for `launchctl`.
#[cfg(target_os = "macos")]
fn macos_supervisor(launchctl: &str) -> Box<dyn WorkerSupervisor> {
    let (gui, user) = domains::ask_both(launchctl);
    match domains::macos_choice(gui, user) {
        domains::Choice::Launchd => Box::new(LaunchdSupervisor::new()),
        domains::Choice::NoDomain(found) => Box::new(NoLaunchdDomain::new(found)),
    }
}

/// What a daemon that found no service manager of its own to use falls back to: a detached
/// process. On macOS only a build with the `testing` feature has it.
#[cfg(any(
    all(unix, not(target_os = "macos")),
    all(target_os = "macos", feature = "testing")
))]
fn fallback(
    _environment: &kr_ipc::paths::EnvironmentPaths,
    _daemon: &Path,
) -> Box<dyn WorkerSupervisor> {
    Box::new(DetachedSupervisor::new())
}

/// The environment's scheduled task, whose starter creates every process.
#[cfg(windows)]
fn fallback(
    environment: &kr_ipc::paths::EnvironmentPaths,
    daemon: &Path,
) -> Box<dyn WorkerSupervisor> {
    match windows::TaskSupervisor::new(environment.clone(), daemon) {
        Ok(supervisor) => Box::new(supervisor),
        Err(error) => Box::new(NoAccount(format!(
            "this account's security identifier could not be read: {error}"
        ))),
    }
}

/// The Windows supervisor of a daemon whose account cannot be read: it starts nothing, and says why
/// when it is asked to.
#[cfg(windows)]
#[derive(Debug)]
struct NoAccount(String);

#[cfg(windows)]
impl WorkerSupervisor for NoAccount {
    fn start(&self, _launch: &WorkerLaunch) -> LaunchOutcome {
        LaunchOutcome::NotStarted {
            detail: self.0.clone(),
        }
    }

    fn start_service(&self, _launch: &ServiceLaunch) -> LaunchOutcome {
        LaunchOutcome::NotStarted {
            detail: self.0.clone(),
        }
    }

    fn describe(&self) -> &'static str {
        "nothing: the account this daemon runs as could not be read, so it starts no worker"
    }

    fn readiness(&self) -> Readiness {
        Readiness::Unavailable {
            found: "the account this daemon runs as could not be read, so no worker can be started",
            remedy: "Stop this daemon and start it again from a session of the account that owns \
                     this environment.",
        }
    }
}

/// The macOS supervisor: a per-session launchd job, in the user's graphical domain or in the
/// background domain, whichever the profile of the launch names.
#[cfg(target_os = "macos")]
#[derive(Debug, Default)]
pub struct LaunchdSupervisor;

/// The program every launchd question and command is put through.
#[cfg(target_os = "macos")]
const LAUNCHCTL: &str = "/bin/launchctl";

#[cfg(target_os = "macos")]
impl LaunchdSupervisor {
    /// Builds the supervisor.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Returns true when launchd answered that this user's graphical domain is there.
    ///
    /// Asked within `SERVICE_MANAGER_BOUND`: a launchd that does not answer has not confirmed the
    /// domain.
    #[must_use]
    pub fn available() -> bool {
        domains::ask(
            LAUNCHCTL,
            &domains::Domain::Graphical.target(kr_ipc::paths::current_uid()),
        ) == domains::DomainAnswer::Present
    }

    /// Starts a service that is not a worker in `home`, which a question put for this launch chose.
    ///
    /// The graphical domain is the user's Aqua login session: a job in it goes away with the login.
    /// The background domain is the same user without it.
    fn start_service_in(&self, home: domains::Home, launch: &ServiceLaunch) -> LaunchOutcome {
        self.start_job(launch, home, None)
    }

    /// Writes one job definition, for the session type its launch belongs to.
    ///
    /// A service that is not a worker names no type where it is loaded into the graphical domain,
    /// which belongs to no session of its own, and names `Background` where it is loaded into the
    /// background domain, which launchd refuses a job without.
    fn write_job(launch: &ServiceLaunch, session_type: Option<&str>) -> Result<PathBuf> {
        let label = launch.label.clone();
        let path = job_definition(&launch.jobs_directory, &label);
        let mut arguments = String::new();
        arguments.push_str(&plist_string(&launch.program.display().to_string()));
        for argument in launch.arguments.clone() {
            arguments.push_str(&plist_string(&argument));
        }
        let document = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
             \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <plist version=\"1.0\">\n<dict>\n\
             <key>Label</key>{label_value}\
             <key>ProgramArguments</key><array>{arguments}</array>\n\
             <key>RunAtLoad</key><false/>\n\
             <key>KeepAlive</key><false/>\n\
             <key>ProcessType</key>{process_type}\
             <key>WorkingDirectory</key>{working_directory}\
             {session_type}\
             <key>StandardErrorPath</key>{diagnostics}\
             </dict>\n</plist>\n",
            label_value = plist_string(&label),
            arguments = arguments,
            process_type = plist_string("Interactive"),
            working_directory = plist_string(&launch.working_directory.display().to_string()),
            session_type = session_type.map_or_else(String::new, |session_type| format!(
                "<key>LimitLoadToSessionType</key>{}",
                plist_string(session_type)
            )),
            diagnostics = plist_string(
                &job_diagnostics(&launch.jobs_directory, &label)
                    .display()
                    .to_string()
            ),
        );
        kr_ipc::paths::write_owner_only_file(&path, document.as_bytes())
            .map_err(ControllerError::Ipc)?;
        Ok(path)
    }
}

#[cfg(target_os = "macos")]
fn plist_string(value: &str) -> String {
    let escaped = value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!("<string>{escaped}</string>\n")
}

#[cfg(target_os = "macos")]
impl WorkerSupervisor for LaunchdSupervisor {
    fn start(&self, launch: &WorkerLaunch) -> LaunchOutcome {
        // The domain the profile names. A headless worker in the graphical domain would have that
        // login's access however little of its environment it was given.
        self.start_job(
            &launch.service(),
            domains::profile_home(launch.profile),
            Some(launch.profile),
        )
    }

    fn start_service(&self, launch: &ServiceLaunch) -> LaunchOutcome {
        // A service belongs to no profile, so launchd is asked at each launch which domain is
        // there, and the job goes to the graphical one first.
        domains::start_service_with(
            launch,
            || domains::ask_both(LAUNCHCTL),
            |home, launch| self.start_service_in(home, launch),
        )
    }

    fn describe(&self) -> &'static str {
        "launchd, one bootstrapped job per session: the user's graphical domain for a \
         desktop-bound session and the background domain for a headless one"
    }
}

#[cfg(target_os = "macos")]
impl LaunchdSupervisor {
    /// Bootstraps one job into the domain of `home` and starts it.
    ///
    /// `profile` is the worker's, and none for a service, which has no advice to be given about a
    /// session.
    fn start_job(
        &self,
        launch: &ServiceLaunch,
        home: domains::Home,
        profile: Option<WorkerProfile>,
    ) -> LaunchOutcome {
        let label = launch.label.clone();
        let domain = home.domain.target(kr_ipc::paths::current_uid());
        let domain = domain.as_str();
        // Writing the job definition and loading it start nothing: `RunAtLoad` is false, so until
        // the kickstart there is no process to be uncertain about.
        let job = match Self::write_job(launch, home.session_type) {
            Ok(job) => job,
            Err(error) => {
                return LaunchOutcome::NotStarted {
                    detail: error.to_string(),
                };
            }
        };
        // Loading the job starts nothing: `RunAtLoad` is false. A bootstrap that fails therefore
        // leaves nothing running, however it failed.
        if let Err(error) = run(
            LAUNCHCTL,
            &["bootstrap", domain, &job.display().to_string()],
        ) {
            return LaunchOutcome::NotStarted {
                detail: domains::bootstrap_failure(&error.detail(), home.domain, profile),
            };
        }
        // `-p` starts a job that is not running and prints the process identifier. `-k` would kill
        // a running job first, which for a session worker means killing a live shell.
        //
        // From here the answer can only be uncertain: a kickstart that fails part way through may
        // still have started the job.
        let output = match run(
            LAUNCHCTL,
            &["kickstart", "-p", &format!("{domain}/{label}")],
        ) {
            Ok(output) => output,
            Err(error) => {
                return LaunchOutcome::Uncertain {
                    detail: error.detail(),
                    pid: None,
                };
            }
        };
        let Some(pid) = parse_pid(&output) else {
            return LaunchOutcome::Uncertain {
                detail: format!(
                    "launchctl kickstart did not report a process identifier: {output}"
                ),
                pid: None,
            };
        };
        settle(pid)
    }

    /// Removes one job this environment defined, once its process has ended, from whichever of
    /// this user's two domains has it, and then its definition.
    ///
    /// What a removal said where it failed and the job went all the same is reported here, apart
    /// from the answer: the job is gone, and a launchctl that could not be ended or collected is
    /// still something a person reading this daemon's log should see.
    fn retire(jobs_directory: &Path, label: &str) -> JobRetirement {
        let uid = kr_ipc::paths::current_uid();
        let (retirement, said) = Self::retire_from(
            jobs_directory,
            label,
            &[format!("gui/{uid}"), format!("user/{uid}")],
        );
        for failure in said {
            eprintln!("kr-controller: {failure}");
        }
        retirement
    }

    /// Removes one job this environment defined, once its process has ended, from whichever of
    /// `domains` has it, and then its definition.
    ///
    /// Removing a job whose process has ended ends nothing, and nothing starts that job again
    /// between the look and the removal: it is neither run at load nor kept alive, and this host
    /// starts it once, before any of this. A job launchd describes as anything but not running is
    /// treated as running and left alone, so a description this build does not recognise costs a
    /// job left loaded rather than a process ended. A domain that does not exist, such as the
    /// graphical domain of a user who has logged out, has nothing loaded in it, and the next domain
    /// is looked at all the same.
    ///
    /// Returns the answer, and beside it what each removal said where it failed and the job was
    /// gone afterwards all the same: a removal that did not answer, or a launchctl that could not
    /// be ended or collected, is reported rather than dropped because the job went anyway.
    fn retire_from(
        jobs_directory: &Path,
        label: &str,
        domains: &[String],
    ) -> (JobRetirement, Vec<String>) {
        let definition = job_definition(jobs_directory, label);
        match std::fs::symlink_metadata(&definition) {
            Ok(_) => {}
            // Written before a job is loaded and removed only once it has gone, so a job with no
            // definition here is not one this environment has loaded.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return (JobRetirement::Gone, Vec::new());
            }
            Err(error) => {
                return (
                    JobRetirement::Unsettled(format!("{}: {error}", definition.display())),
                    Vec::new(),
                );
            }
        }
        let mut said = Vec::new();
        for domain in domains {
            let target = format!("{domain}/{label}");
            match job_state(&target) {
                JobState::NotLoaded => continue,
                JobState::Running => return (JobRetirement::StillRunning, said),
                JobState::Unknown(detail) => return (JobRetirement::Unsettled(detail), said),
                JobState::Ended => {}
            }
            // Whether the removal took is read back from launchd rather than from this command's
            // own answer: a job something else removed a moment earlier is gone all the same.
            let failure = removal_failure(&target, &launchctl_within(&["bootout", &target]));
            // Whatever the look after it says, what the removal itself said goes with the answer.
            let removal_said = failure.as_deref().map_or_else(String::new, |failure| {
                format!("; removing it said: {failure}")
            });
            match job_state(&target) {
                JobState::NotLoaded => {
                    said.extend(failure.map(|failure| {
                        format!("{target} is gone, and removing it said: {failure}")
                    }))
                }
                JobState::Unknown(detail) => {
                    return (
                        JobRetirement::Unsettled(format!("{detail}{removal_said}")),
                        said,
                    );
                }
                JobState::Running | JobState::Ended => {
                    return (
                        JobRetirement::Unsettled(format!(
                            "{target} is still loaded after it was removed{removal_said}"
                        )),
                        said,
                    );
                }
            }
        }
        let retirement = match std::fs::remove_file(&definition) {
            Ok(()) => JobRetirement::Gone,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => JobRetirement::Gone,
            Err(error) => JobRetirement::Unsettled(format!("{}: {error}", definition.display())),
        };
        (retirement, said)
    }
}

/// What removing a job said, where it said anything but that it removed it.
#[cfg(target_os = "macos")]
fn removal_failure(
    target: &str,
    removal: &std::result::Result<std::process::Output, String>,
) -> Option<String> {
    match removal {
        Ok(output) if output.status.success() => None,
        Ok(output) => Some(format!(
            "launchctl bootout {target} answered {:?}: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).trim()
        )),
        Err(detail) => Some(detail.clone()),
    }
}

/// What launchd says about one job.
#[cfg(target_os = "macos")]
#[derive(Debug)]
enum JobState {
    /// launchd does not have the job in that domain.
    NotLoaded,
    /// The job is loaded and its process is running, or launchd describes it some other way.
    Running,
    /// The job is loaded and has no process.
    Ended,
    /// launchd's answer could not be read.
    Unknown(String),
}

/// How long one command put to a service manager is given to answer: a question, a removal, a
/// load or a start.
#[cfg(any(target_os = "macos", target_os = "linux"))]
const SERVICE_MANAGER_BOUND: std::time::Duration = std::time::Duration::from_secs(10);

/// How long one command put to the Windows Task Scheduler is given before it is taken for hung.
///
/// The Task Scheduler answers slowly on a machine that is busy starting processes: with two dozen
/// tasks being registered, run and read at once on a busy host, its answers took from a fraction
/// of a second to ten seconds for a run, and to nearly fifty for the list of its tasks. A call put
/// to it is waited for, because a start that gave its question up early fails although the
/// Scheduler would have answered. The bound is only what ends a call that never will, and it is
/// well past the slowest answer measured.
#[cfg(windows)]
const TASK_SCHEDULER_BOUND: std::time::Duration = std::time::Duration::from_secs(120);

/// How long a command that did not answer is given to be collected once it has been ended.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
const COLLECT_BOUND: std::time::Duration = std::time::Duration::from_secs(5);

/// Runs `launchctl` within [`SERVICE_MANAGER_BOUND`], and returns its answer or why there was none.
#[cfg(target_os = "macos")]
fn launchctl_within(arguments: &[&str]) -> std::result::Result<std::process::Output, String> {
    command_within(LAUNCHCTL, arguments, SERVICE_MANAGER_BOUND).map_err(|failure| failure.detail())
}

/// Runs one service-manager command, gives it `bound` to answer, and returns its answer or why there
/// was none.
///
/// What it prints is read while it runs, so an answer of any size cannot stall it. It is this
/// process's own child: one that did not answer, could not be waited for, or whose output could not
/// be read is ended and given [`COLLECT_BOUND`] to be collected. The two are deadlines on the
/// command and on its collection; starting it and its readers, and taking in what a collected one
/// left in its pipes, come on top of them. A failure to end or collect it is part of what this
/// returns, and the readers of a command that was not collected are left to finish by themselves.
///
/// A command that could not be started at all is [`RunFailure::NotRun`]; every failure after it
/// started is [`RunFailure::Failed`], because it may have reached the service manager first.
///
/// A build with the `testing` feature does not start a command of a service-manager program, for any
/// verb, in a run that names a stand-in service manager or in a marked installation, and does not
/// start a `launchctl` command that changes the manager when the run did not ask for the account's
/// own launchd: that is a command that could not be started. This runner has no stand-in to give a
/// command, so a run that names one never reaches a manager through it.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn command_within(
    program: &str,
    arguments: &[&str],
    bound: std::time::Duration,
) -> std::result::Result<std::process::Output, RunFailure> {
    #[cfg(all(feature = "testing", unix))]
    {
        if let Some(refusal) = kr_ipc::testing::manager_stand_in::refusal_after(Path::new(program))
        {
            return Err(RunFailure::NotRun(format!("{program}: {refusal}")));
        }
    }
    #[cfg(feature = "testing")]
    {
        if let Some(refusal) = kr_ipc::testing::account_launchd::refusal_given(
            kr_ipc::testing::account_launchd::asked(),
            Path::new(program),
            arguments,
        ) {
            return Err(RunFailure::NotRun(format!("{program}: {refusal}")));
        }
    }
    let asked = format!("{program} {}", arguments.join(" "));
    let mut child = std::process::Command::new(program)
        .args(arguments)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|error| RunFailure::NotRun(format!("{program}: {error}")))?;
    let printed = match child.stdout.take().map(read_to_the_end_aside).transpose() {
        Ok(reader) => reader,
        Err(error) => {
            let detail = format!("{asked}: its answer could not be read: {error}");
            return Err(RunFailure::Failed(end_and_collect(&mut child, detail).0));
        }
    };
    let said = match child.stderr.take().map(read_to_the_end_aside).transpose() {
        Ok(reader) => reader,
        Err(error) => {
            let detail = format!("{asked}: what it said could not be read: {error}");
            return Err(RunFailure::Failed(end_and_collect(&mut child, detail).0));
        }
    };
    let deadline = std::time::Instant::now() + bound;
    let ended = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Ok(None) => {
                break Err(format!("{asked} did not answer within {bound:?}"));
            }
            Err(error) => {
                break Err(format!("{asked} could not be waited for: {error}"));
            }
        }
    };
    let (ended, collected) = match ended {
        Ok(status) => (Ok(status), true),
        Err(detail) => {
            let (detail, collected) = end_and_collect(&mut child, detail);
            (Err(RunFailure::Failed(detail)), collected)
        }
    };
    // A collected command has closed its pipes, so both readers have finished or are about to.
    let read = |reader: Option<std::thread::JoinHandle<Vec<u8>>>| {
        reader
            .filter(|_| collected)
            .and_then(|reader| reader.join().ok())
            .unwrap_or_default()
    };
    let (stdout, stderr) = (read(printed), read(said));
    ended.map(|status| std::process::Output {
        status,
        stdout,
        stderr,
    })
}

/// Ends a command this process started and has not collected, and collects it within
/// [`COLLECT_BOUND`]. Returns `detail` with whatever of that failed added to it, and whether the
/// command was collected.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn end_and_collect(child: &mut std::process::Child, mut detail: String) -> (String, bool) {
    if let Err(error) = child.kill() {
        detail.push_str(&format!("; ending it failed: {error}"));
    }
    let deadline = std::time::Instant::now() + COLLECT_BOUND;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return (detail, true),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Ok(None) => {
                detail.push_str(&format!(
                    "; it was still running {COLLECT_BOUND:?} after it was ended"
                ));
                return (detail, false);
            }
            Err(error) => {
                detail.push_str(&format!("; collecting it failed: {error}"));
                return (detail, false);
            }
        }
    }
}

/// Reads a pipe to its end on a thread of its own, or says why no thread could be made for it.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn read_to_the_end_aside(
    mut pipe: impl std::io::Read + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<Vec<u8>>> {
    std::thread::Builder::new()
        .name("service manager output".to_owned())
        .spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            bytes
        })
}

/// Asks launchd about one job, `<domain>/<label>`.
#[cfg(target_os = "macos")]
fn job_state(target: &str) -> JobState {
    match launchctl_within(&["print", target]) {
        Ok(output) => job_state_answered(
            target,
            output.status.code(),
            &String::from_utf8_lossy(&output.stdout),
            &String::from_utf8_lossy(&output.stderr),
        ),
        Err(detail) => JobState::Unknown(detail),
    }
}

/// Reads what `launchctl print <domain>/<label>` answered: its exit code, its description of the
/// job, and what it said when it would not describe one.
#[cfg(target_os = "macos")]
fn job_state_answered(target: &str, code: Option<i32>, printed: &str, said: &str) -> JobState {
    /// What `launchctl print` exits with for a domain that does not exist.
    const NO_SUCH_DOMAIN: i32 = 112;
    /// What `launchctl print` exits with for a job the domain does not have.
    const NOT_LOADED: i32 = 113;

    match code {
        Some(0) => job_state_described(printed),
        // A job cannot be loaded in a domain that is not there.
        Some(NO_SUCH_DOMAIN | NOT_LOADED) => JobState::NotLoaded,
        _ => JobState::Unknown(format!(
            "launchctl print {target} answered {code:?}: {}",
            said.trim()
        )),
    }
}

/// Reads whether a loaded job has a process from launchd's description of it.
///
/// The job's own state is at the first level of the description, one tab in. Sections nested
/// inside it carry states of their own, which say nothing about the job's process.
#[cfg(target_os = "macos")]
fn job_state_described(description: &str) -> JobState {
    let not_running = description
        .lines()
        .any(|line| line == "\tstate = not running");
    let has_process = description.lines().any(|line| line.starts_with("\tpid = "));
    if not_running && !has_process {
        JobState::Ended
    } else {
        JobState::Running
    }
}

/// The systemd supervisor: a transient user service per session.
#[cfg(target_os = "linux")]
#[derive(Debug, Default)]
pub struct SystemdSupervisor;

#[cfg(target_os = "linux")]
impl SystemdSupervisor {
    /// Builds the supervisor.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Returns true when this host has a user service manager to ask.
    ///
    /// Asked within `SERVICE_MANAGER_BOUND`: a manager that does not answer is not one this host
    /// can start a worker through either.
    #[must_use]
    pub fn available() -> bool {
        // A user manager that answers a property query is a user manager that exists. Running
        // `systemctl` successfully proves only that the binary is installed, which a host with no
        // user manager also has.
        command_within(
            "systemctl",
            &["--user", "show", "--property=Version", "--value"],
            SERVICE_MANAGER_BOUND,
        )
        .is_ok_and(|output| output.status.success())
    }
}

#[cfg(target_os = "linux")]
impl WorkerSupervisor for SystemdSupervisor {
    fn start(&self, launch: &WorkerLaunch) -> LaunchOutcome {
        // A worker's unit carries the selected desktop's own handles. Every other service this
        // manager starts carries none, because nothing else here belongs to a login session.
        self.start_unit(&launch.service(), &launch.desktop_environment)
    }

    fn start_service(&self, launch: &ServiceLaunch) -> LaunchOutcome {
        self.start_unit(launch, &[])
    }

    fn describe(&self) -> &'static str {
        "systemd, one transient user service per session"
    }
}

#[cfg(target_os = "linux")]
impl SystemdSupervisor {
    /// Starts one transient unit, with whatever login-session environment its launch carries.
    fn start_unit(&self, launch: &ServiceLaunch, desktop: &[(String, String)]) -> LaunchOutcome {
        let unit = launch.label.clone();
        // A transient *service*, not a scope: `MainPID` is defined for a service, so the launcher
        // has an identity to record. A scope would leave the controller guessing.
        // `--collect`, so the manager drops the unit once its process has ended however it ended.
        // Without it a unit whose process failed stays listed, failed, until somebody resets it,
        // and nothing here ever would.
        let mut arguments = vec![
            "--user".to_owned(),
            format!("--unit={unit}"),
            "--collect".to_owned(),
            "-p".to_owned(),
            "Type=exec".to_owned(),
            "-p".to_owned(),
            "Restart=no".to_owned(),
            "-p".to_owned(),
            format!("WorkingDirectory={}", launch.working_directory.display()),
            "--quiet".to_owned(),
        ];
        // A worker's unit is delegated to the worker: it makes a control group of its own below the
        // unit for the session's processes, and the manager leaves a group below a delegated unit
        // alone. A plugin host has no use for the right, and keeps the manager's whole say.
        if unit.starts_with("kr-worker-") {
            arguments.push("-p".to_owned());
            arguments.push("Delegate=yes".to_owned());
        }
        // The selected desktop's own handles, passed to the unit rather than left to whatever the
        // user manager happens to hold. A manager started at boot holds none of them. They are
        // options to the launcher, so they go before the program it is told to start.
        for (name, value) in desktop {
            arguments.push(format!("--setenv={name}={value}"));
        }
        // Every other handle a login session publishes is removed from what the unit inherits.
        // Setting the collected ones is not enough on its own: the user manager holds one
        // environment for the whole user, so a handle this host did not collect would reach the
        // worker from whichever login imported it, and a worker watching one desktop while its
        // tools reach another is what an execution context has to rule out. The two lists are
        // disjoint, which is what lets this stand although the manager applies it last.
        let cleared: Vec<&str> = crate::desktop::agent::session_variables()
            .into_iter()
            .filter(|name| !desktop.iter().any(|(set, _)| set == name))
            .collect();
        if !cleared.is_empty() {
            arguments.push(format!("--property=UnsetEnvironment={}", cleared.join(" ")));
        }
        arguments.push(launch.program.display().to_string());
        arguments.extend(launch.arguments.clone());
        let borrowed: Vec<&str> = arguments.iter().map(String::as_str).collect();
        match run("systemd-run", &borrowed) {
            Ok(_) => {}
            // The command never ran, so the manager was never asked.
            Err(RunFailure::NotRun(detail)) => return LaunchOutcome::NotStarted { detail },
            // The command ran and failed. It may have reached the manager before it did, so what
            // happened to the unit is not settled from here.
            Err(RunFailure::Failed(detail)) => {
                return LaunchOutcome::Uncertain { detail, pid: None };
            }
        }
        // The unit exists from here on, so anything that goes wrong afterwards leaves a process
        // that may be running.
        let output = match run(
            "systemctl",
            &["--user", "show", "-p", "MainPID", "--value", &unit],
        ) {
            Ok(output) => output,
            Err(error) => {
                return LaunchOutcome::Uncertain {
                    detail: error.detail(),
                    pid: None,
                };
            }
        };
        let Some(pid) = output.trim().parse::<u32>().ok().filter(|pid| *pid != 0) else {
            return LaunchOutcome::Uncertain {
                detail: format!("the transient service {unit} reported no main process"),
                pid: None,
            };
        };
        settle(pid)
    }
}

/// Kills everything in the transient service `label` started, through the user's service manager.
///
/// The unit's control group holds every process the worker started, including ones that left its
/// session; the manager ends them all, and the manager's own word that the unit is not loaded
/// (the unit was collected between the question and the call) is the outcome asked for. The
/// command is given `bound` to answer, and no more than [`SERVICE_MANAGER_BOUND`]; one that does
/// not answer is ended and given [`COLLECT_BOUND`] to be collected, which is on top of it. A
/// caller with a deadline of its own runs this on a thread it does not wait for past it.
///
/// Returns whether the kill was delivered: false when the manager has no such unit any more.
///
/// # Errors
///
/// Returns why the manager could not be asked or refused.
#[cfg(target_os = "linux")]
pub(crate) fn kill_unit(
    label: &str,
    bound: std::time::Duration,
) -> std::result::Result<bool, String> {
    let unit = format!("{label}.service");
    match command_within(
        "systemctl",
        &["--user", "kill", "--signal=SIGKILL", &unit],
        bound.min(SERVICE_MANAGER_BOUND),
    ) {
        Ok(output) if output.status.success() => Ok(true),
        Ok(output) if String::from_utf8_lossy(&output.stderr).contains("not loaded") => Ok(false),
        Ok(output) => Err(format!(
            "systemctl --user kill {unit}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )),
        Err(failure) => Err(failure.detail()),
    }
}

/// The service this host started that a process is in, when it is in one: the label of its
/// transient unit and the reservation it was started for.
///
/// Read from the process's control group, which names the service the manager runs it in, or the
/// group a worker made below its service for its session, or one below that. A process in any other
/// control group, or on a platform without them, is in none.
#[cfg(target_os = "linux")]
#[must_use]
pub fn host_started_service_of(pid: u32) -> Option<HostStartedService> {
    let in_group = kr_ipc::identity::control_group_of(pid)?;
    let path = kr_worker::session_group::service_of(&in_group).to_owned();
    let leaf = path.rsplit('/').next()?;
    let label = leaf.strip_suffix(".service")?;
    SERVICE_LABEL_PREFIXES.iter().find_map(|prefix| {
        let reservation_id: ReservationId = label.strip_prefix(prefix)?.parse().ok()?;
        (format!("{prefix}{reservation_id}") == label).then(|| HostStartedService {
            unit: leaf.to_owned(),
            path: path.clone(),
            worker: *prefix == SERVICE_LABEL_PREFIXES[0],
            reservation_id,
        })
    })
}

/// A transient service this host started, and where it runs.
#[cfg(target_os = "linux")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostStartedService {
    /// The unit's name, `<label>.service`.
    pub unit: String,
    /// Its control group's path in the unified hierarchy.
    pub path: String,
    /// Whether it is a session's worker, and not a plugin host.
    pub worker: bool,
    /// The reservation it was started for.
    pub reservation_id: ReservationId,
}

/// Moves this process, a control daemon a command started with `--own-session`, out of the service
/// of a session when it was started inside one, so that the end of that service does not end it.
///
/// A command run by a session's shell starts its daemon as a child of the shell, which puts the
/// daemon in the session's transient service: `setsid` changes the session and the process group
/// and not the control group, and the manager's end of the service ends every process in it. The
/// platform's way out is a transient scope of the daemon's own, which installs nothing, keeps
/// nothing and takes no privilege (section 7 names a transient user unit or scope). It is taken only
/// when the daemon's control group is a service this host started and the user manager answers
/// about that very unit; anywhere else this does nothing and the daemon starts where it is.
///
/// The process replaces itself by `systemd-run --user --scope`, which makes the scope for its own
/// process and then runs the daemon in that same process: the number, the parent, the session, the
/// working directory and the first three descriptors stay what they were, so the command that
/// started the daemon still holds the right child. The daemon has taken no release hold yet, and
/// the new image takes it as every start does. The daemon's arguments are passed as they are, `--own-session`
/// included, because an update restarts a daemon with the arguments it was started with; the new
/// image does not run this again, since it then leads its session and is in a scope.
///
/// On systemd from 254 the scope's command line is passed with environment expansion off: the
/// default turned on for scopes in 258, and the arguments are paths the daemon must be given as they
/// are.
///
/// Returns only when the process was not moved, with why when something failed on the way. Every
/// call it makes of the manager is bounded, and the scope request itself has no bound of its own:
/// a manager that takes the request and never finishes it leaves the process waiting as
/// `systemd-run`, and the command that started it reports a daemon that did not answer.
#[cfg(target_os = "linux")]
pub fn leave_the_service_it_started_in() -> Option<String> {
    use std::os::unix::process::CommandExt as _;

    let service = host_started_service_of(std::process::id())?;
    // The manager that answers must be the one that holds this unit: it says this process's
    // control group is the unit's.
    match command_within(
        "systemctl",
        &[
            "--user",
            "show",
            "--property=ControlGroup",
            "--value",
            &service.unit,
        ],
        SERVICE_MANAGER_BOUND,
    ) {
        Ok(output)
            if output.status.success()
                && String::from_utf8_lossy(&output.stdout).trim() == service.path => {}
        Ok(output) => {
            return Some(format!(
                "the user's service manager does not hold {} as this process's control group: {}",
                service.unit,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Err(failure) => return Some(failure.detail()),
    }
    // One tool: the one whose version is read is the one that is run.
    let Some(tool) = program_on_the_path("systemd-run") else {
        return Some("systemd-run is not on the search path".to_owned());
    };
    let tool_name = tool.display().to_string();
    let version = match command_within(&tool_name, &["--version"], SERVICE_MANAGER_BOUND) {
        Ok(output) if output.status.success() => String::from_utf8_lossy(&output.stdout)
            .split_whitespace()
            .nth(1)
            .and_then(|word| word.parse::<u32>().ok()),
        Ok(output) => {
            return Some(format!(
                "{tool_name} --version: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Err(failure) => return Some(failure.detail()),
    };
    let Some(version) = version else {
        return Some(format!("the version {tool_name} reports could not be read"));
    };
    let image = match kr_ipc::install::image_path() {
        Ok(image) => image,
        Err(error) => {
            return Some(format!(
                "this program's own path could not be read: {error}"
            ));
        }
    };
    let mut command = std::process::Command::new(&tool);
    command.args(["--user", "--scope", "--quiet", "--collect"]);
    if version >= 254 {
        command.arg("--expand-environment=no");
    }
    command
        .arg(format!(
            "--unit={}",
            kr_ipc::identity::daemon_scope_name(kr_ipc::new_uuid())
        ))
        .arg("--")
        .arg(image)
        .args(std::env::args_os().skip(1));
    // Returns only when the program could not be run.
    let error = command.exec();
    Some(format!("{tool_name} could not be run: {error}"))
}

/// The first executable file called `name` on the search path.
#[cfg(target_os = "linux")]
fn program_on_the_path(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;

    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|directory| directory.join(name))
        .find(|candidate| {
            std::fs::metadata(candidate)
                .is_ok_and(|about| about.is_file() && about.permissions().mode() & 0o111 != 0)
        })
}

/// The fallback supervisor: a detached process that leaves this daemon's session or process group.
///
/// This is what a Unix host without a per-user service manager of its own uses. A Mac never does
/// in a shipped build: it starts a job in a launchd domain that answered, or starts nothing, and
/// only a build with the `testing` feature holds a macOS daemon to this supervisor, for the suites
/// that must start no launchd job. A worker is made no process group here and leaves this daemon's session and
/// terminal by its own `setsid` as the first thing it does; a plain service, the plugin runtime
/// above all, is given a process group of its own and stays in the daemon's session. Neither is
/// reached by what is aimed at this daemon's group, and each is reparented, to init or to the nearest
/// process that adopts orphans, when this daemon exits. There is no parent-death signal, and the
/// daemon reconnects to its endpoint rather than to a pipe.
///
/// On Unix its standard error goes where a launchd job's does, the job's diagnostics file in the
/// owner-only jobs directory, so what a process says there on its way out is kept whichever
/// supervisor started it.
#[cfg(unix)]
#[derive(Debug, Default)]
pub struct DetachedSupervisor;

/// What the detached supervisor says it is: the text `kr doctor` prints, and the one thing that
/// tells the doctor this daemon starts its workers as detached processes.
#[cfg(unix)]
pub const DETACHED_DESCRIPTION: &str = "a detached process in a session or process group of its own, reparented when this daemon exits";

#[cfg(unix)]
impl DetachedSupervisor {
    /// Builds the supervisor.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

#[cfg(unix)]
impl WorkerSupervisor for DetachedSupervisor {
    fn start(&self, launch: &WorkerLaunch) -> LaunchOutcome {
        // A worker is given the selected desktop's own handles; nothing else this supervisor
        // starts belongs to a login session, so nothing else is given any.
        self.spawn(
            &launch.service(),
            &launch.desktop_environment,
            Leads::ItsOwnSession,
        )
    }

    fn start_service(&self, launch: &ServiceLaunch) -> LaunchOutcome {
        self.spawn(launch, &[], Leads::ItsOwnGroup)
    }

    fn describe(&self) -> &'static str {
        DETACHED_DESCRIPTION
    }
}

#[cfg(unix)]
impl DetachedSupervisor {
    /// Starts one process, with whatever login-session environment its launch carries.
    fn spawn(
        &self,
        launch: &ServiceLaunch,
        desktop: &[(String, String)],
        leads: Leads,
    ) -> LaunchOutcome {
        let started =
            open_diagnostics(&launch.jobs_directory, &launch.label).and_then(|diagnostics| {
                detached_command(
                    &launch.program,
                    &launch.arguments,
                    &launch.working_directory,
                    desktop,
                    diagnostics,
                    leads,
                )
            });
        match started {
            Ok(child) => settle(child),
            // The spawn itself failed, so no process exists.
            Err(error) => LaunchOutcome::NotStarted {
                detail: error.to_string(),
            },
        }
    }
}

/// What a detached process leads once it has started.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Leads {
    /// A process group, made for it at its start, in the session of the daemon that started it.
    ///
    /// For a service that makes no session of its own: it is outside the daemon's kill tree by
    /// being outside its process group, and that is all that separates it.
    ItsOwnGroup,
    /// A session, which it makes for itself as the first thing it does.
    ///
    /// A worker calls `setsid`, which fails for a process that leads a process group, so it is not
    /// made a group leader here. Until its first lines have run it is in the daemon's group and
    /// session; then it leaves both, and with them the daemon's terminal.
    ItsOwnSession,
}

/// Opens the diagnostics file of the job labelled `label` for a detached process to write its
/// standard error to, creating it owner-only where it is absent.
///
/// Every write lands at its end, as a launchd job's writes to the same file do. It is opened
/// without following a link and without waiting on it, and taken only when what was opened is a
/// regular file of this user's that nobody else can read or write: the mode a file is created with
/// says nothing about one that was already there.
#[cfg(unix)]
fn open_diagnostics(jobs_directory: &Path, label: &str) -> Result<std::fs::File> {
    use rustix::fs::{Mode, OFlags};
    use std::os::unix::fs::MetadataExt as _;

    let path = job_diagnostics(jobs_directory, label);
    let refused = |detail: String| {
        ControllerError::supervision(format!(
            "the diagnostics file {} for {label} cannot be written: {detail}",
            path.display()
        ))
    };
    let opened = rustix::fs::open(
        &path,
        OFlags::WRONLY
            | OFlags::APPEND
            | OFlags::CREATE
            | OFlags::NOFOLLOW
            | OFlags::NONBLOCK
            | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
    .map_err(|error| refused(error.to_string()))?;
    let file = std::fs::File::from(opened);
    let about = file
        .metadata()
        .map_err(|error| refused(error.to_string()))?;
    if !about.file_type().is_file()
        || about.uid() != kr_ipc::paths::current_uid()
        || about.mode() & 0o077 != 0
    {
        return Err(refused(
            "it is not a file of this user's that only this user can read and write".to_owned(),
        ));
    }
    Ok(file)
}

#[cfg(unix)]
fn detached_command(
    program: &Path,
    arguments: &[String],
    working_directory: &Path,
    desktop: &[(String, String)],
    diagnostics: std::fs::File,
    leads: Leads,
) -> Result<u32> {
    use std::os::unix::process::CommandExt as _;

    // A worker is not made a process group leader here: it makes itself the leader of a session as
    // the first thing it does, which a group leader cannot do, and that leaves this daemon's
    // session and controlling terminal. Doing it in the worker keeps it out of the child-setup
    // path, where the only way to call `setsid` is one this codebase does not allow. A service that
    // makes no session of its own, the plugin runtime, is given a process group of its own instead,
    // which is what keeps it out of this daemon's kill tree. Either is reparented when this daemon
    // exits, to init or to the nearest process that adopts orphans. This is the fallback for a host
    // with no service manager to ask; where one exists, that manager owns the process.
    let mut command = std::process::Command::new(program);
    if leads == Leads::ItsOwnGroup {
        command.process_group(0);
    }
    command.args(arguments);
    // Never the daemon's own directory: the worker outlives this daemon, so a directory inherited
    // from it would be held open by a process nothing can see the parentage of.
    command.current_dir(working_directory);
    // This supervisor launches from the daemon's own environment, so a desktop-bound worker is
    // given the selected login session's handles explicitly rather than inheriting whatever the
    // daemon was started with.
    command.envs(desktop.iter().map(|(name, value)| (name, value)));
    // Its standard error goes to the job's diagnostics file, as a launchd job's does, and not to
    // the daemon's: a worker outlives the daemon, and what it says on its way out, such as why it
    // refused to set something up, is read from that file.
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(diagnostics);
    let child = command.spawn().map_err(|error| {
        ControllerError::supervision(format!("start {}: {error}", program.display()))
    })?;
    Ok(child.id())
}

/// How long the launcher's reported process is given to become readable.
pub const IDENTITY_SETTLE: std::time::Duration = std::time::Duration::from_secs(2);

/// Reads a started process's identity and says what the launch produced.
///
/// A service manager reports the process identifier as soon as it has spawned the process, which
/// can be before the kernel will answer questions about it: the process may still be part way
/// through replacing its image. Retrying briefly is the difference between recording the identity
/// and refusing a worker that started perfectly well.
#[must_use]
pub fn settle(pid: u32) -> LaunchOutcome {
    match identity_when_available(pid) {
        Ok(identity) => LaunchOutcome::Started(identity),
        // The launcher reported a process and the kernel will not describe it. That is not proof
        // the process never ran, so the reservation keeps its slot.
        Err(error) => LaunchOutcome::Uncertain {
            detail: error.to_string(),
            pid: Some(pid),
        },
    }
}

/// Reads a freshly started process's start identity, allowing for the moment it takes to appear.
///
/// # Errors
///
/// Returns [`ControllerError::Supervision`] when the identity is still unreadable at the deadline.
pub fn identity_when_available(pid: u32) -> Result<ProcessStartIdentity> {
    let deadline = std::time::Instant::now() + IDENTITY_SETTLE;
    loop {
        match kr_ipc::identity::process_start_identity(pid) {
            Ok(identity) => return Ok(identity),
            Err(error) => {
                if std::time::Instant::now() >= deadline {
                    return Err(ControllerError::supervision(format!(
                        "the launcher reported process {pid}, which the kernel will not describe: {error}"
                    )));
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }
}

/// Why a launcher command did not produce an answer.
///
/// Only the service managers use this: launchd, systemd and the Task Scheduler.
///
/// The two are not the same. A command that never ran started nothing. A command that ran and
/// failed part way through may have reached the service manager first, and treating that as
/// "nothing started" would free a slot something may still be occupying.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
#[derive(Clone, Debug)]
pub enum RunFailure {
    /// The command could not be started at all.
    NotRun(String),
    /// The command ran and reported a failure.
    Failed(String),
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
impl RunFailure {
    /// What went wrong, in words.
    #[must_use]
    pub fn detail(&self) -> String {
        match self {
            Self::NotRun(detail) | Self::Failed(detail) => detail.clone(),
        }
    }
}

/// Runs a service manager's command within [`SERVICE_MANAGER_BOUND`] and returns what it printed.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn run(program: &str, arguments: &[&str]) -> std::result::Result<String, RunFailure> {
    let output = command_within(program, arguments, SERVICE_MANAGER_BOUND)?;
    if !output.status.success() {
        return Err(RunFailure::Failed(format!(
            "{program} {}: {}",
            arguments.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The process that `launchctl kickstart -p` names: the last number in what it printed. The
/// command line reads it the same way.
#[cfg(target_os = "macos")]
#[must_use]
pub fn parse_pid(output: &str) -> Option<u32> {
    // The documented output names the process, for example "service spawned with pid 4242".
    output
        .split_whitespace()
        .rev()
        .find_map(|word| word.trim_end_matches('.').parse::<u32>().ok())
}

/// Opens a local terminal window on a session this host created.
///
/// Section 7's `terminal` presentation opens an installed terminal application running `kr attach`
/// on the new session, and a session created on a remote device can ask for one too: the daemon is
/// the only party on this host that can open it. Opening one is a separate step from creating the
/// session, so a host that cannot open a window still has the session and says so.
pub trait TerminalPresenter: Send + Sync + std::fmt::Debug {
    /// Opens a window running `command`, and says which application took it.
    ///
    /// `requested` is the application the create request named, which is the first step of section
    /// 7's order and an error rather than a substitution when this host does not have it.
    ///
    /// # Errors
    ///
    /// Returns why no window appeared. The session it was for exists either way.
    fn present(
        &self,
        requested: Option<&str>,
        command: &[String],
    ) -> std::result::Result<Selection, TerminalUnavailable>;

    /// Names this presenter for diagnostics.
    fn describe(&self) -> String;
}

/// The terminal applications installed on this host.
#[derive(Debug, Clone)]
pub struct InstalledTerminals {
    /// The environment's state directory, where its saved terminal preference is kept.
    state_dir: PathBuf,
}

impl InstalledTerminals {
    /// Returns a presenter that reads one environment's saved preference, after writing it again
    /// with its format stated where it states none.
    #[must_use]
    pub fn in_environment(state_dir: PathBuf) -> Self {
        // A preference saved before its format was recorded is written again, stamped.
        terminal::stamp_preference(&state_dir);
        Self { state_dir }
    }
}

impl TerminalPresenter for InstalledTerminals {
    fn present(
        &self,
        requested: Option<&str>,
        command: &[String],
    ) -> std::result::Result<Selection, TerminalUnavailable> {
        // The order section 7 fixes: what the request named, then this environment's saved
        // preference, then what is detected. A preference that names something no longer installed
        // is not an error, because nobody asked for it just now; a request that does is.
        let available = terminal::detect();
        let preference = terminal::saved_preference(&self.state_dir);
        let selection = terminal::select(requested, preference.as_deref(), &available)?;
        terminal::open(&selection, command)?;
        Ok(selection)
    }

    fn describe(&self) -> String {
        "the terminal applications installed on this host".to_owned()
    }
}

/// A host with no terminal application to open.
///
/// A headless installation has no window server and no desktop launcher, so a presentation request
/// is answered with the session and the reason rather than with a window.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoTerminal;

impl TerminalPresenter for NoTerminal {
    fn present(
        &self,
        _requested: Option<&str>,
        _command: &[String],
    ) -> std::result::Result<Selection, TerminalUnavailable> {
        Err(TerminalUnavailable::NoneAvailable)
    }

    fn describe(&self) -> String {
        "a host with no terminal application".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_protocol::scalars::Uuid;

    fn launch() -> WorkerLaunch {
        WorkerLaunch {
            reservation_id: ReservationId::new(Uuid::from_bytes([1; 16])),
            session_id: kr_protocol::ids::SessionId::new(Uuid::from_bytes([2; 16])),
            environment_id: kr_protocol::ids::EnvironmentId::new(Uuid::from_bytes([3; 16])),
            display_number: kr_protocol::session::DisplayNumber::new(7),
            program: PathBuf::from("/usr/local/bin/kr-worker"),
            rendezvous: PathBuf::from("/run/kr/r.sock"),
            runtime_directory: PathBuf::from("/run/kr"),
            state_directory: PathBuf::from("/var/lib/kr"),
            jobs_directory: PathBuf::from("/var/lib/kr/jobs"),
            working_directory: PathBuf::from(
                "/var/lib/kr/workers/02020202-0202-0202-0202-020202020202",
            ),
            desktop_environment: Vec::new(),
            profile: WorkerProfile::HeadlessUser,
        }
    }

    #[test]
    fn the_argument_vector_carries_only_non_secret_facts() {
        let arguments = launch().arguments();
        assert!(arguments.contains(&"--reservation".to_owned()));
        assert!(arguments.contains(&"--session".to_owned()));
        assert!(arguments.contains(&"--rendezvous".to_owned()));
        assert!(
            !arguments.iter().any(|argument| argument.contains("key")
                || argument.contains("token")
                || argument.contains("secret")),
            "no secret reaches the job definition"
        );
    }

    #[test]
    fn a_worker_launch_is_a_service_launch_with_a_worker_in_it() {
        let launch = launch();
        let service = launch.service();
        assert_eq!(service.label, launch.label());
        assert_eq!(service.program, launch.program);
        assert_eq!(service.arguments, launch.arguments());
        assert_eq!(service.jobs_directory, launch.jobs_directory);
    }

    #[test]
    fn a_platform_supervisor_starts_a_worker_through_the_service_path() {
        // Every platform supervisor's `start` is its `start_service` with a worker's job
        // description, so the two paths cannot diverge.
        #[derive(Debug, Default)]
        struct Recording(std::sync::Mutex<Vec<ServiceLaunch>>);

        impl WorkerSupervisor for Recording {
            fn start(&self, launch: &WorkerLaunch) -> LaunchOutcome {
                self.start_service(&launch.service())
            }

            fn start_service(&self, launch: &ServiceLaunch) -> LaunchOutcome {
                if let Ok(mut recorded) = self.0.lock() {
                    recorded.push(launch.clone());
                }
                LaunchOutcome::NotStarted {
                    detail: "this supervisor records rather than starts".to_owned(),
                }
            }

            fn describe(&self) -> &'static str {
                "a recording supervisor"
            }
        }

        let supervisor = Recording::default();
        let launch = launch();
        let outcome = supervisor.start(&launch);
        assert!(matches!(outcome, LaunchOutcome::NotStarted { .. }));
        let recorded = supervisor.0.lock().expect("the recording");
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].label, launch.label());
        assert_eq!(recorded[0].arguments, launch.arguments());
    }

    #[test]
    fn a_supervisor_that_cannot_start_a_service_says_which_one() {
        #[derive(Debug)]
        struct WorkersOnly;

        impl WorkerSupervisor for WorkersOnly {
            fn start(&self, _launch: &WorkerLaunch) -> LaunchOutcome {
                LaunchOutcome::NotStarted {
                    detail: "not in this test".to_owned(),
                }
            }

            fn describe(&self) -> &'static str {
                "a supervisor for workers only"
            }
        }

        let outcome = WorkersOnly.start_service(&ServiceLaunch {
            label: "kr-plugin-host-1".to_owned(),
            program: PathBuf::from("/usr/local/bin/kr-plugin-host"),
            arguments: Vec::new(),
            jobs_directory: PathBuf::from("/var/lib/kr/jobs"),
            working_directory: PathBuf::from("/var/lib/kr/services/kr-plugin-host-1"),
        });
        let LaunchOutcome::NotStarted { detail } = outcome else {
            panic!("a supervisor that cannot start a service started one");
        };
        assert!(detail.contains("kr-plugin-host-1"));
        assert!(detail.contains("workers only"));
    }

    #[test]
    fn the_job_label_names_the_reservation() {
        assert_eq!(
            launch().label(),
            "kr-worker-01010101-0101-0101-0101-010101010101"
        );
    }

    /// The job definition a service manager reads names the directory the process runs in.
    ///
    /// A launched process inheriting a directory is the thing this prevents: the launcher's
    /// directory is whoever started the daemon's, and a service manager's is the system's. It holds
    /// for every service this host starts, not only for workers, which is why the job is written
    /// from a service launch.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_job_definition_names_the_directory_the_worker_runs_in() {
        let host = kr_ipc::testing::TempHost::create();
        let mut launch = launch();
        launch.jobs_directory = host.environment().jobs_dir();
        let job = LaunchdSupervisor::write_job(&launch.service(), Some("Aqua"))
            .expect("writes the job definition");
        let document = std::fs::read_to_string(job).expect("reads it back");
        assert!(
            document.contains(
                "<key>WorkingDirectory</key><string>/var/lib/kr/workers/02020202-0202-0202-0202-020202020202</string>"
            ),
            "the job names the worker's own directory: {document}"
        );
    }

    /// A job definition names the session type of the home it goes to: `Background` where a service
    /// is loaded into the background domain, which launchd refuses a job without, and none where it
    /// is loaded into the graphical one.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_service_definition_names_the_session_type_of_its_home() {
        let host = kr_ipc::testing::TempHost::create();
        let mut launch = launch();
        launch.jobs_directory = host.environment().jobs_dir();
        let service = launch.service();
        for (home, named) in [
            (domains::Home::BACKGROUND, Some("Background")),
            (domains::Home::GRAPHICAL_SERVICE, None),
            (domains::Home::GRAPHICAL_WORKER, Some("Aqua")),
        ] {
            let job = LaunchdSupervisor::write_job(&service, home.session_type)
                .expect("writes the job definition");
            let document = std::fs::read_to_string(&job).expect("reads it back");
            match named {
                Some(named) => assert!(
                    document.contains(&format!(
                        "<key>LimitLoadToSessionType</key><string>{named}</string>"
                    )),
                    "{home:?}: {document}"
                ),
                None => assert!(
                    !document.contains("LimitLoadToSessionType"),
                    "{home:?}: {document}"
                ),
            }
        }
    }

    /// launchd's own supervisor is ready: the doctor's `supervisor` check fails only for the
    /// refusing one.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_launchd_supervisor_is_ready() {
        assert_eq!(LaunchdSupervisor::new().readiness(), Readiness::Ready);
    }

    /// A worker's job runs in the session type its profile names: the job's program writes what
    /// `launchctl managername` says of the domain it was bootstrapped into.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_worker_job_is_in_the_domain_its_profile_names() {
        if kr_ipc::testing::account_launchd::stands_down("a launchd job") {
            return;
        }
        launchd_domains_are_here();
        let host = kr_ipc::testing::TempHost::create();
        for (profile, domain, manager) in [
            (WorkerProfile::HeadlessUser, "user", "Background"),
            (WorkerProfile::DesktopBound, "gui", "Aqua"),
        ] {
            let written = host.root().join(format!("manager-of-{manager}"));
            let program = host.root().join(format!("write-manager-{manager}"));
            kr_ipc::testing::place_script(
                &program,
                format!(
                    "#!/bin/sh\n/bin/launchctl managername > \"{}\"\n",
                    written.display()
                ),
            );
            let mut launch = launch();
            launch.reservation_id = ReservationId::new(kr_ipc::new_uuid());
            launch.program = program;
            launch.jobs_directory = host.environment().jobs_dir();
            launch.working_directory = host.root().to_path_buf();
            launch.profile = profile;
            let label = launch.label();
            let _own = OwnJob(label.clone());
            let outcome = LaunchdSupervisor::new().start(&launch);
            assert!(
                !matches!(outcome, LaunchOutcome::NotStarted { .. }),
                "the {profile:?} job was started: {outcome:?}"
            );
            until_ended(&format!(
                "{domain}/{}/{label}",
                kr_ipc::paths::current_uid()
            ));
            assert_eq!(
                std::fs::read_to_string(&written)
                    .expect("the job wrote the manager it ran in")
                    .trim(),
                manager,
                "{profile:?}"
            );
        }
    }

    /// The two questions launchd is asked at start are answered as the supervisor reads them: both
    /// of this user's domains are there on a host with a login, and a domain of a user who never
    /// has one is not, by the exit code that says so.
    #[cfg(target_os = "macos")]
    #[test]
    fn launchd_answers_both_questions_and_a_domain_that_is_not_there_by_exit_112() {
        if kr_ipc::testing::account_launchd::stands_down("a launchd job") {
            return;
        }
        launchd_domains_are_here();
        assert_eq!(
            domains::ask_both(LAUNCHCTL),
            (
                domains::DomainAnswer::Present,
                domains::DomainAnswer::Present
            )
        );
        assert_eq!(
            domains::ask(LAUNCHCTL, "gui/1"),
            domains::DomainAnswer::Absent
        );
    }

    /// A service started in the background domain is a `Background` job, and its retirement leaves
    /// no job in either domain and no definition, and keeps what the job wrote.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_service_in_the_background_domain_is_a_background_job_and_is_retired() {
        if kr_ipc::testing::account_launchd::stands_down("a launchd job") {
            return;
        }
        launchd_domains_are_here();
        let host = kr_ipc::testing::TempHost::create();
        let jobs = host.environment().jobs_dir();
        let written = host.root().join("manager-of-the-service");
        let program = host.root().join("write-manager-of-the-service");
        kr_ipc::testing::place_script(
            &program,
            format!(
                "#!/bin/sh\n/bin/launchctl managername > \"{}\"\n",
                written.display()
            ),
        );
        let label = format!("kr-plugin-host-{}", ReservationId::new(kr_ipc::new_uuid()));
        let _own = OwnJob(label.clone());
        let service = ServiceLaunch {
            label: label.clone(),
            program,
            arguments: Vec::new(),
            jobs_directory: jobs.clone(),
            working_directory: host.root().to_path_buf(),
        };
        let outcome =
            LaunchdSupervisor::new().start_service_in(domains::Home::BACKGROUND, &service);
        assert!(
            !matches!(outcome, LaunchOutcome::NotStarted { .. }),
            "the service job was started: {outcome:?}"
        );
        let uid = kr_ipc::paths::current_uid();
        until_ended(&format!("user/{uid}/{label}"));
        assert_eq!(
            std::fs::read_to_string(&written)
                .expect("the job wrote the manager it ran in")
                .trim(),
            "Background"
        );

        assert_eq!(retire_service_job(&jobs, &label), JobRetirement::Gone);
        for domain in ["gui", "user"] {
            assert!(
                matches!(
                    job_state(&format!("{domain}/{uid}/{label}")),
                    JobState::NotLoaded
                ),
                "{domain} no longer has the job"
            );
        }
        assert!(
            !job_definition(&jobs, &label).exists(),
            "its definition went with it"
        );
        assert!(
            job_diagnostics(&jobs, &label).exists(),
            "what the job wrote is kept"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_kickstart_output_yields_the_process_identifier() {
        assert_eq!(parse_pid("service spawned with pid 4242"), Some(4242));
        assert_eq!(parse_pid("spawned process 17.\n"), Some(17));
        assert_eq!(parse_pid("no identifier here"), None);
    }

    /// A file in the jobs directory is listed as a worker job only where this host wrote it.
    #[test]
    fn only_a_worker_job_definition_this_host_writes_is_listed() {
        let host = kr_ipc::testing::TempHost::create();
        let jobs = host.environment().jobs_dir();
        let defined = ReservationId::new(Uuid::from_bytes([4; 16]));
        // Letters in it, so that its spelling in capitals is another spelling.
        let other = ReservationId::new(Uuid::from_bytes([0xab; 16]));
        for name in [
            format!("{}.plist", worker_label(defined)),
            // What a job wrote, rather than a job.
            format!("{}.diagnostics", worker_label(other)),
            // Another kind of service's job.
            format!("kr-plugin-host-{other}.plist"),
            // Names this host never writes.
            "kr-worker-not-a-reservation.plist".to_owned(),
            format!("kr-worker-{}.plist", other.to_string().to_uppercase()),
        ] {
            std::fs::write(jobs.join(name), b"").expect("writes a file");
        }
        assert_eq!(defined_worker_jobs(&jobs), vec![defined]);
        assert!(defines_worker_job(&jobs, defined));
        // Not `other`: a volume that ignores case holds its capitalised file under this name too.
        assert!(!defines_worker_job(
            &jobs,
            ReservationId::new(Uuid::from_bytes([6; 16]))
        ));
    }

    /// A job this environment never defined is gone as far as this environment is concerned.
    #[test]
    fn a_job_this_environment_never_defined_is_gone() {
        let host = kr_ipc::testing::TempHost::create();
        assert_eq!(
            retire_worker_job(
                &host.environment().jobs_dir(),
                ReservationId::new(kr_ipc::new_uuid())
            ),
            JobRetirement::Gone
        );
    }

    /// launchd's description of a job is read at its own level, and only a job it describes as not
    /// running with no process counts as ended.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_job_has_ended_only_where_launchd_says_it_has_no_process() {
        let ended = "gui/501/kr-worker-x = {\n\tactive count = 0\n\tstate = not running\n\n\
                     \tendpoints = {\n\t\tstate = active\n\t}\n}\n";
        assert!(matches!(job_state_described(ended), JobState::Ended));
        let running = "gui/501/kr-worker-x = {\n\tactive count = 1\n\tstate = running\n\
                       \tpid = 4242\n}\n";
        assert!(matches!(job_state_described(running), JobState::Running));
        // A nested section's state says nothing about the job's own process.
        let nested = "gui/501/kr-worker-x = {\n\tendpoints = {\n\t\tstate = not running\n\t}\n}\n";
        assert!(matches!(job_state_described(nested), JobState::Running));
        // A description this build does not recognise leaves the job where it is.
        let unknown = "gui/501/kr-worker-x = {\n\tstate = spawn scheduled\n}\n";
        assert!(matches!(job_state_described(unknown), JobState::Running));
        assert!(matches!(job_state_described(""), JobState::Running));
    }

    /// A launchd job this test defined, removed from both of this user's domains when the test
    /// ends, however it ends.
    #[cfg(target_os = "macos")]
    struct OwnJob(String);

    #[cfg(target_os = "macos")]
    impl Drop for OwnJob {
        fn drop(&mut self) {
            let uid = kr_ipc::paths::current_uid();
            for domain in ["gui", "user"] {
                let _ = launchctl_within(&["bootout", &format!("{domain}/{uid}/{}", self.0)]);
            }
        }
    }

    /// Requires this user's launchd domains, which a job is started into.
    ///
    /// A host without them starts no job of this kind, so there is nothing for these checks to
    /// look at there, and a check that returned early would be counted as one that passed.
    #[cfg(target_os = "macos")]
    fn launchd_domains_are_here() {
        assert!(
            LaunchdSupervisor::available(),
            "this user has no graphical launchd domain on this host, so no job can be started and \
             this check cannot run"
        );
    }

    /// Waits until launchd describes `target` as loaded with no process.
    #[cfg(target_os = "macos")]
    fn until_ended(target: &str) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            match job_state(target) {
                JobState::Ended => return,
                JobState::Running => {}
                other => panic!("launchd does not describe {target} as loaded: {other:?}"),
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{target} still had a process 30 s after it was started"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    /// Starts a worker's job in this user's background domain whose process ends at once, and waits
    /// until launchd describes it as loaded with no process.
    ///
    /// The program is the system's own, which ignores its arguments, and the job runs in `host`'s
    /// own tree on the internal disk. Returns the job's reservation, its label, its target and the
    /// guard that removes it when the test ends.
    #[cfg(target_os = "macos")]
    fn an_ended_worker_job(
        host: &kr_ipc::testing::TempHost,
    ) -> (ReservationId, String, String, OwnJob) {
        let reservation_id = ReservationId::new(kr_ipc::new_uuid());
        let mut launch = launch();
        launch.reservation_id = reservation_id;
        launch.program = PathBuf::from("/usr/bin/true");
        launch.jobs_directory = host.environment().jobs_dir();
        launch.working_directory = host.root().to_path_buf();
        launch.profile = WorkerProfile::HeadlessUser;
        let label = launch.label();
        let own = OwnJob(label.clone());
        let outcome = LaunchdSupervisor::new().start(&launch);
        assert!(
            !matches!(outcome, LaunchOutcome::NotStarted { .. }),
            "the job was started: {outcome:?}"
        );
        let target = format!("user/{}/{label}", kr_ipc::paths::current_uid());
        until_ended(&target);
        (reservation_id, label, target, own)
    }

    /// A worker's job whose process has ended is removed from launchd, and its definition with
    /// it, while what the job wrote stays.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_worker_job_whose_process_has_ended_goes_with_its_definition() {
        if kr_ipc::testing::account_launchd::stands_down("a launchd job") {
            return;
        }
        launchd_domains_are_here();
        let host = kr_ipc::testing::TempHost::create();
        let jobs = host.environment().jobs_dir();
        let (reservation_id, label, target, _own) = an_ended_worker_job(&host);

        assert_eq!(
            retire_worker_job(&jobs, reservation_id),
            JobRetirement::Gone
        );
        assert!(
            matches!(job_state(&target), JobState::NotLoaded),
            "launchd no longer has the job"
        );
        assert!(
            !defines_worker_job(&jobs, reservation_id),
            "its definition went with it"
        );
        assert!(
            jobs.join(format!("{label}.diagnostics")).exists(),
            "what the job wrote is kept"
        );
        assert_eq!(
            retire_worker_job(&jobs, reservation_id),
            JobRetirement::Gone,
            "and a second look finds nothing left to remove"
        );
    }

    /// A domain that is not there has nothing loaded in it, and the domains after it are still
    /// looked at: the graphical domain of a user who has logged out does not keep an ended
    /// background job loaded.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_domain_that_is_not_there_does_not_stop_the_removal() {
        if kr_ipc::testing::account_launchd::stands_down("a launchd job") {
            return;
        }
        launchd_domains_are_here();
        // An account that never has a graphical login, so its graphical domain is never there.
        let absent = "gui/1".to_owned();
        let asked = launchctl_within(&["print", &absent]).expect("launchctl answers");
        assert_eq!(
            asked.status.code(),
            Some(112),
            "launchd says {absent} is not there: {}",
            String::from_utf8_lossy(&asked.stderr)
        );
        let host = kr_ipc::testing::TempHost::create();
        let jobs = host.environment().jobs_dir();
        let (_, label, target, _own) = an_ended_worker_job(&host);

        let domains = [absent, format!("user/{}", kr_ipc::paths::current_uid())];
        assert_eq!(
            LaunchdSupervisor::retire_from(&jobs, &label, &domains),
            (JobRetirement::Gone, Vec::new())
        );
        assert!(
            matches!(job_state(&target), JobState::NotLoaded),
            "the job in the domain after the absent one was removed"
        );
    }

    /// What `launchctl print` answered is read by its exit code first: no domain and no job are
    /// both nothing loaded, a description is read for its process, and anything else is unknown.
    #[cfg(target_os = "macos")]
    #[test]
    fn launchds_answer_is_read_by_its_exit_code() {
        let target = "gui/501/kr-worker-x";
        let ended = "gui/501/kr-worker-x = {\n\tstate = not running\n}\n";
        assert!(matches!(
            job_state_answered(target, Some(112), "", "Could not find domain"),
            JobState::NotLoaded
        ));
        assert!(matches!(
            job_state_answered(target, Some(113), "", "Could not find service"),
            JobState::NotLoaded
        ));
        assert!(matches!(
            job_state_answered(target, Some(0), ended, ""),
            JobState::Ended
        ));
        assert!(matches!(
            job_state_answered(target, Some(1), "", "Bad request."),
            JobState::Unknown(_)
        ));
        assert!(matches!(
            job_state_answered(target, None, ended, ""),
            JobState::Unknown(_)
        ));
    }

    /// A worker's job whose process is still running is left loaded, with its process running and
    /// its definition in place.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_worker_job_whose_process_is_running_is_left_alone() {
        if kr_ipc::testing::account_launchd::stands_down("a launchd job") {
            return;
        }
        launchd_domains_are_here();
        let host = kr_ipc::testing::TempHost::create();
        let jobs = host.environment().jobs_dir();
        let reservation_id = ReservationId::new(kr_ipc::new_uuid());
        let label = worker_label(reservation_id);
        let own = OwnJob(label.clone());
        // The system's own program that stays, under a worker's label in this user's graphical
        // domain.
        let outcome = LaunchdSupervisor::new().start_service(&ServiceLaunch {
            label: label.clone(),
            program: PathBuf::from("/bin/sleep"),
            arguments: vec!["600".to_owned()],
            jobs_directory: jobs.clone(),
            working_directory: host.root().to_path_buf(),
        });
        let LaunchOutcome::Started(identity) = outcome else {
            panic!("the job was started: {outcome:?}");
        };
        let target = format!("gui/{}/{label}", kr_ipc::paths::current_uid());

        assert_eq!(
            retire_worker_job(&jobs, reservation_id),
            JobRetirement::StillRunning
        );
        assert!(
            matches!(job_state(&target), JobState::Running),
            "the job is still loaded"
        );
        assert_eq!(
            kr_ipc::identity::process_state(&identity),
            kr_ipc::identity::ProcessState::Running,
            "and its process was not ended"
        );
        assert!(
            defines_worker_job(&jobs, reservation_id),
            "and its definition is kept for the next look"
        );

        // This test's own job goes, and launchd ends the process in it as it does.
        drop(own);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while kr_ipc::identity::process_state(&identity) != kr_ipc::identity::ProcessState::Ended {
            assert!(
                std::time::Instant::now() < deadline,
                "the process of this test's own job outlived its removal"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    /// Only a label this host gives a job is looked at: a worker's or a plugin host's, spelt as
    /// this host spells it. Anything else is refused before launchd is asked about it.
    #[test]
    fn a_label_this_host_does_not_give_a_job_is_left_alone() {
        let host = kr_ipc::testing::TempHost::create();
        let jobs = host.environment().jobs_dir();
        // Letters in it, so that its spelling in capitals is another spelling.
        let reservation_id = ReservationId::new(Uuid::from_bytes([0xcd; 16]));
        for label in [
            "com.example.agent".to_owned(),
            "kr-plugin-host-not-a-reservation".to_owned(),
            format!(
                "kr-plugin-host-{}",
                reservation_id.to_string().to_uppercase()
            ),
            format!("kr-helper-{reservation_id}"),
        ] {
            // A definition under that name, which is what a label this host gives would have.
            std::fs::write(jobs.join(format!("{label}.plist")), b"").expect("writes a file");
            let JobRetirement::Unsettled(detail) = retire_service_job(&jobs, &label) else {
                panic!("{label} is not a label this host gives a job, and it was looked at");
            };
            assert!(detail.contains("left alone"), "{detail}");
            assert!(
                jobs.join(format!("{label}.plist")).exists(),
                "and its file is where it was"
            );
        }
        // Both labels this host does give, with nothing defined under them, are gone.
        for label in [
            worker_label(reservation_id),
            format!("kr-plugin-host-{reservation_id}"),
        ] {
            assert_eq!(retire_service_job(&jobs, &label), JobRetirement::Gone);
        }
    }

    /// A service-manager command that does not answer is ended and collected within its bound,
    /// and one that could not be started at all is told apart from one that ran and failed.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_service_manager_command_is_given_a_bound_and_told_apart_by_how_it_failed() {
        let started = std::time::Instant::now();
        let Err(RunFailure::Failed(detail)) =
            command_within("/bin/sleep", &["30"], std::time::Duration::from_millis(200))
        else {
            panic!("a command that does not answer within its bound is a failure of one that ran");
        };
        assert!(detail.contains("did not answer within"), "{detail}");
        assert!(
            !detail.contains("still running") && !detail.contains("collecting it failed"),
            "it was ended and collected: {detail}"
        );
        assert!(
            started.elapsed() < COLLECT_BOUND,
            "it was ended long before the thirty seconds it asked for: {:?}",
            started.elapsed()
        );

        assert!(
            matches!(
                command_within(
                    "/nonexistent/service-manager",
                    &[],
                    std::time::Duration::from_secs(1)
                ),
                Err(RunFailure::NotRun(_))
            ),
            "a command that could not be started never reached anything"
        );

        let Err(RunFailure::Failed(detail)) = run("/bin/sh", &["-c", "echo refused >&2; exit 3"])
        else {
            panic!("a command that answered with a failure is a failure of one that ran");
        };
        assert!(
            detail.contains("refused"),
            "it says what it was told: {detail}"
        );
        assert_eq!(
            run("/bin/sh", &["-c", "echo answered"]).expect("a command that answers"),
            "answered\n"
        );
    }

    /// What a removal said is kept wherever it said anything but that it removed the job.
    #[cfg(target_os = "macos")]
    #[test]
    fn what_a_removal_said_is_kept_where_it_failed() {
        use std::os::unix::process::ExitStatusExt as _;

        let answered =
            |raw: i32, said: &str| -> std::result::Result<std::process::Output, String> {
                Ok(std::process::Output {
                    status: std::process::ExitStatus::from_raw(raw),
                    stdout: Vec::new(),
                    stderr: said.as_bytes().to_vec(),
                })
            };
        let target = "gui/501/kr-worker-x";
        assert_eq!(removal_failure(target, &answered(0, "")), None);
        let failed = removal_failure(target, &answered(36 << 8, "Operation now in progress"))
            .expect("a removal that answered a failure");
        assert!(
            failed.contains("Some(36)") && failed.contains("Operation now in progress"),
            "{failed}"
        );
        let unanswered = "launchctl bootout gui/501/kr-worker-x did not answer within 10s; it was \
                          still running 5s after it was ended";
        assert_eq!(
            removal_failure(target, &Err(unanswered.to_owned())).as_deref(),
            Some(unanswered),
            "a launchctl that could not be collected is part of what is reported"
        );
    }

    /// A plugin host's job whose process has ended is removed from launchd, and its definition
    /// with it, the same way a worker's is.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_plugin_host_job_whose_process_has_ended_goes_with_its_definition() {
        if kr_ipc::testing::account_launchd::stands_down("a launchd job") {
            return;
        }
        launchd_domains_are_here();
        let host = kr_ipc::testing::TempHost::create();
        let jobs = host.environment().jobs_dir();
        let label = format!("kr-plugin-host-{}", kr_ipc::new_uuid());
        let _own = OwnJob(label.clone());
        // The system's own program that ends at once, as a service in this user's graphical
        // domain, which is where a plugin host is started.
        let outcome = LaunchdSupervisor::new().start_service(&ServiceLaunch {
            label: label.clone(),
            program: PathBuf::from("/usr/bin/true"),
            arguments: Vec::new(),
            jobs_directory: jobs.clone(),
            working_directory: host.root().to_path_buf(),
        });
        assert!(
            !matches!(outcome, LaunchOutcome::NotStarted { .. }),
            "the job was started: {outcome:?}"
        );
        let target = format!("gui/{}/{label}", kr_ipc::paths::current_uid());
        until_ended(&target);

        assert_eq!(retire_service_job(&jobs, &label), JobRetirement::Gone);
        assert!(
            matches!(job_state(&target), JobState::NotLoaded),
            "launchd no longer has the job"
        );
        assert!(
            !jobs.join(format!("{label}.plist")).exists(),
            "its definition went with it"
        );
    }

    /// A transient unit whose process failed is collected by the user manager rather than kept
    /// listed as failed.
    ///
    /// It starts transient units in this account's own service manager (`systemctl --user`), so an
    /// ordinary run on a person's machine does not run it. It runs with `--ignored` on a Linux
    /// host whose account has a user service manager, as a developer's workstation or a build host
    /// where the account lingers; where there is none it fails and says so.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "starts transient units in this account's own service manager (`systemctl --user`), so an ordinary run on a person's machine does not run it"]
    fn a_transient_unit_whose_process_failed_is_collected() {
        assert!(
            SystemdSupervisor::available(),
            "this account has no user service manager to ask, so this check cannot run here"
        );
        let host = kr_ipc::testing::TempHost::create();
        let unit = format!("kr-test-collect-{}", kr_ipc::new_uuid());
        // A unit this test made, reset when the test ends however it ends, so a manager that kept
        // it keeps nothing of this test's afterwards.
        struct OwnUnit(String);
        impl Drop for OwnUnit {
            fn drop(&mut self) {
                let _ = command_within(
                    "systemctl",
                    &["--user", "reset-failed", &format!("{}.service", self.0)],
                    SERVICE_MANAGER_BOUND,
                );
            }
        }
        let _own = OwnUnit(unit.clone());
        let outcome = SystemdSupervisor::new().start_service(&ServiceLaunch {
            label: unit.clone(),
            program: PathBuf::from("/bin/sh"),
            arguments: vec!["-c".to_owned(), "exit 3".to_owned()],
            jobs_directory: host.environment().jobs_dir(),
            working_directory: host.root().to_path_buf(),
        });
        assert!(
            !matches!(outcome, LaunchOutcome::NotStarted { .. }),
            "the unit was started: {outcome:?}"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let shown = command_within(
                "systemctl",
                &[
                    "--user",
                    "show",
                    "--property=LoadState,ActiveState",
                    &format!("{unit}.service"),
                ],
                SERVICE_MANAGER_BOUND,
            )
            .expect("the user manager answers");
            let said = String::from_utf8_lossy(&shown.stdout).into_owned();
            if said.contains("LoadState=not-found") {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the unit whose process failed is still listed 30 s after it started: {said}"
            );
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    /// A process launched as `label` in `host`'s environment through the detached supervisor,
    /// running `script` in the system's shell.
    #[cfg(unix)]
    fn detached_shell(
        host: &kr_ipc::testing::TempHost,
        label: &str,
        script: &str,
    ) -> LaunchOutcome {
        DetachedSupervisor::new().start_service(&ServiceLaunch {
            label: label.to_owned(),
            program: PathBuf::from("/bin/sh"),
            arguments: vec!["-c".to_owned(), script.to_owned()],
            jobs_directory: host.environment().jobs_dir(),
            working_directory: host.environment().state_dir().to_path_buf(),
        })
    }

    /// A worker the detached supervisor starts keeps what it says on its standard error: why it
    /// refused something reaches the job's diagnostics file, where a launchd job's goes, and is
    /// there once the worker has ended. Its standard output is not written there.
    #[cfg(unix)]
    #[test]
    fn a_detached_worker_keeps_what_it_says_on_its_standard_error() {
        use std::os::unix::fs::PermissionsExt as _;

        let host = kr_ipc::testing::TempHost::create();
        let label = worker_label(ReservationId::new(kr_ipc::new_uuid()));
        let reason = "kr-worker: claude is not integrated for this launch: this host refused it";
        let outcome = detached_shell(
            &host,
            &label,
            &format!("echo '{reason}' >&2; echo 'said on its standard output'; exit 3"),
        );
        assert!(
            !matches!(outcome, LaunchOutcome::NotStarted { .. }),
            "the worker was started: {outcome:?}"
        );

        let diagnostics = job_diagnostics(&host.environment().jobs_dir(), &label);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let said = loop {
            let said = std::fs::read_to_string(&diagnostics).unwrap_or_default();
            if said.contains(reason) {
                break said;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "what the worker said on its standard error was lost: {} holds {said:?}",
                diagnostics.display()
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        assert_eq!(
            said.trim(),
            reason,
            "only what it said on its standard error"
        );
        let mode = std::fs::metadata(&diagnostics)
            .expect("the diagnostics file")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "the diagnostics file is owner-only");
    }

    /// A diagnostics file that is a link, or that another account could read, is not written
    /// through, and nothing is started: a process whose standard error went somewhere else would
    /// say why it failed to whoever put the link there.
    #[cfg(unix)]
    #[test]
    fn a_diagnostics_file_that_is_a_link_or_open_to_others_starts_nothing() {
        use std::os::unix::fs::PermissionsExt as _;

        let host = kr_ipc::testing::TempHost::create();
        let jobs = host.environment().jobs_dir();
        let elsewhere = host.root().join("elsewhere");
        std::fs::write(&elsewhere, b"").expect("a file the link names");

        let linked = worker_label(ReservationId::new(kr_ipc::new_uuid()));
        std::os::unix::fs::symlink(&elsewhere, job_diagnostics(&jobs, &linked)).expect("a link");
        let open = worker_label(ReservationId::new(kr_ipc::new_uuid()));
        let widened = job_diagnostics(&jobs, &open);
        std::fs::write(&widened, b"").expect("a diagnostics file");
        std::fs::set_permissions(&widened, std::fs::Permissions::from_mode(0o644))
            .expect("readable by others");

        let marker = host.root().join("started");
        for label in [&linked, &open] {
            match detached_shell(&host, label, &format!("touch '{}'", marker.display())) {
                LaunchOutcome::NotStarted { detail } => {
                    assert!(detail.contains("diagnostics"), "{detail}");
                }
                other => {
                    panic!("a start whose diagnostics file is {label}'s was not refused: {other:?}")
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!marker.exists(), "nothing was started");
        assert_eq!(
            std::fs::read(&elsewhere).expect("the file the link names"),
            b"",
            "nothing was written through the link"
        );
    }

    /// A launchd job's definition names the same diagnostics file the detached supervisor writes,
    /// so the two keep a process's standard error in one place.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_launchd_job_writes_its_standard_error_where_a_detached_process_does() {
        let host = kr_ipc::testing::TempHost::create();
        let mut launch = launch();
        launch.jobs_directory = host.environment().jobs_dir();
        let service = launch.service();
        let definition = LaunchdSupervisor::write_job(&service, Some("Background"))
            .expect("the definition is written");
        let written = std::fs::read_to_string(&definition).expect("the definition");
        let diagnostics = job_diagnostics(&service.jobs_directory, &service.label);
        assert!(
            written.contains(&format!(
                "<key>StandardErrorPath</key>{}",
                plist_string(&diagnostics.display().to_string())
            )),
            "the definition names {}: {written}",
            diagnostics.display()
        );
    }

    /// What a child of the case checks, with the variable removed: the runner refuses a
    /// `launchctl` command that changes the manager and starts nothing, and a read reaches the
    /// program.
    #[test]
    #[ignore = "run by a child of the case with the variable removed"]
    #[cfg(unix)]
    fn the_runner_fixture_for_a_run_that_did_not_ask() {
        use kr_ipc::testing::account_launchd::{REFUSAL, VARIABLE, place_fake_in};

        assert!(
            std::env::var_os(VARIABLE).is_none(),
            "the child has the variable removed"
        );
        let folder = kr_ipc::testing::PrivateTempDir::create();
        let (program, ran) = place_fake_in(folder.path());
        let program = program.to_str().expect("a path that is text");
        let bound = std::time::Duration::from_secs(5);

        let Err(RunFailure::NotRun(detail)) =
            command_within(program, &["bootstrap", "gui/501", "/x/y.plist"], bound)
        else {
            panic!("a change that a run that did not ask is given to run is refused unrun");
        };
        assert!(detail.contains(REFUSAL), "{detail}");
        assert!(!ran.exists(), "the refused change started the program");

        command_within(program, &["print", "gui/501"], bound).expect("a read is run");
        assert!(ran.exists(), "a read did not reach the program");
    }

    /// The controller's runner of service-manager commands refuses a `launchctl` command that
    /// changes the manager when the run did not ask, without starting the program.
    #[test]
    #[cfg(unix)]
    fn the_controllers_runner_refuses_a_launchctl_change_it_is_asked_to_run_when_the_run_did_not_ask()
     {
        let child = kr_ipc::testing::account_launchd::run_fixture(
            concat!(
                module_path!(),
                "::the_runner_fixture_for_a_run_that_did_not_ask"
            ),
            None,
        );
        assert!(
            child.passed,
            "the runner of a run that did not ask:\n{}",
            child.log
        );
    }

    /// What a child of the case checks, with a stand-in named: the runner has no stand-in to give a
    /// command, so it starts nothing, neither the program it was given nor the stand-in.
    #[test]
    #[ignore = "run by a child of the case with a stand-in named"]
    #[cfg(unix)]
    fn the_runner_fixture_for_a_run_that_names_a_stand_in() {
        kr_ipc::testing::manager_stand_in::assert_runner_refuses_a_manager_program_beside_a_stand_in(
            |program| {
                command_within(
                    program.to_str().expect("a path that is text"),
                    &["print", "gui/501"],
                    std::time::Duration::from_secs(5),
                )
                .is_ok()
            },
        );
    }

    /// What a child of the case checks, in a marked installation with the variable removed: the
    /// runner starts nothing.
    #[test]
    #[ignore = "run by a child of the case, copied into a marked folder, with the variable removed"]
    #[cfg(unix)]
    fn the_runner_fixture_for_a_marked_installation_with_no_variable() {
        kr_ipc::testing::manager_stand_in::assert_runner_refuses_a_marked_installation_with_no_variable(
            |program| {
                command_within(
                    program.to_str().expect("a path that is text"),
                    &["print", "gui/501"],
                    std::time::Duration::from_secs(5),
                )
                .is_ok()
            },
        );
    }

    /// The controller's runner of service-manager commands starts nothing in a run that names a
    /// stand-in, and nothing in a marked installation whose run lost the variable: it has no
    /// stand-in to give a command, and the real program is refused for every verb.
    #[test]
    #[cfg(unix)]
    fn the_controllers_runner_starts_no_service_manager_program_in_a_held_run() {
        let folder = kr_ipc::testing::PrivateTempDir::create();
        let stand_in = kr_ipc::testing::manager_stand_in::place_installation(folder.path());
        let named = kr_ipc::testing::manager_stand_in::run_fixture(
            concat!(
                module_path!(),
                "::the_runner_fixture_for_a_run_that_names_a_stand_in"
            ),
            Some(stand_in.as_os_str()),
            None,
        );
        assert!(
            named.passed,
            "the runner of a run that names a stand-in:\n{}",
            named.log
        );
        let marked = kr_ipc::testing::PrivateTempDir::create();
        let _ = kr_ipc::testing::manager_stand_in::place_installation(marked.path());
        let lost = kr_ipc::testing::manager_stand_in::run_fixture(
            concat!(
                module_path!(),
                "::the_runner_fixture_for_a_marked_installation_with_no_variable"
            ),
            None,
            Some(marked.path()),
        );
        assert!(
            lost.passed,
            "the runner of a marked installation with no variable:\n{}",
            lost.log
        );
    }
}
