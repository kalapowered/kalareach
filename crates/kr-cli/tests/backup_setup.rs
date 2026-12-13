//! `kr backup setup`, against a real control daemon, the storage service stand-in and the real `kr`
//! binary on a pseudo-terminal, or on Windows on a pseudo-console.
//!
//! The owner's command makes the recovery seed in its own process, shows the kit once, and gives
//! the daemon what it needs to write the bundle, enrol the host's writer and record the setup, and
//! nothing that opens a backup.
//! Everything but the service is real. The service is the stand-in (`kr-service-stand-in`), which
//! answers as the deployed Worker does and is held to a recording of it.
//!
//! On Windows the window is a pseudo-console that runs this test binary as the observer
//! (`setup_console`), which runs `kr`, ignores Ctrl-C and Ctrl-Break itself, and then says how it
//! ended and what it found in the console, and reads one line of its own: the one thing that shows
//! what `kr` left waiting in the console.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kr_client::recovery::{kit_fingerprint, parse_kit};
use kr_client::services::account::{AccountToken, IssuedGrant, RefreshToken};
use kr_controller::account::{HostAccount, Service};
use kr_controller::backup::store::{Production, Remote};
use kr_controller::backup::uploader::SERVICE_CHAIN_LENGTH;
use kr_controller::config::Outbound;
use kr_controller::error::ControllerError;
use kr_controller::quiet::Timer;
use kr_controller::service::{Controller, ControllerSetup};
use kr_controller::singleton::SingletonLock;
use kr_controller::supervision::{LaunchOutcome, WorkerLaunch, WorkerSupervisor};
use kr_controller::testing::HeldTimer;
use kr_crypto::kdf::RecoverySeed;
use kr_crypto::store::{StoreSelection, open_store_in};
use kr_ipc::client::LocalClient;
use kr_ipc::endpoint::Listener;
use kr_ipc::paths::Endpoint;
use kr_ipc::verify::ControllerIdentity;
use kr_protocol::backup_setup::{BackupSetupState, BackupStatusParams, BackupStatusResult};
use kr_protocol::ids::{ArchiveId, BackupGeneration, BuildId};
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::Method;
use kr_protocol::scalars::Nullable;
use kr_protocol::service::GatewayOrigin;
use kr_service_stand_in::{ACCOUNT, Moment, Served, TOKEN, serve};
use serde_json::Value;

#[cfg(windows)]
mod setup_console;
mod support;

use support::kr;

/// How long a wait for something to happen is given. It fails when the thing never happens.
const LIVENESS_DEADLINE: Duration = Duration::from_secs(120);

/// Where the stand-in is asked to write and read the recovery bundle.
const SYNC: &str = "/api/sync/exchange";

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

/* -------------------------------------------------------------------------- */
/* A host and its daemon                                                       */
/* -------------------------------------------------------------------------- */

#[derive(Debug)]
struct NoWorkers;

impl WorkerSupervisor for NoWorkers {
    fn start(&self, _launch: &WorkerLaunch) -> LaunchOutcome {
        LaunchOutcome::NotStarted {
            detail: "this test starts no workers".to_owned(),
        }
    }

    fn describe(&self) -> &'static str {
        "a supervisor that starts nothing"
    }
}

/// A host signed in to the stand-in's account, with its daemon, and directories of its own for the
/// commands it runs.
struct Rig {
    served: Arc<Served>,
    timer: Arc<HeldTimer>,
    endpoint: Endpoint,
    controller: Option<Arc<Controller>>,
    serving: Vec<tokio::task::JoinHandle<kr_controller::error::Result<()>>>,
    work: PathBuf,
    home: PathBuf,
    // Declared last: the directory is removed after every field above has let go of its files.
    temp: kr_ipc::testing::TempHost,
}

impl Drop for Rig {
    fn drop(&mut self) {
        for task in &self.serving {
            task.abort();
        }
    }
}

impl Rig {
    async fn start() -> Self {
        Self::start_at(Arc::new(serve().await), |_| {}).await
    }

    /// A host whose storage service is one its owner runs: the stand-in is another service than
    /// the managed account service, as it is for a shipped daemon, and the host is signed in at it
    /// for storage.
    async fn start_owner_run() -> Self {
        Self::start_over(Arc::new(serve().await), |_| {}, true).await
    }

    /// As [`Self::start_owner_run`], for a host that stands before its daemon starts as `prepare`
    /// leaves it.
    async fn start_owner_run_with(prepare: impl FnOnce(&kr_ipc::testing::TempHost)) -> Self {
        Self::start_over(Arc::new(serve().await), prepare, true).await
    }

    /// A host that stands before its daemon starts as `prepare` leaves it.
    async fn start_with(prepare: impl FnOnce(&kr_ipc::testing::TempHost)) -> Self {
        Self::start_at(Arc::new(serve().await), prepare).await
    }

    /// A host configured for `served`, which may hold the backups of another host.
    async fn start_at(
        served: Arc<Served>,
        prepare: impl FnOnce(&kr_ipc::testing::TempHost),
    ) -> Self {
        Self::start_over(served, prepare, false).await
    }

    /// As [`Self::start_at`], with the daemon given no standing for the stand-in as the managed
    /// account service when `owner_run`.
    async fn start_over(
        served: Arc<Served>,
        prepare: impl FnOnce(&kr_ipc::testing::TempHost),
        owner_run: bool,
    ) -> Self {
        let temp = kr_ipc::testing::TempHost::create();
        let work = temp.root().join("w");
        let home = temp.root().join("h");
        for directory in [&work, &home] {
            std::fs::create_dir(directory).expect("a directory on the internal disk");
        }
        #[cfg(windows)]
        for directory in ["Local", "Roaming"] {
            std::fs::create_dir_all(home.join("AppData").join(directory))
                .expect("a folder for the host's program data");
        }
        write_document(&temp, served.origin());
        keep_sign_in(&temp, served.origin()).await;
        let environment = temp.environment();
        let environment_id = temp.environment_id();
        environment.create().expect("the environment's directories");
        prepare(&temp);
        let secrets = environment.secrets_dir();
        let timer = HeldTimer::automatic();
        let origin = served.origin().to_owned();
        let controller = kr_controller::testing::taken_over(|| {
            let secrets = secrets.clone();
            kr_controller::testing::with_account_origin(
                (!owner_run).then(|| origin.clone()),
                Controller::start_on_timer(
                    ControllerSetup {
                        paths: environment.clone(),
                        environment_id,
                        identity: Box::new(move || {
                            let store = open_store_in(&secrets)
                                .expect("a secret store for the test environment");
                            Ok(ControllerIdentity::open(
                                store.store.as_ref(),
                                environment_id,
                                false,
                            )
                            .expect("an identity"))
                        }),
                        secret_store: StoreSelection::File,
                        boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
                        supervisor: Box::new(NoWorkers),
                        worker_program: PathBuf::from("/nonexistent/kr-worker"),
                        build_id: build(),
                        release: "0".to_owned(),
                        shell_packages: None,
                        terminal: Box::new(kr_controller::supervision::NoTerminal),
                    },
                    Arc::clone(&timer) as Arc<dyn Timer>,
                ),
            )
        })
        .await
        .unwrap_or_else(|error| panic!("the daemon starts: {error}"));
        let endpoint = environment.controller_endpoint().expect("an endpoint");
        let clients = Listener::bind(&endpoint).expect("binds the client endpoint");
        let serving = vec![tokio::spawn(Arc::clone(&controller).serve_clients(clients))];
        Self {
            temp,
            served,
            timer,
            endpoint,
            controller: Some(controller),
            serving,
            work,
            home,
        }
    }

    /// The daemon, which the rig holds until [`Self::let_go_of_the_daemon`].
    fn controller(&self) -> &Arc<Controller> {
        self.controller
            .as_ref()
            .expect("the daemon is held until the case lets go of it")
    }

    /// Ends the daemon and returns when it is gone: the tasks that serve are cancelled and awaited,
    /// the rig lets go of the daemon, and the lock that the daemon holds on its environment can be
    /// taken. On Windows that lock is an open file that shares nothing, so a scan of the host's
    /// files meets it for as long as the daemon is alive. The host's folder stays.
    async fn let_go_of_the_daemon(&mut self) {
        for task in std::mem::take(&mut self.serving) {
            task.abort();
            let _ = task.await;
        }
        drop(self.controller.take());
        let lock = self.temp.environment().singleton_lock();
        let begun = Instant::now();
        loop {
            match SingletonLock::hold(&lock, self.temp.environment_id()) {
                Ok(held) => {
                    drop(held);
                    return;
                }
                Err(ControllerError::AlreadyRunning { .. })
                    if begun.elapsed() < LIVENESS_DEADLINE =>
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(error) => panic!(
                    "the lock {} was not free {:?} after the rig let go of the daemon: {error}",
                    lock.display(),
                    begun.elapsed()
                ),
            }
        }
    }

    fn origin(&self) -> &str {
        self.served.origin()
    }

    /// The requests the stand-in has been given for `path`.
    fn requests_to(&self, path: &str) -> usize {
        self.served.web().requests_to(path)
    }

    /// The environment every `kr` this test runs is given on Windows: what a program needs to start
    /// there, and this host's directories.
    #[cfg(windows)]
    fn variables(&self) -> Vec<(&'static str, String)> {
        let mut variables = Vec::new();
        for name in [
            "SystemRoot",
            "SystemDrive",
            "windir",
            "TEMP",
            "TMP",
            "ComSpec",
            "PATHEXT",
        ] {
            if let Ok(value) = std::env::var(name) {
                variables.push((name, value));
            }
        }
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
        variables.push(("PATH", format!(r"{root}\System32")));
        variables.push(("TERM", "xterm-256color".to_owned()));
        // The folders a program keeps its data in are the host's own below its home.
        variables.push(("USERPROFILE", self.home.display().to_string()));
        variables.push((
            "LOCALAPPDATA",
            self.home
                .join("AppData")
                .join("Local")
                .display()
                .to_string(),
        ));
        variables.push((
            "APPDATA",
            self.home
                .join("AppData")
                .join("Roaming")
                .display()
                .to_string(),
        ));
        variables.push((
            "KR_RUNTIME_DIR",
            self.temp.paths().runtime_root().display().to_string(),
        ));
        variables.push((
            "KR_STATE_DIR",
            self.temp.paths().state_root().display().to_string(),
        ));
        variables
    }

    /// The environment every `kr` this test runs is given: this host's directories, a home of its
    /// own, and nothing of the person running the test.
    #[cfg(unix)]
    fn variables(&self) -> Vec<(&'static str, String)> {
        vec![
            ("PATH", "/usr/bin:/bin".to_owned()),
            ("TERM", "xterm-256color".to_owned()),
            ("HOME", self.home.display().to_string()),
            (
                "KR_RUNTIME_DIR",
                self.temp.paths().runtime_root().display().to_string(),
            ),
            (
                "KR_STATE_DIR",
                self.temp.paths().state_root().display().to_string(),
            ),
        ]
    }

    /// Runs `kr` with `line` and waits for it. Its standard input is empty and its output is a
    /// pipe, so it is not at a terminal.
    fn run(&self, line: &[&str]) -> std::process::Output {
        self.run_with(line, &[])
    }

    /// As [`Self::run`], with more variables in the command's environment.
    fn run_with(&self, line: &[&str], more: &[(&str, &str)]) -> std::process::Output {
        std::process::Command::new(kr())
            .args(line)
            .env_clear()
            .envs(self.variables())
            .envs(more.iter().copied())
            .current_dir(&self.work)
            .stdin(std::process::Stdio::null())
            .output()
            .expect("kr runs")
    }

    /// `backup.status`, as the command asks it.
    async fn status(&self) -> BackupStatusResult {
        let mut client = LocalClient::connect(&self.endpoint, LocalClientKind::Cli, build())
            .await
            .expect("connects");
        client
            .request(Method::BackupStatus, &BackupStatusParams {})
            .await
            .expect("the call reaches the daemon")
            .expect("backup.status is served on the local socket")
            .to_typed()
            .expect("a result of the declared shape")
    }

    /// Whether the daemon's record shows `generation` of `archive` as made and published.
    fn published(&self, archive: ArchiveId, generation: u64) -> bool {
        self.controller()
            .backup()
            .generation(archive, BackupGeneration::new(generation))
            .expect("the store reads")
            .is_some_and(|record| {
                record.production == Production::Complete && record.remote == Remote::Published
            })
    }

    /// Waits until `generation` of `archive` is published, looking again each time the daemon
    /// finishes a pass.
    async fn until_published(&self, archive: ArchiveId, generation: u64) {
        self.until_published_within(archive, generation, LIVENESS_DEADLINE)
            .await;
    }

    /// As [`Self::until_published`], with a deadline of the caller's.
    async fn until_published_within(
        &self,
        archive: ArchiveId,
        generation: u64,
        deadline: Duration,
    ) {
        let mut passes = self
            .controller()
            .backup_runtime()
            .expect("a carrier")
            .passes();
        tokio::time::timeout(deadline, async {
            while !self.published(archive, generation) {
                passes.changed().await.expect("the carrier is running");
            }
        })
        .await
        .unwrap_or_else(|_| panic!("generation {generation} was never published"));
    }

    /// The fingerprint of the setup the daemon records, when it records one.
    async fn recorded_kit(&self) -> Option<String> {
        match self.status().await.setup {
            BackupSetupState::Committed {
                kit_fingerprint, ..
            } => Some(kit_fingerprint),
            BackupSetupState::None {} | BackupSetupState::InProgress { .. } => None,
        }
    }
}

fn write_document(host: &kr_ipc::testing::TempHost, origin: &str) {
    write_document_at(host, origin, 1);
}

/// As [`write_document`], at the revision named: a document changed in place is a changed backup.
fn write_document_at(host: &kr_ipc::testing::TempHost, origin: &str, revision: u64) {
    let environment = host.environment();
    let mut document = kr_protocol::hostinfo::configuration::ConfigurationDocument::empty();
    document.revision = revision;
    document.storage.origin = Nullable::some(origin.to_owned());
    let path = kr_worker::config::document_path(&environment);
    std::fs::create_dir_all(path.parent().expect("a state directory")).expect("the directory");
    kr_ipc::paths::write_owner_only_file(
        &path,
        kr_protocol::hostinfo::configuration::contents(&document).as_bytes(),
    )
    .expect("the document");
}

/// Keeps a sign-in in the secret store the daemon will open, as a finished browser sign-in leaves
/// one.
async fn keep_sign_in(host: &kr_ipc::testing::TempHost, origin: &str) {
    let environment = host.environment();
    let store = open_store_in(&environment.secrets_dir()).expect("the daemon's secret store");
    let account = HostAccount::new(
        Arc::from(store.store),
        host.environment_id(),
        environment.runtime_root(),
        Ok(Service::at_origin(
            &GatewayOrigin::new(origin).expect("the service's origin"),
            Vec::new(),
            Outbound::Closed("this suite only keeps the grant it seeds".to_owned()),
        )),
        None,
    );
    account
        .keep_for_test(IssuedGrant {
            client: kr_client::services::account::Client::Desktop,
            access_token: AccountToken::new(TOKEN).expect("a token"),
            // Long enough that a slow run is not ended by a token that nothing here can renew.
            expires_in_seconds: 86_400,
            refresh_token: RefreshToken::new("a-refresh-token").expect("a token"),
            scopes: ["openid", "voice", "backup.write"]
                .iter()
                .map(|scope| (*scope).to_owned())
                .collect(),
            subject: "account-1".to_owned(),
        })
        .await;
}

