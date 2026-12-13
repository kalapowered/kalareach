//! The whole host path, with real processes.
//!
//! A control daemon, a worker it started, a real shell in a real pseudo-terminal, and the things
//! the specification says must survive: a daemon that restarts while the shell is producing
//! output, a session limit that refuses before anything is spawned, and a create token that is
//! retried.
//!
//! Every path these tests use is on the internal disk: the worker is copied there before it is
//! started, and the host gives it a working directory of its own there rather than letting it
//! inherit this process's. A process a service manager launches is its own identity to the
//! operating system, and one that reaches a removable volume asks the person sitting at the
//! machine for permission; a test suite must never do that, so every create checks what the
//! kernel actually gave the process it started, where the platform can be asked for it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use kr_controller::registry::Registry;
use kr_controller::service::{Controller, ControllerSetup};
#[cfg(unix)]
use kr_controller::supervision::DetachedSupervisor;
use kr_controller::supervision::{LaunchOutcome, ServiceLaunch, WorkerLaunch, WorkerSupervisor};
use kr_crypto::store::{StoreSelection, open_store_in};
use kr_ipc::client::LocalClient;
use kr_ipc::endpoint::Listener;
use kr_ipc::testing::started_environment::StartedEnvironment;
use kr_ipc::verify::ControllerIdentity;
use kr_protocol::envelope::ActionTarget;
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{ActionId, BuildId, EnvironmentId, SessionId};
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::Method;
use kr_protocol::scalars::Nullable;
use kr_protocol::session::{
    Presentation, SessionCloseParams, SessionCloseResult, SessionCreateParams, SessionCreateResult,
    SessionListParams, SessionListResult, SessionState, ShellMode,
};

#[cfg(unix)]
#[path = "host/prepare_start.rs"]
mod prepare_start;

#[path = "../../kr-controller/tests/teardown/mod.rs"]
#[allow(
    clippy::disallowed_methods,
    reason = "the shared teardown says its progress on the test's own error output"
)]
mod teardown;

/// Starts the worker through this host's own supervisor, and names its package root.
///
/// A test that wants the worker to look somewhere else has to say so in the launch: the variable
/// is added to what the launch sets for the worker, which every supervisor here gives the process
/// it starts (on Windows with the environment the Task Scheduler builds for the user, and not the
/// daemon's).
#[derive(Debug)]
struct WorkerWithPackageRoot {
    packages: PathBuf,
    inner: Box<dyn WorkerSupervisor>,
}

impl WorkerSupervisor for WorkerWithPackageRoot {
    fn start(&self, launch: &WorkerLaunch) -> LaunchOutcome {
        let mut told = launch.clone();
        told.desktop_environment.push((
            kr_shell_integration::host::package::PACKAGE_ROOT_VARIABLE.to_owned(),
            self.packages.display().to_string(),
        ));
        self.inner.start(&told)
    }

    fn describe(&self) -> &'static str {
        "this host's supervisor, with the worker told where this test's packages are"
    }

    fn readiness(&self) -> kr_controller::supervision::Readiness {
        self.inner.readiness()
    }
}

/// Starts the worker through this host's own supervisor with a variable of the host's own in its
/// environment, which every process the worker starts without clearing its environment inherits,
/// whatever becomes of that process's parent.
#[cfg(unix)]
#[derive(Debug)]
struct MarkedWorkers {
    /// The variable and its value, joined as the environment holds them.
    marker: (String, String),
    inner: Box<dyn WorkerSupervisor>,
}

#[cfg(unix)]
impl WorkerSupervisor for MarkedWorkers {
    fn start(&self, launch: &WorkerLaunch) -> LaunchOutcome {
        let mut told = launch.clone();
        told.desktop_environment.push(self.marker.clone());
        self.inner.start(&told)
    }

    fn start_service(&self, launch: &ServiceLaunch) -> LaunchOutcome {
        self.inner.start_service(launch)
    }

    fn describe(&self) -> &'static str {
        "this host's supervisor, with the worker's environment marked"
    }

    fn readiness(&self) -> kr_controller::supervision::Readiness {
        self.inner.readiness()
    }
}

/// Starts the worker through this host's own supervisor, and tells it a runtime directory that is
/// not the daemon's.
///
/// The worker builds the addresses of its own below the runtime directory it is told, as the daemon
/// builds its addresses below its own, so a case that needs the worker's address to be longer than
/// the daemon's says so in the launch.
#[cfg(unix)]
#[derive(Debug)]
struct WorkersWithARuntimeRoot {
    root: PathBuf,
    inner: Box<dyn WorkerSupervisor>,
}

#[cfg(unix)]
impl WorkerSupervisor for WorkersWithARuntimeRoot {
    fn start(&self, launch: &WorkerLaunch) -> LaunchOutcome {
        let mut told = launch.clone();
        told.runtime_directory = self.root.clone();
        self.inner.start(&told)
    }

    fn start_service(&self, launch: &ServiceLaunch) -> LaunchOutcome {
        self.inner.start_service(launch)
    }

    fn describe(&self) -> &'static str {
        "this host's supervisor, with the worker told a runtime directory of its own"
    }

    fn readiness(&self) -> kr_controller::supervision::Readiness {
        self.inner.readiness()
    }
}

/// One request the daemon made of its supervisor.
#[derive(Clone, Debug)]
struct Launch {
    /// What was asked for.
    what: Requested,
    /// For a worker, what the environment's registry held for its session at that moment, read
    /// from the database on disk through a connection of its own: the reservation's phase and its
    /// create token, or why nothing could be read.
    reserved: Option<String>,
}

/// What the daemon asked its supervisor to start.
///
/// A worker's program is compared as a path, one component at a time, and not as text. The daemon
/// resolves the program it is given before it launches it, and resolving drops what changes only
/// the spelling, such as a doubled separator in the temporary directory this host was made under.
/// Two spellings of one path are the same program.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Requested {
    /// A session's worker, by its program.
    Worker(PathBuf),
    /// A separately supervised service, such as the plugin runtime, by its label.
    Service(String),
}

/// Starts what this host's supervisor starts, and keeps a list of every request.
///
/// A worker and a separately supervised service, such as the plugin runtime, are both started
/// through the daemon's supervisor, so the list is everything the daemon asked the platform to run
/// for this environment.
#[derive(Debug)]
struct RecordingSupervisor {
    launched: Arc<std::sync::Mutex<Vec<Launch>>>,
    registry: PathBuf,
    inner: Box<dyn WorkerSupervisor>,
}

impl RecordingSupervisor {
    fn note(&self, launch: Launch) {
        self.launched
            .lock()
            .expect("the launch list is not poisoned")
            .push(launch);
    }

    /// The durable reservation for `session_id`, as another reader of the database sees it.
    fn reserved(&self, session_id: SessionId) -> String {
        rusqlite::Connection::open_with_flags(
            &self.registry,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .and_then(|connection| {
            connection.query_row(
                "SELECT phase, lower(hex(create_token)) FROM reservations WHERE session_id = ?1",
                [session_id.get().as_bytes().as_slice()],
                |row| {
                    Ok(format!(
                        "{} {}",
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?
                    ))
                },
            )
        })
        .unwrap_or_else(|error| format!("nothing readable: {error}"))
    }
}

impl WorkerSupervisor for RecordingSupervisor {
    fn start(&self, launch: &WorkerLaunch) -> LaunchOutcome {
        self.note(Launch {
            what: Requested::Worker(launch.program.clone()),
            reserved: Some(self.reserved(launch.session_id)),
        });
        self.inner.start(launch)
    }

    fn start_service(&self, launch: &ServiceLaunch) -> LaunchOutcome {
        self.note(Launch {
            what: Requested::Service(launch.label.clone()),
            reserved: None,
        });
        self.inner.start_service(launch)
    }

    fn describe(&self) -> &'static str {
        "this host's supervisor, with every request remembered"
    }

    fn readiness(&self) -> kr_controller::supervision::Readiness {
        self.inner.readiness()
    }
}

/// A pipe that is the standard error of every worker a daemon starts, and that nothing reads.
///
/// A standard error that has stopped draining is a pipe nobody reads or a journal that has stalled:
/// a write to it waits for a reader and nothing can cancel the wait. The workers are children of
/// this test, so it can see one end.
#[cfg(unix)]
#[derive(Debug)]
struct HeldStandardError {
    /// The end the workers write to, kept so that the case can fill the pipe.
    writer: std::io::PipeWriter,
    /// The end nothing reads while a case holds the pipe full, kept so that a write waits for a
    /// reader and is not refused. A case that lets the workers' lines drain reads what is there.
    /// None for a pipe whose reading end is closed, which refuses every write.
    reader: Option<std::io::PipeReader>,
    /// The workers this pipe was given to.
    workers: std::sync::Mutex<Vec<std::process::Child>>,
}

#[cfg(unix)]
impl HeldStandardError {
    /// A pipe whose reading end is closed, so that every write to it is refused.
    fn refusing() -> Arc<Self> {
        let (_, writer) = std::io::pipe().expect("a pipe");
        Arc::new(Self {
            writer,
            reader: None,
            workers: std::sync::Mutex::default(),
        })
    }

    fn new() -> Arc<Self> {
        use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};

        let (reader, writer) = std::io::pipe().expect("a pipe");
        // Only the end this case reads is made to return when the pipe is empty: the workers
        // write to the other end, which stays as it is.
        let flags = fcntl_getfl(&reader).expect("the flags of the pipe");
        fcntl_setfl(&reader, flags | OFlags::NONBLOCK).expect("a read that does not wait");
        Arc::new(Self {
            writer,
            reader: Some(reader),
            workers: std::sync::Mutex::default(),
        })
    }

    /// Fills the pipe to the last byte, so that the next write to it waits for a reader.
    ///
    /// The workers hold the same end of the pipe as `writer`, so its flags are theirs too. This is
    /// done while a worker has nothing to say, and `fill_pipe` restores the flags before it
    /// returns.
    fn fill(&self) {
        fill_pipe(&self.writer);
    }

    /// What the workers have written to the pipe and nothing has read.
    fn said(&self) -> String {
        let Some(reader) = &self.reader else {
            return String::new();
        };
        let mut said = Vec::new();
        let mut chunk = [0_u8; 4096];
        loop {
            match rustix::io::read(reader, &mut chunk) {
                Ok(0) | Err(rustix::io::Errno::AGAIN) => break,
                Ok(count) => said.extend_from_slice(&chunk[..count]),
                Err(error) => panic!("reading the pipe: {error}"),
            }
        }
        String::from_utf8_lossy(&said).into_owned()
    }

    /// Whether a worker was started with this pipe and every one has ended with success.
    fn every_worker_ended_well(&self) -> bool {
        let mut workers = self.workers.lock().expect("the list is not poisoned");
        !workers.is_empty()
            && workers.iter_mut().all(|worker| {
                worker
                    .try_wait()
                    .expect("polls the worker")
                    .is_some_and(|status| status.success())
            })
    }
}

/// Fills a pipe to the last byte, so that the next write to it waits for a reader. The pipe's flags
/// are restored before this returns.
#[cfg(unix)]
fn fill_pipe(writer: &std::io::PipeWriter) {
    use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};

    let flags = fcntl_getfl(writer).expect("the flags of the pipe");
    fcntl_setfl(writer, flags | OFlags::NONBLOCK).expect("a write that does not wait");
    for chunk in [1024_usize, 1] {
        let bytes = vec![b'.'; chunk];
        loop {
            match rustix::io::write(writer, &bytes) {
                Ok(_) => {}
                Err(rustix::io::Errno::AGAIN) => break,
                Err(error) => panic!("filling the pipe: {error}"),
            }
        }
    }
    fcntl_setfl(writer, flags).expect("a write that waits again");
}

/// Starts each worker as a process of this test with the standard error of [`HeldStandardError`],
/// as the detached supervisor does with a diagnostics file.
#[cfg(unix)]
#[derive(Debug)]
struct WorkersOnAHeldStandardError(Arc<HeldStandardError>);

#[cfg(unix)]
impl WorkerSupervisor for WorkersOnAHeldStandardError {
    fn start(&self, launch: &WorkerLaunch) -> LaunchOutcome {
        let service = launch.service();
        let started = self
            .0
            .writer
            .try_clone()
            .and_then(|standard_error| {
                std::process::Command::new(&service.program)
                    .args(&service.arguments)
                    .current_dir(&service.working_directory)
                    .envs(launch.desktop_environment.iter().map(|(n, v)| (n, v)))
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(standard_error)
                    .spawn()
            })
            .map(|worker| {
                let pid = worker.id();
                self.0
                    .workers
                    .lock()
                    .expect("the list is not poisoned")
                    .push(worker);
                pid
            });
        match started {
            Ok(pid) => kr_controller::supervision::settle(pid),
            Err(error) => LaunchOutcome::NotStarted {
                detail: error.to_string(),
            },
        }
    }

    fn describe(&self) -> &'static str {
        "this host's supervisor, with a standard error nothing reads"
    }
}

struct Host {
    /// The host tree, which ends every worker its daemon started before it goes.
    temp: teardown::Tree,
    /// The environment's scheduled task, through which a Windows daemon here starts each worker.
    /// Declared after the tree, so it is removed once the tree has ended what was started;
    /// removing it would not end a running worker in any case.
    #[cfg(windows)]
    task: kr_controller::supervision::windows::testing::TestTask,
    worker: PathBuf,
    environment_id: EnvironmentId,
    /// Where this daemon looks for qualified shell packages, when a test gives it an installation.
    shell_packages: Option<PathBuf>,
    /// Where the worker this daemon starts looks for its own, when a test gives it one.
    worker_packages: Option<PathBuf>,
    /// Everything the daemon asked its supervisor to start, when a test keeps the list.
    launched: Option<Arc<std::sync::Mutex<Vec<Launch>>>>,
    /// Whether the daemon starts its workers through the supervisor the shipping daemon chooses on
    /// this platform, rather than as detached processes of its own. Windows has one start only.
    #[cfg(not(windows))]
    platform_service: bool,
    /// The standard error of the workers this daemon starts, when a test gives them a pipe nobody
    /// reads.
    #[cfg(unix)]
    standard_error: Option<Arc<HeldStandardError>>,
    /// The variable, with a value no other process has, that the workers this daemon starts are
    /// given, when a test looks for what they started by it.
    #[cfg(unix)]
    lineage: Option<(String, String)>,
    /// The runtime directory the workers this daemon starts are told, when a test gives them one
    /// that is not the daemon's.
    #[cfg(unix)]
    worker_runtime_root: Option<PathBuf>,
}

impl Host {
    fn create() -> Self {
        let temp = teardown::Tree::create();
        let environment_id = temp.environment_id();
        // The worker is copied to the internal disk before it is started. The build tree may live
        // on a removable volume, and a launched process that reaches one prompts the person at the
        // machine for permission. The copy is started once here, where nothing is timed, so the
        // operating system's check of a new executable is not paid inside a create's rendezvous.
        let worker = temp.root().join(if cfg!(windows) {
            "kr-worker.exe"
        } else {
            "kr-worker"
        });
        kr_ipc::testing::place_and_start_once(
            std::path::Path::new(env!("CARGO_BIN_EXE_kr-worker")),
            &worker,
            &["--version"],
        );
        #[cfg(windows)]
        let task = kr_controller::supervision::windows::testing::TestTask::register(
            &temp.environment(),
            &kr_controller::supervision::windows::testing::built_binary("kr-controller")
                .unwrap_or_else(|missing| panic!("{missing}")),
        )
        .unwrap_or_else(|failure| panic!("the environment's task: {failure}"));
        Self {
            #[cfg(windows)]
            task,
            temp,
            worker,
            environment_id,
            shell_packages: None,
            worker_packages: None,
            launched: None,
            #[cfg(not(windows))]
            platform_service: false,
            #[cfg(unix)]
            standard_error: None,
            #[cfg(unix)]
            lineage: None,
            #[cfg(unix)]
            worker_runtime_root: None,
        }
    }

    /// The supervisor this host's daemon starts workers through.
    ///
    /// On Windows, the one the shipping daemon chooses: the environment's scheduled task, whose
    /// starter creates each worker outside the jobs this daemon runs in, which under `cargo test`
    /// are a job that kills its members when it closes and forbids breakaway. Where no user is
    /// signed in, the same type over the task a host with no session registers. Elsewhere, a
    /// detached process of the daemon's own, or the platform's service manager when a test asks.
    fn platform_supervisor(&self) -> Box<dyn WorkerSupervisor> {
        #[cfg(unix)]
        if let Some(held) = &self.standard_error {
            return Box::new(WorkersOnAHeldStandardError(Arc::clone(held)));
        }
        #[cfg(windows)]
        {
            self.task.product_supervisor(&self.paths())
        }
        #[cfg(not(windows))]
        {
            if self.platform_service {
                kr_controller::supervision::detect(&self.paths(), &self.worker)
            } else {
                Box::new(DetachedSupervisor::new())
            }
        }
    }

    /// Starts the daemon's workers through the supervisor the shipping daemon chooses here.
    #[cfg(not(windows))]
    fn through_the_platform(mut self) -> Self {
        self.platform_service = true;
        self
    }

    /// Windows has one start, the environment's task, which is what the shipping daemon chooses.
    #[cfg(windows)]
    fn through_the_platform(self) -> Self {
        self
    }

    /// Starts the daemon's workers with a standard error that a case can fill and nothing reads.
    #[cfg(unix)]
    fn with_a_standard_error_nobody_reads(mut self) -> Self {
        self.standard_error = Some(HeldStandardError::new());
        self
    }

    /// Gives each worker this daemon starts a variable in its environment that nothing else on the
    /// machine has, so that a case can find what the worker started by it.
    #[cfg(unix)]
    fn marking_workers(mut self) -> Self {
        self.lineage = Some((
            "KR_TEST_WORKER_LINEAGE".to_owned(),
            kr_ipc::new_uuid().to_string(),
        ));
        self
    }

    /// Tells the workers this daemon starts to build their addresses below `root`, and not below
    /// the daemon's own runtime directory.
    #[cfg(unix)]
    fn with_a_runtime_root_for_workers(mut self, root: PathBuf) -> Self {
        self.worker_runtime_root = Some(root);
        self
    }

    /// Makes this environment's record of the processes its daemon and workers create, which the
    /// product writes to wherever a test has made one, before the daemon starts.
    fn recording_creations(self) -> Self {
        kr_ipc::testing::created::begin(self.paths().state_dir())
            .expect("makes the record of what is created");
        self
    }

    /// Everything the daemon and its workers have created for this environment, in the order each
    /// wrote it.
    fn creations(&self) -> Vec<kr_ipc::testing::created::Created> {
        kr_ipc::testing::created::read(self.paths().state_dir())
            .unwrap_or_else(|error| panic!("{error}"))
    }

    /// The supervisor the daemon starts workers through: `inner`, and with the environment marked
    /// where the host asks for it.
    fn with_the_marking(&self, inner: Box<dyn WorkerSupervisor>) -> Box<dyn WorkerSupervisor> {
        #[cfg(unix)]
        if let Some(marker) = &self.lineage {
            return Box::new(MarkedWorkers {
                marker: marker.clone(),
                inner,
            });
        }
        inner
    }

    /// The supervisor the daemon starts workers through: `inner`, and with the runtime directory
    /// the workers are told changed where the host asks for it.
    fn with_the_runtime_root(&self, inner: Box<dyn WorkerSupervisor>) -> Box<dyn WorkerSupervisor> {
        #[cfg(unix)]
        if let Some(root) = &self.worker_runtime_root {
            return Box::new(WorkersWithARuntimeRoot {
                root: root.clone(),
                inner,
            });
        }
        inner
    }

    /// Starts the daemon's workers with a standard error whose reading end is closed, so that every
    /// write to it is refused.
    #[cfg(unix)]
    fn with_a_standard_error_that_refuses(mut self) -> Self {
        self.standard_error = Some(HeldStandardError::refusing());
        self
    }

    /// The pipe the workers write their standard error to.
    #[cfg(unix)]
    fn held_standard_error(&self) -> &HeldStandardError {
        self.standard_error
            .as_ref()
            .expect("this host gives its workers a standard error nothing reads")
    }

    /// Installs a qualified Zsh package for the daemon, and none for the worker.
    ///
    /// The daemon is told where this installation's packages are, so a managed create naming that
    /// shell is admitted. The package it resolves travels to the worker, and the binary that
    /// package names cannot be executed, so the worker starts, claims its reservation, fails to
    /// start the root shell and says so. Everything here is this test's own: nothing depends on
    /// what the machine happens to have installed.
    /// Keeps a list of everything the daemon asks its supervisor to start.
    fn recording_launches(mut self) -> Self {
        self.launched = Some(Arc::default());
        self
    }

    /// Every request the daemon has made of its supervisor so far.
    fn requests(&self) -> Vec<Launch> {
        self.launched
            .as_ref()
            .expect("this host keeps a list of launches")
            .lock()
            .expect("the launch list is not poisoned")
            .clone()
    }

    /// What the daemon has asked its supervisor to start so far.
    fn launches(&self) -> Vec<Requested> {
        self.requests()
            .into_iter()
            .map(|launch| launch.what)
            .collect()
    }

    fn with_shell_package(self) -> Self {
        self.shell_package(false)
    }

    /// Installs a qualified Zsh package whose shell starts and stays, and never says a word to the
    /// worker: a session that cannot qualify, as one whose profile never opens the bridge is.
    ///
    /// The shell writes its process identifier to [`Self::silent_shell_pid_file`] and ignores the
    /// signals that ask a process to stop, so that it goes only when the worker forces it, and a
    /// case can tell whether it has gone. It ends of its own accord after two minutes.
    fn with_a_silent_shell_package(self) -> Self {
        self.shell_package(true)
    }

    /// Where the silent shell writes its process identifier.
    fn silent_shell_pid_file(&self) -> PathBuf {
        self.temp.root().join("silent-shell.pid")
    }