/* -------------------------------------------------------------------------- */
/* A terminal window                                                           */
/* -------------------------------------------------------------------------- */

/// A terminal window `kr` runs in, with the person's side of it: what the window has shown, and a
/// way to type.
struct Window {
    /// Held so that the terminal stays open for as long as the window does; Unix reads its modes.
    #[cfg_attr(
        windows,
        expect(dead_code, reason = "the pseudo-console is held open and never read")
    )]
    terminal: portable_pty::PtyPair,
    shell: Box<dyn portable_pty::Child + Send + Sync>,
    typing: Arc<Mutex<Box<dyn Write + Send>>>,
    seen: Arc<Mutex<Vec<u8>>>,
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = self.shell.kill();
        let _ = self.shell.wait();
    }
}

impl Window {
    /// Opens a window whose shell runs `kr` with `arguments`, prints the status it ended with, and
    /// then reads one line of its own, so a test can tell whether anything was left waiting in the
    /// terminal's input.
    fn run(rig: &Rig, arguments: &[&str]) -> Self {
        Self::run_with(rig, arguments, &[])
    }

    /// As [`Self::run`], with more variables in the command's environment.
    fn run_with(rig: &Rig, arguments: &[&str], more: &[(&str, &str)]) -> Self {
        Self::start(rig, arguments, more, &[])
    }

    /// As [`Self::run`], with `typed` already waiting in the terminal's input before `kr` starts, as
    /// a person's line typed before the command has said anything.
    fn run_after_typing(rig: &Rig, arguments: &[&str], typed: &[u8]) -> Self {
        Self::start(rig, arguments, &[], typed)
    }

    /// The window of a command on Windows: this test binary as the observer, which runs `kr` with
    /// `arguments`. The observer's own settings go in `more` (`setup_console`'s variables).
    #[cfg(windows)]
    fn start(rig: &Rig, arguments: &[&str], more: &[(&str, &str)], typed: &[u8]) -> Self {
        let mut environment: Vec<(String, String)> = rig
            .variables()
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value))
            .collect();
        environment.extend(
            more.iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned())),
        );
        environment.push((setup_console::KR.to_owned(), kr().display().to_string()));
        environment.push((setup_console::ARGUMENTS.to_owned(), arguments.join("\n")));
        // A line typed before the command runs is put into the console's input by the observer,
        // as key records, before it starts `kr`, and read back there: written from here it could
        // arrive after `kr` has thrown the empty queue away.
        if !typed.is_empty() {
            environment.push((
                setup_console::TYPE_AHEAD.to_owned(),
                String::from_utf8_lossy(typed).into_owned(),
            ));
        }
        let opened = setup_console::open(setup_console::SETUP, &environment, &rig.work);
        Self {
            terminal: opened.terminal,
            shell: opened.shell,
            typing: opened.typing,
            seen: opened.seen,
        }
    }

    #[cfg(unix)]
    fn start(rig: &Rig, arguments: &[&str], more: &[(&str, &str)], typed: &[u8]) -> Self {
        let terminal = portable_pty::native_pty_system()
            .openpty(portable_pty::PtySize {
                rows: 24,
                cols: 200,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("opens a terminal");
        let mut command = portable_pty::CommandBuilder::new("/bin/sh");
        command.arg("-c");
        // The shell ignores the interrupt a Ctrl-C raises, so that it outlives the command it runs
        // and the test can read what the command left; `kr` installs its own handler.
        command.arg(
            "trap '' INT; \"$KR\" \"$@\"; echo \"kr ended $?\"; IFS= read -r first; echo \"first:$first\"",
        );
        command.arg("sh");
        for argument in arguments {
            command.arg(argument);
        }
        command.env_clear();
        for (name, value) in rig.variables() {
            command.env(name, value);
        }
        for (name, value) in more {
            command.env(name, value);
        }
        command.env("KR", kr().display().to_string());
        command.cwd(&rig.work);
        let typing = terminal.master.take_writer().expect("a writer");
        let mut typing = typing;
        if !typed.is_empty() {
            typing
                .write_all(typed)
                .and_then(|()| typing.flush())
                .expect("types into the window");
        }
        let typing = Arc::new(Mutex::new(typing));
        let shell = terminal
            .slave
            .spawn_command(command)
            .expect("starts the window's shell");
        let mut reader = terminal.master.try_clone_reader().expect("a reader");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let collected = Arc::clone(&seen);
        std::thread::spawn(move || {
            let mut buffer = [0_u8; 4096];
            while let Ok(read) = reader.read(&mut buffer) {
                if read == 0 {
                    break;
                }
                collected
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .extend_from_slice(&buffer[..read]);
            }
        });
        Self {
            terminal,
            shell,
            typing,
            seen,
        }
    }

    /// Every byte the window has shown so far, as the terminal sent it.
    fn transcript(&self) -> Vec<u8> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// What the window has shown so far, with the terminal's own line endings made plain.
    #[cfg(unix)]
    fn shown(&self) -> String {
        String::from_utf8_lossy(&self.seen.lock().unwrap_or_else(PoisonError::into_inner))
            .replace("\r\n", "\n")
    }

    /// What the console has drawn so far, read as a person reads the screen: the pseudo-console's
    /// bytes hold cursor moves and redraws, so a count of a line measures what the console drew and
    /// not how often it sent it.
    #[cfg(windows)]
    fn shown(&self) -> String {
        setup_console::Screen::of(&self.transcript()).text()
    }

    /// Waits until the window has shown `marker`, and returns what it has shown. It fails when it
    /// never does.
    fn wait_for(&self, marker: &str) -> String {
        let started = Instant::now();
        loop {
            let shown = self.shown();
            if shown.contains(marker) {
                return shown;
            }
            assert!(
                started.elapsed() < LIVENESS_DEADLINE,
                "the window never showed {marker:?}: {}",
                shown.escape_debug()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Waits until the window has shown one of `markers`, and returns what it has shown. It fails
    /// when it shows none.
    fn wait_for_either(&self, markers: &[&str]) -> String {
        let started = Instant::now();
        loop {
            let shown = self.shown();
            if markers.iter().any(|marker| shown.contains(marker)) {
                return shown;
            }
            assert!(
                started.elapsed() < LIVENESS_DEADLINE,
                "the window never showed any of {markers:?}: {}",
                shown.escape_debug()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Waits until the window has shown `marker` `count` times. A question is shown again after
    /// each wrong answer, and an answer typed before it is shown again is thrown away.
    fn wait_for_nth(&self, marker: &str, count: usize) -> String {
        let started = Instant::now();
        loop {
            let shown = self.shown();
            if shown.matches(marker).count() >= count {
                return shown;
            }
            assert!(
                started.elapsed() < LIVENESS_DEADLINE,
                "the window never showed {marker:?} {count} times: {}",
                shown.escape_debug()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Types bytes as they are.
    fn type_bytes(&mut self, bytes: &[u8]) {
        // The Enter key of a console sends a carriage return, where a Unix terminal sends a line
        // feed, so a line end typed as `\n` here is typed as the key of the platform.
        #[cfg(windows)]
        let converted: Vec<u8> = bytes
            .iter()
            .map(|byte| if *byte == b'\n' { b'\r' } else { *byte })
            .collect();
        #[cfg(windows)]
        let bytes = converted.as_slice();
        let mut typing = self.typing.lock().unwrap_or_else(PoisonError::into_inner);
        typing
            .write_all(bytes)
            .and_then(|()| typing.flush())
            .expect("types into the window");
    }

    /// Types one line, as a person does.
    fn type_line(&mut self, line: &str) {
        self.type_bytes(format!("{line}\n").as_bytes());
    }

    /// Asserts that the terminal is as `kr` found it after the command ended and `shown` was read:
    /// on Unix that echo is on; on Windows that the console's two mode words, which the observer
    /// read before it started `kr` and read again after it ended, are equal.
    fn assert_the_terminal_is_as_found(&self, shown: &str) {
        #[cfg(unix)]
        {
            let _ = shown;
            assert!(self.echoes(), "echo is on");
        }
        #[cfg(windows)]
        {
            let (before, after) = modes_of(shown);
            assert_eq!(
                before, after,
                "the console's modes after kr ended are the ones before it started: {shown}"
            );
        }
    }

    /// Whether the terminal echoes what is typed, as its modes say now.
    #[cfg(unix)]
    fn echoes(&self) -> bool {
        use std::os::unix::fs::OpenOptionsExt as _;

        let name = self
            .terminal
            .master
            .tty_name()
            .expect("the terminal's name");
        let tty = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOCTTY)
            .open(name)
            .expect("the terminal opens");
        rustix::termios::tcgetattr(&tty)
            .expect("the terminal's modes")
            .local_modes
            .contains(rustix::termios::LocalModes::ECHO)
    }

    /// Answers the plan and brings the dialogue to the question about the end of the seed. Returns
    /// the kit it showed.
    fn bring_up_the_kit(&mut self) -> Kit {
        self.wait_for("Type yes to go on");
        self.type_line("yes");
        let shown = self.wait_for("type the last 8 symbols of its seed line");
        Kit::of(&shown)
    }

    /// Types the end of the kit's seed, in the case and with the dashes a person may use, and says
    /// that the kit is stored.
    fn confirm(&mut self, kit: &Kit) {
        self.type_line(&kit.end_as_typed());
        self.wait_for("Type yes when the kit is stored");
        self.type_line("yes");
    }
}

/// The most input records that the observer on Windows saw waiting in the console while `kr` ran.
#[cfg(windows)]
fn most_queued_of(shown: &str) -> usize {
    shown
        .lines()
        .find_map(|line| {
            line.split_once("kr-observer: most queued ")
                .map(|(_, rest)| rest)
        })
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|count| count.parse().ok())
        .unwrap_or_else(|| panic!("the observer said how much waited in the input: {shown}"))
}

/// What the observer on Windows said the console's two mode words were before it started `kr` and
/// after `kr` ended.
#[cfg(windows)]
fn modes_of(shown: &str) -> (String, String) {
    let line = shown
        .lines()
        .find_map(|line| {
            line.find("kr-observer: modes before ")
                .map(|at| &line[at..])
        })
        .unwrap_or_else(|| panic!("the observer said what the modes were: {shown}"));
    let words: Vec<&str> = line.split_whitespace().collect();
    // "kr-observer:" "modes" "before" <words> "after" <words>
    (words[3].to_owned(), words[5].to_owned())
}

/// The kit as the window showed it.
struct Kit {
    text: String,
}

impl Kit {
    /// Takes the kit out of what the window showed: from its format line to its last origin line.
    fn of(shown: &str) -> Self {
        let start = shown
            .find("kalareach-recovery-kit/1")
            .expect("the kit is shown");
        let rest = &shown[start..];
        let last_origin = rest.rfind("origin: ").expect("the kit names an origin");
        let end = last_origin + rest[last_origin..].find('\n').expect("a line end");
        Self {
            text: format!("{}\n", &rest[..end]),
        }
    }

    fn seed_line(&self) -> &str {
        self.text
            .lines()
            .find_map(|line| line.strip_prefix("seed: "))
            .expect("a seed line")
    }

    /// The last eight symbols of the seed line, in lower case, grouped as printed.
    fn end_as_typed(&self) -> String {
        let symbols: String = self.seed_line().chars().filter(|c| *c != '-').collect();
        let end = &symbols[symbols.len() - 8..];
        format!("{}-{}", &end[..4], &end[4..]).to_lowercase()
    }

    /// The fingerprint the kit's seed gives the recovery recipient.
    fn fingerprint(&self) -> String {
        let kit = parse_kit(&self.text).expect("the kit shown is a recovery kit");
        let seed = RecoverySeed::from_kit(&kit).expect("the checksum holds");
        kit_fingerprint(seed.recipient().expect("a recipient").public())
    }

    fn locator(&self) -> &str {
        self.text
            .lines()
            .find_map(|line| line.strip_prefix("locator: "))
            .expect("a locator line")
    }
}

/// The fingerprint a window printed.
fn printed_fingerprint(shown: &str) -> String {
    shown
        .lines()
        .find_map(|line| line.strip_prefix("Kit fingerprint: "))
        .expect("a fingerprint is printed")
        .trim()
        .to_owned()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Every file below `root`, by relative path.
///
/// A folder, an entry or a file the scan cannot look at would leave a scan of the tree vacuous, so
/// it fails the case, unless it was removed since its folder was listed. A socket or a pipe is not
/// a file and is not read.
fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, at: &Path, into: &mut BTreeMap<String, Vec<u8>>) {
        let entries = match std::fs::read_dir(at) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => panic!("{} cannot be listed: {error}", at.display()),
        };
        for entry in entries {
            let path = match entry {
                Ok(entry) => entry.path(),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => panic!("an entry of {} cannot be read: {error}", at.display()),
            };
            let kind = match std::fs::metadata(&path) {
                Ok(kind) => kind,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => panic!("{} cannot be examined: {error}", path.display()),
            };
            if kind.is_dir() {
                walk(root, &path, into);
            } else if kind.is_file() {
                let bytes = match std::fs::read(&path) {
                    Ok(bytes) => bytes,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => panic!("{} cannot be read: {error}", path.display()),
                };
                into.insert(
                    path.strip_prefix(root)
                        .expect("below the root")
                        .display()
                        .to_string(),
                    bytes,
                );
            }
        }
    }
    let mut found = BTreeMap::new();
    walk(root, root, &mut found);
    found
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

/* -------------------------------------------------------------------------- */
/* The setup                                                                   */
/* -------------------------------------------------------------------------- */

/// The whole run, at a terminal: the plan, the kit shown once, the end of the seed typed back in
/// the case and with the dashes a person may use, the word yes. The kit that was shown is the kit a
/// restore reads, its fingerprint is the one the host records and `kr doctor` shows, and the
/// service holds a bundle at the kit's place that the kit's seed opens. What the daemon was given
/// carries nothing that opens a backup: not the seed's bytes, not its printed symbols, not the kit,
/// not the bundle's key; and no file of the host holds them.
///
/// KR-REQ-20.18, the part about what the kit carries: the kit shown begins with its format line,
/// parses with a seed whose checksum holds, names the service's origin, and its locator names a
/// bundle at the service that the kit's seed opens. Not shown here: the crypto profile version, a
/// QR form, bundle updates under the stable locator, multiple-service kits and the offline export,
/// which the restore and export cases show.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_kit_that_setup_shows_is_the_one_the_host_records_and_the_daemon_is_given_no_seed() {
    let mut rig = Rig::start().await;
    kr_controller::testing::tap_backup_enable(rig.temp.environment_id());
    let mut window = Window::run(&rig, &["backup", "setup"]);
    let kit = window.bring_up_the_kit();
    assert_eq!(
        kit.text.lines().next(),
        Some("kalareach-recovery-kit/1"),
        "{}",
        kit.text
    );
    window.confirm(&kit);
    let shown = window.wait_for("kr ended 0");
    assert!(shown.contains("Backups are set up."), "{shown}");

    // The kit is a kit: it parses, its checksum holds and it names the service as the daemon holds
    // it, byte for byte.
    let parsed = parse_kit(&kit.text).expect("the kit shown is a recovery kit");
    assert_eq!(parsed.service_origins, [rig.origin().to_owned()]);
    // The fingerprint printed is the kit's, the daemon's and the doctor's.
    let fingerprint = kit.fingerprint();
    assert_eq!(printed_fingerprint(&shown), fingerprint);
    assert_eq!(rig.recorded_kit().await, Some(fingerprint.clone()));
    let doctor = rig.run(&["doctor", "--json"]);
    assert!(
        text(&doctor.stdout).contains(&format!("set up with the kit {fingerprint}")),
        "{}",
        text(&doctor.stdout)
    );
    // The bundle is where the kit says.
    let sealed = rig
        .served
        .web()
        .bundle(kit.locator())
        .expect("the service holds the bundle");
    let seed = RecoverySeed::from_kit(&parsed).expect("the checksum holds");
    let context = parsed
        .context(rig.origin())
        .expect("the kit names the origin");
    let key = seed.bundle_key_for(&context).expect("a key");

    // What the daemon was given, as it arrived.
    let calls = kr_controller::testing::tapped_backup_enable(rig.temp.environment_id());
    assert_eq!(calls.len(), 1, "one call reached the daemon");
    // The call asks for the lifetime a setup of a slow service needs, as the companion's does.
    assert_eq!(
        kr_controller::testing::tapped_backup_enable_lifetimes(rig.temp.environment_id()),
        [kr_client::recovery::ENABLE_TTL],
        "a setup outlasts the default lifetime"
    );
    let symbols: String = kit.seed_line().chars().filter(|c| *c != '-').collect();
    let hidden: Vec<(&str, Vec<u8>)> = vec![
        ("the seed's bytes", parsed.seed.expose().to_vec()),
        ("the seed as printed", kit.seed_line().as_bytes().to_vec()),
        ("the seed's symbols", symbols.as_bytes().to_vec()),
        ("the kit's text", kit.text.as_bytes().to_vec()),
        ("the bundle's key", key.expose().to_vec()),
    ];
    for (name, value) in &hidden {
        assert!(!contains(&calls[0], value), "the call carries {name}");
    }
    assert!(
        contains(&calls[0], &sealed),
        "the tap sees the bundle the daemon was given, so its search is not empty"
    );
    // Nor does any file of the host. The daemon holds `controller.lock` open and shares nothing on
    // Windows, so it is ended first and its folder is kept for the scan.
    rig.let_go_of_the_daemon().await;
    for (name, bytes) in tree(rig.temp.root()) {
        for (what, value) in &hidden {
            assert!(!contains(&bytes, value), "{name} holds {what}");
        }
    }
    // The bundle the daemon was given is the one the kit's seed opens.
    let bundle = kr_crypto::archive::decrypt_recovery_bundle(&key, &sealed)
        .expect("the bundle opens under the kit");
    assert_eq!(bundle.trusted_writers.len(), 1);
    assert_eq!(bundle.trusted_producers.len(), 1);
}

/// The forms in which a document could carry `key`, as the bytes to look for in it: the bytes
/// themselves and their hexadecimal in either case; and base64 in either alphabet, which puts three
/// bytes in four characters, so that the characters standing for the key's whole groups of three are
/// the same wherever the key lies in a longer value. Which groups those are depends on where the key
/// starts, so each of the three ways it can start is looked for.
fn forms_of(key: &[u8]) -> Vec<(String, Vec<u8>)> {
    let hex = |upper: bool| -> Vec<u8> {
        key.iter()
            .map(|byte| {
                if upper {
                    format!("{byte:02X}")
                } else {
                    format!("{byte:02x}")
                }
            })
            .collect::<String>()
            .into_bytes()
    };
    let mut forms = vec![
        ("as bytes".to_owned(), key.to_vec()),
        ("in lower-case hexadecimal".to_owned(), hex(false)),
        ("in upper-case hexadecimal".to_owned(), hex(true)),
    ];
    for start in 0..3 {
        let whole = &key[start..start + (key.len() - start) / 3 * 3];
        let url = kr_protocol::scalars::to_base64url(whole);
        forms.push((
            format!("in base64url from its byte {start}"),
            url.clone().into_bytes(),
        ));
        forms.push((
            format!("in base64 from its byte {start}"),
            url.replace('-', "+").replace('_', "/").into_bytes(),
        ));
    }
    forms
}

/// How `key` is carried in `haystack`, in a form [`forms_of`] names or as serde writes a list of
/// bytes, a list of numbers, with any space between its items; nothing when it is not.
fn carried_in(haystack: &[u8], key: &[u8]) -> Option<String> {
    if let Some((form, _)) = forms_of(key)
        .into_iter()
        .find(|(_, needle)| contains(haystack, needle))
    {
        return Some(form);
    }
    let compact: Vec<u8> = haystack
        .iter()
        .copied()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    let numbers = key
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(",")
        .into_bytes();
    contains(&compact, &numbers).then(|| "as a list of numbers".to_owned())
}

/// Every key of `kept` that is carried in an object of `clear`, as the object's label and the key's
/// name with the form. Each object is read on its own.
fn carried_keys(clear: &[(String, Vec<u8>)], kept: &[(String, Vec<u8>)]) -> Vec<String> {
    let mut found = Vec::new();
    for (label, bytes) in clear {
        for (name, key) in kept {
            if let Some(form) = carried_in(bytes, key) {
                found.push(format!("{label} holds the {name} {form}"));
            }
        }
    }
    found
}

/// The private keys the host keeps, read from the secret store its daemon wrote them to, as a name
/// and the bytes: the seeds of the controller identity and of the device keys (transport, which is
/// the reusable endpoint key; authorisation, which is the control-signing key; stored envelope; and
/// notification preview), the backup writer's seed, and the private keys of the four X25519 pairs,
/// which are made from their seeds by a hash (the first half of the seed's SHA-512, which is what
/// libsodium's `crypto_box_seed_keypair` makes of it) and are checked here against the public key
/// each pair has.
fn host_private_keys(rig: &Rig) -> Vec<(String, Vec<u8>)> {
    use kr_crypto::store::{SecretName, load_device_keys};
    use kr_protocol::pairing::KeyPurpose;

    let store = open_store_in(&rig.temp.environment().secrets_dir()).expect("the daemon's store");
    let identity_scope = rig.temp.environment_id().to_string();
    let device_scope = kr_controller::service::net::device_key_scope(rig.temp.environment_id());
    let mut kept = Vec::new();
    for (whose, scope) in [
        ("controller identity", &identity_scope),
        ("device", &device_scope),
    ] {
        for purpose in [
            KeyPurpose::Transport,
            KeyPurpose::Authorisation,
            KeyPurpose::StoredEnvelope,
            KeyPurpose::NotificationPreview,
        ] {
            let name = SecretName::device_key(scope, purpose).expect("a name");
            let seed = store
                .store
                .get(&name)
                .expect("the store reads")
                .unwrap_or_else(|| panic!("the daemon kept a {whose} {purpose:?} key"));
            kept.push((format!("{whose} {purpose:?}"), seed.expose().to_vec()));
        }
        let pairs = load_device_keys(store.store.as_ref(), scope)
            .expect("the store reads")
            .unwrap_or_else(|| panic!("the daemon kept a {whose} set of keys"));
        for (purpose, public) in [
            (
                KeyPurpose::StoredEnvelope,
                pairs.stored_envelope.public().as_bytes(),
            ),
            (
                KeyPurpose::NotificationPreview,
                pairs.notification_preview.public().as_bytes(),
            ),
        ] {
            let seed = &kept
                .iter()
                .find(|(name, _)| *name == format!("{whose} {purpose:?}"))
                .expect("the seed was read")
                .1;
            let secret =
                aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA512, seed).as_ref()[..32].to_vec();
            let derived = aws_lc_rs::agreement::PrivateKey::from_private_key(
                &aws_lc_rs::agreement::X25519,
                &secret,
            )
            .expect("an X25519 private key")
            .compute_public_key()
            .expect("its public key");
            assert_eq!(
                derived.as_ref(),
                public.as_slice(),
                "the {whose} {purpose:?} private key is the first half of its seed's hash"
            );
            kept.push((format!("{whose} {purpose:?} private (derived)"), secret));
        }
    }
    let writer = SecretName::backup_writer(&device_scope).expect("a name");
    kept.push((
        "backup writer".to_owned(),
        store
            .store
            .get(&writer)
            .expect("the store reads")
            .expect("the daemon kept a backup writer key")
            .expose()
            .to_vec(),
    ));
    assert_eq!(
        kept.len(),
        13,
        "two sets of four seeds, the four X25519 private keys made from them and the writer's"
    );
    for (name, key) in &kept {
        assert!(key.len() >= 32, "the {name} key is a key, not a stub");
    }
    kept
}

/// KR-REQ-20.17, `kr backup setup` only, and only what this case reads: the kit the command shows,
/// the recovery seed that kit gives, everything the terminal shows, the parameters of the call the
/// daemon is given, the recovery bundle that call carries and the service holds (opened with the
/// kit's seed alone, as the JSON a client sees and as canonical bytes), and every request the
/// daemon sends the service, each body, the content beside it and the account token, hold none of
/// the private keys the host keeps. The host keeps two sets of four keys (transport, which is the
/// reusable endpoint key; authorisation, which is the control-signing key; stored envelope; and
/// notification preview): the controller identity that signs its workers' tokens, and the device
/// keys it pairs with. It also keeps a backup writer's key. The case reads all nine seeds from the
/// secret store the daemon wrote them to, after the setup, and for the four X25519 keys the private
/// key made from the seed too, checked against the public key the pair has. Each key is looked for
/// as bytes, in hexadecimal of either case, in either base64 alphabet wherever it lies in a longer
/// value, and as a list of numbers. The kit writes its seed as grouped base32, which the scan does
/// not look for, so the seed is decoded from the kit as the terminal showed it and its bytes are
/// scanned: a key the host keeps used as the recovery seed is found there. The controls are the
/// scan finding a key in each of those forms where one is put (each built apart from the scan's own
/// list of forms); a key as the seed the kit gives; the kit's seed line (printed from the kit as
/// parsed) in the terminal's transcript; the host's writer key in the bundle; and the bundle's
/// ciphertext in the call and in what the daemon sent, so the scan reads what was shown and sent.
/// Not shown here: a key in a binary list of integers, split, reversed or otherwise transformed;
/// the files of the host, which hold the keys themselves in the secret store; the rest of the call
/// the parameters travel in (its target, preconditions and proof); the parts of a request the
/// stand-in does not keep (its headers other than the token, a query on its path, the signature
/// block, any member of the signed document other than its body, and the authentication requests,
/// which the stand-in answers before it keeps a record); the daemon's later requests (the backups
/// it makes), which the production case reads; or the other data paths of backup and recovery
/// material.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_setup_shows_and_sends_holds_none_of_the_private_keys_the_host_keeps() {
    let rig = Rig::start().await;
    kr_controller::testing::tap_backup_enable(rig.temp.environment_id());
    let mut window = Window::run(&rig, &["backup", "setup"]);
    let kit = window.bring_up_the_kit();
    window.confirm(&kit);
    let shown = window.wait_for("kr ended 0");
    assert!(shown.contains("Backups are set up."), "{shown}");
    let transcript = window.transcript();

    let kept = host_private_keys(&rig);

    // The bundle the call carries and the service holds, opened with the kit's seed alone.
    let parsed = parse_kit(&kit.text).expect("the kit shown is a recovery kit");
    let seed = RecoverySeed::from_kit(&parsed).expect("the checksum holds");
    let context = parsed
        .context(rig.origin())
        .expect("the kit names the origin");
    let key = seed.bundle_key_for(&context).expect("a key");
    let web = rig.served.web();
    let sealed = web
        .bundle(kit.locator())
        .expect("the service holds the bundle");
    let bundle = kr_crypto::archive::decrypt_recovery_bundle(&key, &sealed)
        .expect("the bundle opens under the kit");
    let bundle_json = serde_json::to_vec(&bundle).expect("a bundle encodes");
    let calls = kr_controller::testing::tapped_backup_enable(rig.temp.environment_id());
    assert_eq!(calls.len(), 1, "one call reached the daemon");

    // Every request the daemon sent the service: the document, the content beside it, the token.
    let mut sent = Vec::new();
    for (at, arrived) in web.arrived().iter().enumerate() {
        let to = format!("request {at} to {}", arrived.path);
        sent.push((
            format!("the body of {to}"),
            serde_json::to_vec(&arrived.body).expect("a body encodes"),
        ));
        if let Some(content) = &arrived.content {
            sent.push((format!("the content of {to}"), content.clone()));
        }
        if let Some(token) = &arrived.token {
            sent.push((format!("the token of {to}"), token.clone().into_bytes()));
        }
    }

    // The controls: the scan finds a key in each form it looks for, wherever the key lies in a
    // longer value, and reads what the terminal showed, the bundle and what was sent. The bytes
    // and the hexadecimal forms are made here and not by the scan's own list of forms, so a form
    // dropped from that list fails here.
    let (_, probe) = &kept[0];
    let lower: String = probe.iter().map(|byte| format!("{byte:02x}")).collect();
    for (form, needle) in [
        ("as bytes", probe.clone()),
        ("in lower-case hexadecimal", lower.clone().into_bytes()),
        (
            "in upper-case hexadecimal",
            lower.to_uppercase().into_bytes(),
        ),
    ] {
        let document = [b"{\"a\":\"".as_slice(), &needle, b"\"}"].concat();
        assert!(
            carried_in(&document, probe).is_some(),
            "the scan misses a key {form}"
        );
    }
    for alphabet in ["base64url", "base64"] {
        for before in 0..3 {
            let mut longer = vec![0x5a_u8; before];
            longer.extend_from_slice(probe);
            longer.extend_from_slice(b"tail");
            let encoded = kr_protocol::scalars::to_base64url(&longer);
            let encoded = if alphabet == "base64" {
                encoded.replace('-', "+").replace('_', "/")
            } else {
                encoded
            };
            let value = format!("{{\"k\":\"{encoded}\"}}").into_bytes();
            assert!(
                carried_in(&value, probe).is_some(),
                "the scan misses a key inside a longer {alphabet} value that starts {before} \
                 bytes before it"
            );
        }
    }
    let list = format!(
        "{{\"k\":[\n  {}\n]}}",
        probe
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(",\n  ")
    )
    .into_bytes();
    assert_eq!(
        carried_in(&list, probe).as_deref(),
        Some("as a list of numbers")
    );
    // The seed's printed line is made from the kit as parsed, not cut from the terminal's text.
    let printed = kr_client::recovery::render_kit(&parsed)
        .expect("the kit's text")
        .to_string();
    let seed_line = printed
        .lines()
        .find_map(|line| line.strip_prefix("seed: "))
        .expect("a seed line");
    assert!(
        carried_in(&transcript, seed_line.as_bytes()).is_some(),
        "the scan does not read the terminal's transcript"
    );
    let writer = rig
        .status()
        .await
        .keys
        .0
        .expect("the host names its keys")
        .writer_public_key;
    assert!(
        carried_in(&bundle_json, writer.as_bytes()).is_some(),
        "the scan does not read the host's writer key in the bundle"
    );
    // The seed the kit gives is the one the bundle opened under, and the scan finds a key the host
    // keeps where that key is the seed.
    assert!(
        !carried_keys(&[("a seed".to_owned(), probe.clone())], &kept).is_empty(),
        "the scan does not find a key the host keeps as the seed the kit gives"
    );
    assert!(
        contains(&calls[0], &sealed),
        "the scan does not read the bundle in the call"
    );
    assert!(
        sent.iter()
            .any(|(_, bytes)| carried_in(bytes, &sealed).is_some()),
        "the scan does not read the bundle in what the daemon sent"
    );

    // Everything the command shows and sends, each read on its own.
    let mut clear = vec![
        ("the kit's text".to_owned(), kit.text.clone().into_bytes()),
        (
            "the seed the kit gives".to_owned(),
            parsed.seed.expose().to_vec(),
        ),
        ("the terminal's transcript".to_owned(), transcript),
        (
            "the parameters of the call the daemon was given".to_owned(),
            calls[0].clone(),
        ),
        ("the bundle as JSON".to_owned(), bundle_json),
        (
            "the bundle as canonical bytes".to_owned(),
            kr_cbor::to_canonical_vec(&bundle).expect("a bundle encodes"),
        ),
    ];
    clear.extend(sent);
    assert_eq!(
        carried_keys(&clear, &kept),
        Vec::<String>::new(),
        "something setup shows or sends holds a private key the host keeps"
    );
}

/// KR-REQ-20.22: the plan a person is asked to confirm states the most backups the host keeps as
/// the figure the uploader holds a host to, which is the thirty daily snapshots the service keeps.
/// A person who answers anything but yes at the plan stops there and nothing is set up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_plan_states_the_most_backups_the_host_keeps_as_the_uploader_keeps_them() {
    let rig = Rig::start().await;
    let mut window = Window::run(&rig, &["backup", "setup"]);
    let plan = window.wait_for("Type yes to go on");
    let most = SERVICE_CHAIN_LENGTH;
    assert!(
        plan.contains(&format!("at least two and at most {most},")),
        "{plan}"
    );
    assert!(
        plan.contains(&format!("the account can hold more than {most}.")),
        "{plan}"
    );
    window.type_line("no");
    let shown = window.wait_for("kr ended");
    assert!(!shown.contains("kr ended 0"), "{shown}");
    assert_eq!(rig.recorded_kit().await, None);
}

/// Typed at the question about the end of the seed three times wrongly, or with the end right and
/// anything but yes at the question after it, the command ends and nothing has been sent to the
/// service or recorded by the host. It says that the kit it showed opens nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wrong_end_of_the_seed_or_an_answer_but_yes_sets_nothing_up() {
    let rig = Rig::start().await;

    let mut window = Window::run(&rig, &["backup", "setup"]);
    window.bring_up_the_kit();
    for tries in 1..=3 {
        window.type_line("AAAAAAAA");
        if tries < 3 {
            window.wait_for_nth("type the last 8 symbols of its seed line", tries + 1);
        }
    }
    let shown = window.wait_for("kr ended");
    assert!(!shown.contains("kr ended 0"), "{shown}");
    assert!(shown.contains("opens nothing"), "{shown}");

    let mut window = Window::run(&rig, &["backup", "setup"]);
    let kit = window.bring_up_the_kit();
    window.type_line(&kit.end_as_typed());
    window.wait_for("Type yes when the kit is stored");
    window.type_line("no");
    let shown = window.wait_for("kr ended");
    assert!(!shown.contains("kr ended 0"), "{shown}");
    assert!(shown.contains("opens nothing"), "{shown}");

    assert_eq!(rig.requests_to(SYNC), 0, "no bundle was written");
    assert_eq!(rig.recorded_kit().await, None);
    assert!(matches!(
        rig.status().await.setup,
        BackupSetupState::None {}
    ));
}

/// Text pasted after the last answer never reaches the shell the command was run from: the
/// command puts the terminal back with the input still waiting discarded, so the next thing the
/// shell reads is the next thing typed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn text_pasted_past_the_last_answer_never_reaches_the_shell() {
    let rig = Rig::start().await;
    let mut window = Window::run(&rig, &["backup", "setup"]);
    let kit = window.bring_up_the_kit();
    window.type_line(&kit.end_as_typed());
    window.wait_for("Type yes when the kit is stored");
    // More than the command reads at once, so some of it is still in the terminal's queue when the
    // command ends.
    let after = "PASTED-AFTER-THE-ANSWER\n".repeat(25);
    window.type_bytes(format!("yes\n{after}").as_bytes());
    // On Windows the observer counted the records that waited in the console's input while `kr`
    // ran. A case where nothing waited behind the answer has nothing for the discard to throw away
    // and would pass without one, so it fails in words instead.
    #[cfg(windows)]
    {
        let shown = window.wait_for("kr ended 0");
        assert!(
            most_queued_of(&shown) >= 100,
            "this case could not make its condition: no pasted text waited in the console's \
             input behind the answer: {shown}"
        );
    }
    #[cfg(not(windows))]
    window.wait_for("kr ended 0");
    window.type_line("marker");
    let shown = window.wait_for("first:");
    assert!(shown.contains("first:marker"), "{}", shown.escape_debug());
}

/// The command is refused where a kit must not be shown or the call cannot be answered, and each
/// refusal comes before anything is made or sent: inside a session, whose worker keeps its output;
/// without a terminal; with `--json`, which a dialogue has no form for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn setup_is_refused_inside_a_session_without_a_terminal_and_as_json() {
    let rig = Rig::start().await;

    let window = Window::run_with(
        &rig,
        &["backup", "setup"],
        &[("KR_SESSION", "00000000-0000-4000-8000-000000000001")],
    );
    let shown = window.wait_for("kr ended");
    assert!(!shown.contains("kr ended 0"), "{shown}");
    assert!(shown.contains("KR_SESSION"), "{shown}");
    assert!(!shown.contains("kalareach-recovery-kit"), "{shown}");

    let output = rig.run(&["backup", "setup"]);
    assert!(!output.status.success());
    assert!(
        text(&output.stderr).contains(NEEDS_A_TERMINAL),
        "{}",
        text(&output.stderr)
    );

    let output = rig.run(&["backup", "setup", "--json"]);
    assert!(!output.status.success());
    let said = format!("{}{}", text(&output.stdout), text(&output.stderr));
    assert!(said.contains("no --json form"), "{said}");

    assert_eq!(rig.requests_to(SYNC), 0);
    assert_eq!(rig.recorded_kit().await, None);
}