    fn shell_package(mut self, silent: bool) -> Self {
        use kr_shell_integration::contract::qualification::ShellKind;
        use kr_shell_integration::host::package::{
            CURRENT_BASENAME, MANIFEST_BASENAME, PackageManifest, PackageShell, PackageStartupEntry,
        };

        let identity = "identity-1";
        let root = self.temp.root().join("packages");
        let directory = root.join(ShellKind::Zsh.as_str()).join(identity);
        std::fs::create_dir_all(directory.join("bin")).expect("creates the package");
        let executable = directory.join("bin").join("zsh");
        if silent {
            let script = directory.join("bin").join("silent.sh");
            std::fs::write(
                &script,
                format!(
                    "#!/bin/sh\necho $$ > '{}'\ntrap '' HUP INT TERM QUIT\ni=0\n\
                     while [ $i -lt 120 ]; do sleep 1; i=$((i+1)); done\n",
                    self.silent_shell_pid_file().display()
                ),
            )
            .expect("writes the shell");
            kr_ipc::testing::place_program(&script, &executable);
        } else {
            kr_ipc::testing::place_program(std::path::Path::new("/bin/cat"), &executable);
            // A file the package record can name and the worker cannot run. Both the daemon's
            // check and the worker's read ask whether the executable is a file, which it is; what
            // fails is starting it, which is the worker's own work and the only part of it this
            // test is about.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;

                std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o600))
                    .expect("a program this worker cannot execute");
            }
        }
        std::fs::create_dir_all(directory.join("startup")).expect("creates the entry directory");
        std::fs::write(
            directory.join("startup/entry"),
            b"# the package's own entry\n",
        )
        .expect("writes the entry");
        let manifest = PackageManifest {
            identity: identity.to_owned(),
            shell: PackageShell {
                kind: ShellKind::Zsh,
                executable,
                upstream_version: "5.9".to_owned(),
                editor_abi: "zle-5.9".to_owned(),
                integration_version: "1".to_owned(),
                patches: Vec::new(),
                modules: Vec::new(),
            },
            startup_entry: PackageStartupEntry {
                file: "startup/entry".to_owned(),
            },
            flags: kr_shell_integration::host::package::PackageFlags::section_seven(ShellKind::Zsh),
            launch: kr_shell_integration::host::package::PackageLaunch::default(),
        };
        std::fs::write(
            directory.join(MANIFEST_BASENAME),
            serde_json::to_string(&manifest).expect("encodes"),
        )
        .expect("writes the record");
        std::fs::write(
            root.join(ShellKind::Zsh.as_str()).join(CURRENT_BASENAME),
            identity,
        )
        .expect("names the identity this installation uses");

        // Where the worker this daemon starts looks for its own packages: a directory this test
        // made and left empty. The value is set on the child rather than on this process, whose
        // environment every other test in this binary shares. A managed create carries the
        // package the daemon resolved, so this decides nothing for one; what it does is keep the
        // worker away from the installation's own root on every other path.
        let empty = self.temp.root().join("no-packages");
        std::fs::create_dir_all(&empty).expect("creates an empty package root");
        self.worker_packages = Some(empty);
        self.shell_packages = Some(root);
        self
    }

    /// Records an install of Zsh's startup entry, as `kr shell install` leaves it: the entry in a
    /// file of the person's, and that file in the installation's record.
    fn with_the_startup_entry(self) -> Self {
        use kr_shell_integration::contract::qualification::ShellKind;
        use kr_shell_integration::host::startup::{
            ENTRY_WRITTEN, EntryRecord, Placement, StartupTarget, entry, install,
        };

        let home = self.temp.root().join("home");
        std::fs::create_dir_all(&home).expect("creates the person's home");
        let zshrc = home.join(".zshrc");
        let record = EntryRecord::in_state_directory(self.paths().state_root());
        let target = StartupTarget {
            kind: ShellKind::Zsh,
            path: zshrc.clone(),
            reason: "the file this host's test writes",
            shared: false,
            placement: Placement::End,
        };
        let body = entry(&target, Path::new("startup/entry"), false).expect("the path is text");
        install(&zshrc, &body, &target.placement, &record).expect("the entry goes in");
        let writers = kr_ipc::install::hold_writers(
            &kr_ipc::install::Writing::in_roots(self.temp.root(), self.temp.root()),
            &mut || {},
        )
        .expect("a test outside a store holds nothing");
        let permit = writers.permit(&ENTRY_WRITTEN).expect("permitted");
        record
            .hold(&permit)
            .expect("holds the record")
            .add(ShellKind::Zsh, &[zshrc])
            .expect("records the file");
        self
    }

    fn paths(&self) -> kr_ipc::paths::EnvironmentPaths {
        self.temp.environment()
    }

    async fn start(&self) -> RunningDaemon {
        let environment = self.paths();
        // The daemon this one replaces may not have let go of the environment yet, which the start
        // waits out: what a restart test asserts is that the replacement takes the environment
        // over, not how soon the runtime drops the last reference to the one before it. Anything
        // else fails at once.
        let started = std::time::Instant::now();
        kr_controller::testing::taken_over(|| {
            let inner: Box<dyn WorkerSupervisor> =
                match (self.worker_packages.clone(), self.launched.clone()) {
                    (Some(packages), _) => Box::new(WorkerWithPackageRoot {
                        packages,
                        inner: self.platform_supervisor(),
                    }),
                    (None, Some(launched)) => Box::new(RecordingSupervisor {
                        launched,
                        registry: environment.registry_database(),
                        inner: self.platform_supervisor(),
                    }),
                    (None, None) => self.platform_supervisor(),
                };
            let supervisor = self
                .temp
                .supervisor(self.with_the_runtime_root(self.with_the_marking(inner)));
            start_daemon(
                self.temp.root(),
                &environment,
                supervisor,
                self.worker.clone(),
                self.shell_packages.clone(),
            )
        })
        .await
        .unwrap_or_else(|error| {
            panic!(
                "the daemon did not start in {:.1?}: {error}",
                started.elapsed()
            )
        })
    }

    async fn client(&self) -> LocalClient {
        LocalClient::connect(
            &self.paths().controller_endpoint().expect("an endpoint"),
            LocalClientKind::Cli,
            build(),
        )
        .await
        .expect("connects to the daemon")
    }
}

/// Starts a control daemon for `environment`, starting its workers through `supervisor`, and
/// serves its rendezvous and client endpoints.
///
/// The daemon's sessions run a login shell, so before any endpoint exists it is given the
/// environment of `tree`, the host's own tree, as the one a session started with the host's
/// environment has: a home inside the tree, not the person's. A create of this suite carries its
/// creator's snapshot (see `create_params`), so no session of the suite takes the host's
/// environment today; the setting keeps a later invisible or app create from the person's home.
async fn start_daemon(
    tree: &Path,
    environment: &kr_ipc::paths::EnvironmentPaths,
    supervisor: Box<dyn WorkerSupervisor>,
    worker: PathBuf,
    shell_packages: Option<PathBuf>,
) -> kr_controller::Result<RunningDaemon> {
    let environment_id = environment.environment_id();
    let secrets = environment.secrets_dir();
    let controller = Controller::start(ControllerSetup {
        paths: environment.clone(),
        environment_id,
        identity: Box::new(move || {
            let store = open_store_in(&secrets).expect("a secret store");
            Ok(
                ControllerIdentity::open(store.store.as_ref(), environment_id, false)
                    .expect("an identity"),
            )
        }),
        secret_store: StoreSelection::File,
        boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
        supervisor,
        worker_program: worker,
        build_id: build(),
        release: "0".to_owned(),
        shell_packages,
        terminal: Box::new(kr_controller::supervision::NoTerminal),
    })
    .await?;
    controller.set_host_environment(StartedEnvironment::within(tree).host_variables());
    let rendezvous = Listener::bind(&environment.rendezvous_endpoint().expect("an endpoint"))
        .expect("binds the rendezvous");
    let clients = Listener::bind(&environment.controller_endpoint().expect("an endpoint"))
        .expect("binds the client endpoint");
    let generation = controller.generation();
    let serving = vec![
        tokio::spawn(Arc::clone(&controller).serve_rendezvous(rendezvous)),
        tokio::spawn(Arc::clone(&controller).serve_clients(clients)),
    ];
    Ok(RunningDaemon {
        controller,
        serving,
        generation,
    })
}

/// A control daemon that is running, and the tasks that are serving for it.
///
/// Stopping one in a test is the same thing as the process exiting: the tasks end, the last
/// reference goes, and the environment's singleton lock is released with it.
struct RunningDaemon {
    controller: Arc<Controller>,
    serving: Vec<tokio::task::JoinHandle<kr_controller::Result<()>>>,
    generation: kr_protocol::ids::ControllerGeneration,
}

impl RunningDaemon {
    /// Ends this daemon the way its process exiting would.
    async fn stop(self) {
        for task in &self.serving {
            task.abort();
        }
        for task in self.serving {
            let _ = task.await;
        }
        drop(self.controller);
        // The lock is released when the last reference goes, and references the runtime still has
        // to drop, or a task this test never awaited, can keep it a moment longer. The next start
        // waits for it rather than assuming a fixed delay is enough.
    }
}

/// How long a wait for something to appear is given.
///
/// A liveness wait is not a measurement. What it is for is to fail when something never happens,
/// and every second above that is patience rather than looseness: these suites run beside each
/// other and beside other work, and a host that needs half a minute to publish a closure record is
/// slow rather than broken. Thirty seconds was inside the range the slowest reference hosts reach,
/// which turned each of these waits into a coin toss; two minutes is outside it. The poll intervals
/// are unchanged, so a wait that succeeds costs what it always did, and each failure says how long
/// it actually waited.
const LIVENESS_DEADLINE: std::time::Duration = std::time::Duration::from_secs(120);

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

/// A shell that prints a marker and then waits, so its output is observable and it does not exit.
/// It works in `root`, the host's tree, and has the home folder that tree holds: every create of
/// this suite is made here, and a session's login shell with no home reads the account's own.
fn create_params(environment_id: EnvironmentId, root: &Path) -> SessionCreateParams {
    SessionCreateParams {
        environment_id,
        presentation: Presentation::Attach,
        shell: Nullable::some(kr_worker::testing::posix_shell()),
        shell_mode: ShellMode::NativeCompat,
        cwd: Nullable::some(root.display().to_string()),
        dimensions: Nullable::null(),
        worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
        palette: Nullable::null(),
        environment_snapshot: vec![
            kr_protocol::session::EnvironmentVariable {
                name: "PATH".to_owned(),
                value: "/usr/bin:/bin".to_owned(),
            },
            kr_protocol::session::EnvironmentVariable {
                name: "PS1".to_owned(),
                value: String::new(),
            },
        ]
        .into_iter()
        .chain(StartedEnvironment::within(root).snapshot_home())
        .collect(),
        launch_profile: kr_protocol::session::LaunchProfile::default(),
        terminal: Nullable::null(),
    }
}

async fn create(client: &mut LocalClient, host: &Host) -> SessionCreateResult {
    create_with(client, host, &[]).await
}

/// Creates a session whose shell is also given `extra` variables.
async fn create_with(
    client: &mut LocalClient,
    host: &Host,
    extra: &[(&str, &str)],
) -> SessionCreateResult {
    let mut params = create_params(host.environment_id, host.temp.root());
    params
        .environment_snapshot
        .extend(
            extra
                .iter()
                .map(|(name, value)| kr_protocol::session::EnvironmentVariable {
                    name: (*name).to_owned(),
                    value: (*value).to_owned(),
                }),
        );
    let outcome = client
        .mutate(
            Method::SessionCreate,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &params,
        )
        .await
        .expect("the call reaches the daemon");
    let created: SessionCreateResult = outcome
        .map(|value| value.to_typed().expect("decodes"))
        .unwrap_or_else(|error| panic!("the create failed: {error}"));
    runs_where_the_host_put_it(host, created.session.session_id);
    created
}

/// Returns the working directory the operating system gave a running process.
///
/// Read from the process table rather than from anything this test arranged: what is being checked
/// is what the process actually got, and a launch that quietly inherited a directory looks exactly
/// like one that was given the right one until the kernel is asked. Linux and macOS answer that
/// for another process, and a refusal to answer fails here. Windows has no supported query for
/// another process's working directory, so this is not built there.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn working_directory_of(pid: u32) -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/{pid}/cwd")).unwrap_or_else(|error| {
            panic!("the working directory of process {pid} could not be read: {error}")
        })
    }
    #[cfg(target_os = "macos")]
    {
        let output = std::process::Command::new("/usr/sbin/lsof")
            .args(["-a", "-d", "cwd", "-p", &pid.to_string(), "-Fn"])
            .output()
            .unwrap_or_else(|error| panic!("the process table could not be read: {error}"));
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .find_map(|line| line.strip_prefix('n').map(PathBuf::from))
            .unwrap_or_else(|| {
                panic!("the process table named no working directory for process {pid}")
            })
    }
}

/// Asserts that the worker this host started runs in the directory the host gave it.
///
/// A worker is deliberately not a child of the process that asked for it, so it inherits nothing
/// worth having: a directory inherited from the daemon belongs to whoever started the daemon, and
/// on this machine that is a build tree on a removable volume. A process holding one open is a
/// volume the person at the machine cannot eject and, on macOS, a permission prompt for every
/// rebuilt binary.
///
/// On Linux and macOS the kernel's own answer for the running worker is compared. Windows has no
/// supported query for another process's working directory, so there what is checked is the
/// directory the host configured and the binary it started.
fn runs_where_the_host_put_it(host: &Host, session_id: SessionId) {
    let registry = Registry::open(host.paths().registry_database(), host.environment_id)
        .expect("opens the registry");
    let worker = registry
        .workers()
        .expect("reads the worker records")
        .into_iter()
        .find(|worker| worker.session_id == session_id)
        .expect("the created session has a worker record");
    let pid = u32::try_from(worker.process_identity.pid.get()).expect("a process identifier");
    let expected = std::fs::canonicalize(host.paths().worker_dir(session_id))
        .expect("the worker's own directory exists");
    // Checked whatever the process table can be asked: the directory the host configured and the
    // binary it started are both outside the workspace, which may be on a removable volume.
    let workspace = workspace_root();
    assert!(
        !expected.starts_with(&workspace),
        "no process this suite starts has a working directory inside the workspace: {}",
        expected.display()
    );
    assert!(
        !host.worker.starts_with(&workspace),
        "and the binary it started is not inside it either: {}",
        host.worker.display()
    );
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let actual = working_directory_of(pid);
        assert_eq!(
            std::fs::canonicalize(&actual).unwrap_or(actual),
            expected,
            "the worker runs in the directory the host configured"
        );
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let _ = pid;
}

/// Returns the workspace this test was built from.
fn workspace_root() -> PathBuf {
    let mut root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    // `<workspace>/crates/<crate>`.
    root.pop();
    root.pop();
    std::fs::canonicalize(&root).unwrap_or(root)
}

/// A session's shell starts under the home of the host's own tree: the startup files it reads are
/// the ones a case puts there, and the person's profile is never read or run. The home reaches the
/// shell through the creator's snapshot, which `create_params` gives it: a create from a client
/// takes that snapshot and nothing of the daemon's environment, and a shell with no home reads the
/// account's own. The case fails when the snapshot's home is not the host tree's.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sessions_shell_has_a_home_inside_the_hosts_own_tree() {
    let host = Host::create();
    let _daemon = host.start().await;
    let mut client = host.client().await;
    let created = create(&mut client, &host).await;
    let session_id = created.session.session_id;
    let dimensions = created.session.dimensions;
    drop(client);

    // The shell's echo of the line is `kr-%s|%s|%s`, so only its output reads `kr-home|`.
    let mut terminal = LocalTerminal::attach(&host, session_id, dimensions, true).await;
    terminal
        .type_line("printf 'kr-%s|%s|%s\\n' home \"$HOME\" \"$PATH\"")
        .await;
    terminal.shown("kr-home|", 1).await;
    let start = terminal.seen.find("kr-home|").expect("the shell's answer");
    let answer = terminal.seen[start..].lines().next().expect("a line");
    let mut parts = answer.trim().splitn(3, '|').skip(1);
    let home = Path::new(parts.next().expect("the home"));
    assert!(
        home.starts_with(host.temp.root()),
        "the shell's home {} is not inside the host's tree {}",
        home.display(),
        host.temp.root().display()
    );
    // What the system adds to a login shell's search path is its own; the person's profile is what
    // would put a folder of the account's home or of a removable volume on it.
    let search_path = parts.next().expect("the search path");
    let account_home = kr_ipc::paths::passwd_entry()
        .and_then(|entry| entry.home)
        .filter(|home| home != "/");
    for folder in search_path.split(':') {
        assert!(
            !Path::new(folder).starts_with("/Volumes")
                && account_home
                    .as_deref()
                    .is_none_or(|home| !Path::new(folder).starts_with(home)),
            "the shell's search path holds {folder}, which the person's profile may have put \
             there: {search_path}"
        );
    }
}