/// A refusal the person can mend, here an account with no allowance, says that the kit opens
/// nothing yet and offers the same kit again. Once it is mended, `retry` sets the host up with the
/// kit that was shown first, and no second kit is shown.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refusal_a_person_can_mend_is_followed_by_the_same_kit_offered_again() {
    let rig = Rig::start().await;
    rig.served.web().refuse_bundle_writes(true);
    let mut window = Window::run(&rig, &["backup", "setup"]);
    let kit = window.bring_up_the_kit();
    window.confirm(&kit);
    let shown = window.wait_for("type retry to use the same kit again");
    assert!(shown.contains("no allowance"), "{shown}");
    assert_eq!(rig.recorded_kit().await, None, "nothing is recorded");
    assert!(rig.served.web().bundle(kit.locator()).is_none());

    rig.served.web().refuse_bundle_writes(false);
    window.type_line("retry");
    let shown = window.wait_for("kr ended 0");
    assert_eq!(
        shown.matches("kalareach-recovery-kit/1").count(),
        1,
        "the kit is shown once"
    );
    assert_eq!(rig.recorded_kit().await, Some(kit.fingerprint()));
    assert!(rig.served.web().bundle(kit.locator()).is_some());
}

/// An answer the daemon could not give is asked for again with the same bytes: a bundle written
/// whose answer was lost, and a read that settles it that fails too, is no reason for a second kit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_whose_outcome_is_unknown_is_repeated_and_finishes() {
    let rig = Rig::start().await;
    rig.served.web().fail(SYNC, 1, Moment::After);
    rig.served.web().fail(SYNC, 2, Moment::Before);
    let mut window = Window::run(&rig, &["backup", "setup"]);
    let kit = window.bring_up_the_kit();
    window.confirm(&kit);
    let shown = window.wait_for("kr ended 0");
    assert_eq!(shown.matches("kalareach-recovery-kit/1").count(), 1);
    assert_eq!(rig.recorded_kit().await, Some(kit.fingerprint()));
}

/// An outcome that stays unknown after the repeats says to keep the kit, and what settles it. The
/// host records nothing here: the first line says only what `kr doctor` will show.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_outcome_that_stays_unknown_says_to_keep_the_kit_until_the_doctor_settles_it() {
    let rig = Rig::start().await;
    for nth in 1..=40 {
        rig.served.web().fail(SYNC, nth, Moment::Before);
    }
    let mut window = Window::run(&rig, &["backup", "setup"]);
    let kit = window.bring_up_the_kit();
    window.confirm(&kit);
    let shown = window.wait_for("kr ended");
    assert!(!shown.contains("kr ended 0"), "{shown}");
    let said = shown
        .rsplit_once("How the setup ended is not known.")
        .expect("the ending is said")
        .1;
    assert!(said.contains("Keep the kit"), "{said}");
    assert!(said.contains(&kit.fingerprint()), "{said}");
    assert!(said.contains("kr doctor"), "{said}");
    assert_eq!(rig.recorded_kit().await, None);
}

/// A host that is set up is not set up again without `--replace`, and says which kit is in use.
/// `--replace` shows what it replaces, sets the host up under a new kit, and leaves the earlier
/// archive's bundle at the service.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn setting_up_again_needs_replace_and_a_replacement_changes_the_kit() {
    let rig = Rig::start().await;
    let mut window = Window::run(&rig, &["backup", "setup"]);
    let first = window.bring_up_the_kit();
    window.confirm(&first);
    window.wait_for("kr ended 0");
    let first_fingerprint = first.fingerprint();
    assert_eq!(rig.recorded_kit().await, Some(first_fingerprint.clone()));

    let window = Window::run(&rig, &["backup", "setup"]);
    let shown = window.wait_for("kr ended");
    assert!(!shown.contains("kr ended 0"), "{shown}");
    assert!(shown.contains(&first_fingerprint), "{shown}");
    assert!(shown.contains("--replace"), "{shown}");
    assert!(!shown.contains("kalareach-recovery-kit/1"), "{shown}");

    let mut window = Window::run(&rig, &["backup", "setup", "--replace"]);
    let second = window.bring_up_the_kit();
    window.confirm(&second);
    let shown = window.wait_for("kr ended 0");
    assert!(
        shown.contains(&format!(
            "Replacing the setup whose kit fingerprint is {first_fingerprint}"
        )),
        "{shown}"
    );
    let second_fingerprint = second.fingerprint();
    assert_ne!(first_fingerprint, second_fingerprint);
    assert_eq!(rig.recorded_kit().await, Some(second_fingerprint));
    assert!(rig.served.web().bundle(first.locator()).is_some());
    assert!(rig.served.web().bundle(second.locator()).is_some());
}

/// A host whose storage service is one its owner runs is set up there by the same command: the plan
/// and the kit name that service, the bundle is written there, and the host's account at that
/// service, which the command does not name, is the one that carries it. The control is the
/// managed service, set up as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_whose_storage_is_a_service_its_owner_runs_is_set_up_there_and_the_kit_names_it() {
    let rig = Rig::start_owner_run().await;
    let mut window = Window::run(&rig, &["backup", "setup"]);
    let kit = window.bring_up_the_kit();
    window.confirm(&kit);
    let shown = window.wait_for("kr ended 0");
    assert!(shown.contains("Backups are set up."), "{shown}");

    let parsed = parse_kit(&kit.text).expect("the kit shown is a recovery kit");
    assert_eq!(
        parsed.service_origins,
        [rig.origin().to_owned()],
        "the kit names the service the owner runs"
    );
    assert!(
        rig.served.web().bundle(kit.locator()).is_some(),
        "the service the owner runs holds the bundle"
    );
    assert_eq!(rig.recorded_kit().await, Some(kit.fingerprint()));
    assert!(
        rig.controller()
            .storage_account()
            .token_scopes_asked()
            .iter()
            .any(|scope| scope == "backup.write"),
        "the host's account at that service carried the setup"
    );
    assert!(
        rig.controller()
            .host_account()
            .token_scopes_asked()
            .is_empty(),
        "the managed account carried none of it"
    );
}

/// Ctrl-C at a question ends the command with the terminal as it was found and nothing sent: at the
/// plan nothing was shown, and after the kit was shown the kit opens nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_interrupt_at_a_question_sets_nothing_up_and_puts_the_terminal_back() {
    let rig = Rig::start().await;

    let mut window = Window::run(&rig, &["backup", "setup"]);
    window.wait_for("Type yes to go on");
    window.type_bytes(&[0x03]);
    let shown = window.wait_for("kr ended");
    assert!(!shown.contains("kr ended 0"), "{shown}");
    assert!(shown.contains("Nothing was set up."), "{shown}");
    // Said as the interrupt, not as an answer that declined: a console ends a read that a Ctrl-C
    // interrupted with no text, which an answer of the end of the input also is.
    assert!(shown.contains("stopped before it finished"), "{shown}");
    assert!(!shown.contains("backups were not set up"), "{shown}");
    window.assert_the_terminal_is_as_found(&shown);
    assert!(!shown.contains("kalareach-recovery-kit"), "{shown}");

    let mut window = Window::run(&rig, &["backup", "setup"]);
    window.bring_up_the_kit();
    window.type_bytes(&[0x03]);
    let shown = window.wait_for("kr ended");
    assert!(!shown.contains("kr ended 0"), "{shown}");
    assert!(shown.contains("opens nothing"), "{shown}");
    window.assert_the_terminal_is_as_found(&shown);

    assert_eq!(rig.requests_to(SYNC), 0);
    assert_eq!(rig.recorded_kit().await, None);
}

/// Ctrl-C while the daemon has the call says to keep the kit, and the kit is in use: the daemon
/// records the setup after the command has gone. A command that told the person to delete the kit
/// here would have them delete the only way to read these backups.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_interrupt_while_the_daemon_has_the_call_says_to_keep_the_kit() {
    let rig = Rig::start().await;
    let (arrived, go) = rig.controller().backup().pause_the_next_setup_commit();
    let mut window = Window::run(&rig, &["backup", "setup"]);
    let kit = window.bring_up_the_kit();
    window.confirm(&kit);
    tokio::task::spawn_blocking(move || arrived.recv_timeout(LIVENESS_DEADLINE))
        .await
        .expect("the wait ends")
        .expect("the commit is on its thread");

    window.type_bytes(&[0x03]);
    let shown = window.wait_for("kr ended");
    assert!(!shown.contains("kr ended 0"), "{shown}");
    // The kit was printed with its fingerprint above; what the interrupt says is what follows it.
    assert!(
        shown.contains("The command stopped while the setup was under way"),
        "the command said it was interrupted under way: {shown}"
    );
    let said = shown
        .rsplit_once("The command stopped while the setup was under way")
        .expect("the interrupt is said")
        .1;
    assert!(said.contains("Keep the kit"), "{said}");
    assert!(said.contains(&kit.fingerprint()), "{said}");
    assert!(!shown.contains("Nothing was set up"), "{shown}");
    assert!(!shown.contains("opens nothing: delete it"), "{shown}");
    window.assert_the_terminal_is_as_found(&shown);

    go.send(()).expect("the commit is waiting");
    tokio::time::timeout(LIVENESS_DEADLINE, async {
        while rig.recorded_kit().await.is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the daemon records the setup the command stopped waiting for");
    assert_eq!(rig.recorded_kit().await, Some(kit.fingerprint()));
}

/// Ctrl-C while the daemon has the call of a replacement names the earlier kit as the only one
/// whose fingerprint in `kr doctor` voids the new kit, because the new setup may be made and then
/// replaced by another before the person looks: a kit that opens nothing is the earlier setup
/// standing, and any other fingerprint is a reason to keep the new kit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_interrupt_during_a_replacement_voids_the_new_kit_only_by_the_earlier_fingerprint() {
    let rig = Rig::start().await;
    let mut window = Window::run(&rig, &["backup", "setup"]);
    let first = window.bring_up_the_kit();
    window.confirm(&first);
    window.wait_for("kr ended 0");
    let first_fingerprint = first.fingerprint();

    let (arrived, go) = rig.controller().backup().pause_the_next_setup_commit();
    let mut window = Window::run(&rig, &["backup", "setup", "--replace"]);
    let second = window.bring_up_the_kit();
    window.confirm(&second);
    tokio::task::spawn_blocking(move || arrived.recv_timeout(LIVENESS_DEADLINE))
        .await
        .expect("the wait ends")
        .expect("the commit is on its thread");
    window.type_bytes(&[0x03]);
    let shown = window.wait_for("kr ended");
    assert!(
        shown.contains("The command stopped while the setup was under way"),
        "the command said it was interrupted under way: {shown}"
    );
    let said = shown
        .rsplit_once("The command stopped while the setup was under way")
        .expect("the interrupt is said")
        .1;
    assert!(said.contains("Keep the kit"), "{said}");
    assert!(said.contains(&second.fingerprint()), "{said}");
    assert!(
        said.contains(&format!("earlier kit fingerprint {first_fingerprint}")),
        "{said}"
    );
    assert!(
        said.contains("any other fingerprint, keep the kit"),
        "{said}"
    );

    go.send(()).expect("the commit is waiting");
    tokio::time::timeout(LIVENESS_DEADLINE, async {
        while rig.recorded_kit().await != Some(second.fingerprint()) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the replacement is recorded after the command has gone");
}

/// Ctrl-C while the command waits for a daemon that has accepted the connection and says nothing
/// ends the command at once, and says that nothing was set up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_interrupt_while_the_daemon_says_nothing_ends_the_command_at_once() {
    let mut rig = Rig::start().await;
    for task in std::mem::take(&mut rig.serving) {
        task.abort();
        let _ = task.await;
    }
    let silent = Listener::bind(&rig.endpoint).expect("binds the endpoint");
    let mut window = Window::run(&rig, &["backup", "setup"]);
    let _held = tokio::time::timeout(LIVENESS_DEADLINE, silent.accept())
        .await
        .expect("the command connects")
        .expect("accepts");
    window.type_bytes(&[0x03]);
    let shown = window.wait_for("kr ended");
    assert!(!shown.contains("kr ended 0"), "{shown}");
    // The interrupt ended it, and not the ten seconds the connection is given.
    assert!(shown.contains("stopped before it finished"), "{shown}");
    assert_eq!(shown.matches("Nothing was set up.").count(), 1, "{shown}");
    window.assert_the_terminal_is_as_found(&shown);
}

/// As the case above, after the kit was shown and `yes` was typed: the call's own connection is the
/// one that waits. The interrupt is said once, and says that the kit opens nothing, because
/// nothing has been sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_interrupt_while_the_daemon_says_nothing_to_the_call_is_said_once() {
    let mut rig = Rig::start().await;
    let mut window = Window::run(&rig, &["backup", "setup"]);
    let kit = window.bring_up_the_kit();
    for task in std::mem::take(&mut rig.serving) {
        task.abort();
        let _ = task.await;
    }
    let silent = Listener::bind(&rig.endpoint).expect("binds the endpoint");
    window.confirm(&kit);
    let _held = tokio::time::timeout(LIVENESS_DEADLINE, silent.accept())
        .await
        .expect("the command connects")
        .expect("accepts");
    window.type_bytes(&[0x03]);
    let shown = window.wait_for("kr ended");
    assert!(!shown.contains("kr ended 0"), "{shown}");
    assert!(shown.contains("stopped before it finished"), "{shown}");
    assert_eq!(
        shown
            .matches("The kit that was shown opens nothing: delete it.")
            .count(),
        1,
        "{shown}"
    );
    assert_eq!(rig.requests_to(SYNC), 0, "nothing reached the service");
}

/// Two setups begun on one host: the one that finishes second is declined at its first try, which
/// recorded nothing, so its kit opens nothing and the host stays set up under the kit of the setup
/// that finished first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_setup_declined_at_its_first_try_because_another_finished_first_opens_nothing() {
    let rig = Rig::start().await;
    let mut slow = Window::run(&rig, &["backup", "setup"]);
    let slow_kit = slow.bring_up_the_kit();
    slow.type_line(&slow_kit.end_as_typed());
    slow.wait_for("Type yes when the kit is stored");

    let mut quick = Window::run(&rig, &["backup", "setup"]);
    let quick_kit = quick.bring_up_the_kit();
    quick.confirm(&quick_kit);
    quick.wait_for("kr ended 0");
    assert_eq!(rig.recorded_kit().await, Some(quick_kit.fingerprint()));

    // The slow window's kit was made before the other setup was recorded.
    slow.type_line("yes");
    let shown = slow.wait_for("kr ended");
    assert!(!shown.contains("kr ended 0"), "{shown}");
    assert!(
        shown.contains("Nothing was set up. The kit that was shown opens nothing: delete it."),
        "{shown}"
    );
    // The plan above says to keep the kit and its fingerprint together; the unknown ending's
    // words are different.
    assert!(!shown.contains("Keep the kit until kr doctor"), "{shown}");
    assert_eq!(rig.recorded_kit().await, Some(quick_kit.fingerprint()));
    assert_ne!(slow_kit.fingerprint(), quick_kit.fingerprint());
    // The decline came before the bundle was written: the service holds nothing for the slow kit.
    assert!(rig.served.web().bundle(slow_kit.locator()).is_none());
}

/// A first try whose answer is lost, and a repeat the daemon declines (here, an account with no
/// allowance): the first try may have recorded the setup, so the decline does not void the kit. The
/// command says to keep it until `kr doctor` settles it, and offers no `retry`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_decline_that_follows_a_lost_answer_says_to_keep_the_kit() {
    let rig = Rig::start().await;
    // The first write and the read that would settle it are lost; the repeat's write is refused for
    // want of an allowance. The faults count requests, so no delay decides which one it meets.
    rig.served.web().fail(SYNC, 1, Moment::Before);
    rig.served.web().fail(SYNC, 2, Moment::Before);
    rig.served.web().fail(
        SYNC,
        3,
        Moment::Refuse {
            status: 402,
            code: "QUOTA_EXHAUSTED",
            retry_after_seconds: None,
        },
    );
    let mut window = Window::run(&rig, &["backup", "setup"]);
    let kit = window.bring_up_the_kit();
    window.confirm(&kit);
    let shown = window.wait_for("kr ended");
    assert!(!shown.contains("kr ended 0"), "{shown}");
    let said = shown
        .rsplit_once("The daemon declined the call")
        .expect("the decline is said")
        .1;
    assert!(said.contains("no allowance"), "{said}");
    assert!(
        said.contains("An earlier try of this call may have set backups up under this kit."),
        "{said}"
    );
    assert!(said.contains("Keep the kit"), "{said}");
    assert!(said.contains(&kit.fingerprint()), "{said}");
    assert!(!shown.contains("type retry"), "{shown}");
    assert!(!shown.contains("opens nothing: delete it"), "{shown}");
    // The sequence the faults make: the write, the read that would settle it, and the repeat's
    // write. The daemon recorded nothing, so this is a kit that may be in use and is not.
    assert_eq!(rig.requests_to(SYNC), 3);
    assert_eq!(rig.recorded_kit().await, None);
}

/// A daemon that cannot be reached when the call is to be made has been given nothing, so the kit
/// that was shown opens nothing. The call is made over a connection of its own: one kept from the
/// start of the dialogue would still reach the daemon here, and the setup would be made.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_that_cannot_be_reached_when_the_call_is_made_has_been_given_nothing() {
    let mut rig = Rig::start().await;
    let mut window = Window::run(&rig, &["backup", "setup"]);
    let kit = window.bring_up_the_kit();
    for task in std::mem::take(&mut rig.serving) {
        task.abort();
        let _ = task.await;
    }
    window.confirm(&kit);
    let shown = window.wait_for("kr ended");
    assert!(!shown.contains("kr ended 0"), "{shown}");
    assert!(
        shown.contains("Nothing was set up. The kit that was shown opens nothing: delete it."),
        "{shown}"
    );
    assert_eq!(rig.requests_to(SYNC), 0, "nothing reached the service");
    window.assert_the_terminal_is_as_found(&shown);
}

/// A closed session the registry holds a closure for, with output in its spool, written into the
/// host's tree before its daemon starts.
fn closed_session(
    host: &kr_ipc::testing::TempHost,
    output: &[u8],
    closed_at_ms: u64,
) -> kr_protocol::ids::SessionId {
    closed_session_in(
        host,
        output,
        closed_at_ms,
        kr_worker::history::SpoolLayout::new(8, 1 << 20),
    )
}

/// As [`closed_session`], with the layout its spool is kept in.
fn closed_session_in(
    host: &kr_ipc::testing::TempHost,
    output: &[u8],
    closed_at_ms: u64,
    layout: kr_worker::history::SpoolLayout,
) -> kr_protocol::ids::SessionId {
    use kr_controller::registry::{LaunchPhase, Registry};
    use kr_protocol::ids::{ActorId, SessionEpoch};
    use kr_protocol::scalars::{Digest256, TimestampMs, U64};
    use kr_protocol::session::{ClosureReason, ClosureRecord, Durability, OwnershipCoverage};

    let mut registry = Registry::open(
        host.environment().registry_database(),
        host.environment_id(),
    )
    .expect("the registry");
    let admission = registry
        .reserve(
            &ActorId::new("local:501").expect("a principal"),
            kr_ipc::new_uuid(),
            Digest256::from_bytes([1; 32]),
            &[0xa0],
            TimestampMs::new(1),
        )
        .expect("a reservation");
    let session_id = admission.reservation.session_id;
    registry
        .set_phase(admission.reservation.reservation_id, LaunchPhase::Closed)
        .expect("the session closes");
    registry
        .record_closure(&ClosureRecord {
            session_id,
            session_epoch: SessionEpoch::V1,
            reason: ClosureReason::RootExit,
            root_exit_code: Nullable::some(U64::new(0)),
            root_signal: Nullable::null(),
            terminated: Vec::new(),
            surviving: Vec::new(),
            ownership_coverage: OwnershipCoverage::Complete,
            durability: Durability::Durable,
            closed_at_ms: TimestampMs::new(closed_at_ms),
        })
        .expect("the closure");
    let mut history = kr_worker::history::OutputHistory::with_spool(
        8,
        host.environment().session_spool(session_id),
        layout,
    )
    .expect("a spool");
    history.append(output).expect("append output");
    session_id
}

/// KR-REQ-18.05, 20.14, 20.15, 20.18, KR-REQ-24.16 and KR-ACC-033, end to end: a host is set up
/// through `kr` at a terminal, its daemon makes a backup of the session that closed on it, and a
/// fresh host, with a state directory of its own and nothing but the kit that was printed, restores
/// the session's output and the configuration as readable files.
///
/// On Windows it shows setup at a console and a restore by file and digest: the kit is shown at a
/// console window, and the restore names the kit with `--kit-file` and confirms the plan by its
/// digest. A restore at a Windows console never asks a question, so no restore dialogue at a
/// console is shown.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fresh_host_restores_the_session_a_set_up_host_backed_up_from_the_kit_setup_printed() {
    let output = b"the output this session wrote\r\n";
    let rig = Rig::start_with(|host| {
        closed_session(host, output, 9_000);
    })
    .await;
    let mut window = Window::run(&rig, &["backup", "setup"]);
    let kit = window.bring_up_the_kit();
    window.confirm(&kit);
    window.wait_for("kr ended 0");

    let BackupSetupState::Committed { archive_id, .. } = rig.status().await.setup else {
        panic!("the host is set up");
    };
    rig.until_published(archive_id, 1).await;

    // A fresh host on the same service: its own state directory, and the kit as the only thing it
    // is given.
    let fresh = Rig::start_at(Arc::clone(&rig.served), |_| {}).await;
    let kit_file = fresh.work.join("kit.txt");
    std::fs::write(&kit_file, &kit.text).expect("the kit file");
    let into = fresh.work.join("restored");
    std::fs::create_dir(&into).expect("a folder to fill");
    let kit_arg = kit_file.display().to_string();
    let into_arg = into.display().to_string();
    let line = |more: &[&str]| -> Vec<String> {
        let mut line: Vec<String> = [
            "backup",
            "restore",
            "--into",
            &into_arg,
            "--kit-file",
            &kit_arg,
        ]
        .iter()
        .map(|word| (*word).to_owned())
        .collect();
        line.extend(more.iter().map(|word| (*word).to_owned()));
        line
    };
    let run = |line: Vec<String>| {
        let words: Vec<&str> = line.iter().map(String::as_str).collect();
        fresh.run(&words)
    };
    let preview = run(line(&["--preview", "--json"]));
    assert!(preview.status.success(), "{}", text(&preview.stderr));
    let plan: Value = serde_json::from_slice(&preview.stdout).expect("the plan is JSON");
    assert_eq!(plan["archive"], archive_id.get().to_string());
    let digest = plan["digest"].as_str().expect("a digest").to_owned();
    let restored = run(line(&["--confirm-plan", &digest, "--json"]));
    assert!(restored.status.success(), "{}", text(&restored.stderr));

    let files = tree(&into);
    let names: Vec<&str> = files.keys().map(String::as_str).collect();
    assert!(names.contains(&"session-0001.json"), "{names:?}");
    assert!(names.contains(&"configuration.json"), "{names:?}");
    // The configuration is the document the set up host reads, and not an empty file.
    let source: Value = serde_json::from_slice(
        &std::fs::read(kr_worker::config::document_path(&rig.temp.environment()))
            .expect("the set up host's document"),
    )
    .expect("the source is JSON");
    let restored_configuration: Value =
        serde_json::from_slice(&files["configuration.json"]).expect("the configuration is JSON");
    assert_eq!(restored_configuration, source);
    // The session's document carries the output it wrote.
    let document: Value = serde_json::from_slice(&files["session-0001.json"]).expect("a document");
    let mut carried = Vec::new();
    for chunk in document["output"]["chunks"]
        .as_array()
        .expect("the document's chunks")
    {
        carried.extend(
            kr_protocol::scalars::from_base64url(chunk["base64url"].as_str().expect("text"))
                .expect("base64url"),
        );
    }
    assert!(
        text(&carried).contains("the output this session wrote"),
        "{}",
        text(&carried)
    );
}