/// KR-REQ-02.03, KR-REQ-24.04: the control daemon restarting does not close the shell: the root
/// shell keeps running, the replacement advances the generation, and it rebuilds its directory by
/// finding the worker again and proving it rather than by trusting a list of processes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "on Windows the worker's rendezvous does not complete across a daemon restart yet, so the worker does not report itself in time"
)]
async fn a_daemon_restart_keeps_the_session_and_its_shell() {
    let host = Host::create();
    let first = host.start().await;
    let mut client = host.client().await;
    let created = create(&mut client, &host).await;
    assert_eq!(created.session.state, SessionState::Live);
    let session_id = created.session.session_id;
    let root = created
        .session
        .root_process
        .as_ref()
        .cloned()
        .expect("the session names its root shell");
    drop(client);

    // The daemon goes. Nothing about the session does: the worker is not this process's child, and
    // a restart is not a reason to end a shell.
    let generation = first.generation;
    first.stop().await;
    let second = host.start().await;
    assert!(
        second.generation.get() > generation.get(),
        "a replacement daemon advances the generation"
    );
    assert_eq!(
        kr_ipc::identity::process_state(&root),
        kr_ipc::identity::ProcessState::Running,
        "the root shell is still running after the daemon restarted"
    );

    let mut client = host.client().await;
    let listed: SessionListResult = client
        .request(
            Method::SessionList,
            &SessionListParams {
                environment_id: Nullable::null(),
                include_closed: false,
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the list succeeds")
        .to_typed()
        .expect("decodes");
    assert!(
        listed
            .sessions
            .iter()
            .any(|summary| summary.session_id == session_id && summary.state == SessionState::Live),
        "the replacement daemon found the session again and proved its worker"
    );
    // And the directory that worker is running in is still there. A replacement daemon sweeps
    // what no session claims, and an adopted session claims its own.
    runs_where_the_host_put_it(&host, session_id);

    close(&mut client, &host, session_id).await;
    second.stop().await;
}

/// A terminal attached on this machine the way `kr attach` attaches.
///
/// The descriptor is read from the environment's runtime directory, the worker named in it is
/// reached on its own endpoint and made to answer a challenge only it can answer, and the attach,
/// the input lease and the subscription are the worker's own. No control daemon takes part.
struct LocalTerminal {
    client: LocalClient,
    session_id: SessionId,
    attachment_id: kr_protocol::ids::AttachmentId,
    epoch: Option<kr_protocol::ids::InputLeaseEpoch>,
    sequence: u64,
    seen: String,
}

impl LocalTerminal {
    /// Attaches a terminal and subscribes it to the session's output.
    async fn attach(
        host: &Host,
        session_id: SessionId,
        dimensions: kr_protocol::session::Dimensions,
        keys: bool,
    ) -> Self {
        let mut terminal = Self::attached(host, session_id, dimensions, keys).await;
        terminal.subscribe().await;
        terminal
    }

    /// Attaches a terminal, and takes the input lease when `keys` is set, without subscribing it.
    async fn attached(
        host: &Host,
        session_id: SessionId,
        dimensions: kr_protocol::session::Dimensions,
        keys: bool,
    ) -> Self {
        use kr_protocol::attachment::{AttachMode, AttachmentCapability, SessionAttachParams};
        use kr_protocol::scalars::CanonicalSet;

        let descriptor = kr_ipc::descriptor::read_all(&host.paths())
            .expect("reads the runtime directory")
            .into_iter()
            .filter_map(|entry| entry.descriptor.ok())
            .find(|descriptor| descriptor.session_id == session_id)
            .expect("the session's descriptor is published");
        let endpoint =
            kr_ipc::paths::Endpoint::from_path(&descriptor.endpoint).expect("an endpoint");
        let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
            .await
            .expect("reaches the worker");
        client
            .verify_worker(&descriptor)
            .await
            .expect("the worker answers the descriptor's challenge");
        let target = ActionTarget {
            environment_id: descriptor.environment_id,
            session_id: Nullable::some(session_id),
            session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
            application_instance_id: Nullable::null(),
            agent_binding_revision: Nullable::null(),
        };
        let mut requested = CanonicalSet::new();
        requested.insert(AttachmentCapability::ObserveTerminal);
        requested.insert(AttachmentCapability::Input);
        let attached: kr_protocol::attachment::SessionAttachResult = client
            .mutate(
                Method::SessionAttach,
                ActionId::new(kr_ipc::new_uuid()),
                target.clone(),
                &SessionAttachParams {
                    session_id,
                    mode: AttachMode::Terminal,
                    claim_geometry: false,
                    dimensions: Nullable::some(dimensions),
                    terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                    requested,
                },
            )
            .await
            .expect("the call reaches the worker")
            .expect("the worker attaches the terminal")
            .to_typed()
            .expect("decodes");
        let attachment_id = attached.attachment.attachment_id;
        let epoch = if keys {
            let lease: kr_protocol::input::InputAcquireResult = client
                .mutate(
                    Method::InputAcquire,
                    ActionId::new(kr_ipc::new_uuid()),
                    target,
                    &kr_protocol::input::InputAcquireParams {
                        session_id,
                        attachment_id,
                        expected_epoch: Nullable::null(),
                    },
                )
                .await
                .expect("the call reaches the worker")
                .expect("the worker hands this terminal the keys")
                .to_typed()
                .expect("decodes");
            Some(lease.lease.epoch)
        } else {
            None
        };
        Self {
            client,
            session_id,
            attachment_id,
            epoch,
            sequence: 0,
            seen: String::new(),
        }
    }

    /// Subscribes this terminal to the session's output.
    ///
    /// It is the last call a terminal makes, because a client drops what arrives while it waits
    /// for an answer of its own and the screen it is drawn is queued the moment it subscribes.
    async fn subscribe(&mut self) {
        let mut streams = kr_protocol::scalars::CanonicalSet::new();
        streams.insert(kr_protocol::recovery::EventStream::Output);
        self.client
            .request(
                Method::EventsSubscribe,
                &kr_protocol::recovery::EventsSubscribeParams {
                    session_id: self.session_id,
                    attachment_id: self.attachment_id,
                    streams,
                    from_cursor: Nullable::null(),
                },
            )
            .await
            .expect("the call reaches the worker")
            .expect("the worker subscribes the terminal");
    }

    /// Types one line into the session, under this terminal's lease.
    async fn type_line(&mut self, line: &str) {
        let epoch = self.epoch.expect("this terminal holds the keys");
        let _: kr_protocol::input::InputWriteResult = self
            .client
            .request(
                Method::InputWrite,
                &kr_protocol::input::InputWriteParams {
                    session_id: self.session_id,
                    attachment_id: self.attachment_id,
                    epoch,
                    sequence: kr_protocol::ids::InputSequence::new(self.sequence),
                    input: kr_protocol::input::InputContent::Bytes {
                        bytes: kr_protocol::scalars::Bytes::new(format!("{line}\n").into_bytes()),
                    },
                },
            )
            .await
            .expect("the call reaches the worker")
            .expect("the worker takes the line")
            .to_typed()
            .expect("decodes");
        self.sequence += 1;
    }

    /// How many times `marker` has reached this terminal so far.
    fn count(&self, marker: &str) -> usize {
        self.seen.matches(marker).count()
    }

    /// Waits until `marker` has reached this terminal `times` times in all.
    async fn shown(&mut self, marker: &str, times: usize) {
        let started = tokio::time::Instant::now();
        let deadline = started + LIVENESS_DEADLINE;
        while self.count(marker) < times {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(remaining, self.client.recv()).await {
                Ok(Ok(kr_protocol::envelope::ControlFrame::Notification(notification)))
                    if notification.event_type.as_str() == "session.output" =>
                {
                    if let Ok(event) = notification
                        .payload
                        .to_typed::<kr_protocol::recovery::OutputEvent>()
                    {
                        self.seen
                            .push_str(&String::from_utf8_lossy(event.bytes.as_slice()));
                    }
                }
                Ok(Ok(_)) => {}
                Ok(Err(error)) => panic!(
                    "waited {:?} for {times} of {marker:?} and the connection ended ({error}): \
                     {:?}",
                    started.elapsed(),
                    self.seen
                ),
                Err(_) => panic!(
                    "waited {:?} for {times} of {marker:?}: {:?}",
                    started.elapsed(),
                    self.seen
                ),
            }
        }
    }
}

/// KR-REQ-02.03, KR-REQ-05.01: the control daemon ends while the shell is producing output. The
/// terminal attached on this machine keeps receiving it; a new terminal attaches through the
/// worker's own descriptor and endpoint while no daemon is running, and types into the shell;
/// and once a replacement daemon has taken over, the session is live with both terminals still
/// attached, and a terminal attaching then is drawn the screen as it now is: the text, the title
/// and the mode the application set before the daemon went are all still in it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_restart_during_output_keeps_the_local_terminals_and_the_screen() {
    let host = Host::create();
    let first = host.start().await;
    let mut client = host.client().await;
    let created = create(&mut client, &host).await;
    let session_id = created.session.session_id;
    let dimensions = created.session.dimensions;
    drop(client);

    // A terminal attached on this machine starts a ticker in the shell: output that keeps coming
    // whatever the daemon is doing, until a file appears in the session's own directory. What the
    // shell echoes of the command is `kr-%s`, so only the ticker itself produces `kr-tick`. Each
    // tick returns to the start of its line rather than starting a new one, so the ticks do not
    // scroll the screen and what was written before the daemon went stays on it.
    let mut watching = LocalTerminal::attach(&host, session_id, dimensions, true).await;
    watching
        .type_line("(while [ ! -e kr-stop ]; do printf 'kr-%s\\r' tick; sleep 0.2; done) &")
        .await;
    watching.shown("kr-tick", 1).await;
    // State of the terminal's own, set before the daemon goes: a line of text, a title and a mode.
    // Each is spelled so that only the output produces it, never the shell's echo of the command.
    watching
        .type_line("printf '\\033]2;kr-%s\\007\\033[?2004hkr-%s-%s\\n' title before restart")
        .await;
    watching.shown("kr-before-restart", 1).await;

    // The daemon goes while the ticker is writing, and the output keeps arriving.
    let generation = first.generation;
    first.stop().await;
    let ticks = watching.count("kr-tick");
    watching.shown("kr-tick", ticks + 3).await;

    // A new terminal attaches with no daemon running, takes the keys and types. The line runs in
    // the shell and reaches the terminal that was already watching.
    let mut typing = LocalTerminal::attach(&host, session_id, dimensions, true).await;
    typing.type_line("printf 'kr-%s\\n' during-restart").await;
    watching.shown("kr-during-restart", 1).await;

    // A replacement daemon takes the environment over and finds the session again, with both
    // terminals still attached, and the output never stopped.
    let second = host.start().await;
    assert!(
        second.generation.get() > generation.get(),
        "a replacement daemon advances the generation"
    );
    let ticks = watching.count("kr-tick");
    watching.shown("kr-tick", ticks + 3).await;
    let mut client = host.client().await;
    let read: kr_protocol::session::SessionReadResult = client
        .request(
            Method::SessionRead,
            &kr_protocol::session::SessionReadParams { session_id },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the daemon reads the session")
        .to_typed()
        .expect("decodes");
    assert_eq!(read.session.state, SessionState::Live);
    assert_eq!(
        read.session.attachment_count.get(),
        2,
        "both terminals are still attached"
    );

    // The screen is right: the ticker stops and a last line is printed, and a terminal attaching
    // now is drawn that line as part of the screen it is given.
    typing
        .type_line(": > kr-stop; printf 'kr-%s\\n' settled")
        .await;
    watching.shown("kr-settled", 1).await;
    let mut late = LocalTerminal::attach(&host, session_id, dimensions, false).await;
    late.shown("kr-settled", 1).await;
    for (what, drawn) in [
        ("the line written before the restart", "kr-before-restart"),
        ("the title set before it", "\u{1b}]2;kr-title"),
        ("and the mode set before it", "\u{1b}[?2004h"),
    ] {
        assert!(
            late.seen.contains(drawn),
            "the screen a terminal is drawn after the restart holds {what}: {:?}",
            late.seen
        );
    }

    close(&mut client, &host, session_id).await;
    second.stop().await;
}

/// KR-REQ-05.03: the daemon publishes each worker's descriptor in the environment's runtime
/// directory, whole and owner-only, and a reader finds the worker from it with no request to
/// anybody: the session's identity and number, the boot, the worker's own process-start identity,
/// the protocol and the endpoint, and nothing secret.
/// KR-REQ-02.04: each worker has a SQLite receipt journal of its own and a private endpoint of its
/// own; no two sessions share either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "on Windows the worker's rendezvous times out before the descriptor is published, so the worker does not report itself in time"
)]
async fn the_descriptor_is_published_whole_and_owner_only_and_names_the_worker() {
    let host = Host::create();
    let daemon = host.start().await;
    let mut client = host.client().await;
    let paths = host.paths();

    // Every read made while the daemon publishes finds whole descriptors or none: a reader is
    // never shown part of a file.
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reader = std::thread::spawn({
        let paths = paths.clone();
        let stop = Arc::clone(&stop);
        move || {
            let mut reads = 0_u64;
            let mut unreadable = Vec::new();
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                for entry in kr_ipc::descriptor::read_all(&paths).expect("reads the directory") {
                    if let Err(error) = entry.descriptor {
                        unreadable.push(error.to_string());
                    }
                }
                reads += 1;
            }
            (reads, unreadable)
        }
    });
    let mut created = Vec::new();
    for _ in 0..3 {
        created.push(create(&mut client, &host).await);
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let (reads, unreadable) = reader.join().expect("the reader finishes");
    assert!(reads > 0, "the directory was read while it was written");

    // Each worker keeps its receipts in a database of its own and is reached on an endpoint of its
    // own.
    let mut journals = std::collections::BTreeSet::new();
    let mut endpoints = std::collections::BTreeSet::new();
    for session in &created {
        let session_id = session.session.session_id;
        let journal = paths.journal_database(session_id);
        let header = std::fs::read(&journal)
            .unwrap_or_else(|error| panic!("reads {}: {error}", journal.display()));
        assert!(
            header.starts_with(b"SQLite format 3\0"),
            "{} is a SQLite database",
            journal.display()
        );
        journals.insert(journal);
        let descriptor = kr_ipc::descriptor::read(&paths, session_id)
            .expect("reads the runtime directory")
            .expect("the descriptor is published");
        endpoints.insert(descriptor.endpoint);
    }
    assert_eq!(journals.len(), created.len(), "one journal per worker");
    assert_eq!(endpoints.len(), created.len(), "one endpoint per worker");
    assert!(
        unreadable.is_empty(),
        "no read found a descriptor it could not decode: {unreadable:?}"
    );

    // The daemon goes. Everything below needs nothing but the files and the workers.
    drop(client);
    daemon.stop().await;
    let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
    for session in &created {
        let session_id = session.session.session_id;
        let file = paths.descriptor_file(session_id);
        let bytes = std::fs::read(&file).expect("the descriptor is published");
        let descriptor: kr_protocol::worker::WorkerDescriptor =
            kr_cbor::from_canonical_slice(&bytes, &kr_cbor::Limits::DEFAULT).expect("a descriptor");
        // Nothing but a descriptor's own fields, none of them a key or a token: the file is the
        // canonical encoding of exactly those fields.
        assert_eq!(
            kr_cbor::to_canonical_vec(&descriptor).expect("encodes"),
            bytes,
            "the file holds the descriptor and nothing else"
        );
        assert_eq!(descriptor.session_id, session_id);
        assert_eq!(descriptor.display_number, session.session.display_number);
        assert_eq!(descriptor.environment_id, host.environment_id);
        assert_eq!(descriptor.boot_identity, boot);
        assert_eq!(
            descriptor.protocol_version,
            kr_protocol::hello::PROTOCOL_VERSION
        );
        assert_eq!(
            kr_ipc::identity::process_state(&descriptor.process_start_identity),
            kr_ipc::identity::ProcessState::Running,
            "the descriptor names the running worker"
        );
        assert_ne!(
            session.session.root_process.as_ref(),
            Some(&descriptor.process_start_identity),
            "and it is the worker, not the shell"
        );
        // The endpoint answers, and the worker behind it proves it is the one described.
        let endpoint =
            kr_ipc::paths::Endpoint::from_path(&descriptor.endpoint).expect("an endpoint");
        let mut worker = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
            .await
            .expect("reaches the worker");
        worker
            .verify_worker(&descriptor)
            .await
            .expect("the worker answers the descriptor's challenge");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;

            let mode = |path: &Path| {
                std::fs::metadata(path)
                    .expect("reads the permissions")
                    .permissions()
                    .mode()
                    & 0o777
            };
            assert_eq!(mode(&file), 0o600, "{} is owner-only", file.display());
            assert_eq!(
                mode(&paths.descriptors_dir()),
                0o700,
                "and so is the directory it is in"
            );
        }
    }

    let daemon = host.start().await;
    let mut client = host.client().await;
    for session in &created {
        close(&mut client, &host, session.session.session_id).await;
    }
    daemon.stop().await;
}

/// KR-REQ-24.27: through a real daemon and a real worker process, a worker created while privacy
/// mode is on reads the state from its launch specification and holds it in its journal by the
/// time the daemon publishes it, which is after its ready report and before the daemon's tick can
/// find it to tell it anything.
///
/// The journal says when it recorded the state and the worker's descriptor says when the daemon
/// published the worker. That the state is held before the shell prints is proved where there is no
/// tick to compete with, in the worker's own privacy tests. The control is a worker created with
/// privacy mode off, whose journal says the initial generation, off.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "on Windows the worker's rendezvous times out before the descriptor is published, so the worker does not report itself in time"
)]
async fn a_worker_created_while_privacy_mode_is_on_holds_the_generation_before_it_is_recorded() {
    for private in [true, false] {
        let host = Host::create();
        let daemon = host.start().await;
        let mut client = host.client().await;
        if private {
            let on = client
                .mutate(
                    Method::PrivacySet,
                    ActionId::new(kr_ipc::new_uuid()),
                    ActionTarget::environment(host.environment_id),
                    &kr_protocol::privacy::PrivacySetParams { enabled: true },
                )
                .await
                .expect("the call reaches the daemon")
                .unwrap_or_else(|error| panic!("privacy mode is turned on: {error}"));
            let report: kr_protocol::privacy::PrivacyReport = on.to_typed().expect("decodes");
            assert!(report.enabled);
        }
        let created = create(&mut client, &host).await;
        let session_id = created.session.session_id;
        let paths = host.paths();
        let descriptor = kr_ipc::descriptor::read(&paths, session_id)
            .expect("reads the runtime directory")
            .expect("the descriptor is published");
        let (generation, enabled, recorded_at_ms): (i64, i64, i64) =
            rusqlite::Connection::open_with_flags(
                paths.journal_database(session_id),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .expect("opens the worker's journal")
            .query_row(
                "SELECT generation, enabled, recorded_at_ms FROM privacy WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("the worker's privacy record");
        if private {
            assert_eq!((generation, enabled), (1, 1));
            assert!(
                u64::try_from(recorded_at_ms).expect("a time") <= descriptor.published_at_ms.get(),
                "the worker held the generation ({recorded_at_ms}) before the daemon recorded it \
                 as running ({})",
                descriptor.published_at_ms.get()
            );
        } else {
            assert_eq!((generation, enabled), (0, 0));
        }
        close(&mut client, &host, session_id).await;
        drop(client);
        daemon.stop().await;
    }
}

/// KR-REQ-07.02: a create presented for attaching makes the session at the creating terminal's
/// size, and that terminal then attaches to it.
/// KR-REQ-07.03: the size of the terminal a session is created from travels in the create request
/// and is the pseudo-terminal's size before the root shell starts: the shell's own first command,
/// run as it starts and before anything attaches or types, reads that size.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_creating_terminals_size_is_the_shells_from_the_start() {
    let host = Host::create();
    let daemon = host.start().await;
    let mut client = host.client().await;
    let size = kr_protocol::session::Dimensions::new(100, 30);
    let mut params = create_params(host.environment_id, host.temp.root());
    params.presentation = Presentation::Attach;
    params.dimensions = Nullable::some(size);
    // An interactive POSIX shell runs the file `ENV` names as it starts, before its first prompt,
    // so the size this file records is the one the shell was started at.
    let startup = host.temp.root().join("kr-measure-at-start.sh");
    let measured = host.temp.root().join("kr-size-at-start");
    std::fs::write(
        &startup,
        format!(
            "stty size > {}\n",
            kr_worker::testing::shell_quoted(&measured)
        ),
    )
    .expect("writes the shell's startup file");
    params
        .environment_snapshot
        .push(kr_protocol::session::EnvironmentVariable {
            name: "ENV".to_owned(),
            value: startup.display().to_string(),
        });
    let created: SessionCreateResult = client
        .mutate(
            Method::SessionCreate,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &params,
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the create succeeds")
        .to_typed()
        .expect("decodes");
    assert_eq!(created.session.dimensions, size);
    let started = std::time::Instant::now();
    let at_start = loop {
        if let Ok(text) = std::fs::read_to_string(&measured)
            && text.ends_with('\n')
        {
            break text;
        }
        assert!(
            started.elapsed() < LIVENESS_DEADLINE,
            "waited {:?} for the shell to measure its terminal as it started",
            started.elapsed()
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    assert_eq!(
        at_start.trim(),
        "30 100",
        "the shell started at the creating terminal's size"
    );
    // A terminal of that size attaches without claiming it, and the shell still says the same.
    let mut terminal = LocalTerminal::attach(&host, created.session.session_id, size, true).await;
    terminal.type_line("stty size").await;
    terminal.shown("30 100", 1).await;
    close(&mut client, &host, created.session.session_id).await;
    daemon.stop().await;
}

/// KR-REQ-05.02: a worker is reached on a private endpoint that carries the operating system's
/// access control: a socket only its owner may open, in a directory only its owner may enter.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workers_endpoint_is_open_to_its_owner_alone() {
    use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _, PermissionsExt as _};

    let host = Host::create();
    let _daemon = host.start().await;
    let mut client = host.client().await;
    let created = create(&mut client, &host).await;
    let descriptor = kr_ipc::descriptor::read(&host.paths(), created.session.session_id)
        .expect("reads the runtime directory")
        .expect("the session's descriptor is published");
    let endpoint = PathBuf::from(&descriptor.endpoint);
    let socket = std::fs::symlink_metadata(&endpoint).expect("the endpoint exists");
    assert!(
        socket.file_type().is_socket(),
        "{} is the worker's socket",
        endpoint.display()
    );
    assert_eq!(
        socket.permissions().mode() & 0o777,
        0o600,
        "only its owner may open it"
    );
    assert_eq!(socket.uid(), kr_ipc::paths::current_uid());
    let directory = endpoint.parent().expect("the socket's directory");
    assert_eq!(
        std::fs::metadata(directory)
            .expect("reads the directory")
            .permissions()
            .mode()
            & 0o777,
        0o700,
        "and only its owner may reach it"
    );
    close(&mut client, &host, created.session.session_id).await;
}

/// KR-REQ-07.58: a worker the detached start launches, which is the start of a host with no
/// service manager to own it, leads a session of its own: it is not in the daemon's session or on
/// the daemon's terminal, so nothing aimed at either reaches it.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_the_detached_start_launches_leads_a_session_of_its_own() {
    let host = Host::create();
    let _daemon = host.start().await;
    let mut client = host.client().await;
    let created = create(&mut client, &host).await;
    let worker = worker_of(&host, created.session.session_id);
    let pid = rustix::process::Pid::from_raw(i32::try_from(worker.pid.get()).expect("a pid"))
        .expect("a process number");
    assert_eq!(
        rustix::process::getsid(Some(pid)).expect("the worker's session"),
        pid,
        "the worker leads a session"
    );
    assert_ne!(
        rustix::process::getsid(Some(pid)).expect("the worker's session"),
        rustix::process::getsid(None).expect("the daemon's session"),
        "and it is not the daemon's"
    );
    close(&mut client, &host, created.session.session_id).await;
}

/// KR-REQ-07.52: a worker whose session has closed waits for an attachment it still owes the
/// closure, says on its standard error that it ends without sending it, and ends, whether that
/// standard error is read or has stopped draining, a pipe nobody reads.
///
/// A terminal that attached and never subscribed is owed the closure, which the worker waits for
/// until its bound before it says so. With the pipe full by then, a line the program wrote where it
/// stood would wait for a reader that never comes. With the pipe left to drain, the line is there
/// to read once the worker has ended.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_that_waited_out_an_attachment_ends_whether_or_not_its_standard_error_drains() {
    for drained in [true, false] {
        let host = Host::create().with_a_standard_error_nobody_reads();
        let _daemon = host.start().await;
        let mut client = host.client().await;
        let created = create(&mut client, &host).await;
        let session_id = created.session.session_id;
        let _silent = LocalTerminal::attached(
            &host,
            session_id,
            kr_protocol::session::Dimensions::new(80, 24),
            false,
        )
        .await;

        if !drained {
            host.held_standard_error().fill();
        }
        close(&mut client, &host, session_id).await;
        until("the worker to end", || {
            host.held_standard_error()
                .every_worker_ended_well()
                .then_some(())
        })
        .await;
        if drained {
            let said = host.held_standard_error().said();
            assert!(
                said.contains("closure"),
                "the worker said it ended without sending a closure: {said}"
            );
        }
    }
}

/// A worker whose standard error refuses every write starts, serves its session and ends with it.
///
/// The pipe's reading end is closed. The line every worker says at its start is let go, and so is
/// any later line; a refused write does not end the worker, as a failed `eprintln!` would.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_whose_standard_error_refuses_every_write_starts_and_ends_with_its_session() {
    let host = Host::create().with_a_standard_error_that_refuses();
    let _daemon = host.start().await;
    let mut client = host.client().await;
    let created = create(&mut client, &host).await;
    close(&mut client, &host, created.session.session_id).await;
    until("the worker to end", || {
        host.held_standard_error()
            .every_worker_ended_well()
            .then_some(())
    })
    .await;
}