/// KR-REQ-20.19 and KR-ACC-033, end to end at a service the owner runs: a host whose storage is that
/// service is set up through `kr` at a terminal, the kit it prints names that service and not the
/// managed one, and a fresh host configured for that service, with nothing but the kit, restores the
/// session that closed on the set up host.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fresh_host_at_the_service_its_owner_runs_restores_from_the_kit_a_set_up_host_printed() {
    let output = b"the output this session wrote\r\n";
    let rig = Rig::start_owner_run_with(|host| {
        closed_session(host, output, 9_000);
    })
    .await;
    let mut window = Window::run(&rig, &["backup", "setup"]);
    let kit = window.bring_up_the_kit();
    assert_eq!(
        parse_kit(&kit.text)
            .expect("the kit shown is a recovery kit")
            .service_origins,
        [rig.origin().to_owned()],
        "the kit names the service the owner runs and not the managed one"
    );
    window.confirm(&kit);
    window.wait_for("kr ended 0");

    let BackupSetupState::Committed { archive_id, .. } = rig.status().await.setup else {
        panic!("the host is set up");
    };
    rig.until_published(archive_id, 1).await;

    // A fresh host configured for the same service: its own state directory, and the kit as the
    // only thing it is given.
    let fresh = Rig::start_over(Arc::clone(&rig.served), |_| {}, true).await;
    let kit_file = fresh.work.join("kit.txt");
    std::fs::write(&kit_file, &kit.text).expect("the kit file");
    let into = fresh.work.join("restored");
    std::fs::create_dir(&into).expect("a folder to fill");
    let kit_arg = kit_file.display().to_string();
    let into_arg = into.display().to_string();
    let preview = fresh.run(&[
        "backup",
        "restore",
        "--into",
        &into_arg,
        "--kit-file",
        &kit_arg,
        "--preview",
        "--json",
    ]);
    assert!(preview.status.success(), "{}", text(&preview.stderr));
    let plan: Value = serde_json::from_slice(&preview.stdout).expect("the plan is JSON");
    assert_eq!(plan["archive"], archive_id.get().to_string());
    let digest = plan["digest"].as_str().expect("a digest").to_owned();
    let restored = fresh.run(&[
        "backup",
        "restore",
        "--into",
        &into_arg,
        "--kit-file",
        &kit_arg,
        "--confirm-plan",
        &digest,
        "--json",
    ]);
    assert!(restored.status.success(), "{}", text(&restored.stderr));
    let files = tree(&into);
    let document: Value = serde_json::from_slice(&files["session-0001.json"]).expect("a document");
    let mut carried = Vec::new();
    for chunk in document["output"]["chunks"]
        .as_array()
        .expect("the document's chunks")
    {
        carried.extend(
            kr_protocol::scalars::from_base64url(chunk["base64url"].as_str().expect("text"))
                .expect("base64url"),
        );
    }
    assert!(
        text(&carried).contains("the output this session wrote"),
        "{}",
        text(&carried)
    );
}

/// KR-ACC-033 and KR-REQ-24.29, end to end through the real `kr`: privacy mode lists the retained
/// archives with a deletion, `kr privacy delete` asks the service to delete one while privacy mode
/// is on, and a fresh host with nothing but the kit restores what is left and not what was deleted.
///
/// A set up host makes two generations, with a session that closed on it in both, and `kr privacy
/// on` reports the change complete once what that session retained is removed. With privacy mode on,
/// the older generation is deleted at a terminal and the newest through `--yes`; a reference the
/// list does not hold and a command inside a session delete nothing, and another collection of the
/// account is untouched. A fresh host, whose own privacy mode is off, restores the newest generation
/// after the older was deleted (the control) and cannot restore once the newest is deleted too, and
/// writes nothing. Turning privacy mode off makes the next backup, which the fresh host restores.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_generation_deleted_under_privacy_mode_is_one_a_fresh_host_can_no_longer_restore() {
    // A session that closed on the host is in both generations, and privacy mode removes what it
    // retained when it is turned on, which the command waits for and reports.
    let rig = Rig::start_with(|host| {
        closed_session(host, b"the output this session wrote\r\n", 9_000);
    })
    .await;
    let mut window = Window::run(&rig, &["backup", "setup"]);
    let kit = window.bring_up_the_kit();
    window.confirm(&kit);
    window.wait_for("kr ended 0");
    let BackupSetupState::Committed { archive_id, .. } = rig.status().await.setup else {
        panic!("the host is set up");
    };
    rig.until_published(archive_id, 1).await;

    // A day later, with the configuration changed, the host makes a second generation.
    rig.timer.advance_day(Duration::from_secs(25 * 3600));
    write_document_at(&rig.temp, rig.origin(), 2);
    rig.controller().backup().signals().produce.notify_one();
    rig.until_published(archive_id, 2).await;

    // Another collection of the account, which no deletion of this host's may touch.
    let other = ArchiveId::new(kr_ipc::new_uuid());
    let other_object = kr_protocol::ids::BackupObjectId::new(kr_ipc::new_uuid());
    rig.served.web().put_object(
        &other.to_string(),
        &other_object.to_string(),
        ACCOUNT,
        vec![7; 64],
    );

    let objects_of = |generation: u64| -> Vec<kr_protocol::ids::BackupObjectId> {
        rig.controller()
            .backup()
            .objects(archive_id, BackupGeneration::new(generation))
            .expect("the store reads")
            .iter()
            .map(|object| object.object_id)
            .collect()
    };
    let held = |object: kr_protocol::ids::BackupObjectId| {
        rig.served
            .web()
            .stored(&archive_id.to_string(), &object.to_string())
            .is_some()
    };
    let first = format!("{archive_id} generation 1");
    let second = format!("{archive_id} generation 2");
    assert!(!objects_of(1).is_empty() && !objects_of(2).is_empty());

    // Privacy mode on: both archives are listed with the command that deletes them.
    let on = rig.run(&["privacy", "on"]);
    assert!(
        on.status.success(),
        "{}{}",
        text(&on.stdout),
        text(&on.stderr)
    );
    let listed = rig.run(&["privacy", "status"]);
    let shown = text(&listed.stdout);
    for reference in [&first, &second] {
        let line = shown
            .lines()
            .find(|line| line.contains(reference.as_str()))
            .unwrap_or_else(|| panic!("{reference} is listed: {shown}"));
        assert!(line.contains("kr privacy delete"), "{line}");
    }

    // Nothing is deleted by a reference the list does not hold, or from inside a session, or
    // without a terminal to confirm at.
    let unknown = rig.run(&[
        "privacy",
        "delete",
        "--yes",
        &format!("{archive_id} generation 9"),
    ]);
    assert!(!unknown.status.success());
    let inside = rig.run_with(
        &["privacy", "delete", "--yes", &first],
        &[("KR_SESSION", "1")],
    );
    assert!(!inside.status.success());
    let unconfirmed = rig.run(&["privacy", "delete", &first]);
    assert!(!unconfirmed.status.success());
    assert_eq!(rig.requests_to("/api/storage/object/delete"), 0);
    for generation in [1, 2] {
        assert!(objects_of(generation).into_iter().all(held));
    }

    // The older generation is deleted at a terminal, by typing the word.
    let mut deleting = Window::run(&rig, &["privacy", "delete", &first]);
    deleting.wait_for("Type delete");
    deleting.type_line("delete");
    deleting.wait_for("kr ended 0");
    assert!(objects_of(1).into_iter().all(|object| !held(object)));
    assert!(objects_of(2).into_iter().all(held));
    assert!(
        rig.served
            .web()
            .stored(&other.to_string(), &other_object.to_string())
            .is_some(),
        "another collection of the account is untouched"
    );

    // A fresh host with nothing but the kit restores the newest generation, which is intact.
    let fresh = Rig::start_at(Arc::clone(&rig.served), |_| {}).await;
    let kit_file = fresh.work.join("kit.txt");
    std::fs::write(&kit_file, &kit.text).expect("the kit file");
    let kit_arg = kit_file.display().to_string();
    let restore = |into: &Path, more: &[&str]| {
        let into_arg = into.display().to_string();
        let mut line = vec![
            "backup",
            "restore",
            "--into",
            &into_arg,
            "--kit-file",
            &kit_arg,
        ];
        line.extend_from_slice(more);
        fresh.run(&line)
    };
    let restored_into = fresh.work.join("restored");
    std::fs::create_dir(&restored_into).expect("a folder to fill");
    let preview = restore(&restored_into, &["--preview", "--json"]);
    assert!(preview.status.success(), "{}", text(&preview.stderr));
    let plan: Value = serde_json::from_slice(&preview.stdout).expect("the plan is JSON");
    let digest = plan["digest"].as_str().expect("a digest").to_owned();
    let restored = restore(&restored_into, &["--confirm-plan", &digest, "--json"]);
    assert!(restored.status.success(), "{}", text(&restored.stderr));
    assert!(!tree(&restored_into).is_empty());

    // The newest is deleted too, without a terminal. The fresh host cannot restore it, and writes
    // nothing.
    let deleted = rig.run(&["privacy", "delete", "--yes", &second]);
    assert!(deleted.status.success(), "{}", text(&deleted.stderr));
    assert!(objects_of(2).into_iter().all(|object| !held(object)));
    let refused_into = fresh.work.join("refused");
    std::fs::create_dir(&refused_into).expect("a folder to fill");
    let refused = restore(&refused_into, &["--preview", "--json"]);
    assert!(!refused.status.success(), "{}", text(&refused.stdout));
    assert!(tree(&refused_into).is_empty());

    // Privacy mode off: the host makes its next backup, and the fresh host restores it.
    let off = rig.run(&["privacy", "off"]);
    assert!(off.status.success(), "{}", text(&off.stderr));
    rig.until_published(archive_id, 3).await;
    let again_into = fresh.work.join("again");
    std::fs::create_dir(&again_into).expect("a folder to fill");
    let preview = restore(&again_into, &["--preview", "--json"]);
    assert!(preview.status.success(), "{}", text(&preview.stderr));
    let plan: Value = serde_json::from_slice(&preview.stdout).expect("the plan is JSON");
    let digest = plan["digest"].as_str().expect("a digest").to_owned();
    let restored = restore(&again_into, &["--confirm-plan", &digest, "--json"]);
    assert!(restored.status.success(), "{}", text(&restored.stderr));
    assert!(!tree(&again_into).is_empty());
}

/// The convention's sizes, at their real values: the producer packs sessions up to the total a
/// restore accepts and leaves the rest out, and a restore of what it made accepts all of it.
///
/// Fourteen closed sessions each hold output that alternates one byte of text with one byte a
/// terminal engine drops, which is the shape that makes the most pieces from the least output: about
/// 7 MB of spool for each, and a document of about 126 MiB (each piece is an entry of at most 38
/// bytes). Together they are over the 1.5 GiB a restore accepts, and twelve of them fit. The
/// generation the host makes holds the newest that fit; the restore's plan of it lists every one as
/// a file to restore and none as refused, and what it restores is under the total.
///
/// It packs, encrypts, uploads and restores more than a gigabyte, so it runs on the build box and
/// only when asked: `cargo test -p kr-cli --test backup_setup -- --ignored the_bounds_hold`.
///
/// KR-ACC-033, the part about a restore with only the kit and the ciphertext the service holds: a
/// fresh host given the kit file previews the restore of what the set-up host uploaded, confirms
/// the digest it was shown, and restores the newest sessions that fit the total. Not shown here:
/// writer and locator substitution, and privacy mode fencing an export.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "packs, uploads and restores about 1.5 GiB at the convention's real sizes; run it on the build box with --ignored"]
async fn the_bounds_hold_at_the_real_scale_and_a_restore_accepts_what_the_producer_packed() {
    /// What a restore accepts of all members together: the convention's 1.5 GiB.
    const TOTAL: u64 = 3 << 29;
    const SESSIONS: usize = 14;
    let pairs = 3_500_000;
    let mut output = Vec::with_capacity(pairs * 2);
    for _ in 0..pairs {
        output.extend_from_slice(&[b'x', 0x07]);
    }
    // Each session with the time it closed at.
    let closed: Mutex<Vec<(u64, String)>> = Mutex::new(Vec::new());
    let rig = Rig::start_with(|host| {
        for closed_at in (9_000..).take(SESSIONS) {
            let id = closed_session_in(
                host,
                &output,
                closed_at,
                kr_worker::history::SpoolLayout::new(8 << 20, 128 << 20),
            );
            closed.lock().unwrap_or_else(PoisonError::into_inner).push((
                closed_at,
                serde_json::to_value(id).expect("an id").to_string(),
            ));
        }
    })
    .await;
    let mut window = Window::run(&rig, &["backup", "setup"]);
    let kit = window.bring_up_the_kit();
    window.confirm(&kit);
    window.wait_for("kr ended 0");
    let BackupSetupState::Committed { archive_id, .. } = rig.status().await.setup else {
        panic!("the host is set up");
    };
    rig.until_published_within(archive_id, 1, Duration::from_secs(3600))
        .await;

    let fresh = Rig::start_at(Arc::clone(&rig.served), |_| {}).await;
    let kit_file = fresh.work.join("kit.txt");
    std::fs::write(&kit_file, &kit.text).expect("the kit file");
    let into = fresh.work.join("restored");
    std::fs::create_dir(&into).expect("a folder to fill");
    let kit_arg = kit_file.display().to_string();
    let into_arg = into.display().to_string();
    let preview = fresh.run(&[
        "backup",
        "restore",
        "--into",
        &into_arg,
        "--kit-file",
        &kit_arg,
        "--preview",
        "--json",
    ]);
    assert!(preview.status.success(), "{}", text(&preview.stderr));
    let plan: Value = serde_json::from_slice(&preview.stdout).expect("the plan is JSON");
    let files = plan["files"].as_array().expect("files");
    let sessions: Vec<u64> = files
        .iter()
        .filter(|file| file["role"] == "a session's export")
        .map(|file| file["bytes"].as_u64().expect("a size"))
        .collect();
    let packed: u64 = sessions.iter().sum();
    assert!(
        plan["not_restored"]
            .as_array()
            .expect("not restored")
            .is_empty(),
        "the restore refuses nothing the producer packed: {}",
        plan["not_restored"]
    );
    assert!(packed <= TOTAL, "the members total {packed} bytes");
    assert!(
        sessions.len() < SESSIONS,
        "the sessions together are over the total, so one is left out: {} packed, {packed} bytes",
        sessions.len()
    );
    let largest = sessions.iter().copied().max().expect("a session");
    assert!(
        packed + largest > TOTAL,
        "the producer left room for another session: {packed} bytes packed"
    );
    let digest = plan["digest"].as_str().expect("a digest").to_owned();
    let restored = fresh.run(&[
        "backup",
        "restore",
        "--into",
        &into_arg,
        "--kit-file",
        &kit_arg,
        "--confirm-plan",
        &digest,
        "--json",
    ]);
    assert!(restored.status.success(), "{}", text(&restored.stderr));

    // What was left out is the oldest: the sessions restored are the newest that fit.
    let mut newest = closed.into_inner().unwrap_or_else(PoisonError::into_inner);
    newest.sort_by_key(|(closed_at, _)| std::cmp::Reverse(*closed_at));
    let expected: std::collections::BTreeSet<String> = newest
        .into_iter()
        .take(sessions.len())
        .map(|(_, id)| id)
        .collect();
    let restored_ids: std::collections::BTreeSet<String> = std::fs::read_dir(&into)
        .expect("the folder")
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("session-"))
        .map(|entry| session_id_at_the_head_of(&entry.path()))
        .collect();
    assert_eq!(restored_ids, expected);
}

/// The identifier a restored session document names, read from the head of the file: a document
/// of this size is not read whole to find it.
fn session_id_at_the_head_of(path: &Path) -> String {
    let mut head = vec![0_u8; 8192];
    let read = std::fs::File::open(path)
        .and_then(|mut file| file.read(&mut head))
        .expect("the document's head");
    let head = String::from_utf8_lossy(&head[..read]);
    let key = "\"session_id\":";
    let at = head.find(key).expect("the document names its session") + key.len();
    let value = head[at..].trim_start();
    let end = value[1..].find('"').expect("a closing quote") + 2;
    value[..end].to_owned()
}

/* -------------------------------------------------------------------------- */
/* What the terminal is left as, on both platforms                             */
/* -------------------------------------------------------------------------- */

/// What a command that is run without a terminal says.
#[cfg(unix)]
const NEEDS_A_TERMINAL: &str = "needs a terminal";
/// What a command that is run without a console says on Windows.
#[cfg(windows)]
const NEEDS_A_TERMINAL: &str =
    "this command needs a Windows console: run it in a console window or in Windows Terminal";