/// A worker that cannot reach its controller says why on its standard error and ends with a
/// failure, whether that standard error is read or has stopped draining. What it says is there to
/// read when the standard error drains.
///
/// The worker program is started with a rendezvous no controller listens on. It says that it has
/// no clock floor to prove authority by, then that it could not connect.
///
/// The writer of the worker's diagnostics is held until the program asks it to finish, so the
/// lines are there to read only if the program waits for them before it ends. A program that ends
/// without waiting is caught on every run, and not on the runs where its thread happens to be
/// quick.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_that_cannot_reach_its_controller_says_why_and_ends_whatever_its_standard_error_does()
 {
    use std::io::Read as _;

    for drained in [true, false] {
        let host = Host::create();
        let (mut reader, writer) = std::io::pipe().expect("a pipe");
        if !drained {
            fill_pipe(&writer);
        }
        let paths = host.paths();
        let rendezvous = host.temp.root().join("no-controller");
        let mut worker = std::process::Command::new(&host.worker)
            .args([
                "--reservation",
                &kr_ipc::new_uuid().to_string(),
                "--session",
                &kr_ipc::new_uuid().to_string(),
                "--environment",
                &host.environment_id.to_string(),
                "--display",
                "1",
                "--rendezvous",
            ])
            .arg(&rendezvous)
            .arg("--runtime-dir")
            .arg(paths.runtime_root())
            .arg("--state-dir")
            .arg(paths.state_root())
            .current_dir(host.temp.root())
            .env("KR_TEST_HOLD_DIAGNOSTICS_UNTIL_DRAIN", "1")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(writer)
            .spawn()
            .expect("starts the worker");

        let started = tokio::time::Instant::now();
        let status = loop {
            if let Some(status) = worker.try_wait().expect("polls the worker") {
                break Some(status);
            }
            if started.elapsed() > LIVENESS_DEADLINE {
                worker.kill().expect("ends the worker by its pid");
                worker.wait().expect("the worker ends");
                break None;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        };
        let what = if drained { "read" } else { "full" };
        assert_eq!(
            status.and_then(|status| status.code()),
            Some(1),
            "the worker with its standard error {what} ended with a failure"
        );
        if drained {
            let mut said = String::new();
            reader
                .read_to_string(&mut said)
                .expect("reads its standard error");
            assert!(
                said.contains("no copy of authority") && said.contains("connect"),
                "the worker said why it could not start: {said}"
            );
        }
    }
}

/// KR-REQ-05.08: an idle session that has been asked to run nothing is its worker and its root
/// shell, and no backend, Wasm instance or model is created for it. This case shows the part of
/// the sentence that a creation shows, once the session has ended and the daemon has let it go:
///
/// - The daemon asked its supervisor to start the worker and nothing else, published no plugin
///   host (the one process that runs a Wasm instance), and was asked for none by the worker. The
///   daemon counts a request for the plugin host as it takes the request up, before it checks the
///   worker, so none can be admitted after the count is read. This holds for a daemon that had no
///   plugin host running already.
/// - The record that the places named below write before they create a process holds the root
///   shell, once, and platform questions asked by the worker with the program and arguments the
///   platform's own list names, and nothing else. The places are the worker's root shell, backend
///   server, backend probe, platform question and desktop check, and the daemon's description
///   process, which is the one process that loads a model. The record is read when the worker has
///   ended, the daemon has let the session go (the last step of its closure) and the description
///   host has taken everything posted to it, so nothing those places were asked for before the
///   session went is still to come. Nothing in it depends on when a process ran or on its name
///   alone.
/// - The description process is shown only for a host with no model files to load, as this host
///   is: with one held, whether a description is queued for an idle session is not shown here.
/// - What no place writes is not shown by the record: the daemon's other starts (service-manager
///   calls, vendor bridge helpers, power and desktop queries, git, terminal windows), which are
///   not children of the worker. The process table read beside the session finds what the
///   worker's own processes leave in their parent, their directory or their environment while
///   they run, over the time the reads take (about a second on Linux, several seconds on macOS),
///   which no case controls. A Wasm instance or a model in the worker's or the daemon's own
///   process is shown by what neither links (`trusted_core.rs`).
///
/// On Windows the places that write are the worker's root shell (the start of the shell in its
/// pseudo-console), its backend probe, the check of the kernel's clock it makes the first time it
/// orders a start (a process created suspended and ended at once), and its query of the time
/// service, which is that platform's question (`w32tm /query /status`, asked by the worker and by
/// the daemon); the description process is the daemon's, as on Unix. No backend server runs there,
/// since a server is run only on a Unix host. The record holds the root shell once, the clock
/// check at most once and the questions, and nothing else. The worker's children are read as well,
/// by their recorded parent, which leaves the pseudo-console's host and nothing else, and does not
/// see a process that a child of the worker left running. The pseudo-console's host is created by
/// the system for the worker's call, not by a place that writes, so only that read sees it, and it
/// takes any number of console hosts by their names; the daemon's two calls to the task scheduler
/// for that start, a query of the task and its run, are the supervisor's: the list of launches
/// asserted above counts the start, not the calls.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_idle_session_runs_nothing_beside_its_shell() {
    let host = Host::create().recording_launches().recording_creations();
    #[cfg(unix)]
    let host = host.marking_workers();
    let daemon = host.start().await;
    let mut client = host.client().await;
    let created = create(&mut client, &host).await;
    #[cfg(unix)]
    nothing_the_worker_started_beside_the_shell_runs(&host, &created).await;
    #[cfg(windows)]
    only_the_pseudo_console_runs_beside_the_shell(&host, &created);
    let worker = worker_of(&host, created.session.session_id);
    close(&mut client, &host, created.session.session_id).await;
    // Read once the worker has ended (it creates nothing more), the daemon has let the session go
    // (it asks for nothing more for it, and a request for the plugin host that comes later is
    // refused) and its description host has taken what was posted about the session, in order.
    until("the worker to end", || {
        (kr_ipc::identity::process_state(&worker) == kr_ipc::identity::ProcessState::Ended)
            .then_some(())
    })
    .await;
    until_the_daemon_has_let_the_session_go(&host, created.session.session_id).await;
    // By its condition, under the suite's hang guard: a host that is slow to turn is a healthy one,
    // and only one that never does is a failure.
    assert!(
        daemon
            .controller
            .descriptions()
            .until_host_has_taken_what_was_posted_within(LIVENESS_DEADLINE)
            .await,
        "the description host took no turn in {LIVENESS_DEADLINE:?}"
    );
    // Everything the daemon asked the platform to run for this environment, over the whole of it.
    let launched = host.launches();
    assert_eq!(
        launched,
        [Requested::Worker(host.worker.clone())],
        "the daemon started the worker and nothing else"
    );
    assert!(
        kr_plugin_service::launcher::read_descriptor(
            &host.paths(),
            &kr_plugin_service::protocol::HostProtocol::V3
        )
        .expect("reads the plugin host's descriptor")
        .is_none(),
        "no plugin runtime was published for a session that asked for none"
    );
    assert_eq!(
        daemon.controller.plugin_runtime_requests(),
        0,
        "the worker of an idle session asked the daemon for the plugin runtime"
    );
    only_the_root_shell_and_platform_questions_were_created(
        &host.creations(),
        u32::try_from(worker.pid.get()).expect("a process identifier"),
        std::process::id(),
    );
    // Ended as its process exiting would end it, before the host's tree goes: the daemon's tasks
    // hold the registry and the environment's lock open until they end, and Windows does not
    // delete a file that is open.
    daemon.stop().await;
}

/// Waits until the daemon has let the session's worker go: its last step of a closure, the removal
/// of the worker's published descriptor, comes after the removal of the worker from the daemon's
/// directory and after everything else that the closure tidies.
async fn until_the_daemon_has_let_the_session_go(host: &Host, session_id: SessionId) {
    until("the daemon to let the closed session's worker go", || {
        kr_ipc::descriptor::read(&host.paths(), session_id)
            .expect("the descriptor directory reads")
            .is_none()
            .then_some(())
    })
    .await;
}

/// What a daemon and its worker created for an idle session, from the record they wrote: the root
/// shell, once, by the worker, and questions to the platform, by the worker or by the daemon (which
/// runs in this test's process), and nothing else.
///
/// A question is told from another process that has the same program by its arguments. What is
/// written under any other name is a creation the session has no use for: a backend, a probe of
/// one, a check of the desktop or the description process.
///
/// The daemon asks its platform while it makes a session, through the helper it shares with the
/// worker, so a question of the daemon's is in the record of every run: the control that a call
/// the daemon makes through a helper of the worker's is recorded at all. A record with none says
/// the daemon's calls do not reach it, and the case then shows nothing of what the daemon starts
/// through those helpers.
///
/// On Windows the worker also creates, once, a process that it ends at once, to check that the
/// kernel's record of when a process started can be believed: it is the one creation there that is
/// neither the root shell nor a question, and it is a process that never runs.
fn only_the_root_shell_and_platform_questions_were_created(
    created: &[kr_ipc::testing::created::Created],
    worker: u32,
    daemon: u32,
) {
    let is_a_question = |made: &kr_ipc::testing::created::Created| {
        made.what == "question" && is_a_platform_question(&made.program, &made.arguments)
    };
    let strangers: Vec<_> = created
        .iter()
        .filter(|made| {
            !((made.by == worker && made.what == "shell")
                || ((made.by == worker || made.by == daemon) && is_a_question(made))
                || (cfg!(windows) && made.by == worker && made.what == "clock"))
        })
        .collect();
    assert!(
        strangers.is_empty(),
        "an idle session's worker and daemon created more than its root shell and the questions \
         the worker and the daemon ask their platform: {strangers:?} of {created:?}"
    );
    assert_eq!(
        created.iter().filter(|made| made.what == "shell").count(),
        1,
        "the worker created the root shell once: {created:?}"
    );
    assert!(
        created.iter().filter(|made| made.what == "clock").count() <= 1,
        "the worker checked the kernel's clock at most once: {created:?}"
    );
    assert!(
        created
            .iter()
            .any(|made| made.by == daemon && is_a_question(made)),
        "no question of the daemon's is in the record, so what it starts through the helpers it \
         shares with the worker is not seen: {created:?}"
    );
}

/// Whether `program` run with `arguments` is a question an idle worker asks its platform, whether
/// its desktop is still there and which process leads its login session. One list for each
/// platform, as the platform module's own calls make them; the worker waits for each question and
/// ends it at a deadline of its own, and a program added there that runs at idle is added here.
#[cfg(target_os = "macos")]
fn is_a_platform_question(program: &str, arguments: &[String]) -> bool {
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match (program, arguments.as_slice()) {
        ("/bin/launchctl", ["print", domain]) => {
            *domain == format!("gui/{}", rustix::process::getuid().as_raw())
        }
        ("/usr/sbin/ioreg", ["-n", "Root", "-d1", "-k", "CGSSessionScreenIsLocked"]) => true,
        _ => false,
    }
}

/// See the list for macOS above.
#[cfg(target_os = "linux")]
fn is_a_platform_question(program: &str, arguments: &[String]) -> bool {
    const LOGIN_PROPERTIES: [&str; 9] = [
        "--property=Type",
        "--property=Class",
        "--property=State",
        "--property=Remote",
        "--property=LockedHint",
        "--property=Active",
        "--property=Leader",
        "--property=Desktop",
        "--property=Name",
    ];
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match (program, arguments.as_slice()) {
        ("loginctl", ["show-user", user, "--property=Display"]) => {
            *user == rustix::process::getuid().as_raw().to_string()
        }
        ("loginctl", ["show-session", _, "--property=Leader"]) => true,
        ("loginctl", ["show-session", _, properties @ ..]) => properties == LOGIN_PROPERTIES,
        _ => false,
    }
}

/// See the list for macOS above. On Windows the worker and the daemon ask the time service for its
/// status, which is the one program either starts to read the platform; the login session is read
/// through the system's own interface and starts none.
#[cfg(windows)]
fn is_a_platform_question(program: &str, arguments: &[String]) -> bool {
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    matches!(
        (program, arguments.as_slice()),
        ("w32tm", ["/query", "/status"])
    )
}

/// What the worker started that is running now beside the root shell, on a Unix host: a process
/// that the worker started and that is not the root shell or something the shell started.
///
/// The worker's children are read from the process table. What a child of theirs left running as a
/// process of its own, with its parent gone, is read by what it took from the worker: the
/// working directory the host gave the worker, which a process the worker starts without a
/// directory of its own begins in, and the variable the host put in the worker's environment, which
/// one that does not clear its environment inherits. Each is the kernel's own record of the
/// process and says nothing about when it started or how long it has run.
///
/// Neither reaches what the worker starts with a directory and an environment of their own: the
/// root shell, and the server of a backend, which is the worker's child. What such a server starts
/// and leaves running is not read here, and a process that clears both itself is not either. macOS
/// shows no environment for the system's own programs, such as `sh`, so for those the directory is
/// the record.
#[cfg(unix)]
struct BesideTheShell {
    worker: u32,
    root: u32,
    /// The directory the host gave the worker, as the kernel spells it.
    directory: PathBuf,
    /// The variable the host put in the worker's environment, and its value.
    marker: (String, String),
}

#[cfg(unix)]
impl BesideTheShell {
    fn of(host: &Host, created: &SessionCreateResult) -> Self {
        let root = u32::try_from(
            created
                .session
                .root_process
                .as_ref()
                .expect("the session names its root shell")
                .pid
                .get(),
        )
        .expect("a process identifier");
        let worker = processes()
            .into_iter()
            .find_map(|(pid, parent)| (pid == root).then_some(parent))
            .expect("the root shell has a parent");
        let directory = std::fs::canonicalize(host.paths().worker_dir(created.session.session_id))
            .expect("the worker's own directory exists");
        Self {
            worker,
            root,
            directory,
            marker: host
                .lineage
                .clone()
                .expect("this host marks the workers it starts"),
        }
    }

    /// The processes that run now, by the start identity that tells one from another that came to
    /// have the same number. A process the kernel will not describe is not one that has ended, and
    /// stops the case.
    fn running(&self) -> Vec<kr_protocol::identity::ProcessStartIdentity> {
        let table = processes();
        let mut shell = std::collections::BTreeSet::from([self.root]);
        while let Some(started) = table
            .iter()
            .find(|(pid, parent)| shell.contains(parent) && !shell.contains(pid))
            .map(|(pid, _)| *pid)
        {
            shell.insert(started);
        }
        let directories = working_directories(&table);
        let marked = carrying(&self.marker, &table);
        table
            .iter()
            .filter(|&&(pid, parent)| {
                pid != self.worker
                    && !shell.contains(&pid)
                    && (parent == self.worker
                        || marked.contains(&pid)
                        || directories
                            .get(&pid)
                            .is_some_and(|directory| directory.starts_with(&self.directory)))
            })
            .filter_map(|&(pid, _)| match kr_ipc::identity::query_process(pid) {
                kr_ipc::identity::ProcessQuery::Present(identity) => Some(identity),
                // It has gone since the table was read: it was not staying.
                kr_ipc::identity::ProcessQuery::Gone => None,
                kr_ipc::identity::ProcessQuery::CannotEstablish(error) => {
                    panic!("what the worker started as process {pid} could not be read: {error}")
                }
            })
            .collect()
    }
}

/// What `ps` says a noted process runs.
#[cfg(unix)]
enum RunsNow {
    /// It is still the process that was noted, and runs this program with these arguments.
    Command(String, Vec<String>),
    /// The kernel says it has ended, so what `ps` printed, if anything, is not about it.
    Ended,
}

/// The program and the arguments a noted process runs, as `ps` prints them, a question's arguments
/// holding no space so that the printed line is split where it has one. A process that the kernel
/// will not describe, or that it says still runs and `ps` prints nothing for, is not one that has
/// ended, and stops the case.
#[cfg(unix)]
fn command_of(identity: &kr_protocol::identity::ProcessStartIdentity) -> RunsNow {
    let output = std::process::Command::new("ps")
        .args(["-ww", "-o", "args=", "-p", &identity.pid.get().to_string()])
        .output()
        .expect("runs ps");
    let printed = String::from_utf8_lossy(&output.stdout);
    let mut words = printed.split_whitespace().map(str::to_owned);
    let program = words.next();
    // Asked after `ps`, so that a process that ended meanwhile is told from one `ps` could not read.
    match (kr_ipc::identity::process_state(identity), program) {
        (kr_ipc::identity::ProcessState::Ended, _) => RunsNow::Ended,
        (kr_ipc::identity::ProcessState::Running, Some(program)) => {
            RunsNow::Command(program, words.collect())
        }
        (state, program) => panic!(
            "what the worker started as {identity:?} could not be read: the kernel says {state:?} \
             and ps printed {program:?}"
        ),
    }
}

/// The backstop of the record: a process table read beside an idle session finds nothing the
/// worker started that is not a question it asks its platform, and every question it asked has
/// ended. The record decides the case; this finds a creation by a place that does not write it,
/// as far as the table shows one.
///
/// For a second of idling every process the worker started beside the shell is noted, by its start
/// identity, and the program and arguments it runs are read. A process that runs any other command
/// than a question fails the case at once, naming it. Each question noted is then waited for
/// until it ends, which the kernel says by the identity: a process the kernel will not describe has
/// not ended, and the wait fails, naming it, only at the liveness bound, which is there so that a
/// question that never ends fails the case and not so that anything is passed or failed by how
/// long it took. Nothing noted is looked for again by where it runs, so a process that gives up
/// its directory after it was noted is still the one that was noted. A process that a short-lived
/// child of the worker left running as a process of its own is noted as the worker's own children
/// are.
///
/// The second of idling says how often the table is read. A process that is gone before it is
/// read, or that the worker starts later than that after it has reported its session, is not
/// seen here, and is the record's to show.
#[cfg(unix)]
async fn nothing_the_worker_started_beside_the_shell_runs(
    host: &Host,
    created: &SessionCreateResult,
) {
    use kr_ipc::identity::{ProcessReading, ProcessState, process_state, read_process};

    let beside = BesideTheShell::of(host, created);
    let mut noted = Vec::new();
    for _ in 0..10 {
        for identity in beside.running() {
            if noted.contains(&identity) {
                continue;
            }
            match read_process(&identity) {
                ProcessReading::Running(_) => {
                    // Gone since it was read: it was not staying.
                    let RunsNow::Command(program, arguments) = command_of(&identity) else {
                        continue;
                    };
                    assert!(
                        is_a_platform_question(&program, &arguments),
                        "the worker started {program:?} {arguments:?} beside its shell, which is \
                         no question it asks its platform: {identity:?}"
                    );
                    noted.push(identity);
                }
                // It ended while it was read: it was not staying.
                ProcessReading::Ended => {}
                ProcessReading::Unknown { detail } => {
                    panic!("what the worker started as {identity:?} could not be read: {detail}")
                }
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let started = std::time::Instant::now();
    loop {
        let staying: Vec<_> = noted
            .iter()
            .map(|identity| (identity, process_state(identity)))
            .filter(|(_, state)| !matches!(state, ProcessState::Ended))
            .collect();
        if staying.is_empty() {
            return;
        }
        assert!(
            started.elapsed() <= LIVENESS_DEADLINE,
            "a question the worker asked its platform has not ended after {:?}: {staying:?}",
            started.elapsed()
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// What the worker has started, on Windows: its root shell, and the host of the pseudo-console the
/// shell runs in, and nothing else. A backend server is run only on a Unix host.
#[cfg(windows)]
fn only_the_pseudo_console_runs_beside_the_shell(host: &Host, created: &SessionCreateResult) {
    let root = u32::try_from(
        created
            .session
            .root_process
            .as_ref()
            .expect("the session names its root shell")
            .pid
            .get(),
    )
    .expect("a process identifier");
    let worker = worker_of(host, created.session.session_id);
    let output = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!(
                "Get-CimInstance Win32_Process -Filter 'ParentProcessId={}' | \
                 ForEach-Object {{ '{{0}} {{1}}' -f $_.ProcessId, $_.Name }}",
                worker.pid.get()
            ),
        ])
        .output()
        .expect("lists the worker's children");
    assert!(
        output.status.success(),
        "the list of the worker's children was read"
    );
    let beside: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let (pid, name) = line.trim().split_once(' ')?;
            let console = ["conhost.exe", "openconsole.exe"]
                .iter()
                .any(|host| name.eq_ignore_ascii_case(host));
            (pid.parse::<u32>().ok()? != root && !console).then(|| line.trim().to_owned())
        })
        .collect();
    assert!(
        beside.is_empty(),
        "the worker started nothing beside its shell and its console: {beside:?}"
    );
}

/// Every process on this machine, with its parent.
#[cfg(unix)]
fn processes() -> Vec<(u32, u32)> {
    let output = read_table(std::process::Command::new("ps").args(["-A", "-o", "pid=,ppid="]));
    String::from_utf8_lossy(&output)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?))
        })
        .collect()
}

/// What a command that reads the machine's process table prints. A command that failed has read
/// nothing, and a case that took its empty output for an empty table would find no process, so it is
/// run again and then stops the case. Three readings are all that a table that is changing while it
/// is read can need.
#[cfg(unix)]
fn read_table(command: &mut std::process::Command) -> Vec<u8> {
    let mut failure = String::new();
    for _ in 0..3 {
        match command.output() {
            Ok(output) if output.status.success() => return output.stdout,
            Ok(output) => {
                failure = format!(
                    "{}: {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
            Err(error) => failure = error.to_string(),
        }
    }
    panic!("the process table could not be read by {command:?}: {failure}")
}

/// The working directory of each process in `table` that the kernel will tell this user, by
/// process. A process that is gone, or that belongs to another user, has none here.
#[cfg(target_os = "linux")]
fn working_directories(table: &[(u32, u32)]) -> std::collections::HashMap<u32, PathBuf> {
    table
        .iter()
        .filter_map(|&(pid, _)| {
            std::fs::read_link(format!("/proc/{pid}/cwd"))
                .ok()
                .map(|directory| (pid, directory))
        })
        .collect()
}

/// The working directory of each of this user's processes, by process, from one reading of the
/// kernel's table of open files.
#[cfg(target_os = "macos")]
fn working_directories(_table: &[(u32, u32)]) -> std::collections::HashMap<u32, PathBuf> {
    let output = read_table(std::process::Command::new("/usr/sbin/lsof").args([
        "-a",
        "-u",
        &rustix::process::getuid().as_raw().to_string(),
        "-d",
        "cwd",
        "-Fpn",
    ]));
    let mut directories = std::collections::HashMap::new();
    let mut pid = None;
    for line in String::from_utf8_lossy(&output).lines() {
        if let Some(number) = line.strip_prefix('p') {
            pid = number.parse::<u32>().ok();
        } else if let (Some(pid), Some(directory)) = (pid, line.strip_prefix('n')) {
            directories.insert(pid, PathBuf::from(directory));
        }
    }
    directories
}

/// The processes in `table` whose environment holds `marker`, as the kernel shows it to this user.
#[cfg(target_os = "linux")]
fn carrying(marker: &(String, String), table: &[(u32, u32)]) -> std::collections::HashSet<u32> {
    let entry = format!("{}={}", marker.0, marker.1);
    table
        .iter()
        .filter(|&&(pid, _)| {
            std::fs::read(format!("/proc/{pid}/environ")).is_ok_and(|bytes| {
                bytes
                    .split(|&byte| byte == 0)
                    .any(|held| held == entry.as_bytes())
            })
        })
        .map(|&(pid, _)| pid)
        .collect()
}

/// The processes whose environment holds `marker`, as `ps` prints it after a process's arguments.
/// It prints none for the system's own programs, which hide it.
#[cfg(target_os = "macos")]
fn carrying(marker: &(String, String), _table: &[(u32, u32)]) -> std::collections::HashSet<u32> {
    let entry = format!("{}={}", marker.0, marker.1);
    let output = read_table(std::process::Command::new("ps").args([
        "-E",
        "-ww",
        "-A",
        "-o",
        "pid=,command=",
    ]));
    String::from_utf8_lossy(&output)
        .lines()
        .filter(|line| line.contains(&entry))
        .filter_map(|line| line.split_whitespace().next()?.parse().ok())
        .collect()
}

/// A worker that reports it could not start resolves its own reservation, and the directory the
/// host prepared for it goes back.
///
/// A root shell that cannot be started is the thing a worker reports before it has a session. The
/// daemon admits the create, resolves the package and sends it; the binary that package names is a
/// file the worker cannot execute, so the worker starts, claims its reservation, says it cannot go
/// on, and exits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "it places a POSIX /bin/cat as a stand-in shell binary, which this platform has not got"
)]
async fn a_worker_that_reports_it_could_not_start_leaves_no_directory() {
    let host = Host::create().with_shell_package().with_the_startup_entry();
    let _controller = host.start().await;
    let mut client = host.client().await;
    let mut params = create_params(host.environment_id, host.temp.root());
    params.shell_mode = ShellMode::Managed;
    params.shell = Nullable::some("zsh".to_owned());

    let refused = client
        .mutate(
            Method::SessionCreate,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &params,
        )
        .await
        .expect("the call reaches the daemon")
        .expect_err("a worker that cannot serve managed mode says so");
    // The daemon reports that it could not start a worker, and carries the worker's own words.
    assert_eq!(refused.code, ErrorCode::ResourceUnavailable);
    assert!(
        refused.message.contains("start the root shell"),
        "the worker's own words reach the caller: {refused}"
    );
    assert!(
        refused.message.to_lowercase().contains("denied")
            || refused.message.to_lowercase().contains("permission"),
        "and they are the report this test arranged, made when the root shell would not start: \
         {refused}"
    );
    // The reservation the report resolved stops occupying the environment, and what was prepared
    // for that worker is given back with it.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let left = worker_dirs(&host);
        if left.is_empty() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the directory prepared for a worker that never started is still there: {left:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// A worker that cannot listen on its address says why to the create that waits for it.
///
/// Something that is not a socket stands where the worker binds. The worker claims its reservation,
/// cannot listen, and ends. Its reason used to be in its own diagnostics alone, and the create
/// said no more than that the worker had not reported itself in time.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_that_cannot_listen_says_why_to_the_create_that_waits_for_it() {
    let host = Host::create();
    let _controller = host.start().await;
    let address = host
        .paths()
        .worker_endpoint(kr_protocol::session::DisplayNumber::new(1))
        .expect("the first worker's address fits")
        .as_path()
        .to_path_buf();
    std::fs::write(&address, b"not a socket").expect("places a file where the worker binds");
    let mut client = host.client().await;
    let params = create_params(host.environment_id, host.temp.root());

    let started = std::time::Instant::now();
    let refused = client
        .mutate(
            Method::SessionCreate,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &params,
        )
        .await
        .expect("the call reaches the daemon")
        .expect_err("a worker that cannot listen serves no session");
    assert!(
        refused
            .message
            .contains("w1.sock: it holds a file; kr does not remove what it did not make"),
        "the worker's own words reach the caller: {refused}"
    );
    // The create answers that the worker could not start, whatever code the listener's own error
    // carries: a file that is not a socket is an untrusted file there, which would otherwise make
    // the create answer as a refusal of the caller's authority.
    assert_eq!(refused.code, ErrorCode::ResourceUnavailable, "{refused}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "the create did not wait out its window for a worker that had ended: {:?}",
        started.elapsed()
    );
}

/// A worker whose own address does not fit a socket address says so, with the address and by how
/// much it is over, to the create that waits for it.
///
/// A daemon of this release refuses a create whose worker's address would not fit before it starts a
/// worker, so the worker is told a runtime directory that is deeper than the daemon's: its `w1.sock`
/// is one byte over what a socket address holds, and the daemon's own addresses fit. The worker
/// claims its reservation, cannot make its address, and says so before it ends.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_whose_own_address_is_too_long_says_so_to_the_create_that_waits_for_it() {
    let limit = kr_ipc::paths::MAX_SOCKET_PATH_LEN;
    let host = Host::create();
    // The worker's address is the runtime root, a separator, eight characters of the environment's
    // identity, a separator and `w1.sock`: seventeen bytes more than the root.
    let anchor = host.temp.root().join("w");
    let padding = (limit - 16)
        .checked_sub(anchor.as_os_str().len() + 1)
        .expect("the host tree is shallower than the worker's runtime root");
    let root = anchor.join("p".repeat(padding));
    assert_eq!(
        root.as_os_str().len(),
        limit - 16,
        "the worker's runtime root is of the length this case is about"
    );
    let too_long = kr_ipc::paths::HostPaths::new(&root, host.temp.root())
        .expect("the roots resolve")
        .environment(host.environment_id)
        .worker_endpoint(kr_protocol::session::DisplayNumber::new(1))
        .expect_err("the worker's address below that root is one byte over");
    assert!(
        too_long.to_string().contains("w1.sock"),
        "the address that does not fit is the worker's own: {too_long}"
    );
    let host = host.with_a_runtime_root_for_workers(root);
    let _controller = host.start().await;
    host.paths()
        .worker_endpoint(kr_protocol::session::DisplayNumber::new(1))
        .expect("the daemon's own address for the first worker fits");
    let mut client = host.client().await;
    let params = create_params(host.environment_id, host.temp.root());

    let started = std::time::Instant::now();
    let refused = client
        .mutate(
            Method::SessionCreate,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &params,
        )
        .await
        .expect("the call reaches the daemon")
        .expect_err("a worker whose address is too long serves no session");
    assert!(
        refused.message.contains("w1.sock"),
        "the worker's own words reach the caller: {refused}"
    );
    assert!(
        refused.message.contains(&format!(
            "is {} bytes, over the {limit}-byte platform limit",
            limit + 1
        )),
        "and they say by how much the address is over: {refused}"
    );
    assert_eq!(refused.code, ErrorCode::ResourceUnavailable, "{refused}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "the create did not wait out its window for a worker that had ended: {:?}",
        started.elapsed()
    );
}

/// A managed create whose shell has no startup entry is refused by the worker as soon as it has
/// the package, with the command that installs the entry, and the reservation it held goes back.
///
/// The shell would never open its bridge, so the create would otherwise wait out the whole of the
/// worker's qualification bound, and the daemon would answer first, with an outcome that names
/// nothing the person can do.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "it places a POSIX /bin/cat as a stand-in shell binary, which this platform has not got"
)]
async fn a_managed_create_whose_shell_has_no_startup_entry_is_refused_naming_the_install() {
    let host = Host::create().with_shell_package();
    let _controller = host.start().await;
    let mut client = host.client().await;
    let mut params = create_params(host.environment_id, host.temp.root());
    params.shell_mode = ShellMode::Managed;
    params.shell = Nullable::some("zsh".to_owned());

    let refused = client
        .mutate(
            Method::SessionCreate,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &params,
        )
        .await
        .expect("the call reaches the daemon")
        .expect_err("a shell with no startup entry cannot be managed");
    // The daemon carries the worker's own words, under the code that says the shell cannot be
    // managed: a caller is told to install the entry or choose another shell, not to wait.
    assert_eq!(refused.code, ErrorCode::ShellIntegrationUnsupported);
    assert!(
        refused.message.contains("no startup entry"),
        "the worker's refusal, and not its wait running out, reaches the caller: {refused}"
    );
    assert!(
        refused.message.contains("kr shell install"),
        "the worker's own words reach the caller: {refused}"
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let left = worker_dirs(&host);
        if left.is_empty() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the directory prepared for a worker that never started is still there: {left:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// A managed create whose shell starts and never opens the bridge is answered with the worker's
/// own reason, not with an outcome nobody can act on.
///
/// The worker waits for the shell to qualify for a bound of its own, and gives up with words that
/// say what the person can do. The daemon has to wait for those words, which come after the shell
/// has started, so its bound on a create whose worker qualifies a shell is longer than the worker's.
/// A daemon whose bound ended first would answer that the worker did not report itself, and the
/// worker's words would reach nobody.
///
/// The worker reports that its launch failed only once the shell it started has ended: the daemon
/// records a launch the worker reported as failed, and a repeat of the create is told the launch
/// failed, which would be false of a shell still running. The report is held at the moment it is
/// about to be made, by a seam compiled in for tests, and the shell is looked at there. The shell
/// ignores the signals that ask a process to stop, so it is gone at that moment only if the worker
/// forced it before it reported; looked at after the create is answered, it could have been ended
/// by a worker that reported first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "it places a POSIX shell script as the shell, which this platform has not got"
)]
async fn a_managed_create_whose_shell_never_qualifies_is_answered_with_the_workers_reason() {
    let host = Host::create()
        .with_a_silent_shell_package()
        .with_the_startup_entry();
    let release = host.temp.root().join("kr-failure-report-go");
    let arrived = host.temp.root().join("kr-failure-report-go.arrived");
    let environment = host.paths();
    let supervisor = host.temp.supervisor(Box::new(WorkerWithVariable {
        name: "KR_TEST_HOLD_FAILURE_REPORT",
        value: release.display().to_string(),
        inner: host.platform_supervisor(),
    }));
    let _controller = start_daemon(
        host.temp.root(),
        &environment,
        supervisor,
        host.worker.clone(),
        host.shell_packages.clone(),
    )
    .await
    .expect("the daemon starts");
    let mut client = host.client().await;
    let mut params = create_params(host.environment_id, host.temp.root());
    params.shell_mode = ShellMode::Managed;
    params.shell = Nullable::some("zsh".to_owned());

    let environment_id = host.environment_id;
    let creating = tokio::spawn(async move {
        client
            .mutate(
                Method::SessionCreate,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(environment_id),
                &params,
            )
            .await
    });
    // The shell names itself when it starts, and its identity is taken then, while it runs: a
    // process identifier that is reused after it has gone is not mistaken for it.
    let pid_file = host.silent_shell_pid_file();
    let shell = until("the silent shell to name itself", || {
        std::fs::read_to_string(&pid_file)
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok())
            .and_then(|pid| kr_ipc::identity::process_start_identity(pid).ok())
    })
    .await;

    until(
        "the worker to be about to report that its launch failed",
        || arrived.exists().then_some(()),
    )
    .await;
    assert!(
        matches!(
            kr_ipc::identity::process_state(&shell),
            kr_ipc::identity::ProcessState::Ended
        ),
        "the worker was about to report its launch failed while the shell it started (process {}) \
         was still running",
        shell.pid.get()
    );
    std::fs::write(&release, b"").expect("lets the report go");

    let refused = creating
        .await
        .expect("the create ran")
        .expect("the call reaches the daemon")
        .expect_err("a shell that never qualifies cannot be managed");
    assert_eq!(refused.code, ErrorCode::ShellIntegrationUnsupported);
    assert!(
        refused.message.contains("did not qualify"),
        "the worker's own words do not reach the caller: {refused}"
    );
}

/// Returns the sessions that still have a directory under this environment's workers folder.
///
/// A directory that cannot be read is a failure rather than an empty answer: an assertion that
/// treated it as empty would pass for the wrong reason.
fn worker_dirs(host: &Host) -> Vec<String> {
    let directory = host.paths().workers_dir();
    let mut names: Vec<String> = std::fs::read_dir(&directory)
        .unwrap_or_else(|error| panic!("reads {}: {error}", directory.display()))
        .map(|entry| {
            entry.unwrap_or_else(|error| {
                panic!("reads an entry of {}: {error}", directory.display())
            })
        })
        .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
        .collect();
    names.sort();
    names
}