/// Ctrl-C at each question that setup asks ends the command with nothing set up and the terminal as
/// it was found, and the next line the person types is the shell's: nothing the dialogue read
/// ahead or left waiting takes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_interrupt_at_each_question_leaves_the_next_line_to_the_shell() {
    let rig = Rig::start().await;

    for question in ["go", "seed", "stored", "retry"] {
        if question == "retry" {
            rig.served.web().refuse_bundle_writes(true);
        }
        let mut window = Window::run(&rig, &["backup", "setup"]);
        match question {
            "go" => {
                window.wait_for("Type yes to go on");
            }
            "seed" => {
                window.bring_up_the_kit();
            }
            "stored" => {
                let kit = window.bring_up_the_kit();
                window.type_line(&kit.end_as_typed());
                window.wait_for("Type yes when the kit is stored");
            }
            _ => {
                let kit = window.bring_up_the_kit();
                window.confirm(&kit);
                window.wait_for("type retry to use the same kit again");
            }
        }
        window.type_bytes(&[0x03]);
        let shown = window.wait_for("kr ended");
        assert!(!shown.contains("kr ended 0"), "{question}: {shown}");
        // The command's own words for the interrupt, at every question: a command that is not armed
        // for it, or that takes the interrupt's empty read for the end of the input, ends without
        // them.
        assert!(
            shown.contains("stopped before it finished"),
            "{question}: the command said it was interrupted: {shown}"
        );
        window.assert_the_terminal_is_as_found(&shown);
        window.type_line("marker");
        let shown = window.wait_for("first:");
        assert!(
            shown.contains("first:marker"),
            "{question}: the next line is the shell's: {}",
            shown.escape_debug()
        );
    }

    assert_eq!(rig.recorded_kit().await, None);
}

/// A line typed before a question is shown is not the answer to it: the person answers what is on
/// the screen.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_line_typed_before_the_question_is_shown_does_not_answer_it() {
    let rig = Rig::start().await;
    let mut window = Window::run_after_typing(&rig, &["backup", "setup"], b"yes\n");
    // On Windows the observer queues the line as key records before it runs `kr`, and reads the
    // queue back: a console that did not take it fails the case here, in words, and never lets the
    // case pass with nothing typed ahead.
    #[cfg(windows)]
    window.wait_until_the_line_is_queued("the line was not queued before kr ran");
    window.wait_for("Type yes to go on");
    window.type_line("no");
    // A command that took the line typed ahead for the answer shows the kit and asks for the end of
    // the seed, where it takes the next line for a wrong end: it never ends, so the case reads the
    // question as well as the end.
    let shown = window.wait_for_either(&["kr ended", "type the last 8 symbols of its seed line"]);
    assert!(
        !shown.contains("type the last 8 symbols of its seed line"),
        "the line typed ahead answered the first question: {shown}"
    );
    assert!(!shown.contains("kr ended 0"), "{shown}");
    assert!(shown.contains("Nothing was set up."), "{shown}");
    assert!(
        !shown.contains("kalareach-recovery-kit"),
        "the line typed ahead went on: {shown}"
    );
    assert_eq!(rig.requests_to(SYNC), 0);
    assert_eq!(rig.recorded_kit().await, None);
}

/* -------------------------------------------------------------------------- */
/* The console on Windows                                                      */
/* -------------------------------------------------------------------------- */

/// When this binary is started as the observer of a console, this case runs it, and otherwise it
/// does nothing.
#[cfg(windows)]
#[test]
fn the_console_half_of_a_setup_window() {
    if let Some(mode) = std::env::var_os(setup_console::MARKER) {
        setup_console::observe(&mode.to_string_lossy());
    }
}

/// What the observer prints before the identifier of the `kr` it started.
const KR_PID_SAID: &str = "kr-observer: kr pid ";

/// The identifier of the `kr` the observer said it started, read from where the marker stands in a
/// line: the test program prints the name of the case it runs before the case's first line, so the
/// observer's first line does not begin at the start of a row. No marker, or a word after it that
/// is not an identifier, gives nothing.
fn pid_the_observer_said(shown: &str) -> Option<u32> {
    shown
        .lines()
        .find_map(|line| line.split_once(KR_PID_SAID).map(|(_, rest)| rest))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|pid| pid.parse().ok())
}

/// The identifier of the `kr` the observer started; the case fails when the observer did not say.
#[cfg(windows)]
fn kr_pid_of(shown: &str) -> u32 {
    pid_the_observer_said(shown)
        .unwrap_or_else(|| panic!("the observer said which kr it started: {shown}"))
}

/// The line as the console shows it when the test program has just printed `test <name> ... `
/// without a line end: the observer's first line follows on the same row. A marker that is not at
/// the start of the line is found, the first identifier is the one said, and a marker with no
/// identifier after it says nothing.
#[test]
fn the_identifier_the_observer_said_is_found_after_the_test_programs_own_text() {
    assert_eq!(
        pid_the_observer_said(
            "test the_console_half_of_a_setup_window ... kr-observer: kr pid 30196\nkr ended 0"
        ),
        Some(30196)
    );
    assert_eq!(
        pid_the_observer_said("noise\nkr-observer: kr pid 7 extra\nkr-observer: kr pid 9"),
        Some(7)
    );
    assert_eq!(pid_the_observer_said("kr-observer: kr pid "), None);
    assert_eq!(pid_the_observer_said("kr-observer: kr pid seven"), None);
    assert_eq!(pid_the_observer_said("kr-observer: ready"), None);
}

/// A line that waits in the console's input behind the answer to the question about the seed's end
/// is not the answer to the question after it: the person answers what is on the screen. The
/// observer puts the seed's end and a `yes` behind it into the console's input in one write and
/// reads the `yes` back from the queue, so the `yes` is in the input before the stored-kit
/// question is shown and cannot arrive after the command has thrown the input away. A fresh answer
/// is then needed, and a `no` ends the command with nothing set up.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_line_queued_behind_the_seeds_end_does_not_answer_the_stored_kit_question() {
    let rig = Rig::start().await;
    let ask = rig.work.join("type-ahead");
    let asked = ask.display().to_string();
    let mut window = Window::run_with(
        &rig,
        &["backup", "setup"],
        &[(setup_console::TYPE_AHEAD_FILE, asked.as_str())],
    );
    let kit = window.bring_up_the_kit();
    // Put in place whole: the observer reads the file as soon as it shows up.
    let staged = rig.work.join("type-ahead.staged");
    std::fs::write(&staged, format!("{}\nyes\n", kit.end_as_typed())).expect("stages the line");
    std::fs::rename(&staged, &ask).expect("asks the observer to queue the line");
    window.wait_until_the_line_is_queued("the yes was not queued behind the answer");
    window.wait_for("Type yes when the kit is stored");
    window.type_line("no");
    let shown = window.wait_for("kr ended");
    assert!(
        !shown.contains("kr ended 0"),
        "the yes that waited behind the seed's end answered the stored-kit question: {shown}"
    );
    assert!(shown.contains("opens nothing"), "{shown}");
    window.assert_the_terminal_is_as_found(&shown);
    assert_eq!(rig.requests_to(SYNC), 0, "no bundle was written");
    assert_eq!(rig.recorded_kit().await, None);
    assert!(matches!(
        rig.status().await.setup,
        BackupSetupState::None {}
    ));
}

/// The way Ctrl-Break reaches a program on a console on this machine.
#[cfg(windows)]
#[derive(Clone, Copy, Debug)]
enum BreakRoute {
    /// The key record of Ctrl+Break, written to the console's input as a person's key is.
    KeyRecord,
    /// A call that sends the event to every program on the console, made from a program on it.
    ConsoleEvent,
}

/// Which way Ctrl-Break reaches a program on a console here, found once by asking a program on a
/// console of its own; the words say why none does.
#[cfg(windows)]
fn break_route() -> &'static Result<BreakRoute, String> {
    static ROUTE: std::sync::OnceLock<Result<BreakRoute, String>> = std::sync::OnceLock::new();
    ROUTE.get_or_init(|| {
        let place = kr_ipc::testing::PrivateTempDir::create();
        let file = place.path().join("break-now");
        let environment: Vec<(String, String)> = std::env::vars()
            .chain([(
                setup_console::BREAK_FILE.to_owned(),
                file.display().to_string(),
            )])
            .collect();
        let opened = setup_console::open(setup_console::BREAK_PROBE, &environment, place.path());
        let mut window = Window {
            terminal: opened.terminal,
            shell: opened.shell,
            typing: opened.typing,
            seen: opened.seen,
        };
        fn waited_for(window: &Window, marker: &str, seconds: u64) -> bool {
            let started = Instant::now();
            while started.elapsed() < Duration::from_secs(seconds) {
                if window.shown().contains(marker) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            false
        }
        if !waited_for(&window, "kr-observer: ready", 60) {
            return Err(format!(
                "the program on the console never said it was ready: {}",
                window.shown()
            ));
        }
        window.type_bytes_exactly(BREAK_KEY_DOWN);
        window.type_bytes_exactly(BREAK_KEY_UP);
        if waited_for(&window, "kr-observer: break arrived", 5) {
            return Ok(BreakRoute::KeyRecord);
        }
        std::fs::write(&file, b"").expect("asks the observer for the event");
        if waited_for(&window, "kr-observer: break arrived", 5) {
            return Ok(BreakRoute::ConsoleEvent);
        }
        Err(format!(
            "neither the Ctrl+Break key record nor the console event reached a program on a \
             console: {}",
            window.shown()
        ))
    })
}

/// Ctrl+Break going down and coming up, as the console's input spells a key record.
#[cfg(windows)]
const BREAK_KEY_DOWN: &[u8] = b"\x1b[3;70;3;1;8;1_";
/// See [`BREAK_KEY_DOWN`].
#[cfg(windows)]
const BREAK_KEY_UP: &[u8] = b"\x1b[3;70;3;0;8;1_";

#[cfg(windows)]
impl Window {
    /// Types bytes with no change at all: `type_bytes` makes the line end of a console of them.
    fn type_bytes_exactly(&mut self, bytes: &[u8]) {
        let mut typing = self.typing.lock().unwrap_or_else(PoisonError::into_inner);
        typing
            .write_all(bytes)
            .and_then(|()| typing.flush())
            .expect("types into the window");
    }

    /// As [`Self::wait_for`], with every white space taken out of what the window showed and of the
    /// marker: a console that does not return at a line end draws each line from where the one
    /// before it ended, so a marker can wrap across rows and no longer stand in one piece.
    fn wait_for_unwrapped(&self, marker: &str) -> String {
        fn squashed(text: &str) -> String {
            text.chars().filter(|c| !c.is_whitespace()).collect()
        }
        let wanted = squashed(marker);
        let started = Instant::now();
        loop {
            let shown = self.shown();
            if squashed(&shown).contains(&wanted) {
                return shown;
            }
            assert!(
                started.elapsed() < LIVENESS_DEADLINE,
                "the window never showed {marker:?}, even with its white space taken out: {}",
                shown.escape_debug()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Waits until the observer says that it queued the typed-ahead line and read it back, and
    /// fails with `what` when it panicked instead. The assertion is here and not in the case that
    /// asks: a console that did not hold the line is a fault of the case's condition, and a case
    /// that stopped there never reached its outcome assertion, so the failure reads as a set-up
    /// fault and never as the kill of the mutation the case is named for.
    fn wait_until_the_line_is_queued(&self, what: &str) {
        let shown = self.wait_for_either(&["kr-observer: typed ahead", "panicked"]);
        assert!(
            shown.contains("kr-observer: typed ahead"),
            "this case could not make its condition: {what}: {shown}"
        );
    }

    /// Sends Ctrl-Break to the program on the console, the way that reaches it here, or fails with
    /// the words that say this machine has none.
    fn send_break(&mut self, rig: &Rig) {
        match break_route() {
            Ok(BreakRoute::KeyRecord) => {
                self.type_bytes_exactly(BREAK_KEY_DOWN);
                self.type_bytes_exactly(BREAK_KEY_UP);
            }
            Ok(BreakRoute::ConsoleEvent) => {
                std::fs::write(rig.work.join("break-now"), b"").expect("asks for the event");
            }
            Err(why) => panic!(
                "this case could not make its condition, because Ctrl-Break reaches no program \
                 on a console here: {why}"
            ),
        }
    }
}

/// The two ways of delivering Ctrl-Break are tried one after the other, so that the cases that
/// need it can say which one they use, and fail with the reason when neither reaches a program.
#[cfg(windows)]
#[test]
fn ctrl_break_reaches_a_program_on_a_console_by_a_key_record_or_by_the_console_event() {
    match break_route() {
        Ok(route) => println!("kr-case: Ctrl-Break reaches a program on a console by {route:?}"),
        Err(why) => panic!(
            "this case could not make its condition, because Ctrl-Break reaches no program on a \
             console here: {why}"
        ),
    }
}

/// Ctrl-C and Ctrl-Break are two ends of the same wait for the daemon: while the daemon has the
/// call, either says to keep the kit.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ctrl_break_while_the_daemon_has_the_call_says_to_keep_the_kit() {
    let rig = Rig::start().await;
    let (arrived, go) = rig.controller().backup().pause_the_next_setup_commit();
    let file = rig.work.join("break-now").display().to_string();
    let mut window = Window::run_with(
        &rig,
        &["backup", "setup"],
        &[(setup_console::BREAK_FILE, file.as_str())],
    );
    let kit = window.bring_up_the_kit();
    window.confirm(&kit);
    tokio::task::spawn_blocking(move || arrived.recv_timeout(LIVENESS_DEADLINE))
        .await
        .expect("the wait ends")
        .expect("the commit is on its thread");

    window.send_break(&rig);
    let shown = window.wait_for("kr ended");
    assert!(!shown.contains("kr ended 0"), "{shown}");
    assert!(
        shown.contains("The command stopped while the setup was under way"),
        "the command said it was interrupted under way: {shown}"
    );
    let said = shown
        .rsplit_once("The command stopped while the setup was under way")
        .expect("the interrupt is said")
        .1;
    assert!(said.contains("Keep the kit"), "{said}");
    assert!(said.contains(&kit.fingerprint()), "{said}");
    window.assert_the_terminal_is_as_found(&shown);
    window.type_line("marker");
    let shown = window.wait_for("first:");
    assert!(shown.contains("first:marker"), "{}", shown.escape_debug());

    go.send(()).expect("the commit is waiting");
}

/// A console that another program left in a raw mode is given back as it was: the dialogue needs
/// line input, echo and processed input and sets them, and the command's end puts the two mode
/// words back.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_console_left_raw_is_given_back_raw_when_the_command_ends() {
    let rig = Rig::start().await;
    let mut window = Window::run_with(&rig, &["backup", "setup"], &[(setup_console::RAW, "1")]);
    window.wait_for("Type yes to go on");
    window.type_bytes_exactly(&[0x03]);
    let shown = window.wait_for("kr ended");
    assert!(!shown.contains("kr ended 0"), "{shown}");
    let (before, after) = modes_of(&shown);
    let input_before = u32::from_str_radix(before.split(':').next().unwrap_or("0"), 16)
        .expect("the input mode is hexadecimal");
    assert_eq!(
        input_before & (0x0002 | 0x0004 | 0x0001),
        0,
        "this case could not make its condition, because the console did not start raw: {shown}"
    );
    assert_eq!(
        before, after,
        "the modes are put back as they were: {shown}"
    );
    window.type_line("marker");
    let shown = window.wait_for("first:");
    assert!(shown.contains("first:marker"), "{}", shown.escape_debug());
}

/// A console that does not return to the start of a line at a line feed shows the kit as it
/// is, line under line: the dialogue sets the output mode it needs and puts it back. The case
/// reads the kit's lines as the screen drew them and does not parse the kit. A command that did
/// not set the mode would draw each line from where the one before it ended, and a question could
/// wrap across rows, so the waits read the screen with its white space taken out and the case
/// reaches its own assertion in that run too.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_kit_is_shown_without_a_staircase_on_a_console_that_does_not_return_at_a_line_end() {
    let rig = Rig::start().await;
    let mut window = Window::run_with(
        &rig,
        &["backup", "setup"],
        &[(setup_console::NO_AUTO_RETURN, "1")],
    );
    window.wait_for_unwrapped("Type yes to go on");
    window.type_line("yes");
    window.wait_for_unwrapped("type the last 8 symbols of its seed line");
    let lines = setup_console::Screen::of(&window.transcript()).lines();
    assert_the_console_did_not_return_at_the_line_feed(&lines);
    for start in [
        "kalareach-recovery-kit/1",
        "seed: ",
        "locator: ",
        "origin: ",
    ] {
        assert!(
            lines.iter().any(|line| line.starts_with(start)),
            "a line of the kit begins at the left edge with {start:?}: {lines:#?}"
        );
    }
    window.type_bytes_exactly(&[0x03]);
    let shown = window.wait_for_unwrapped("kr ended");
    // The case's condition, asserted: the output mode that the observer set was in force when `kr`
    // started, so a kit shown at the left edge is the command's doing and not the console's.
    let (before, _) = modes_of(&shown);
    let output_before = u32::from_str_radix(before.rsplit(':').next().unwrap_or("0"), 16)
        .expect("the output mode is hexadecimal");
    assert_eq!(
        output_before & 0x0008,
        0x0008,
        "this case could not make its condition: the console did not start without a return at a \
         line end: {shown}"
    );
    window.assert_the_terminal_is_as_found(&shown);
}

/// The no-staircase case's condition, from the screen it read: the plan's first line, which `kr`
/// writes before anything else, starts where the observer's line ended, because this console drew
/// a line feed without a return while the flag was set. Without it a kit at the left edge shows
/// nothing, and the case would pass with or without the command's clear. The assertion is in a
/// helper, so that a console that returns at a line feed reads as a set-up fault in the case and
/// never as the kill of the mutation the case is named for.
#[cfg(windows)]
fn assert_the_console_did_not_return_at_the_line_feed(lines: &[String]) {
    let plan = lines
        .iter()
        .find(|line| line.contains("Setting this host's backups up at"))
        .expect("the plan is shown");
    assert!(
        plan.starts_with(' '),
        "this case could not make its condition: the console returned at a line feed while the \
         flag was set, so a kit at the left edge shows nothing: {lines:#?}"
    );
}

/// An answer longer than the bound ends the dialogue and leaves nothing of it in the console: the
/// next line the person types is the shell's. That the line is read to its end and kept to the
/// bound is shown by `backup::kit::answer_tests::a_line_over_the_bound_keeps_the_bound_and_leaves_nothing_on_the_handle`:
/// the handle's reader is closed when the command ends, so a console case cannot tell a reader that
/// took the whole line from one that left some for its own handle.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_over_the_bound_is_read_to_the_end_of_its_line_and_leaves_nothing_behind() {
    let rig = Rig::start().await;
    let mut window = Window::run(&rig, &["backup", "setup"]);
    window.wait_for("Type yes to go on");
    window.type_line(&"a".repeat(10_000));
    let shown = window.wait_for("kr ended");
    assert!(!shown.contains("kr ended 0"), "{shown}");
    assert!(shown.contains("Nothing was set up."), "{shown}");
    window.assert_the_terminal_is_as_found(&shown);
    window.type_line("marker");
    let shown = window.wait_for("first:");
    assert!(shown.contains("first:marker"), "{}", shown.escape_debug());
}

/// A command run under a debugger refuses before it makes a kit, in the words of the refusal.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_run_under_a_debugger_is_refused_before_a_kit_is_made() {
    let rig = Rig::start().await;
    let window = Window::run_with(
        &rig,
        &["backup", "setup"],
        &[(setup_console::DEBUGGED, "1")],
    );
    let shown = window.wait_for("kr ended");
    assert!(!shown.contains("kr ended 0"), "{shown}");
    assert!(
        shown.contains(
            "the recovery kit is not made because a debugger is attached to this process"
        ),
        "{shown}"
    );
    assert!(!shown.contains("kalareach-recovery-kit"), "{shown}");
    assert_eq!(rig.requests_to(SYNC), 0);
    assert_eq!(rig.recorded_kit().await, None);
}

/* -------------------------------------------------------------------------- */
/* Another program of the account                                              */
/* -------------------------------------------------------------------------- */

/// A plain program of the account, which the opens of a case are tried on too: what its list lets
/// an open do is what the opens at `kr` would do without the protection.
#[cfg(windows)]
struct Control {
    child: std::process::Child,
}

#[cfg(windows)]
impl Control {
    fn start() -> Self {
        let child = std::process::Command::new(std::env::current_exe().expect("this binary"))
            .args([
                "--exact",
                setup_console::THE_TEST,
                "--nocapture",
                "--test-threads=1",
            ])
            .env(setup_console::MARKER, setup_console::IDLE)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("starts a plain program");
        let control = Self { child };
        let started = Instant::now();
        while setup_console::threads_of(control.child.id()).len() < 2 {
            assert!(
                started.elapsed() < Duration::from_secs(60),
                "this case could not make its condition: the plain program never had its threads"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        control
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }
}

#[cfg(windows)]
impl Drop for Control {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The system's answer to an open of a thread that no longer exists.
#[cfg(windows)]
const ERROR_INVALID_PARAMETER: u32 = 87;

/// The opens that take a thread over, with what each asks for.
#[cfg(windows)]
const TAKEOVER: [(&str, u32); 5] = [
    ("its context", setup_console::rights::THREAD_GET_CONTEXT),
    (
        "setting its context",
        setup_console::rights::THREAD_SET_CONTEXT,
    ),
    (
        "suspending it",
        setup_console::rights::THREAD_SUSPEND_RESUME,
    ),
    ("ending it", setup_console::rights::THREAD_TERMINATE),
    ("rewriting its list", setup_console::rights::WRITE_DAC),
];

/// `setup` waiting at its first question, as a program of the same account sees it: its
/// identifier, with the removal of this program's own debug privilege said first.
#[cfg(windows)]
async fn setup_at_its_first_question() -> (Rig, Window, u32) {
    println!("kr-case: {}", setup_console::drop_the_debug_privilege());
    let rig = Rig::start().await;
    let window = Window::run(&rig, &["backup", "setup"]);
    let shown = window.wait_for("Type yes to go on");
    let pid = kr_pid_of(&shown);
    (rig, window, pid)
}

/// The thread of `pid` that was made first, which ran the command's protection.
#[cfg(windows)]
fn first_thread_of(pid: u32) -> setup_console::Thread {
    setup_console::threads_of(pid)
        .into_iter()
        .filter(|thread| thread.created != 0)
        .min_by_key(|thread| thread.created)
        .unwrap_or_else(|| panic!("the process {pid} has a thread whose creation time can be read"))
}

/// The threads of `pid` made after `mark`, as the system lists them now: none while `kr` has made
/// none. The command writes its question before it makes the thread that reads the answer, so a
/// list taken at the moment the question shows can miss it; each case looks again in its own body.
#[cfg(windows)]
fn threads_made_after(pid: u32, mark: u64) -> Vec<setup_console::Thread> {
    setup_console::threads_of(pid)
        .into_iter()
        .filter(|thread| thread.created > mark)
        .collect()
}

/// Whether the thread `thread` of `pid` has ended since it was listed: an open of it then gives the
/// system's answer for a thread that does not exist, which is no refusal and no grant.
#[cfg(windows)]
fn has_ended(pid: u32, thread: u32) -> bool {
    !setup_console::threads_of(pid)
        .iter()
        .any(|listed| listed.id == thread)
}

/// The process of a command that waits at a question refuses a program of the account the opens
/// that read its memory, copy its handles or rewrite its list, and grants the one a supervisor
/// needs; a plain program of the account grants all four.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_process_of_a_command_at_a_question_refuses_the_opens_that_read_or_take_it() {
    use setup_console::{ACCESS_DENIED, open_process, rights};

    let (_rig, _window, pid) = setup_at_its_first_question().await;
    for (what, right) in [
        ("reading memory", rights::PROCESS_VM_READ),
        ("copying a handle", rights::PROCESS_DUP_HANDLE),
        ("rewriting the list", rights::WRITE_DAC),
    ] {
        assert_eq!(
            open_process(pid, right).map(|_| ()),
            Err(ACCESS_DENIED),
            "the open for {what} is refused with ERROR_ACCESS_DENIED"
        );
    }
    let queried = open_process(pid, rights::PROCESS_QUERY_LIMITED);
    assert!(
        queried.is_ok(),
        "the open for a query is granted, and the system said {:?}",
        queried.err()
    );

    let control = Control::start();
    for (what, right) in [
        ("reading memory", rights::PROCESS_VM_READ),
        ("copying a handle", rights::PROCESS_DUP_HANDLE),
        ("rewriting the list", rights::WRITE_DAC),
    ] {
        assert!(
            open_process(control.pid(), right).is_ok(),
            "this case could not make its condition: a plain program of the account refuses the \
             open for {what}, so a refusal at kr shows nothing"
        );
    }
}

/// The token of a command at a question grants a program of the account a query and refuses it the
/// opens that change what the command's later threads allow, or copy the token; and a thread the
/// command makes at its next question, after those tries, is still refused.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_token_of_a_command_at_a_question_refuses_the_opens_that_change_what_it_allows() {
    use setup_console::{ACCESS_DENIED, open_process, open_thread, open_token, rights};

    let (_rig, mut window, pid) = setup_at_its_first_question().await;
    let process = open_process(pid, rights::PROCESS_QUERY_LIMITED).expect("a query of the process");
    let queried = open_token(&process, rights::TOKEN_QUERY);
    assert!(
        queried.is_ok(),
        "the token open for a query is granted, and the system said {:?}",
        queried.err()
    );
    for (what, right) in [
        ("its default list", rights::TOKEN_ADJUST_DEFAULT),
        ("a copy", rights::TOKEN_DUPLICATE),
        ("its list", rights::WRITE_DAC),
    ] {
        assert_eq!(
            open_token(&process, right).map(|_| ()),
            Err(ACCESS_DENIED),
            "the token open for {what} is refused with ERROR_ACCESS_DENIED"
        );
    }

    let control = Control::start();
    let plain =
        open_process(control.pid(), rights::PROCESS_QUERY_LIMITED).expect("a plain program");
    for (what, right) in [
        ("a query", rights::TOKEN_QUERY),
        ("its default list", rights::TOKEN_ADJUST_DEFAULT),
        ("a copy", rights::TOKEN_DUPLICATE),
        ("its list", rights::WRITE_DAC),
    ] {
        assert!(
            open_token(&plain, right).is_ok(),
            "this case could not make its condition: the token of a plain program of the account \
             refuses the open for {what}, so the premise is wrong and a refusal at kr shows \
             nothing"
        );
    }

    // The next question's reader thread is made after the tries above and must take the default
    // list that the token holds, not what the tries changed. A thread counts only when every open
    // below was tried on it while it was live: a thread that ends first is passed over, and the
    // loop looks again until one completes or the deadline comes.
    let after_the_tries = setup_console::now();
    window.type_line("yes");
    window.wait_for("type the last 8 symbols of its seed line");
    let mut completed = 0_usize;
    let started = Instant::now();
    while completed == 0 && started.elapsed() < LIVENESS_DEADLINE {
        for thread in threads_made_after(pid, after_the_tries) {
            let mut live = true;
            for (what, right) in [
                ("its context", rights::THREAD_GET_CONTEXT),
                ("its list", rights::WRITE_DAC),
            ] {
                let opened = open_thread(thread.id, right);
                if opened.as_ref().err() == Some(&ERROR_INVALID_PARAMETER)
                    && has_ended(pid, thread.id)
                {
                    live = false;
                    break;
                }
                assert_eq!(
                    opened.map(|_| ()),
                    Err(ACCESS_DENIED),
                    "the open of a later thread for {what} is refused with ERROR_ACCESS_DENIED"
                );
            }
            if live {
                completed += 1;
            }
        }
        if completed == 0 {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    assert!(
        completed >= 1,
        "this case could not make its condition: no thread made after the tries stayed live \
         through both opens ({completed} completed)"
    );
    println!("kr-case: {completed} later thread(s) completed both opens while live");
}

/// The thread that ran the protection refuses the opens that take a thread over; a plain
/// program's threads grant them.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_first_thread_of_a_command_at_a_question_refuses_the_opens_that_take_it_over() {
    use setup_console::{ACCESS_DENIED, open_thread, rights};

    let (_rig, _window, pid) = setup_at_its_first_question().await;
    let first = first_thread_of(pid).id;
    for (what, right) in TAKEOVER {
        assert_eq!(
            open_thread(first, right).map(|_| ()),
            Err(ACCESS_DENIED),
            "the open of thread {first} for {what} is refused with ERROR_ACCESS_DENIED"
        );
    }
    let queried = open_thread(first, rights::THREAD_QUERY_LIMITED);
    assert!(
        queried.is_ok(),
        "the open of thread {first} for a query is granted, and the system said {:?}",
        queried.err()
    );

    let control = Control::start();
    for thread in setup_console::threads_of(control.pid()) {
        assert!(
            open_thread(thread.id, rights::THREAD_GET_CONTEXT).is_ok()
                && open_thread(thread.id, rights::WRITE_DAC).is_ok(),
            "this case could not make its condition: a thread of a plain program of the account \
             refuses the opens, so a refusal at kr shows nothing"
        );
    }
}

/// A thread the command makes after the protection, here the reader of the next question, takes
/// the token's default list and refuses the same opens.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_thread_made_after_the_protection_refuses_the_opens_that_take_it_over() {
    use setup_console::{ACCESS_DENIED, open_thread, rights};

    let (_rig, mut window, pid) = setup_at_its_first_question().await;
    let before = setup_console::now();
    window.type_line("yes");
    window.wait_for("type the last 8 symbols of its seed line");
    // A thread counts only when every open below was tried on it while it was live: a thread that
    // ends first is passed over, and the loop looks again until one completes or the deadline
    // comes.
    let mut completed = 0_usize;
    let started = Instant::now();
    while completed == 0 && started.elapsed() < LIVENESS_DEADLINE {
        for thread in threads_made_after(pid, before) {
            let mut live = true;
            for (what, right) in TAKEOVER {
                let opened = open_thread(thread.id, right);
                if opened.as_ref().err() == Some(&ERROR_INVALID_PARAMETER)
                    && has_ended(pid, thread.id)
                {
                    live = false;
                    break;
                }
                assert_eq!(
                    opened.map(|_| ()),
                    Err(ACCESS_DENIED),
                    "the open of thread {} for {what} is refused with ERROR_ACCESS_DENIED",
                    thread.id
                );
            }
            if live {
                let queried = open_thread(thread.id, rights::THREAD_QUERY_LIMITED);
                if queried.as_ref().err() == Some(&ERROR_INVALID_PARAMETER)
                    && has_ended(pid, thread.id)
                {
                    live = false;
                } else {
                    assert!(
                        queried.is_ok(),
                        "the open of thread {} for a query is granted, and the system said {:?}",
                        thread.id,
                        queried.err()
                    );
                }
            }
            if live {
                completed += 1;
            }
        }
        if completed == 0 {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    assert!(
        completed >= 1,
        "this case could not make its condition: no thread made after the first answer stayed \
         live through every open ({completed} completed)"
    );
    println!("kr-case: {completed} later thread(s) completed every open while live");
}