/// KR-REQ-07.14: a create past the environment's limit is refused with `SESSION_LIMIT` before
/// anything is spawned: the daemon's only request of its supervisor is the first session's worker.
/// The session already running is not evicted to make room.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_environment_limit_refuses_before_anything_is_spawned() {
    let host = Host::create().recording_launches();
    {
        // The limit is part of the environment's record, so it is set before the daemon starts.
        let mut registry = Registry::open(host.paths().registry_database(), host.environment_id)
            .expect("opens the registry");
        registry.set_session_limit(1).expect("sets the limit");
    }
    let _controller = host.start().await;
    let mut client = host.client().await;
    let created = create(&mut client, &host).await;

    let refused = client
        .mutate(
            Method::SessionCreate,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &create_params(host.environment_id, host.temp.root()),
        )
        .await
        .expect("the call reaches the daemon");
    assert_eq!(
        refused.err().map(|error| error.code),
        Some(ErrorCode::SessionLimit),
        "the environment is full and nothing is evicted to make room"
    );
    let listed: SessionListResult = client
        .request(
            Method::SessionList,
            &SessionListParams {
                environment_id: Nullable::null(),
                include_closed: true,
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the list succeeds")
        .to_typed()
        .expect("decodes");
    assert_eq!(
        listed.sessions.len(),
        1,
        "the refused create left no session behind: {:?}",
        listed.sessions
    );
    assert_eq!(listed.sessions[0].session_id, created.session.session_id);
    assert_eq!(
        listed.sessions[0].state,
        SessionState::Live,
        "and the session that was running still is"
    );
    assert_eq!(
        host.launches(),
        [Requested::Worker(host.worker.clone())],
        "the refused create launched nothing"
    );
    close(&mut client, &host, created.session.session_id).await;
}

/// KR-REQ-07.07, KR-REQ-24.05: by the time the daemon asks its supervisor for the worker, the create
/// is already durable: another reader of the registry's database finds its reservation, under its
/// create token, in the spawned phase. A create retried with that token resolves to the session its
/// first attempt made, and the environment holds one session, one launch and one worker for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repeated_create_token_returns_the_same_session() {
    let host = Host::create().recording_launches();
    let _controller = host.start().await;
    let mut client = host.client().await;
    let token = ActionId::new(kr_ipc::new_uuid());
    let params = create_params(host.environment_id, host.temp.root());

    let first: SessionCreateResult = client
        .mutate(
            Method::SessionCreate,
            token,
            ActionTarget::environment(host.environment_id),
            &params,
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the create succeeds")
        .to_typed()
        .expect("decodes");
    let second: SessionCreateResult = client
        .mutate(
            Method::SessionCreate,
            token,
            ActionTarget::environment(host.environment_id),
            &params,
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the retry succeeds")
        .to_typed()
        .expect("decodes");
    assert_eq!(
        second.session.session_id, first.session.session_id,
        "one token, one session"
    );
    assert!(second.deduplicated, "the retry says it is one");
    assert_eq!(
        second.session.root_process, first.session.root_process,
        "and it names the one shell the first attempt started"
    );
    let listed: SessionListResult = client
        .request(
            Method::SessionList,
            &SessionListParams {
                environment_id: Nullable::null(),
                include_closed: true,
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the list succeeds")
        .to_typed()
        .expect("decodes");
    assert_eq!(
        listed.sessions.len(),
        1,
        "one token, one execution: {:?}",
        listed.sessions
    );
    assert_eq!(worker_dirs(&host).len(), 1, "and one worker was prepared");
    let requests = host.requests();
    assert_eq!(requests.len(), 1, "and launched: {requests:?}");
    let token_hex: String = token
        .get()
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(
        requests[0].reserved.as_deref(),
        Some(format!("spawned {token_hex}").as_str()),
        "the reservation was on disk, under this create's token, when the worker was asked for"
    );
    close(&mut client, &host, first.session.session_id).await;
}

/// KR-REQ-05.05: a closed session's descriptor is retired, the daemon answers a reader asking about
/// the session with the closure record its worker wrote, and asking launches nothing: the only
/// process the daemon ever asked its supervisor for is the session's original worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closed_session_answers_with_the_record_its_worker_wrote() {
    let host = Host::create().recording_launches();
    let _controller = host.start().await;
    let mut client = host.client().await;
    let created = create(&mut client, &host).await;
    let session_id = created.session.session_id;
    let shell = created.session.shell_path.clone();

    let closed = close(&mut client, &host, session_id).await;
    assert_eq!(closed.session_id, session_id);

    // The worker's own record, not a reconstruction: the shell it ran survives the session.
    //
    // A close is accepted before anything is signalled, so the tombstone appears once the daemon
    // has seen the worker end. The list is asked until it does, rather than once and immediately:
    // asking once would be a test of how busy the machine is.
    let started = std::time::Instant::now();
    let deadline = started + LIVENESS_DEADLINE;
    let summary = loop {
        let listed: SessionListResult = client
            .request(
                Method::SessionList,
                &SessionListParams {
                    environment_id: Nullable::null(),
                    include_closed: true,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the list succeeds")
            .to_typed()
            .expect("decodes");
        let found = listed
            .sessions
            .iter()
            .find(|summary| summary.session_id == session_id)
            .cloned();
        if let Some(summary) = found {
            break summary;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "waited {:?} for the closed session to be listed",
            started.elapsed()
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    };
    assert_eq!(summary.state, SessionState::Closed);
    assert_eq!(
        summary.shell_path, shell,
        "the closed session still says which shell it ran"
    );
    assert!(
        summary.closure.is_present(),
        "a closed session carries its closure record"
    );

    // Nothing on disk still points at an endpoint for it: the descriptor is retired.
    let descriptor = host.paths().descriptor_file(session_id);
    let started = std::time::Instant::now();
    while descriptor.exists() {
        assert!(
            started.elapsed() < LIVENESS_DEADLINE,
            "the closed session's descriptor is still published: {}",
            descriptor.display()
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    // Asking the daemon about it answers with the record, and starts nothing in its place.
    let read: kr_protocol::session::SessionReadResult = client
        .request(
            Method::SessionRead,
            &kr_protocol::session::SessionReadParams { session_id },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the daemon answers for a closed session")
        .to_typed()
        .expect("decodes");
    assert_eq!(read.session.state, SessionState::Closed);
    assert!(read.session.closure.is_present());
    let running: SessionListResult = client
        .request(
            Method::SessionList,
            &SessionListParams {
                environment_id: Nullable::null(),
                include_closed: false,
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the list succeeds")
        .to_typed()
        .expect("decodes");
    assert!(
        running.sessions.is_empty(),
        "reading a closed session started nothing: {:?}",
        running.sessions
    );
    assert_eq!(
        host.launches(),
        [Requested::Worker(host.worker.clone())],
        "and no process was launched for it after the first"
    );
}

/// How the session a create was retried for had ended.
#[derive(Clone, Copy, Debug)]
enum Ending {
    /// Closed on request.
    Closed,
    /// Its worker was killed, and the daemon found it so.
    Crashed,
    /// Its worker was killed while the daemon was down, and the daemon that started afterwards
    /// found it so.
    CrashedWhileTheDaemonWasDown,
}

/// A create asked again, under its token, after its session ended answers with the session as it
/// ended and starts nothing.
///
/// The daemon is asked to start a worker once, for the first create. The retry is answered from
/// the closure record the first execution left: it is the same session, closed, with no endpoint,
/// and the daemon asked its supervisor for no worker and holds no live session. The control is a
/// create under another token, which starts a worker of its own, so the list of launches is one
/// that would show a second.
async fn a_create_retried_after_its_session_ended_starts_no_worker(ending: Ending) {
    let host = Host::create().recording_launches();
    let mut daemon = Some(host.start().await);
    let mut client = host.client().await;
    let params = create_params(host.environment_id, host.temp.root());
    let token = ActionId::new(kr_ipc::new_uuid());
    // The request is composed once, as a client does, and a retry sends that same request: from the
    // same connection, or from a new one once the old is gone.
    let request = client
        .compose(
            Method::SessionCreate,
            token,
            ActionTarget::environment(host.environment_id),
            &params,
        )
        .await
        .expect("composes the request");
    let created: SessionCreateResult = client
        .repeat(&request)
        .await
        .expect("the call reaches the daemon")
        .expect("the create succeeds")
        .to_typed()
        .expect("decodes");
    let session_id = created.session.session_id;
    assert_eq!(
        host.launches(),
        [Requested::Worker(host.worker.clone())],
        "the first create asked for the one worker"
    );

    match ending {
        Ending::Closed => {
            close(&mut client, &host, session_id).await;
            // The list says Closed while the daemon still lists the worker, and a retry that comes
            // then is a different case (the daemon's answer carries no endpoint for a worker that
            // says it has closed). This one is the retry once the daemon has let the session go.
            until_the_daemon_has_let_the_session_go(&host, session_id).await;
        }
        Ending::Crashed => {
            crash(&worker_of(&host, session_id));
            closure_of(&mut client, session_id).await;
        }
        Ending::CrashedWhileTheDaemonWasDown => {
            let worker = worker_of(&host, session_id);
            drop(client);
            daemon.take().expect("a daemon").stop().await;
            crash(&worker);
            daemon = Some(host.start().await);
            client = host.client().await;
            closure_of(&mut client, session_id).await;
        }
    }

    let retried: SessionCreateResult = client
        .repeat(&request)
        .await
        .expect("the call reaches the daemon")
        .expect("the retry is answered")
        .to_typed()
        .expect("decodes");
    assert!(retried.deduplicated, "{ending:?}: the retry says it is one");
    assert_eq!(
        retried.session.session_id, session_id,
        "{ending:?}: it is the session the first create made"
    );
    assert_eq!(
        retried.session.state,
        SessionState::Closed,
        "{ending:?}: and the session is as it ended, not a live one"
    );
    assert!(
        retried.endpoint.0.is_none(),
        "{ending:?}: a closed session has no endpoint to attach to"
    );
    let live: SessionListResult = client
        .request(
            Method::SessionList,
            &SessionListParams {
                environment_id: Nullable::null(),
                include_closed: false,
            },
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the list succeeds")
        .to_typed()
        .expect("decodes");
    assert!(
        live.sessions.is_empty(),
        "{ending:?}: the retry made no live session: {:?}",
        live.sessions
    );
    let launches = host.launches();
    assert_eq!(
        launches
            .iter()
            .filter(|launch| matches!(launch, Requested::Worker(_)))
            .count(),
        1,
        "{ending:?}: the retry asked for no second worker: {launches:?}"
    );

    // The control: another token is another create, and the list of launches shows it.
    let another: SessionCreateResult = client
        .mutate(
            Method::SessionCreate,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &params,
        )
        .await
        .expect("the call reaches the daemon")
        .expect("the create succeeds")
        .to_typed()
        .expect("decodes");
    assert!(!another.deduplicated);
    assert_ne!(another.session.session_id, session_id);
    assert_eq!(
        host.launches()
            .iter()
            .filter(|launch| matches!(launch, Requested::Worker(_)))
            .count(),
        2,
        "{ending:?}: a create under another token asks for a worker of its own"
    );
    close(&mut client, &host, another.session.session_id).await;
    drop(daemon);
}

/// KR-ACC-029: a create retried after its session was closed starts no worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_retried_after_its_session_closed_starts_no_worker() {
    a_create_retried_after_its_session_ended_starts_no_worker(Ending::Closed).await;
}

/// KR-ACC-029: a create retried after its worker crashed starts no worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_retried_after_its_worker_crashed_starts_no_worker() {
    a_create_retried_after_its_session_ended_starts_no_worker(Ending::Crashed).await;
}

/// KR-ACC-029: a create retried to a daemon that started after its worker crashed starts no worker.
///
/// The daemon that answers is not the one that took the first create: it holds only what that one
/// left on disk, and what it found of the session when it started.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_retried_to_a_daemon_that_found_its_worker_crashed_starts_no_worker() {
    a_create_retried_after_its_session_ended_starts_no_worker(Ending::CrashedWhileTheDaemonWasDown)
        .await;
}

async fn close(client: &mut LocalClient, host: &Host, session_id: SessionId) -> SessionCloseResult {
    let outcome = client
        .mutate(
            Method::SessionClose,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget {
                environment_id: host.environment_id,
                session_id: Nullable::some(session_id),
                session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
                application_instance_id: Nullable::null(),
                agent_binding_revision: Nullable::null(),
            },
            &SessionCloseParams { session_id },
        )
        .await
        .expect("the call reaches the daemon");
    let closed: SessionCloseResult = outcome
        .map(|value| value.to_typed().expect("decodes"))
        .unwrap_or_else(|error| panic!("the close failed: {error}"));
    // The acceptance says `closing`; the closure finishes afterwards. Waiting for the record is
    // what makes the next assertion about the record rather than about the acceptance.
    let started = tokio::time::Instant::now();
    let deadline = started + LIVENESS_DEADLINE;
    while tokio::time::Instant::now() < deadline {
        let listed: SessionListResult = client
            .request(
                Method::SessionList,
                &SessionListParams {
                    environment_id: Nullable::null(),
                    include_closed: true,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the list succeeds")
            .to_typed()
            .expect("decodes");
        if listed.sessions.iter().any(|summary| {
            summary.session_id == session_id && summary.state == SessionState::Closed
        }) {
            return closed;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!(
        "waited {:?} for the session to finish closing",
        started.elapsed()
    );
}

/// What the helper below is told: the host tree's roots, the worker and the starter.
#[cfg(windows)]
const DAEMON_RUNTIME_ROOT: &str = "KR_HOST_TEST_DAEMON_RUNTIME_ROOT";
#[cfg(windows)]
const DAEMON_STATE_ROOT: &str = "KR_HOST_TEST_DAEMON_STATE_ROOT";
#[cfg(windows)]
const DAEMON_WORKER: &str = "KR_HOST_TEST_DAEMON_WORKER";
#[cfg(windows)]
const DAEMON_STARTER: &str = "KR_HOST_TEST_DAEMON_STARTER";

/// The supervisor the daemon in the nested jobs starts its worker through: the one the shipping
/// daemon chooses.
#[cfg(windows)]
fn nested_daemon_supervisor(
    environment: &kr_ipc::paths::EnvironmentPaths,
    starter: &Path,
) -> Box<dyn WorkerSupervisor> {
    kr_controller::supervision::windows::testing::supervisor_for(environment, starter)
        .expect("the supervisor the daemon here starts through")
}

/// Hosts a control daemon for its parent's host tree, inside the jobs its parent built, until
/// those jobs end it.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a helper process of the nested-job test below, which starts it itself"]
async fn a_daemon_for_its_parents_tree() {
    let (Some(runtime_root), Some(state_root), Some(worker), Some(starter)) = (
        std::env::var_os(DAEMON_RUNTIME_ROOT),
        std::env::var_os(DAEMON_STATE_ROOT),
        std::env::var_os(DAEMON_WORKER),
        std::env::var_os(DAEMON_STARTER),
    ) else {
        return;
    };
    let paths = kr_ipc::paths::HostPaths::new(runtime_root, state_root).expect("the roots");
    let environment_id = paths
        .recorded_environment_id()
        .expect("the tree's identity")
        .expect("the tree has an environment");
    let environment = paths.environment(environment_id);
    let mut word = String::new();
    std::io::stdin()
        .read_line(&mut word)
        .expect("the parent's word that the jobs are in place");
    let supervisor = nested_daemon_supervisor(&environment, Path::new(&starter));
    let _daemon = start_daemon(
        paths.state_root(),
        &environment,
        supervisor,
        PathBuf::from(worker),
        None,
    )
    .await
    .expect("the daemon starts");
    println!("daemon ready");
    std::future::pending::<()>().await;
}

/// KR-REQ-07.58: a worker outlives every job the daemon that asked for it runs in, however those
/// jobs are nested. The daemon runs in the nesting a breakaway decision cannot see through: an
/// outer job that ends its members when it closes and does not let them leave, over an inner one
/// that lets them. A worker the daemon created itself, even one asked to break away, would still
/// be in the outer job and end with it. This one is created by the environment's task's starter,
/// so it was never in either: when the jobs close and take the daemon with them, the worker runs
/// on, and the host's cleanup still finds it by the identity the daemon recorded and closes it.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_outlives_the_nested_jobs_its_daemon_ran_in() {
    use std::io::{BufRead as _, Write as _};
    use std::os::windows::io::AsHandle as _;

    use kr_ipc::starter::{BREAKAWAY_OK, Job, KILL_ON_JOB_CLOSE};

    let host = Host::create();
    let starter = host.task.definition().starter.clone();
    let hosts = host.temp.paths().clone();
    let mut daemon = std::process::Command::new(std::env::current_exe().expect("this test"))
        .args([
            "a_daemon_for_its_parents_tree",
            "--exact",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(DAEMON_RUNTIME_ROOT, hosts.runtime_root())
        .env(DAEMON_STATE_ROOT, hosts.state_root())
        .env(DAEMON_WORKER, &host.worker)
        .env(DAEMON_STARTER, &starter)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("the daemon's process starts");
    let outer = Job::create(KILL_ON_JOB_CLOSE).expect("the outer job");
    outer
        .assign(daemon.as_handle())
        .expect("the daemon is in the outer job");
    let inner = Job::create(BREAKAWAY_OK).expect("the inner job");
    inner
        .assign(daemon.as_handle())
        .expect("the daemon is in the inner job, beneath the outer");
    writeln!(daemon.stdin.take().expect("its input"), "go").expect("the word is given");
    // Its output is read to the end on a thread of its own, so the helper never writes into a
    // closed pipe; the first line that says it is ready is passed on.
    let output = daemon.stdout.take().expect("its output");
    let (ready, is_ready) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in std::io::BufReader::new(output)
            .lines()
            .map_while(std::result::Result::ok)
        {
            if line.contains("daemon ready") {
                let _ = ready.send(());
            }
        }
    });
    is_ready
        .recv_timeout(kr_controller::testing::ENVIRONMENT_HANDOVER_DEADLINE)
        .expect("the daemon in the nested jobs is ready");

    let mut client = host.client().await;
    let created = create(&mut client, &host).await;
    drop(client);
    let registry = Registry::open(host.paths().registry_database(), host.environment_id)
        .expect("opens the registry");
    let worker = registry
        .workers()
        .expect("reads the worker records")
        .into_iter()
        .find(|worker| worker.session_id == created.session.session_id)
        .expect("the created session has a worker record")
        .process_identity;
    drop(registry);

    // The jobs close. The outer one ends every process in it, the daemon among them.
    assert!(
        daemon.try_wait().expect("the daemon's state").is_none(),
        "the daemon was still running when its jobs closed"
    );
    drop(inner);
    drop(outer);
    // Closing a job that kills on close ends its members as `TerminateJobObject` does, with the
    // exit code it is given, which is zero: that the daemon has ended is what the wait shows.
    tokio::task::spawn_blocking(move || daemon.wait())
        .await
        .expect("the wait")
        .expect("the jobs ended the daemon, and its process is collected");
    let _ = reader.join();
    assert_eq!(
        kr_ipc::identity::process_state(&worker),
        kr_ipc::identity::ProcessState::Running,
        "the worker outlived every job its daemon ran in"
    );

    // The host's cleanup finds the worker by the identity the daemon recorded, and the worker
    // closes its own session when asked.
    let environment = host.paths();
    let unresolved = tokio::task::spawn_blocking(move || {
        teardown::end_what_the_daemon_started(&environment, Vec::new())
    })
    .await
    .expect("the cleanup");
    assert_eq!(unresolved, Vec::<String>::new(), "the cleanup ended it");
    assert_ne!(
        kr_ipc::identity::process_state(&worker),
        kr_ipc::identity::ProcessState::Running,
        "the worker closed when it was asked"
    );
}

/// Removing the environment's task, as clearing the setup does, leaves a worker it started
/// running: removing a task ends no process it started.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn removing_the_environments_task_leaves_its_running_worker_running() {
    let host = Host::create();
    let daemon = host.start().await;
    let mut client = host.client().await;
    let created = create(&mut client, &host).await;
    let session_id = created.session.session_id;
    let definition = host.task.definition().clone();
    assert!(
        kr_controller::supervision::windows::remove(&definition).expect("removed"),
        "the task was there to remove"
    );
    let registry = Registry::open(host.paths().registry_database(), host.environment_id)
        .expect("opens the registry");
    let worker = registry
        .workers()
        .expect("reads the worker records")
        .into_iter()
        .find(|worker| worker.session_id == session_id)
        .expect("the created session has a worker record")
        .process_identity;
    drop(registry);
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    assert_eq!(
        kr_ipc::identity::process_state(&worker),
        kr_ipc::identity::ProcessState::Running,
        "the worker runs on after its task has gone"
    );
    let closed = close(&mut client, &host, session_id).await;
    assert_eq!(closed.session_id, session_id, "and closes as usual");
    drop(client);
    daemon.stop().await;
}

/// What `whoami` says of a process: its account, the integrity level it runs at, and whether it
/// holds the Administrators group in force.
#[derive(Debug, PartialEq, Eq)]
struct Standing {
    account: String,
    integrity: String,
    administrators: Option<bool>,
}

impl Standing {
    /// Reads the output of `whoami /user /fo csv /nh` and of `whoami /groups /fo csv /nh`.
    fn read(user: &str, groups: &str) -> Self {
        fn fields(line: &str) -> Vec<&str> {
            let line = line.trim();
            let line = line.strip_prefix('"').unwrap_or(line);
            let line = line.strip_suffix('"').unwrap_or(line);
            line.split("\",\"").collect()
        }
        let account = user
            .lines()
            .find_map(|line| fields(line).get(1).map(|sid| (*sid).to_owned()))
            .unwrap_or_else(|| panic!("whoami names the account's identifier: {user:?}"));
        let mut integrity = None;
        let mut administrators = None;
        for line in groups.lines() {
            let fields = fields(line);
            let (Some(sid), Some(attributes)) = (fields.get(2), fields.get(3)) else {
                continue;
            };
            if sid.starts_with("S-1-16-") {
                integrity = Some((*sid).to_owned());
            }
            if *sid == "S-1-5-32-544" {
                administrators = Some(!attributes.contains("deny only"));
            }
        }
        Self {
            account,
            integrity: integrity
                .unwrap_or_else(|| panic!("whoami names the integrity level: {groups:?}")),
            administrators,
        }
    }

    /// What this process, which is the daemon's, runs as.
    #[cfg(windows)]
    fn of_this_process() -> Self {
        let whoami = |argument: &str| {
            let output = std::process::Command::new("whoami.exe")
                .args([argument, "/fo", "csv", "/nh"])
                .output()
                .expect("whoami runs");
            assert!(output.status.success(), "whoami {argument} answered");
            String::from_utf8_lossy(&output.stdout).into_owned()
        };
        Self::read(&whoami("/user"), &whoami("/groups"))
    }
}

/// KR-REQ-06.12: the session root shell is not a superuser shell: the process a session launches
/// as its root shell runs as the account of the host that started it, at the integrity level that
/// account's token has, with no privilege raised by the host. On Windows the worker is created by
/// the environment's task, whose principal runs with the least privilege, and the shell it starts
/// is compared with the daemon's own process.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_root_shell_runs_as_the_hosts_own_account_and_level() {
    let host = Host::create();
    let daemon = host.start().await;
    let mut client = host.client().await;
    // The shell says who it is as it starts: its startup file runs before its first prompt, in the
    // directory the session was given. `whoami`'s switches are not paths, so the shell is told
    // not to turn them into ones.
    let startup = host.temp.root().join("kr-who.sh");
    // The program is named in full: the shell's own search path finds the coreutils `whoami` of
    // the POSIX tools first, which takes none of these switches.
    let whoami = kr_worker::testing::shell_quoted(
        &PathBuf::from(std::env::var_os("SystemRoot").expect("the system directory"))
            .join("System32")
            .join("whoami.exe"),
    );
    std::fs::write(
        &startup,
        format!(
            "MSYS_NO_PATHCONV=1 {whoami} /user /fo csv /nh > kr-user 2>&1\n\
             MSYS_NO_PATHCONV=1 {whoami} /groups /fo csv /nh > kr-groups 2>&1\n\
             : > kr-who-done\n"
        ),
    )
    .expect("writes the shell's startup file");
    let created = create_with(
        &mut client,
        &host,
        &[("ENV", startup.to_str().expect("a path"))],
    )
    .await;
    let root = host.temp.root().to_path_buf();
    until("the shell to say who it is", || {
        root.join("kr-who-done").exists().then_some(())
    })
    .await;
    let read = |name: &str| {
        std::fs::read_to_string(root.join(name)).unwrap_or_else(|error| panic!("{name}: {error}"))
    };
    let shell = Standing::read(&read("kr-user"), &read("kr-groups"));
    let daemons = Standing::of_this_process();
    assert_eq!(
        shell, daemons,
        "the root shell runs as the daemon's account, at the daemon's integrity level, with the \
         Administrators group in force exactly when the daemon has it"
    );
    close(&mut client, &host, created.session.session_id).await;
    daemon.stop().await;
}

/// KR-REQ-06.12: the comparison above decides only if the reading of `whoami` tells one principal
/// from another, and the machine it runs on cannot show that by itself: an administrator's token
/// there is the full one, the same whether a task asks for the least privilege or the highest, so a
/// shell raised above its host would read the same as one that was not. Here the reading is held to
/// what `whoami` printed for the principals a shell could run as: the full administrator the
/// daemon runs as on that machine, the same administrator under a restricted token, the system
/// account, and an ordinary account. Each of the others differs from the administrator in the
/// field a shell run above or below its host would differ in.
#[test]
fn the_reading_of_whoami_tells_the_principals_a_shell_could_run_as_apart() {
    fn printed(name: &str) -> Standing {
        let read = |kind: &str| {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/whoami")
                .join(format!("{name}-{kind}.csv"));
            std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path:?}: {error}"))
        };
        Standing::read(&read("user"), &read("groups"))
    }
    const HIGH: &str = "S-1-16-12288";
    let administrator = printed("administrator");
    assert!(
        administrator.account.ends_with("-500"),
        "the administrator is the built-in account: {administrator:?}"
    );
    assert_eq!(administrator.integrity, HIGH);
    assert_eq!(
        administrator.administrators,
        Some(true),
        "the full token holds the Administrators group in force"
    );

    // The same account with the Administrators group present only to deny, which is how a token
    // that is not the full one holds it.
    let restricted = printed("restricted");
    assert_eq!(restricted.account, administrator.account);
    assert_eq!(restricted.integrity, administrator.integrity);
    assert_eq!(restricted.administrators, Some(false));
    assert_ne!(restricted, administrator);

    // A shell run by the system account: another account, at the highest level there is.
    let system = printed("system");
    assert_eq!(system.account, "S-1-5-18");
    assert_eq!(system.integrity, "S-1-16-16384");
    assert_ne!(system.account, administrator.account);
    assert_ne!(system.integrity, administrator.integrity);

    // An ordinary account signed in at the medium level, which holds no Administrators group at
    // all: another account, at a lower level, with the group absent.
    let standard = printed("standard");
    assert_ne!(standard.account, administrator.account);
    assert_eq!(standard.integrity, "S-1-16-8192");
    assert_eq!(standard.administrators, None);
    assert_ne!(standard.integrity, administrator.integrity);
}

/// What the daemon's `host.doctor` says.
#[cfg(windows)]
async fn doctor_of(client: &mut LocalClient) -> kr_protocol::hostinfo::HostDoctorResult {
    client
        .request(Method::HostDoctor, &())
        .await
        .expect("the call reaches the daemon")
        .expect("the doctor answers")
        .to_typed()
        .expect("decodes")
}

/// `kr doctor` says whether this daemon can start workers: where the environment's task is the one
/// this installation registers it says so, and where the task is gone it says that nothing can be
/// started and what to run.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_doctor_says_whether_the_environments_task_can_start_workers() {
    use kr_protocol::hostinfo::{DoctorStatus, HostDoctorResult};

    let host = Host::create();
    let daemon = host.start().await;
    let mut client = host.client().await;
    let supervisor_check = |doctor: HostDoctorResult| {
        let check = doctor
            .checks
            .into_iter()
            .find(|check| check.id() == "supervisor")
            .expect("the doctor has a check of what starts workers");
        (
            check.status,
            check.detail().to_owned(),
            check.remedy().map(str::to_owned),
        )
    };
    let (status, _, _) = supervisor_check(doctor_of(&mut client).await);
    assert_eq!(
        status,
        DoctorStatus::Ok,
        "the task is there to start workers"
    );
    assert!(
        kr_controller::supervision::windows::remove(host.task.definition()).expect("removed"),
        "the task was there to remove"
    );
    let (status, detail, remedy) = supervisor_check(doctor_of(&mut client).await);
    assert_eq!(
        status,
        DoctorStatus::Failed,
        "nothing can be started without the task"
    );
    assert!(
        remedy.is_some_and(|remedy| remedy.contains("kr host startup --set standalone")),
        "the remedy names the setup step: {detail}"
    );
    daemon.stop().await;
}

/// The doctor's line about the peer check the workers stated, where it has one.
#[cfg(windows)]
fn peer_check_line(
    doctor: kr_protocol::hostinfo::HostDoctorResult,
) -> Option<kr_protocol::hostinfo::DoctorCheck> {
    doctor
        .checks
        .into_iter()
        .find(|check| check.id() == "gateway-peer-check")
}

/// Starts a daemon, makes one session through it and returns that session with the doctor's line
/// about the peer check, and ends the daemon: the line a worker's own report made.
///
/// With `temporary_folder`, the worker the daemon starts is given that folder as its temporary
/// folder, which is where its check makes the folder it makes its socket in.
#[cfg(windows)]
async fn the_peer_check_line_after_a_create(
    host: &Host,
    temporary_folder: Option<&Path>,
) -> (SessionCreateResult, kr_protocol::hostinfo::DoctorCheck) {
    let environment = host.paths();
    let inner = host.platform_supervisor();
    let supervisor = match temporary_folder {
        Some(folder) => host.temp.supervisor(Box::new(WorkerWithVariable {
            name: "TMP",
            value: folder.display().to_string(),
            inner,
        })),
        None => host.temp.supervisor(inner),
    };
    let daemon = start_daemon(
        host.temp.root(),
        &environment,
        supervisor,
        host.worker.clone(),
        None,
    )
    .await
    .expect("the daemon starts");
    let mut client = host.client().await;
    let created = create(&mut client, host).await;
    let line = peer_check_line(doctor_of(&mut client).await)
        .expect("a Windows daemon with a running session has a line about the peer check");
    close(&mut client, host, created.session.session_id).await;
    drop(client);
    daemon.stop().await;
    (created, line)
}

/// KR-REQ-07.45: a worker whose check of its host could not be made starts all the same. Its
/// session is created and live, and the doctor says what the worker found and that a command
/// integration that needs a gateway runs as typed; a worker whose host lets the check be made
/// states that it passed.
///
/// The worker's temporary folder is a folder that exists, whose path is over what a Unix-domain
/// socket's path can hold, so the socket its check asks with cannot be made there and the check
/// states that it could not set it up. The worker is the real one, started through the host's own
/// task.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_never_stops_a_start() {
    use kr_protocol::hostinfo::DoctorStatus;

    let host = Host::create();
    let long = host.temp.root().join("t".repeat(130));
    std::fs::create_dir(&long).expect("makes a temporary folder with a long name");
    assert!(
        long.as_os_str().len() > 128,
        "the folder's path is over what a socket's path holds"
    );
    let (created, line) = the_peer_check_line_after_a_create(&host, Some(&long)).await;
    assert_eq!(
        created.session.state,
        SessionState::Live,
        "the session started whatever its worker found"
    );
    assert_eq!(line.status, DoctorStatus::Warning);
    assert!(
        line.detail().contains("could not set up the socket"),
        "{}",
        line.detail()
    );
    assert!(
        line.detail().contains("runs without it, as typed"),
        "{}",
        line.detail()
    );
    assert!(line.remedy().is_some());
    drop(host);

    // A host with an ordinary temporary folder: the worker's check passes.
    let host = Host::create();
    let (created, line) = the_peer_check_line_after_a_create(&host, None).await;
    assert_eq!(created.session.state, SessionState::Live);
    assert_eq!(line.status, DoctorStatus::Ok, "{}", line.detail());
    assert!(
        line.detail()
            .contains("passed in 1 of the running sessions"),
        "{}",
        line.detail()
    );
}

/// A worker states its peer check once, to the daemon that started it, so a daemon that starts
/// again reads the worker it adopts as not known, and says so as Ok and not as a warning. It does
/// not put its own answer in the worker's place: the line says "not known" and nothing of a pass.
/// A session created after the restart states its own, and the line counts each.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_that_starts_again_reads_an_adopted_worker_as_unknown() {
    use kr_protocol::hostinfo::DoctorStatus;

    let host = Host::create();
    let first = host.start().await;
    let mut client = host.client().await;
    let adopted = create(&mut client, &host).await;
    let before = peer_check_line(doctor_of(&mut client).await)
        .expect("a Windows daemon with a running session has a line about the peer check");
    assert_eq!(before.status, DoctorStatus::Ok);
    assert!(
        before
            .detail()
            .contains("passed in 1 of the running sessions"),
        "the daemon the worker reported to knows its class: {}",
        before.detail()
    );
    drop(client);
    first.stop().await;

    let second = host.start().await;
    let mut client = host.client().await;
    let started = tokio::time::Instant::now();
    let after = loop {
        if let Some(line) = peer_check_line(doctor_of(&mut client).await) {
            break line;
        }
        assert!(
            started.elapsed() < LIVENESS_DEADLINE,
            "the replacement daemon never adopted the worker"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    assert_eq!(after.status, DoctorStatus::Ok, "{}", after.detail());
    assert!(
        after
            .detail()
            .contains("is not known in 1 of the running sessions"),
        "{}",
        after.detail()
    );
    assert!(
        !after.detail().contains("passed"),
        "the daemon's own answer is not the worker's: {}",
        after.detail()
    );

    // A session this daemon starts states its own.
    let created = create(&mut client, &host).await;
    let counted = peer_check_line(doctor_of(&mut client).await).expect("a line");
    assert!(
        counted
            .detail()
            .contains("passed in 1 of the running sessions"),
        "{}",
        counted.detail()
    );
    assert!(
        counted
            .detail()
            .contains("is not known in 1 of the running sessions"),
        "{}",
        counted.detail()
    );
    close(&mut client, &host, created.session.session_id).await;
    close(&mut client, &host, adopted.session.session_id).await;
    drop(client);
    second.stop().await;
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-07.66, KR-REQ-24.25: what a crashed worker leaves, and who stops it
// ---------------------------------------------------------------------------------------------

/// The root shell's startup file, which builds the session's tree and writes each member's process
/// number where the test reads it.
///
/// `plain` is a background job. `stubborn` ignores hang-up and terminate, and writes its number
/// only once its traps are in place. `orphan` is the same with its parent gone. `escaped` (Unix)
/// calls `setsid` in a child of its own, so it leaves the terminal's session, and keeps its parent
/// alive. `jobonly` (Windows) is made with a console of its own, so only the session's job holds
/// it.
const TREE: &str = r#"
n() { p=$2; if [ -r "/proc/$p/winpid" ]; then p=$(cat "/proc/$p/winpid"); fi; printf '%s
' "$p" > "$1.pid"; }
sleep 600 &
n plain $!
case $(uname) in
  MINGW*|MSYS*)
    ( trap '' HUP TERM; exec sleep 601 ) &
    n stubborn $!
    ( ( trap '' HUP TERM; exec sleep 602 ) & n orphan $! )
    "${SYSTEMROOT:-/c/Windows}/System32/WindowsPowerShell/v1.0/powershell.exe" -NoProfile -Command '$p = Start-Process -FilePath "$env:SystemRoot\System32\PING.EXE" -ArgumentList "-n","605","127.0.0.1" -WindowStyle Hidden -PassThru; Set-Content -Path jobonly.pid -Value $p.Id'
    ;;
  *)
    sh -c 'trap "" HUP TERM; echo $$ > stubborn.pid; exec sleep 601' &
    ( sh -c 'trap "" HUP TERM; echo $$ > orphan.pid; exec sleep 602' & )
    perl -e 'use POSIX qw(setsid); $SIG{HUP} = "IGNORE"; $SIG{TERM} = "IGNORE"; if (fork() == 0) { setsid() or die "setsid: $!"; open(F, ">escaped.pid"); print F $$; close F; exec "sleep", "603"; } sleep 600' &
    ;;
esac
"#;

/// What the root shell goes on to do once the test says so, on a Linux host with a service manager:
/// it makes `drifter`, which ignores hang-up and terminate, calls `setsid` and has its parent end
/// at once, so it is in no list of the session's tree and the service's control group is all that
/// holds it.
const DRIFTER: &str = r#"
while [ ! -e kr-go ]; do sleep 0.05; done
perl -e 'use POSIX qw(setsid); $SIG{HUP} = "IGNORE"; $SIG{TERM} = "IGNORE"; exit 0 if fork(); setsid() or die "setsid: $!"; open(F, ">drifter.pid"); print F $$; close F; exec "sleep", "604";'
"#;

/// Everything the crash tests started, ended by identity when a test is over however it ended.
struct Members(Vec<kr_protocol::identity::ProcessStartIdentity>);

impl Drop for Members {
    fn drop(&mut self) {
        for identity in &self.0 {
            let _ = kr_ipc::identity::stop_process(identity, kr_ipc::identity::Stop::Kill);
        }
    }
}

/// How a crash test starts its worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Start {
    /// As the daemon starts one on this platform without a service manager: a detached process on
    /// Unix, and on Windows the environment's task.
    Plain,
    /// Through the service manager the shipping daemon chooses: launchd on macOS, a transient user
    /// service on Linux.
    Service,
}

/// Reads the number a member of the tree wrote, once it has written one.
fn member_of(host: &Host, name: &str) -> Option<kr_protocol::identity::ProcessStartIdentity> {
    let text = std::fs::read_to_string(host.temp.root().join(format!("{name}.pid"))).ok()?;
    let pid = text.trim().parse::<u32>().ok()?;
    kr_ipc::identity::process_start_identity(pid).ok()
}

/// Waits for `check` to give something, polling, for at most [`LIVENESS_DEADLINE`].
async fn until<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let started = tokio::time::Instant::now();
    loop {
        if let Some(found) = check() {
            return found;
        }
        assert!(
            started.elapsed() < LIVENESS_DEADLINE,
            "waited {LIVENESS_DEADLINE:?} for {what}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// Waits until the worker's record of its session's processes names every member of `named`, read
/// as the control daemon reads it.
///
/// Only the record decides, with a deadline that ends a wait nothing will answer. What each poll
/// found is kept, so that a wait that does end says what the journal held and which members the
/// record lacked. Every member of these trees runs for minutes, and the record holds a process
/// only until it is read as ended, so a member that the record lacks and that has ended stops the
/// wait at once and is named: the tree did not stay up, which no wait on the worker's record can
/// answer.
async fn until_recorded(
    host: &Host,
    session_id: SessionId,
    named: &[(&str, kr_protocol::identity::ProcessStartIdentity)],
) {
    let started = tokio::time::Instant::now();
    loop {
        let found = match read_record(host, session_id) {
            Err(error) => format!("the journal could not be read: {error}"),
            Ok(None) => "the journal held no record".to_owned(),
            Ok(Some(record)) => {
                let lacking: Vec<&(&str, kr_protocol::identity::ProcessStartIdentity)> = named
                    .iter()
                    .filter(|(_, identity)| !record.processes.contains(identity))
                    .collect();
                if lacking.is_empty() {
                    return;
                }
                let names: Vec<&str> = lacking.iter().map(|(name, _)| *name).collect();
                for (name, identity) in &lacking {
                    assert_ne!(
                        kr_ipc::identity::process_state(identity),
                        kr_ipc::identity::ProcessState::Ended,
                        "{name} is no longer running, so the tree did not stay up: the record names \
                         {} processes and lacks {names:?}",
                        record.processes.len(),
                    );
                }
                format!(
                    "the record names {} processes and lacks {names:?}; what the worker could not \
                     establish: {:?}",
                    record.processes.len(),
                    record.limits
                )
            }
        };
        assert!(
            started.elapsed() < LIVENESS_DEADLINE,
            "waited {LIVENESS_DEADLINE:?} for the worker to record its session's processes: {found}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// What the worker has recorded of its session's processes, as the control daemon reads it, or why
/// the journal would not say.
fn read_record(
    host: &Host,
    session_id: SessionId,
) -> kr_worker::error::Result<Option<kr_worker::ownership::OwnedRecord>> {
    kr_worker::journal::Journal::open_read_only(host.paths().journal_database(session_id))?
        .read_owned(session_id)
}

/// What the worker has recorded of its session's processes, if the journal says.
#[cfg(unix)]
fn recorded_by(host: &Host, session_id: SessionId) -> Option<kr_worker::ownership::OwnedRecord> {
    read_record(host, session_id).ok().flatten()
}

/// The identity of a session's worker, from the registry the daemon wrote.
fn worker_of(host: &Host, session_id: SessionId) -> kr_protocol::identity::ProcessStartIdentity {
    let registry = Registry::open(host.paths().registry_database(), host.environment_id)
        .expect("opens the registry");
    registry
        .workers()
        .expect("reads the worker records")
        .into_iter()
        .find(|worker| worker.session_id == session_id)
        .expect("a worker record")
        .process_identity
}

/// Stops the worker where it is, without ending it: it runs nothing more until it is killed.
/// Asks for the stop and returns whether every thread of the worker has stopped.
#[cfg(target_os = "linux")]
fn hold_still(worker: &kr_protocol::identity::ProcessStartIdentity) -> bool {
    let pid = rustix::process::Pid::from_raw(i32::try_from(worker.pid.get()).expect("a pid"))
        .expect("a process number");
    rustix::process::kill_process(pid, rustix::process::Signal::STOP).expect("stops it");
    let Ok(threads) = std::fs::read_dir(format!("/proc/{}/task", worker.pid.get())) else {
        return false;
    };
    let mut all = true;
    for thread in threads.flatten() {
        let state = std::fs::read_to_string(thread.path().join("stat"))
            .ok()
            .and_then(|stat| {
                stat.rsplit_once(')')
                    .and_then(|(_, rest)| rest.split_whitespace().next().map(str::to_owned))
            });
        all &= matches!(state.as_deref(), Some("T" | "t"));
    }
    all
}

/// Kills the worker, the way a crash does: no chance to say anything.
fn crash(worker: &kr_protocol::identity::ProcessStartIdentity) {
    assert_eq!(
        kr_ipc::identity::process_state(worker),
        kr_ipc::identity::ProcessState::Running,
        "the worker is running before it is killed"
    );
    #[cfg(unix)]
    {
        let pid = rustix::process::Pid::from_raw(i32::try_from(worker.pid.get()).expect("a pid"))
            .expect("a process number");
        rustix::process::kill_process(pid, rustix::process::Signal::KILL).expect("kills it");
    }
    #[cfg(windows)]
    {
        let status = std::process::Command::new("taskkill.exe")
            .args(["/PID", &worker.pid.get().to_string(), "/F"])
            .status()
            .expect("taskkill runs");
        assert!(status.success(), "taskkill ended the worker");
    }
}

/// Lists the closed sessions through the daemon until `session_id` is one, and returns its closure.
async fn closure_of(
    client: &mut LocalClient,
    session_id: SessionId,
) -> kr_protocol::session::ClosureRecord {
    let started = tokio::time::Instant::now();
    loop {
        let listed: SessionListResult = client
            .request(
                Method::SessionList,
                &SessionListParams {
                    environment_id: Nullable::null(),
                    include_closed: true,
                },
            )
            .await
            .expect("the call reaches the daemon")
            .expect("the list succeeds")
            .to_typed()
            .expect("decodes");
        if let Some(closure) = listed
            .sessions
            .iter()
            .find(|summary| {
                summary.session_id == session_id && summary.state == SessionState::Closed
            })
            .and_then(|summary| summary.closure.0.clone())
        {
            return closure;
        }
        assert!(
            started.elapsed() < LIVENESS_DEADLINE,
            "waited {LIVENESS_DEADLINE:?} for the closure"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// What a crashed worker's session must have had stopped by the time its closure is visible, and
/// what its coverage says.
struct Expect {
    /// The members the platform's boundary or the worker's record holds.
    ended: Vec<&'static str>,
    /// The members that ignore the request to end, which the cleanup has to force.
    forced: Vec<&'static str>,
    /// Whether the closure claims every owned process was accounted for.
    complete: bool,
}

impl Expect {
    fn of(start: Start) -> Self {
        let mut ended = vec!["plain", "stubborn", "orphan"];
        let mut forced = Vec::new();
        let mut complete = false;
        if cfg!(windows) {
            ended.push("jobonly");
            complete = true;
        } else {
            forced.extend(["stubborn", "orphan"]);
            if cfg!(target_os = "linux") {
                // The worker is the child subreaper, so a process that left the root's session
                // while its parent lives is in its tree.
                ended.push("escaped");
                forced.push("escaped");
                if start == Start::Service {
                    // A process in no list at all, held by the service's control group.
                    ended.push("drifter");
                    forced.push("drifter");
                    complete = true;
                }
            }
        }
        Self {
            ended,
            forced,
            complete,
        }
    }
}

/// Builds the tree, crashes the worker and checks what is left when the closure can be read.
///
/// With `daemon_down` the daemon is stopped before the worker is killed and started again
/// afterwards, so it is the start of a daemon that finds a worker dead.
async fn a_crashed_workers_session_is_stopped_before_its_closure_is_recorded(
    start: Start,
    daemon_down: bool,
) {
    let host = match start {
        Start::Plain => Host::create(),
        Start::Service => Host::create().through_the_platform(),
    }
    .recording_launches();
    let drifts = cfg!(target_os = "linux") && start == Start::Service;
    let script = host.temp.root().join("tree.sh");
    std::fs::write(
        &script,
        if drifts {
            format!("{TREE}{DRIFTER}")
        } else {
            TREE.to_owned()
        },
    )
    .expect("writes the tree");
    let daemon = host.start().await;
    let client_first = host.client().await;
    let mut client = client_first;
    let created = create_with(
        &mut client,
        &host,
        &[("ENV", script.to_str().expect("a path"))],
    )
    .await;
    let session_id = created.session.session_id;
    let root = created
        .session
        .root_process
        .as_ref()
        .cloned()
        .expect("the session names its root shell");
    let expect = Expect::of(start);
    let mut named: Vec<(&str, kr_protocol::identity::ProcessStartIdentity)> =
        vec![("root", root.clone())];
    for name in &expect.ended {
        if *name == "drifter" {
            continue;
        }
        let identity = until(&format!("{name} to write its number"), || {
            member_of(&host, name)
        })
        .await;
        named.push((*name, identity));
    }
    #[cfg_attr(not(unix), expect(unused_mut, reason = "only Unix adds a late member"))]
    let mut members = Members(named.iter().map(|(_, identity)| identity.clone()).collect());
    // The one process the platform leaves for ever (macOS) is the test's to end by identity.
    #[cfg(unix)]
    if !expect.ended.contains(&"escaped") {
        let escaped = until("escaped to write its number", || {
            member_of(&host, "escaped")
        })
        .await;
        members.0.push(escaped);
    }
    // The worker has recorded them: this is what the cleanup acts on.
    until_recorded(&host, session_id, &named).await;
    let worker = worker_of(&host, session_id);
    // A process that is in no list of the session's tree and is in the service's control group.
    // The worker is held still first, so that it can look at nothing and write nothing while the
    // shell makes it: the record the worker leaves cannot name it, and only the group can end it.
    #[cfg(target_os = "linux")]
    if drifts {
        // The stop of two of the processes that ignore the request is refused, as the kernel
        // refuses one that belongs to another account: only the service manager can end them, and
        // the closure must say it was forced. `orphan` stays in the service's group itself.
        let member = |wanted: &str| {
            named
                .iter()
                .find(|(name, _)| *name == wanted)
                .map(|(_, identity)| identity.clone())
                .unwrap_or_else(|| panic!("the tree's {wanted} member"))
        };
        let stubborn = member("stubborn");
        kr_controller::testing::refuse_stopping(stubborn.clone());
        kr_controller::testing::refuse_stopping(member("orphan"));
        until("the worker to stop, every thread of it", || {
            hold_still(&worker).then_some(())
        })
        .await;
        // `stubborn` is also moved into a control group two levels below the service's, as a
        // process of a session can be by what it runs: the manager's kill reaches it there, and
        // the cleanup has to read it as the group's member to say it was forced. The service's
        // group is the account's own to make groups in under a user service manager.
        let below = Path::new("/sys/fs/cgroup")
            .join(
                recorded_by(&host, session_id)
                    .and_then(|record| record.cgroup)
                    .expect("the worker recorded its group")
                    .trim_start_matches('/'),
            )
            .join("below/under");
        std::fs::create_dir_all(&below).expect("makes control groups below the service's");
        std::fs::write(below.join("cgroup.procs"), stubborn.pid.get().to_string())
            .expect("moves the stubborn process into it");
        let now = std::fs::read_to_string(format!("/proc/{}/cgroup", stubborn.pid.get()))
            .expect("its group");
        assert!(
            now.trim().ends_with("/below/under"),
            "the stubborn process is in a group below the service's: {now}"
        );
        std::fs::write(host.temp.root().join("kr-go"), b"").expect("lets the shell go on");
        let drifter = until("the drifter to write its number", || {
            member_of(&host, "drifter")
        })
        .await;
        members.0.push(drifter.clone());
        let record = recorded_by(&host, session_id).expect("the record");
        let group = record
            .cgroup
            .as_deref()
            .expect("the worker recorded its group");
        let ran_in = std::fs::read_to_string(format!("/proc/{}/cgroup", drifter.pid.get()))
            .expect("its group");
        assert!(
            ran_in.trim().trim_start_matches("0::").starts_with(group),
            "the drifter is in the service's control group or one below it: {ran_in} against {group}"
        );
        assert!(
            !record.processes.contains(&drifter),
            "the record does not name the drifter: {record:?}"
        );
        named.push(("drifter", drifter));
    }
    #[cfg(not(target_os = "linux"))]
    let _ = drifts;
    let descriptor = kr_ipc::descriptor::read(&host.paths(), session_id)
        .expect("reads the runtime directory")
        .expect("the session's descriptor is published");
    let (daemon, mut client) = if daemon_down {
        drop(client);
        daemon.stop().await;
        crash(&worker);
        (host.start().await, host.client().await)
    } else {
        crash(&worker);
        (daemon, client)
    };
    let closure = closure_of(&mut client, session_id).await;

    // Nothing more is waited for from here: the closure is written after the cleanup.
    assert_eq!(
        closure.reason,
        kr_protocol::session::ClosureReason::WorkerCrash
    );
    for (name, identity) in &named {
        assert_eq!(
            kr_ipc::identity::process_state(identity),
            kr_ipc::identity::ProcessState::Ended,
            "{name} was still there when the closure was written: {closure:?}"
        );
        // Every member is listed whoever ended it, the drifter, which the worker never recorded
        // and only the unit's control group held, among them: the manager's kill ended it, and the
        // closure says so.
        let listed = closure
            .terminated
            .iter()
            .find(|terminated| terminated.identity == *identity)
            .unwrap_or_else(|| panic!("{name} is named in the closure: {closure:?}"));
        assert_eq!(
            listed.forced,
            expect.forced.contains(name),
            "{name} forced or not as expected: {closure:?}"
        );
    }
    assert_eq!(
        closure.ownership_coverage,
        if expect.complete {
            kr_protocol::session::OwnershipCoverage::Complete
        } else {
            kr_protocol::session::OwnershipCoverage::Incomplete
        },
        "{closure:?}"
    );
    if !expect.complete {
        assert!(
            closure
                .surviving
                .iter()
                .any(|resource| resource.kind == "unestablished"),
            "an incomplete closure says what was not found: {closure:?}"
        );
    }
    // The worker's endpoint and descriptor are gone, and the daemon started one worker.
    assert!(
        kr_ipc::descriptor::read(&host.paths(), session_id)
            .expect("reads the runtime directory")
            .is_none(),
        "the descriptor was fenced"
    );
    #[cfg(unix)]
    assert!(
        !Path::new(&descriptor.endpoint).exists(),
        "the endpoint was fenced"
    );
    #[cfg(windows)]
    let _ = descriptor;
    assert_eq!(
        host.launches()
            .iter()
            .filter(|launch| matches!(launch, Requested::Worker(_)))
            .count(),
        1,
        "the crash started no second worker"
    );
    // The record the dead worker left does not name what only the service's group held: it was
    // stopped before the shell made the process, so nothing could have written it in since.
    #[cfg(target_os = "linux")]
    if let Some((_, drifter)) = named.iter().find(|(name, _)| *name == "drifter") {
        let record = recorded_by(&host, session_id).expect("the record the worker left");
        assert!(
            !record.processes.contains(drifter),
            "the final record does not name the drifter either: {record:?}"
        );
    }
    drop(members);
    drop(client);
    daemon.stop().await;
}

/// KR-REQ-07.66, KR-REQ-24.25: a crash is cleaned up before the session's identity is released.
///
/// The worker is killed without a chance to say anything (`SIGKILL`, or `taskkill /F` on Windows,
/// where core-ci's windows job runs this case), and the closure the daemon writes names the crash,
/// the processes of the session's tree it ended and whether it could account for all of them.
///
/// KR-REQ-27.05, the part about an independent kill of the worker: the worker dies with the daemon
/// running, the session's own tree is stopped before the closure that names the crash is recorded,
/// and the crash starts no second worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crashed_workers_tree_is_stopped_before_its_closure_is_recorded() {
    a_crashed_workers_session_is_stopped_before_its_closure_is_recorded(Start::Plain, false).await;
}

/// The same when it is the start of a daemon that finds the worker dead.
///
/// KR-REQ-27.05, the part about independent kills: the worker dies while the daemon is stopped, and
/// the daemon that starts after finds the dead worker, stops its session's tree and records the
/// crash, starting no second worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crashed_workers_tree_is_stopped_by_the_daemon_that_starts_after_it() {
    a_crashed_workers_session_is_stopped_before_its_closure_is_recorded(Start::Plain, true).await;
}

/// The same under the service manager the shipping daemon chooses, whose control group also holds
/// what the worker never saw.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    target_os = "linux",
    ignore = "starts transient units in this account's own service manager (`systemctl --user`), so \
              an ordinary run on a person's machine does not run it; \
              `scripts/service-manager-cases.sh` runs it"
)]
async fn a_crashed_workers_tree_is_stopped_under_the_platforms_service_manager() {
    if kr_ipc::testing::account_launchd::stands_down("a launchd job") {
        return;
    }
    a_crashed_workers_session_is_stopped_before_its_closure_is_recorded(Start::Service, false)
        .await;
}

/// The client half of the survivor test, run only as the survivor process itself.
///
/// It is started by the session's root shell with hang-up and terminate ignored, and it waits for
/// the test to say the worker is gone. Then it does what a process left behind by a session can do
/// to act as that session, and writes down what came of each attempt: it reaches for the worker's
/// old endpoint, asks the daemon to attach to the old session, and writes to the terminal it was
/// given.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "the client half of the survivor test, run only as its own process"]
async fn a_survivor_of_a_crashed_session_tries_to_act_as_it() {
    let Some(directory) = std::env::var_os("KR_SURVIVOR_DIR").map(PathBuf::from) else {
        return;
    };
    let config = loop {
        if directory.join("survivor.go").exists()
            && let Ok(text) = std::fs::read_to_string(directory.join("survivor.config"))
        {
            break text;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    let mut lines = config.lines();
    let (worker_endpoint, controller_endpoint, session) = (
        lines.next().expect("the worker's endpoint").to_owned(),
        lines.next().expect("the daemon's endpoint").to_owned(),
        lines.next().expect("the session").to_owned(),
    );
    let session_id: SessionId = session.parse().expect("the session identifier");
    let mut said = Vec::new();

    // The worker's own endpoint, which the session's worker answered on.
    said.push(match kr_ipc::paths::Endpoint::from_path(&worker_endpoint) {
        Ok(endpoint) => {
            match LocalClient::connect(&endpoint, LocalClientKind::Cli, build()).await {
                Ok(_) => "worker_endpoint=connected".to_owned(),
                Err(_) => "worker_endpoint=refused".to_owned(),
            }
        }
        Err(_) => "worker_endpoint=refused".to_owned(),
    });

    // The daemon, asked to put a prompt to the agent of the session this process belongs to.
    let endpoint = kr_ipc::paths::Endpoint::from_path(&controller_endpoint).expect("an endpoint");
    let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
        .await
        .expect("the daemon is there to be asked");
    let environment_id = EnvironmentId::new(
        std::env::var("KR_SURVIVOR_ENVIRONMENT")
            .expect("the environment")
            .parse()
            .expect("an environment identifier"),
    );
    let instance = kr_protocol::ids::ApplicationInstanceId::new(kr_ipc::new_uuid());
    let outcome = client
        .mutate(
            Method::AgentPromptSubmit,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget {
                environment_id,
                session_id: Nullable::some(session_id),
                session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
                application_instance_id: Nullable::some(instance),
                agent_binding_revision: Nullable::some(
                    kr_protocol::ids::AgentBindingRevision::new(1),
                ),
            },
            &kr_protocol::agent::AgentPromptParams {
                target: kr_protocol::agent::AgentMutationTarget {
                    subject: kr_protocol::agent::AgentSubject {
                        session_id,
                        application_instance_id: instance,
                    },
                    binding_revision: kr_protocol::ids::AgentBindingRevision::new(1),
                },
                draft_id: Nullable::null(),
                text: Nullable::some(
                    kr_protocol::agent::PromptText::new("run this").expect("a prompt"),
                ),
            },
        )
        .await;
    said.push(match outcome {
        Ok(Err(error)) => format!("daemon_prompt=refused:{}", error.code.as_str()),
        Err(error) => format!("daemon_prompt=failed:{error}"),
        Ok(Ok(_)) => "daemon_prompt=accepted".to_owned(),
    });

    // The terminal this process was given, whose other end went with the worker.
    let written = {
        use std::io::Write as _;
        let mut out = std::io::stdout();
        out.write_all(b"x\n").and_then(|()| out.flush())
    };
    said.push(if written.is_err() {
        "terminal_write=refused".to_owned()
    } else {
        "terminal_write=written".to_owned()
    });

    // Written whole and then named, so a reader never meets it half written.
    std::fs::write(directory.join("survivor.out.part"), said.join("\n"))
        .expect("writes what came of it");
    std::fs::rename(
        directory.join("survivor.out.part"),
        directory.join("survivor.out"),
    )
    .expect("names what came of it");
    // And stays, as a survivor does, until the test ends it.
    tokio::time::sleep(std::time::Duration::from_secs(600)).await;
}

/// The contract for a process that outlasts the cleanup: it is named in the closure by
/// identifier, start and where it ran, with incomplete coverage; the session's endpoint,
/// descriptor and terminal are gone, so nothing it holds lets it act as the session; and no later
/// session shares its identity.
///
/// The process is real, started by the session's shell, and keeps running. The platform's refusal
/// to stop it is the only part supplied (a test has no second account to make a process that
/// refuses a signal), through the hook the controller offers its tests.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_process_that_outlasts_the_cleanup_is_named_and_cannot_act_as_the_session() {
    let host = Host::create().recording_launches();
    let half = host.temp.root().join("survivor-half");
    kr_ipc::testing::place_and_start_once(
        &std::env::current_exe().expect("this test's own path"),
        &half,
        &["--list"],
    );
    let script = host.temp.root().join("survivor.sh");
    std::fs::write(
        &script,
        format!(
            "export KR_SURVIVOR_DIR={root} KR_SURVIVOR_ENVIRONMENT='{environment}'\n\
             sleep 600 &\n\
             echo $! > plain.pid\n\
             sh -c 'trap \"\" HUP TERM; echo $$ > survivor.pid; exec \"$0\" --ignored --exact \
             a_survivor_of_a_crashed_session_tries_to_act_as_it --nocapture' {half} &\n",
            root = kr_worker::testing::shell_quoted(host.temp.root()),
            environment = host.environment_id,
            half = kr_worker::testing::shell_quoted(&half),
        ),
    )
    .expect("writes the startup file");
    let daemon = host.start().await;
    let mut client = host.client().await;
    let created = create_with(
        &mut client,
        &host,
        &[("ENV", script.to_str().expect("a path"))],
    )
    .await;
    let session_id = created.session.session_id;
    let plain = until("plain to write its number", || member_of(&host, "plain")).await;
    let survivor = until("the survivor to write its number", || {
        member_of(&host, "survivor")
    })
    .await;
    let _members = Members(vec![plain.clone(), survivor.clone()]);
    until_recorded(&host, session_id, &[("the survivor", survivor.clone())]).await;
    let descriptor = kr_ipc::descriptor::read(&host.paths(), session_id)
        .expect("reads the runtime directory")
        .expect("the session's descriptor is published");
    let cgroup = recorded_by(&host, session_id).and_then(|record| record.cgroup);
    kr_controller::testing::refuse_stopping(survivor.clone());
    std::fs::write(
        host.temp.root().join("survivor.config"),
        format!(
            "{}\n{}\n{}\n",
            descriptor.endpoint,
            host.paths()
                .controller_endpoint()
                .expect("an endpoint")
                .as_text(),
            session_id
        ),
    )
    .expect("writes the survivor's instructions");

    crash(&worker_of(&host, session_id));
    let closure = closure_of(&mut client, session_id).await;

    // The closure names it, and does not claim it gone.
    assert_eq!(
        closure.reason,
        kr_protocol::session::ClosureReason::WorkerCrash
    );
    let named = closure
        .surviving
        .iter()
        .find(|resource| resource.kind == "process")
        .unwrap_or_else(|| panic!("the survivor is in the closure: {closure:?}"));
    assert!(
        named
            .detail
            .contains(&format!("process {} ", survivor.pid.get()))
            && named
                .detail
                .contains(&format!("started {}", survivor.start_value.get())),
        "by identifier and start: {named:?}"
    );
    assert!(
        named.detail.contains("recorded the session's processes in")
            || named.detail.contains("ran in the control group"),
        "and by where the worker recorded it: {named:?} (the worker's group was {cgroup:?})"
    );
    assert!(
        !closure
            .terminated
            .iter()
            .any(|terminated| terminated.identity == survivor),
        "it is not claimed gone"
    );
    assert_eq!(
        closure.ownership_coverage,
        kr_protocol::session::OwnershipCoverage::Incomplete
    );
    assert_eq!(
        kr_ipc::identity::process_state(&survivor),
        kr_ipc::identity::ProcessState::Running,
        "it is still there"
    );
    assert_eq!(
        kr_ipc::identity::process_state(&plain),
        kr_ipc::identity::ProcessState::Ended,
        "and what could be stopped was"
    );

    // Nothing it holds lets it act as the session.
    assert!(
        kr_ipc::descriptor::read(&host.paths(), session_id)
            .expect("reads the runtime directory")
            .is_none(),
        "the descriptor is gone"
    );
    std::fs::write(host.temp.root().join("survivor.go"), b"").expect("lets the survivor try");
    let said = until("the survivor to say what came of its attempts", || {
        std::fs::read_to_string(host.temp.root().join("survivor.out")).ok()
    })
    .await;
    eprintln!("what the survivor's attempts came to: {said}");
    assert!(said.contains("worker_endpoint=refused"), "{said}");
    assert!(
        said.contains("daemon_prompt=refused:SESSION_CLOSED"),
        "{said}"
    );
    assert!(said.contains("terminal_write=refused"), "{said}");

    // And no later session shares its identity.
    let second = create(&mut client, &host).await;
    let registry = Registry::open(host.paths().registry_database(), host.environment_id)
        .expect("opens the registry");
    let first_reservation = registry
        .reservation_for_session(session_id)
        .expect("reads")
        .expect("the first session's reservation");
    let second_reservation = registry
        .reservation_for_session(second.session.session_id)
        .expect("reads")
        .expect("the second session's reservation");
    assert_ne!(
        first_reservation.reservation_id, second_reservation.reservation_id,
        "so the service and the control group named from it differ"
    );
    assert!(
        second_reservation.display_number.get() > first_reservation.display_number.get(),
        "and so does the number of the endpoint"
    );
    drop(registry);
    close(&mut client, &host, second.session.session_id).await;
    drop(client);
    daemon.stop().await;
}

/// Adds one variable to the environment of the worker the daemon starts, as every supervisor here
/// hands the process it starts.
#[derive(Debug)]
struct WorkerWithVariable {
    name: &'static str,
    value: String,
    inner: Box<dyn WorkerSupervisor>,
}

impl WorkerSupervisor for WorkerWithVariable {
    fn start(&self, launch: &WorkerLaunch) -> LaunchOutcome {
        let mut told = launch.clone();
        told.desktop_environment
            .push((self.name.to_owned(), self.value.clone()));
        self.inner.start(&told)
    }

    fn start_service(&self, launch: &ServiceLaunch) -> LaunchOutcome {
        self.inner.start_service(launch)
    }

    fn describe(&self) -> &'static str {
        "this host's supervisor, with a variable added to the worker's environment"
    }
}

/// KR-REQ-17.54: a worker its daemon launched serves no local caller what the host holds to its
/// owner's lease before the daemon has said what the local owner may do, from the first moment its
/// endpoint is bound.
///
/// The worker is held between its shell and its ready report by a seam compiled in for tests, with
/// its endpoint already bound, so the window is reached by construction: a local client on that
/// endpoint is refused a read that is held, and is not refused what is the session's own tooling.
/// Once the daemon has recorded the worker and told it, the same client is served.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_serves_no_held_method_to_a_local_caller_before_its_daemon_has_told_it() {
    let host = Host::create();
    let release = host.temp.root().join("kr-ready-go");
    let environment = host.paths();
    let supervisor = host.temp.supervisor(Box::new(WorkerWithVariable {
        name: "KR_TEST_HOLD_READY",
        value: release.display().to_string(),
        inner: host.platform_supervisor(),
    }));
    let daemon = start_daemon(
        host.temp.root(),
        &environment,
        supervisor,
        host.worker.clone(),
        None,
    )
    .await
    .expect("the daemon starts");
    let mut client = host.client().await;
    let params = create_params(host.environment_id, host.temp.root());
    let create = tokio::spawn(async move {
        let outcome = client
            .mutate(
                Method::SessionCreate,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(params.environment_id),
                &params,
            )
            .await;
        (client, outcome)
    });
    let (session_id, display) = until("the reservation to be claimed", || {
        let registry =
            Registry::open(host.paths().registry_database(), host.environment_id).ok()?;
        let claimed = registry
            .reservations_in(kr_controller::registry::LaunchPhase::Claimed)
            .ok()?;
        claimed
            .first()
            .map(|reservation| (reservation.session_id, reservation.display_number))
    })
    .await;

    // The worker serves its endpoint while it waits to report: a local client reaches it.
    let endpoint = host
        .paths()
        .worker_endpoint(display)
        .expect("the worker's endpoint");
    let mut local = {
        let started = tokio::time::Instant::now();
        loop {
            match LocalClient::connect(&endpoint, LocalClientKind::Cli, build()).await {
                Ok(connected) => break connected,
                Err(error) => {
                    assert!(
                        started.elapsed() < LIVENESS_DEADLINE,
                        "the worker's endpoint was not reachable: {error}"
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            }
        }
    };
    let refused = local
        .request(
            Method::SessionRead,
            &kr_protocol::session::SessionReadParams { session_id },
        )
        .await
        .expect("the worker answers")
        .expect_err("a held read is refused before the daemon has told the worker");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(
        refused.message.contains("not yet told this session"),
        "{refused:?}"
    );
    let tooling = local
        .request(
            Method::QuestionReadOwn,
            &kr_protocol::question::QuestionReadOwnParams {
                session_id,
                question_id: kr_protocol::ids::QuestionId::new(kr_ipc::new_uuid()),
                caller_token: kr_protocol::question::CallerToken::new(vec![
                    0;
                    kr_protocol::question::CALLER_TOKEN_BYTES
                ]),
                wait_ms: Nullable::null(),
            },
        )
        .await
        .expect("the worker answers")
        .expect_err("a process outside every session has no question");
    assert_eq!(tooling.code, ErrorCode::NotInKrSession, "{tooling:?}");

    // The worker reports, the daemon records it and tells it, and the same client is served.
    std::fs::write(&release, b"go").expect("releases the worker");
    let (mut client, created) = create.await.expect("the create ends");
    created
        .expect("the call reaches the daemon")
        .expect("the session is created");
    // The daemon tells a worker as it makes it known, waiting for that at most a short while, so
    // a worker that was slow to answer is told by the daemon's next pass instead.
    let started = tokio::time::Instant::now();
    loop {
        let answer = local
            .request(
                Method::SessionRead,
                &kr_protocol::session::SessionReadParams { session_id },
            )
            .await
            .expect("the worker answers");
        if answer.is_ok() {
            break;
        }
        assert!(
            started.elapsed() < LIVENESS_DEADLINE,
            "a worker the daemon has told serves a host that is not exclusive: {answer:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    close(&mut client, &host, session_id).await;
    drop(client);
    daemon.stop().await;
}

/// KR-REQ-07.66, KR-REQ-24.25: a worker that dies after its claim and before it reports itself has
/// started a shell, and what that shell started is stopped before the session identity is released.
///
/// The worker is held between its shell and its ready report by a seam compiled in for tests, so
/// the state is reached by construction: the registry shows the reservation claimed and no worker
/// row, and the create that was waiting for the report gives up when the worker dies.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_that_dies_after_its_claim_and_before_it_reports_has_its_tree_stopped() {
    let host = Host::create().recording_launches();
    let release = host.temp.root().join("kr-ready-go");
    let script = host.temp.root().join("tree.sh");
    std::fs::write(&script, TREE).expect("writes the tree");
    // The worker is started with the hold; the daemon's supervisor adds the variable.
    let environment = host.paths();
    let supervisor = host.temp.supervisor(Box::new(WorkerWithVariable {
        name: "KR_TEST_HOLD_READY",
        value: release.display().to_string(),
        inner: Box::new(DetachedSupervisor::new()),
    }));
    let daemon = start_daemon(
        host.temp.root(),
        &environment,
        supervisor,
        host.worker.clone(),
        None,
    )
    .await
    .expect("the daemon starts");
    let mut client = host.client().await;
    let mut params = create_params(host.environment_id, host.temp.root());
    params
        .environment_snapshot
        .push(kr_protocol::session::EnvironmentVariable {
            name: "ENV".to_owned(),
            value: script.display().to_string(),
        });
    let create = tokio::spawn(async move {
        client
            .mutate(
                Method::SessionCreate,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(params.environment_id),
                &params,
            )
            .await
    });
    let session_id = until("the reservation to be claimed", || {
        let registry =
            Registry::open(host.paths().registry_database(), host.environment_id).ok()?;
        let claimed = registry
            .reservations_in(kr_controller::registry::LaunchPhase::Claimed)
            .ok()?;
        claimed.first().map(|reservation| reservation.session_id)
    })
    .await;
    let mut named = Vec::new();
    for name in ["plain", "stubborn", "orphan"] {
        named.push((
            name,
            until(&format!("{name} to write its number"), || {
                member_of(&host, name)
            })
            .await,
        ));
    }
    let _members = Members(named.iter().map(|(_, identity)| identity.clone()).collect());
    until_recorded(&host, session_id, &named).await;
    let launcher = {
        let registry = Registry::open(host.paths().registry_database(), host.environment_id)
            .expect("opens the registry");
        registry
            .reservation_for_session(session_id)
            .expect("reads")
            .expect("the reservation")
            .launcher_identity
            .expect("the launch recorded the worker")
    };
    assert!(
        Registry::open(host.paths().registry_database(), host.environment_id)
            .expect("opens the registry")
            .workers()
            .expect("reads")
            .iter()
            .all(|worker| worker.session_id != session_id),
        "the worker has not reported, so the registry holds no worker for the session"
    );
    crash(&launcher);
    let _ = create.await;

    let mut client = host.client().await;
    let closure = closure_of(&mut client, session_id).await;
    assert_eq!(
        closure.reason,
        kr_protocol::session::ClosureReason::WorkerCrash
    );
    for (name, identity) in &named {
        assert_eq!(
            kr_ipc::identity::process_state(identity),
            kr_ipc::identity::ProcessState::Ended,
            "{name} was still there when the closure was written: {closure:?}"
        );
        assert!(
            closure
                .terminated
                .iter()
                .any(|terminated| terminated.identity == *identity),
            "{name} is named in the closure: {closure:?}"
        );
    }
    assert_eq!(
        closure.ownership_coverage,
        kr_protocol::session::OwnershipCoverage::Incomplete
    );
    drop(client);
    daemon.stop().await;
}

/// KR-REQ-07.66, KR-REQ-24.25: a worker that accepted a close and died before it recorded its own
/// closure is a crash, and what its session owned is stopped before the daemon records the closure.
///
/// The worker is stopped (not ended) once it has accepted the close, so it can neither signal its
/// tree nor write a closure, and then ended; the test reads the journal to show it left none.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_that_dies_after_accepting_a_close_has_its_tree_stopped_by_the_daemon() {
    let host = Host::create().recording_launches();
    let script = host.temp.root().join("tree.sh");
    std::fs::write(&script, TREE).expect("writes the tree");
    let daemon = host.start().await;
    let mut client = host.client().await;
    let created = create_with(
        &mut client,
        &host,
        &[("ENV", script.to_str().expect("a path"))],
    )
    .await;
    let session_id = created.session.session_id;
    let mut named = Vec::new();
    for name in ["plain", "stubborn", "orphan"] {
        named.push((
            name,
            until(&format!("{name} to write its number"), || {
                member_of(&host, name)
            })
            .await,
        ));
    }
    let _members = Members(named.iter().map(|(_, identity)| identity.clone()).collect());
    until_recorded(&host, session_id, &named).await;
    let worker = worker_of(&host, session_id);
    let pid = rustix::process::Pid::from_raw(i32::try_from(worker.pid.get()).expect("a pid"))
        .expect("a process number");

    // The close is accepted, and the worker is stopped before it can do anything with it.
    let accepted: SessionCloseResult = client
        .mutate(
            Method::SessionClose,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget {
                environment_id: host.environment_id,
                session_id: Nullable::some(session_id),
                session_epoch: Nullable::some(kr_protocol::ids::SessionEpoch::V1),
                application_instance_id: Nullable::null(),
                agent_binding_revision: Nullable::null(),
            },
            &SessionCloseParams { session_id },
        )
        .await
        .expect("the call reaches the daemon")
        .map(|value| value.to_typed().expect("decodes"))
        .unwrap_or_else(|error| panic!("the close failed: {error}"));
    rustix::process::kill_process(pid, rustix::process::Signal::STOP).expect("stops the worker");
    assert!(
        accepted.closure.0.is_none(),
        "the worker accepted the close and had recorded no closure: {accepted:?}"
    );
    let journal =
        kr_worker::journal::Journal::open_read_only(host.paths().journal_database(session_id))
            .expect("opens the journal");
    assert!(
        journal.read_closure(session_id).expect("reads").is_none(),
        "the journal holds no closure, so what follows is the daemon's"
    );
    drop(journal);
    crash(&worker);

    let closure = closure_of(&mut client, session_id).await;
    for (name, identity) in &named {
        assert_eq!(
            kr_ipc::identity::process_state(identity),
            kr_ipc::identity::ProcessState::Ended,
            "{name} was still there when the closure was written: {closure:?}"
        );
    }
    assert!(
        closure
            .terminated
            .iter()
            .any(|terminated| terminated.identity == named[1].1 && terminated.forced),
        "the process that ignores the request was forced by the daemon: {closure:?}"
    );
    drop(client);
    daemon.stop().await;
}

/// What the root shell does at once in the control group tests: it makes `leaver`, which ignores
/// hang-up and terminate, calls `setsid` and has its parent end, so that it is in no list of the
/// session's tree and only the session's control group holds it.
#[cfg(target_os = "linux")]
const LEAVER: &str = r#"
perl -e 'use POSIX qw(setsid); $SIG{HUP} = "IGNORE"; $SIG{TERM} = "IGNORE"; exit 0 if fork(); setsid() or die "setsid: $!"; open(F, ">leaver.pid"); print F $$; close F; exec "sleep", "607";'
"#;

/// KR-REQ-07.60: a session whose worker is the process of a service of its own rests on a control
/// group that worker makes below the service. The root shell is placed in it before it runs, so a
/// process that left the shell's session and lost its parent is in it, and the closure ends it
/// with the group and says it accounted for everything.
///
/// The control group is the kernel's: the shell's and the leaver's own `/proc/<pid>/cgroup` name
/// it, and the worker's record says the session rests on it.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "starts transient units in this account's own service manager (`systemctl --user`), so \
            an ordinary run on a person's machine does not run it; \
            `scripts/service-manager-cases.sh` runs it"]
async fn a_session_in_a_service_rests_on_a_control_group_and_a_close_ends_what_left_its_tree() {
    let host = Host::create().through_the_platform().recording_launches();
    let script = host.temp.root().join("leaver.sh");
    std::fs::write(&script, LEAVER).expect("writes the script");
    let daemon = host.start().await;
    let mut client = host.client().await;
    let created = create_with(
        &mut client,
        &host,
        &[("ENV", script.to_str().expect("a path"))],
    )
    .await;
    let session_id = created.session.session_id;
    let root = created
        .session
        .root_process
        .as_ref()
        .cloned()
        .expect("the session names its root shell");
    let leaver = until("the leaver to write its number", || {
        member_of(&host, "leaver")
    })
    .await;
    let _cleanup = Members(vec![root.clone(), leaver.clone()]);

    let record = until(
        "the worker to record the leaver below a control group",
        || recorded_by(&host, session_id).filter(|record| record.processes.contains(&leaver)),
    )
    .await;
    assert!(
        record.boundary.contains("control group") && record.boundary.ends_with("/session"),
        "the session rests on the control group the worker made: {}",
        record.boundary
    );
    for (what, who) in [("root shell", &root), ("leaver", &leaver)] {
        let group = std::fs::read_to_string(format!("/proc/{}/cgroup", who.pid.get()))
            .expect("the process's group");
        assert!(
            group.trim().ends_with("/session"),
            "the {what} is in the session's control group: {group}"
        );
    }
    let lineage = kr_ipc::identity::process_lineage(
        u32::try_from(leaver.pid.get()).expect("a process number"),
    )
    .expect("the leaver's lineage");
    assert_ne!(
        lineage.session,
        Some(u32::try_from(root.pid.get()).expect("a process number")),
        "the leaver left the root shell's session, so only the group held it"
    );

    close(&mut client, &host, session_id).await;
    let closure = closure_of(&mut client, session_id).await;
    assert_eq!(
        kr_ipc::identity::process_state(&leaver),
        kr_ipc::identity::ProcessState::Ended,
        "the closure left the leaver running: {closure:?}"
    );
    assert!(
        closure
            .terminated
            .iter()
            .any(|terminated| terminated.identity == leaver),
        "the closure names the leaver among the processes it ended: {closure:?}"
    );
    assert_eq!(
        closure.ownership_coverage,
        kr_protocol::session::OwnershipCoverage::Complete,
        "a boundary that held everything reports complete coverage: {closure:?}"
    );
    drop(client);
    daemon.stop().await;
}

/// KR-REQ-07.60: a session whose worker is not the process of a service of its own, as one started
/// as a detached process is not, has no control group to rest on, and rests on its terminal and
/// process group as it always did. It claims no more than that.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_whose_worker_is_no_service_rests_on_its_terminal() {
    let host = Host::create().recording_launches();
    let daemon = host.start().await;
    let mut client = host.client().await;
    let created = create_with(&mut client, &host, &[]).await;
    let session_id = created.session.session_id;
    let record = until("the worker to record its session's boundary", || {
        recorded_by(&host, session_id)
    })
    .await;
    assert!(
        record.boundary.contains("controlling terminal")
            && !record.boundary.contains("control group"),
        "the boundary is the terminal's, not a group's: {}",
        record.boundary
    );
    close(&mut client, &host, session_id).await;
    drop(client);
    daemon.stop().await;
}
