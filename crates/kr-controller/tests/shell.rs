//! Creating a session with a shell, and setting that shell up.
//!
//! Three things meet here: which shell a create request is allowed to launch, what the session it
//! produces is labelled as, and what `kr shell` writes into the user's own configuration. None of
//! them can be answered by a unit test on its own, because each is a decision one component takes
//! about another's inputs.
//!
//! Every path is on the internal disk: the daemon's runtime tree, its registry and the shell
//! packages these tests install are all under a temporary host tree, and nothing a launched process
//! opens is in the workspace.

use std::path::Path;
use std::sync::Arc;

use kr_controller::service::{Controller, ControllerSetup};
use kr_controller::supervision::{LaunchOutcome, WorkerLaunch, WorkerSupervisor};
use kr_crypto::store::{StoreSelection, open_store_in};
use kr_ipc::client::LocalClient;
use kr_ipc::endpoint::Listener;
use kr_ipc::testing::started_environment::StartedEnvironment;
use kr_ipc::verify::ControllerIdentity;
use kr_protocol::envelope::ActionTarget;
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{ActionId, BuildId, EnvironmentId};
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::Method;
use kr_protocol::scalars::Nullable;
use kr_protocol::session::EnvironmentSource;
use kr_protocol::session::{EnvironmentVariable, Presentation, SessionCreateParams, ShellMode};
use kr_protocol::worker::EnvironmentOrigin;
use kr_shell_integration::contract::qualification::ShellKind;
use kr_shell_integration::host::package::{
    CURRENT_BASENAME, MANIFEST_BASENAME, PACKAGE_ROOT_VARIABLE, PackageManifest, PackageSet,
    PackageShell, PackageStartupEntry, ShellPackage, StartupMode,
};
use kr_shell_integration::host::startup::{self, Change, EntryRecord, HomeLayout};
use kr_shell_integration::host::terminal::{
    self, Source, TerminalApplication, TerminalUnavailable,
};
use kr_worker::environment::{ExecutionContext, build as build_environment};

mod teardown;

/// A supervisor that starts nothing. Every test here is about what happens before a worker runs.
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

struct Host {
    _controller: Arc<Controller>,
    environment_id: EnvironmentId,
    endpoint: kr_ipc::paths::Endpoint,
    // Declared last: the directory is removed after every field above has let go of its files.
    _temp: kr_ipc::testing::TempHost,
}

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

async fn host(shell_packages: Option<std::path::PathBuf>) -> Host {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let environment_id = temp.environment_id();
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
        supervisor: Box::new(NoWorkers),
        worker_program: std::path::PathBuf::from("/nonexistent/kr-worker"),
        build_id: build(),
        release: "0".to_owned(),
        shell_packages,
        terminal: Box::new(kr_controller::supervision::NoTerminal),
    })
    .await
    .expect("the daemon starts");
    let endpoint = environment.controller_endpoint().expect("an endpoint");
    let listener = Listener::bind(&endpoint).expect("binds the endpoint");
    tokio::spawn(Arc::clone(&controller).serve_clients(listener));
    Host {
        _temp: temp,
        _controller: controller,
        environment_id,
        endpoint,
    }
}

fn create(
    environment_id: EnvironmentId,
    mode: ShellMode,
    shell: Option<&str>,
) -> SessionCreateParams {
    SessionCreateParams {
        environment_id,
        presentation: Presentation::Invisible,
        shell: Nullable(shell.map(str::to_owned)),
        shell_mode: mode,
        cwd: Nullable::some("/".to_owned()),
        dimensions: Nullable::null(),
        worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
        environment_snapshot: Vec::new(),
        palette: Nullable::null(),
        launch_profile: kr_protocol::session::LaunchProfile::default(),
        terminal: Nullable::null(),
    }
}

fn target(environment_id: EnvironmentId) -> ActionTarget {
    ActionTarget {
        environment_id,
        session_id: Nullable::null(),
        session_epoch: Nullable::null(),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    }
}

/// Installs a package the way a build does: an identity directory, a record and a current pointer.
///
/// The executable is a copy of a real program on the internal disk, because what these tests check
/// about it is that the host resolves and launches the package's own binary rather than a
/// substitute.
fn install_package(root: &Path, kind: ShellKind) {
    let identity = "identity-1";
    let directory = root.join(kind.as_str()).join(identity);
    std::fs::create_dir_all(directory.join("bin")).expect("creates the package");
    let executable = directory.join("bin").join(kind.as_str());
    kr_ipc::testing::place_program(std::path::Path::new("/bin/cat"), &executable);
    std::fs::create_dir_all(directory.join("startup")).expect("creates the entry directory");
    std::fs::write(
        directory.join("startup/entry"),
        b"# the package's own entry\n",
    )
    .expect("writes the entry");
    let manifest = PackageManifest {
        identity: identity.to_owned(),
        shell: PackageShell {
            kind,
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
        flags: kr_shell_integration::host::package::PackageFlags::section_seven(kind),
        launch: kr_shell_integration::host::package::PackageLaunch::default(),
    };
    std::fs::write(
        directory.join(MANIFEST_BASENAME),
        serde_json::to_string(&manifest).expect("encodes"),
    )
    .expect("writes the record");
    std::fs::write(root.join(kind.as_str()).join(CURRENT_BASENAME), identity)
        .expect("names the identity this installation uses");
}

// --------------------------------------------------------------------------------------------
// KR-REQ-07.19, KR-REQ-07.20: an unsupported shell is named, and native_compat is labelled.
// --------------------------------------------------------------------------------------------

/// KR-REQ-07.19, KR-REQ-07.16.
///
/// KR-REQ-07.18: a create that asks for a script invocation is refused before anything is spawned,
/// so it never becomes an interactive shell.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a managed shell here is a zsh, bash or fish package placed from /bin/cat, and the root shell is /bin/sh, which this platform has not got"
)]
async fn a_managed_create_without_a_qualified_package_is_refused_before_anything_is_spawned() {
    let packages = tempfile::tempdir().expect("a directory");
    // The daemon is told where its packages are rather than being expected to find a variable: a
    // test then describes an installation that has none without changing this process's own
    // environment.
    let host = host(Some(packages.path().to_path_buf())).await;
    let mut client = LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let refused = client
        .mutate(
            Method::SessionCreate,
            ActionId::new(kr_ipc::new_uuid()),
            target(host.environment_id),
            &create(host.environment_id, ShellMode::Managed, None),
        )
        .await
        .expect("reaches the daemon")
        .expect_err("refused");
    assert_eq!(refused.code, ErrorCode::ShellIntegrationUnsupported);

    // A shell KalaReach qualifies, with no package installed for it, is the same refusal by name.
    install_package(packages.path(), ShellKind::Zsh);
    let refused = client
        .mutate(
            Method::SessionCreate,
            ActionId::new(kr_ipc::new_uuid()),
            target(host.environment_id),
            &create(host.environment_id, ShellMode::Managed, Some("/bin/ksh")),
        )
        .await
        .expect("reaches the daemon")
        .expect_err("refused");
    assert_eq!(refused.code, ErrorCode::ShellIntegrationUnsupported);
    assert!(
        refused.message.contains("ksh"),
        "the refusal names the shell: {}",
        refused.message
    );

    // And a script invocation never becomes an interactive shell.
    let refused = client
        .mutate(
            Method::SessionCreate,
            ActionId::new(kr_ipc::new_uuid()),
            target(host.environment_id),
            &create(
                host.environment_id,
                ShellMode::Managed,
                Some("zsh -c 'make release'"),
            ),
        )
        .await
        .expect("reaches the daemon")
        .expect_err("refused");
    assert_eq!(refused.code, ErrorCode::ShellIntegrationUnsupported);
}

/// KR-REQ-07.16: the worker launches the package its daemon resolved, not one of its own.
#[test]
#[cfg_attr(
    windows,
    ignore = "a managed shell here is a zsh, bash or fish package placed from /bin/cat, and the root shell is /bin/sh, which this platform has not got"
)]
fn the_package_a_worker_launches_is_the_one_the_daemon_resolved() {
    let admitted = tempfile::tempdir().expect("a directory");
    install_package(admitted.path(), ShellKind::Zsh);
    let elsewhere = tempfile::tempdir().expect("a second directory");
    install_package(elsewhere.path(), ShellKind::Zsh);

    let resolved = PackageSet::discover(admitted.path())
        .expect("reads the package")
        .select(Some("zsh"))
        .expect("qualified")
        .directory
        .clone();
    // What the worker is told to read is one directory, and reading it gives exactly the package
    // that directory holds: the other installation is a different build of the same shell and is
    // never reached from here.
    let launched = ShellPackage::read(&resolved).expect("reads the resolved package");
    assert_eq!(launched.directory, resolved);
    assert_eq!(launched.kind(), ShellKind::Zsh);
    let other = ShellPackage::read(
        &PackageSet::discover(elsewhere.path())
            .expect("reads the package")
            .select(Some("zsh"))
            .expect("qualified")
            .directory
            .clone(),
    )
    .expect("reads the other package");
    assert_ne!(
        launched.executable(),
        other.executable(),
        "two installations of the same shell are two different binaries"
    );

    // A directory with no identity record is a named failure rather than a fall back to discovery.
    let empty = tempfile::tempdir().expect("a third directory");
    assert!(ShellPackage::read(empty.path()).is_err());
}

/// KR-REQ-07.20, KR-ACC-035: stock compatibility is an explicit choice and never a substitution.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stock_shell_is_labelled_rather_than_claiming_the_managed_contract() {
    assert!(!ShellMode::NativeCompat.claims_managed_editor());
    assert!(ShellMode::Managed.claims_managed_editor());
    assert_eq!(ShellMode::NativeCompat.as_str(), "native_compat");
    // The controller refuses a managed create it cannot serve rather than quietly creating a
    // native_compat session in its place, which is what "never an automatic fallback" means.
    let packages = tempfile::tempdir().expect("a directory");
    let set = PackageSet::discover(packages.path()).expect("reads nothing");
    assert!(set.select(None).is_err());
}

// --------------------------------------------------------------------------------------------
// KR-REQ-07.16, KR-REQ-07.17: the exact package, its declared flags and its recorded identity.
// --------------------------------------------------------------------------------------------

/// KR-REQ-07.16, KR-REQ-07.17.
#[test]
#[cfg_attr(
    windows,
    ignore = "a managed shell here is a zsh, bash or fish package placed from /bin/cat, and the root shell is /bin/sh, which this platform has not got"
)]
fn a_managed_session_launches_the_package_binary_with_the_arguments_its_record_declares() {
    let packages = tempfile::tempdir().expect("a directory");
    install_package(packages.path(), ShellKind::Zsh);
    // The record declares flags that are not section 7's, so that a host with a table of its own
    // would answer with the table and not with the record.
    declare_flags(
        packages.path(),
        ShellKind::Zsh,
        &["--declared-interactive"],
        &["--declared-login", "-x"],
    );
    let set = PackageSet::discover(packages.path()).expect("reads the package");
    let package = set.select(Some("zsh")).expect("qualified");
    assert_eq!(
        package.executable(),
        packages.path().join("zsh/identity-1/bin/zsh"),
        "the exact binary the reader patch was built into"
    );
    // The arguments are the record's own, per startup mode. Section 7 gives macOS the login
    // startup and Linux the interactive one, so what this asserts is the mode rather than one
    // platform's answer.
    assert_eq!(
        package.arguments(StartupMode::Login),
        ["--declared-login", "-x"]
    );
    assert_eq!(
        package.arguments(StartupMode::Interactive),
        ["--declared-interactive"]
    );
    assert_eq!(
        package.interactive_flags(),
        package.arguments(StartupMode::for_host())
    );
    let identity = package.identity();
    assert_eq!(identity.kind, ShellKind::Zsh);
    assert_eq!(identity.upstream_version, "5.9");
    assert_eq!(identity.editor_abi, "zle-5.9");
    assert_eq!(identity.integration_version, "1");
}

/// Gives the installed package of `kind` a record that declares `interactive` and `login` as its
/// flags, in place of the ones the fixture wrote.
fn declare_flags(root: &Path, kind: ShellKind, interactive: &[&str], login: &[&str]) {
    let record = root
        .join(kind.as_str())
        .join("identity-1")
        .join(MANIFEST_BASENAME);
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&record).expect("reads the record"))
            .expect("a record");
    manifest["flags"] = serde_json::json!({ "interactive": interactive, "login": login });
    std::fs::write(&record, manifest.to_string()).expect("writes the record");
}

/// Installs a Zsh package whose shell records the arguments it was started with and then ends, and
/// whose record declares `interactive` and `login` as its flags.
///
/// Each start appends one line per argument to `report` and a line of `--` after them, so the
/// launches of one package can be read in order.
#[cfg(unix)]
fn install_recording_package(root: &Path, report: &Path, interactive: &[&str], login: &[&str]) {
    install_package(root, ShellKind::Zsh);
    let directory = root.join("zsh/identity-1");
    kr_ipc::testing::place_script(
        &directory.join("bin/zsh"),
        format!(
            "#!/bin/sh\n{{ for argument in \"$@\"; do printf '%s\\n' \"$argument\"; done; \
             printf -- '--\\n'; }} >> '{}'\n",
            report.display()
        ),
    );
    declare_flags(root, ShellKind::Zsh, interactive, login);
}

/// Records an install of Zsh's startup entry in `home`, as `kr shell install` leaves it: the entry
/// in a file of the person's, and that file in the installation's record. A managed create is
/// refused without it, because a shell that never read the entry would never open its bridge.
#[cfg(unix)]
fn record_the_startup_entry(daemon: &Daemon, home: &Path) {
    use kr_shell_integration::host::startup::{
        ENTRY_WRITTEN, EntryRecord, Placement, StartupTarget, entry, install,
    };

    let zshrc = home.join(".zshrc");
    let record = EntryRecord::in_state_directory(daemon.tree.environment().state_root());
    let target = StartupTarget {
        kind: ShellKind::Zsh,
        path: zshrc.clone(),
        reason: "the file this host's test writes",
        shared: false,
        placement: Placement::End,
    };
    let body = entry(&target, Path::new("startup/entry"), false).expect("the path is text");
    install(&zshrc, &body, &target.placement, &record).expect("the entry goes in");
    let root = daemon.tree.root();
    let writers =
        kr_ipc::install::hold_writers(&kr_ipc::install::Writing::in_roots(root, root), &mut || {})
            .expect("a test outside a store holds nothing");
    let permit = writers.permit(&ENTRY_WRITTEN).expect("permitted");
    record
        .hold(&permit)
        .expect("holds the record")
        .add(ShellKind::Zsh, &[zshrc])
        .expect("records the file");
}

/// KR-REQ-07.16: a managed create launches the package's shell with the flags the package's record
/// declares for the session's startup mode, and with no others.
///
/// The record here declares flags that are not section 7's, on a real daemon with a real worker:
/// a host that launched a table of its own would start the shell with `-i` or `-l -i`, and what the
/// shell records would say so. The shell never qualifies, so each create is refused once it has
/// ended; what the case reads is the arguments it was started with.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_managed_create_launches_the_flags_its_package_declares() {
    let packages = tempfile::tempdir().expect("a directory");
    let report = packages.path().join("arguments-report.txt");
    install_recording_package(
        packages.path(),
        &report,
        &["--declared-interactive", "-q"],
        &["--declared-login", "-q", "-x"],
    );
    let scratch = tempfile::tempdir().expect("a directory");
    let daemon = Daemon::start_with_packages(
        &[
            ("PATH", "/usr/bin:/bin".to_owned()),
            ("HOME", scratch.path().display().to_string()),
        ],
        packages.path(),
    )
    .await;

    record_the_startup_entry(&daemon, scratch.path());

    let mut launches: Vec<Vec<String>> = Vec::new();
    for startup in [
        kr_protocol::session::ShellStartup::Interactive,
        kr_protocol::session::ShellStartup::Login,
    ] {
        let mut request = create(daemon.environment_id, ShellMode::Managed, Some("zsh"));
        request.cwd = Nullable::some(scratch.path().display().to_string());
        request.launch_profile.startup = startup;
        let refused = daemon
            .client()
            .await
            .mutate(
                Method::SessionCreate,
                ActionId::new(kr_ipc::new_uuid()),
                target(daemon.environment_id),
                &request,
            )
            .await
            .expect("reaches the daemon")
            .expect_err("a shell that ends without qualifying cannot be managed");
        assert_eq!(refused.code, ErrorCode::ShellIntegrationUnsupported);
        let text = std::fs::read_to_string(&report).unwrap_or_else(|error| {
            panic!("the shell recorded no arguments ({error}); the create was refused: {refused:?}")
        });
        let arguments: Vec<String> = text
            .split("--\n")
            .nth(launches.len())
            .expect("this launch is in the report")
            .lines()
            .map(str::to_owned)
            .collect();
        launches.push(arguments);
    }
    assert_eq!(
        launches,
        vec![
            vec!["--declared-interactive", "-q"],
            vec!["--declared-login", "-q", "-x"],
        ],
        "the interactive create and then the login create, as the record declares them"
    );
    daemon.stop();
}

/// Makes a managed create for zsh in `home` through the daemon and says what it is told: `Ok`
/// where the session was created and the error's code where it was refused. The case asserts it.
/// The wait for the daemon's answer has a bound of its own: a daemon that never answers fails the
/// case here and does not leave it waiting.
#[cfg(unix)]
async fn the_managed_create_is_told(daemon: &Daemon, home: &Path) -> Result<(), ErrorCode> {
    let mut request = create(daemon.environment_id, ShellMode::Managed, Some("zsh"));
    request.cwd = Nullable::some(home.display().to_string());
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        daemon
            .client()
            .await
            .mutate(
                Method::SessionCreate,
                ActionId::new(kr_ipc::new_uuid()),
                target(daemon.environment_id),
                &request,
            )
            .await
            .expect("reaches the daemon")
            .map(|_| ())
            .map_err(|refused| refused.code)
    })
    .await
    .expect("the daemon answers the create within the bound")
}

/// The phase the daemon's registry holds for its one reservation.
#[cfg(unix)]
fn the_reservations_phase(daemon: &Daemon) -> String {
    rusqlite::Connection::open(daemon.tree.environment().registry_database())
        .expect("opens the registry")
        .query_row("SELECT phase FROM reservations", [], |row| row.get(0))
        .expect("the one reservation")
}

/// A managed create whose package task does not join is undone like any failure after the claim:
/// the create is told the launch failed, and not that its outcome is unknown, the row is `failed`,
/// and the package's shell never starts.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_managed_create_whose_package_task_does_not_join_is_told_the_launch_failed() {
    let packages = tempfile::tempdir().expect("a directory");
    let report = packages.path().join("arguments-report.txt");
    install_recording_package(packages.path(), &report, &["-i"], &["-l", "-i"]);
    let scratch = tempfile::tempdir().expect("a directory");
    let daemon = Daemon::start_with_packages(
        &[
            ("PATH", "/usr/bin:/bin".to_owned()),
            ("HOME", scratch.path().display().to_string()),
        ],
        packages.path(),
    )
    .await;
    record_the_startup_entry(&daemon, scratch.path());
    daemon
        .controller
        .as_ref()
        .expect("a daemon")
        .fail_the_next_step_after_the_claim(kr_controller::service::StepAfterTheClaim::PackageTask);

    let told = the_managed_create_is_told(&daemon, scratch.path()).await;

    assert_eq!(told, Err(ErrorCode::ResourceUnavailable));
    assert_eq!(the_reservations_phase(&daemon), "failed");
    assert!(!report.exists(), "the package's shell never started");
    daemon.stop();
}

/// A managed create whose package is gone by the time its claim is taken is undone: the create is
/// told the shell cannot be managed, and not that its outcome is unknown, the row is `failed`, and
/// the package's shell never starts.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_managed_create_whose_package_is_gone_at_its_claim_is_told_the_shell_cannot_be_managed() {
    let packages = tempfile::tempdir().expect("a directory");
    let report = packages.path().join("arguments-report.txt");
    install_recording_package(packages.path(), &report, &["-i"], &["-l", "-i"]);
    let scratch = tempfile::tempdir().expect("a directory");
    let daemon = Daemon::start_with_packages(
        &[
            ("PATH", "/usr/bin:/bin".to_owned()),
            ("HOME", scratch.path().display().to_string()),
        ],
        packages.path(),
    )
    .await;
    record_the_startup_entry(&daemon, scratch.path());
    let (claimed, resume) = daemon
        .controller
        .as_ref()
        .expect("a daemon")
        .pause_rendezvous_after_claim();

    let (told, ()) = tokio::join!(the_managed_create_is_told(&daemon, scratch.path()), async {
        tokio::time::timeout(std::time::Duration::from_secs(60), claimed)
            .await
            .expect("the worker claimed its launch")
            .expect("the claim was committed");
        std::fs::remove_dir_all(packages.path().join("zsh")).expect("the package is removed");
        resume.send(()).expect("the rendezvous goes on");
    });

    assert_eq!(told, Err(ErrorCode::ShellIntegrationUnsupported));
    assert_eq!(the_reservations_phase(&daemon), "failed");
    assert!(!report.exists(), "the package's shell never started");
    daemon.stop();
}

/// A create whose specification does not fit one control frame is refused after its worker is
/// admitted: the create is told the launch failed, and the row is `failed`. The worker is not
/// stopped: it reads the end of its connection and ends on its own.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_whose_specification_does_not_fit_is_told_the_launch_failed() {
    let scratch = tempfile::tempdir().expect("a directory");
    let daemon = Daemon::start(&[
        ("PATH", "/usr/bin:/bin".to_owned()),
        ("HOME", scratch.path().display().to_string()),
    ])
    .await;
    daemon
        .controller
        .as_ref()
        .expect("a daemon")
        .pad_the_next_specification(2 << 20);
    let mut request = create(
        daemon.environment_id,
        ShellMode::NativeCompat,
        Some("/bin/sh"),
    );
    request.cwd = Nullable::some(scratch.path().display().to_string());

    let told = daemon
        .client()
        .await
        .mutate(
            Method::SessionCreate,
            ActionId::new(kr_ipc::new_uuid()),
            target(daemon.environment_id),
            &request,
        )
        .await
        .expect("reaches the daemon")
        .expect_err("a launch that is refused is told so");

    assert_eq!(told.code, ErrorCode::ResourceUnavailable, "{told:?}");
    assert_eq!(the_reservations_phase(&daemon), "failed");
    daemon.stop();
}

// --------------------------------------------------------------------------------------------
// KR-REQ-07.25 to 07.28: what the root shell's environment is built from.
// --------------------------------------------------------------------------------------------

/// KR-REQ-07.25, KR-REQ-07.26, KR-REQ-07.27, KR-REQ-07.28.
#[test]
fn the_environment_is_the_creators_snapshot_filtered_and_then_the_contexts_and_then_the_hosts() {
    let session_id = kr_protocol::ids::SessionId::new(kr_ipc::new_uuid());
    let snapshot: Vec<EnvironmentVariable> = [
        ("PATH", "/usr/bin:/bin"),
        ("LANG", "en_GB.UTF-8"),
        ("ITERM_SESSION_ID", "w0t0p0"),
        ("LC_TERMINAL", "iTerm2"),
        ("WT_SESSION", "abc"),
        ("KONSOLE_DBUS_SESSION", "/Sessions/1"),
        ("TERM", "xterm-kitty"),
        ("SSH_TTY", "/dev/ttys004"),
        ("SSH_CONNECTION", "10.0.0.1 52000 10.0.0.2 22"),
        ("DISPLAY", ":99"),
        ("KR_SHELL_BRIDGE", "/tmp/forged"),
        ("KR_SHELL_BRIDGE_SECRET", "forged"),
        ("ANTHROPIC_API_KEY", "a-credential"),
    ]
    .into_iter()
    .map(|(name, value)| EnvironmentVariable {
        name: name.to_owned(),
        value: value.to_owned(),
    })
    .collect();
    let mut context = ExecutionContext::default();
    context
        .variables
        .insert("DISPLAY".to_owned(), ":0".to_owned());
    let built = build_environment(
        &snapshot,
        EnvironmentOrigin::CreatorSnapshot,
        &[],
        &context,
        "/opt/kr/zsh",
        "0.4.0",
        session_id,
    );

    // Physical-terminal identity is removed and replaced, and the removal is what diagnostics show.
    for removed in [
        "ITERM_SESSION_ID",
        "LC_TERMINAL",
        "WT_SESSION",
        "KONSOLE_DBUS_SESSION",
        "SSH_TTY",
    ] {
        assert!(
            !built.variables.contains_key(removed),
            "{removed} is removed"
        );
        assert!(built.removed.iter().any(|name| name == removed));
    }
    assert_eq!(
        built.variables.get("TERM").map(String::as_str),
        Some("xterm-256color")
    );
    assert_eq!(
        built.variables.get("COLORTERM").map(String::as_str),
        Some("truecolor")
    );
    assert_eq!(
        built.variables.get("TERM_PROGRAM").map(String::as_str),
        Some("KalaReach")
    );
    assert_eq!(
        built
            .variables
            .get("TERM_PROGRAM_VERSION")
            .map(String::as_str),
        Some("0.4.0")
    );
    // `SHELL` names the executable that was actually launched.
    assert_eq!(
        built.variables.get("SHELL").map(String::as_str),
        Some("/opt/kr/zsh")
    );
    // Connection facts that describe the selected environment are kept.
    assert!(built.variables.contains_key("SSH_CONNECTION"));
    // The execution context wins over the creator's snapshot.
    assert_eq!(
        built.variables.get("DISPLAY").map(String::as_str),
        Some(":0")
    );
    // Reserved bootstrap values come only from the worker: a creator cannot preload one.
    assert!(!built.variables.contains_key("KR_SHELL_BRIDGE"));
    assert!(!built.variables.contains_key("KR_SHELL_BRIDGE_SECRET"));
    // A credential the creator had is passed to the shell and never named in the diagnostics.
    assert_eq!(
        built.variables.get("ANTHROPIC_API_KEY").map(String::as_str),
        Some("a-credential")
    );
    let diagnostics = format!("{:?} {:?}", built.sources, built.removed);
    assert!(
        !diagnostics.contains("a-credential"),
        "a credential never appears in diagnostics: {diagnostics}"
    );
    assert_eq!(built.sources.path, EnvironmentSource::CreatorSnapshot);
    assert_eq!(built.sources.locale, EnvironmentSource::CreatorSnapshot);
}

// --------------------------------------------------------------------------------------------
// KR-REQ-07.29, KR-REQ-07.30, KR-REQ-07.40, KR-REQ-07.41: the guarded startup entries.
// --------------------------------------------------------------------------------------------

/// KR-REQ-07.29, KR-REQ-07.30, KR-REQ-07.40.
#[test]
#[cfg_attr(
    windows,
    ignore = "a managed shell here is a zsh, bash or fish package placed from /bin/cat, and the root shell is /bin/sh, which this platform has not got"
)]
fn setup_adds_one_marked_entry_per_shell_and_removal_deletes_only_that() {
    let home = tempfile::tempdir().expect("a directory");
    let state = tempfile::tempdir().expect("a directory");
    let record = EntryRecord::in_state_directory(&state.path().join("state"));
    let packages = tempfile::tempdir().expect("a directory");
    install_package(packages.path(), ShellKind::Zsh);
    install_package(packages.path(), ShellKind::Bash);
    let set = PackageSet::discover(packages.path()).expect("reads the packages");

    // The user has their own configuration, and a ZDOTDIR that moves where Zsh reads from.
    let zdotdir = home.path().join("dotfiles/zsh");
    std::fs::create_dir_all(&zdotdir).expect("creates ZDOTDIR");
    std::fs::write(zdotdir.join(".zshrc"), "export EDITOR=vim\n").expect("writes");
    std::fs::write(home.path().join(".bashrc"), "alias ll='ls -la'\n").expect("writes");
    std::fs::write(
        home.path().join(".bash_profile"),
        "export PATH=$PATH:/opt\n",
    )
    .expect("writes");
    let layout = HomeLayout {
        home: home.path().to_path_buf(),
        zdotdir: Some(zdotdir.clone()),
        xdg_config_home: None,
        powershell: None,
    };

    for package in set.packages() {
        for target in layout.targets(package.kind()) {
            let body = startup::entry(
                &target,
                &package.startup_entry(),
                package.kind() == ShellKind::Zsh,
            )
            .expect("the path is text");
            assert_eq!(
                startup::install(&target.path, &body, &target.placement, &record)
                    .expect("installs"),
                Change::Added
            );
        }
    }

    // Zsh's entry is in the file the shell actually reads.
    let zshrc = std::fs::read_to_string(zdotdir.join(".zshrc")).expect("reads");
    assert!(
        zshrc.starts_with("export EDITOR=vim\n"),
        "the user's own line is kept"
    );
    assert!(zshrc.contains(startup::MARKER_BEGIN));
    assert!(
        !home.path().join(".zshrc").exists(),
        "nothing is written to a file this shell does not read"
    );
    // Bash gets .bashrc and the login file that does not source it, and neither is replaced.
    let bashrc = std::fs::read_to_string(home.path().join(".bashrc")).expect("reads");
    assert!(bashrc.starts_with("alias ll='ls -la'\n"));
    let profile = std::fs::read_to_string(home.path().join(".bash_profile")).expect("reads");
    assert!(profile.starts_with("export PATH=$PATH:/opt\n"));
    // Nothing anywhere points a shell somewhere else.
    for text in [&zshrc, &bashrc, &profile] {
        for forbidden in ["ZDOTDIR=", "--rcfile", "--norc", "--noprofile"] {
            assert!(
                !text.contains(forbidden),
                "{forbidden} appears in a startup file"
            );
        }
    }
    // The bootstrap values are what activation depends on: the entry does nothing without them.
    assert!(zshrc.contains("KR_SHELL_BRIDGE"));

    // Removal deletes the marked entry and leaves everything else exactly as it was.
    for package in set.packages() {
        for target in layout.targets(package.kind()) {
            assert_eq!(
                startup::remove(&target.path, &record, package.kind()).expect("removes"),
                Change::Removed
            );
        }
    }
    assert_eq!(
        std::fs::read_to_string(zdotdir.join(".zshrc")).expect("reads"),
        "export EDITOR=vim\n"
    );
    assert_eq!(
        std::fs::read_to_string(home.path().join(".bashrc")).expect("reads"),
        "alias ll='ls -la'\n"
    );
    assert_eq!(
        std::fs::read_to_string(home.path().join(".bash_profile")).expect("reads"),
        "export PATH=$PATH:/opt\n"
    );
}

/// KR-REQ-07.41: the documented bypass for a known auto-wrapper, inside KalaReach shells only.
#[test]
fn a_known_auto_wrapper_gets_its_documented_session_local_bypass() {
    let target = kr_shell_integration::host::startup::StartupTarget {
        kind: ShellKind::Zsh,
        path: std::path::PathBuf::from("/home/someone/.zshrc"),
        reason: "a test",
        shared: false,
        placement: startup::Placement::End,
    };
    let with = startup::entry(&target, Path::new("/opt/kr/entry"), true).expect("the path is text");
    assert!(with.contains(startup::NSH_BYPASS_VARIABLE));
    assert!(
        with.contains("KR_SHELL_BRIDGE"),
        "the bypass is set only where the worker exported the bridge, which is a KR shell"
    );
    let without =
        startup::entry(&target, Path::new("/opt/kr/entry"), false).expect("the path is text");
    assert!(!without.contains(startup::NSH_BYPASS_VARIABLE));
    // And nothing else of that tool's configuration is touched: the entry names one variable.
    assert_eq!(with.matches("NSH_").count(), 1);
}

// --------------------------------------------------------------------------------------------
// KR-REQ-07.31, KR-REQ-07.43, KR-REQ-01.21: the terminal a presented session opens in.
// --------------------------------------------------------------------------------------------

/// KR-REQ-07.31, KR-REQ-07.43.
#[test]
fn the_terminal_is_chosen_in_order_and_a_host_with_none_says_so_once() {
    let available = vec![
        TerminalApplication {
            id: "iterm2".to_owned(),
            name: "iTerm2".to_owned(),
            detail: "/Applications/iTerm.app".to_owned(),
        },
        TerminalApplication {
            id: "apple-terminal".to_owned(),
            name: "Terminal".to_owned(),
            detail: "/System/Applications/Utilities/Terminal.app".to_owned(),
        },
    ];
    assert_eq!(
        terminal::select(Some("apple-terminal"), Some("iterm2"), &available)
            .expect("chosen")
            .source,
        Source::Profile
    );
    assert_eq!(
        terminal::select(None, Some("apple-terminal"), &available)
            .expect("chosen")
            .source,
        Source::Preference
    );
    assert_eq!(
        terminal::select(None, None, &available)
            .expect("chosen")
            .source,
        Source::Detected
    );
    let unavailable = terminal::select(None, None, &[]).expect_err("refused");
    assert_eq!(unavailable, TerminalUnavailable::NoneAvailable);
    assert_eq!(unavailable.code(), ErrorCode::TerminalUnavailable);
    // The presentation failure is separate from the session: it carries its own code, and nothing
    // here creates or names a second session.
    assert_eq!(
        unavailable.to_protocol_error().code,
        ErrorCode::TerminalUnavailable
    );
}

/// One request a presenter was asked to open: the application named, and the command.
type PresentationRequest = (Option<String>, Vec<String>);

/// A presenter that opens nothing and records what it was asked to open.
#[derive(Debug, Clone, Default)]
struct RefusingTerminal {
    asked: Arc<std::sync::Mutex<Vec<PresentationRequest>>>,
}

impl kr_controller::supervision::TerminalPresenter for RefusingTerminal {
    fn present(
        &self,
        requested: Option<&str>,
        command: &[String],
    ) -> std::result::Result<terminal::Selection, TerminalUnavailable> {
        self.asked
            .lock()
            .expect("the record is not poisoned")
            .push((requested.map(str::to_owned), command.to_vec()));
        Err(TerminalUnavailable::NoneAvailable)
    }

    fn describe(&self) -> String {
        "a presenter that opens nothing".to_owned()
    }
}

/// KR-REQ-07.43, KR-REQ-07.31, KR-REQ-01.21: a terminal that cannot be opened is reported against
/// the session that was created, and nothing creates a second one. The same create asked again, as
/// by a caller that lost the answer, is answered from what the first came to: the same session
/// and the same `TERMINAL_UNAVAILABLE`, with no second window asked for and no second session.
/// KR-REQ-07.11: the failed presentation is attempted once and never retries the execution.
/// KR-REQ-07.02: a create presented in a terminal asks for one terminal window running
/// `kr attach` on the new session.
/// KR-REQ-07.50: the terminal is asked to run an argument vector in which the session's identity is
/// an argument of its own, never text assembled into a command line.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a managed shell here is a zsh, bash or fish package placed from /bin/cat, and the root shell is /bin/sh, which this platform has not got"
)]
async fn a_terminal_that_cannot_be_opened_leaves_one_live_session_and_a_presentation_error() {
    let worker_build = worker_beside_this_test();
    // This test's daemon starts a real worker through the platform's own supervisor, so the tree
    // ends whatever it started, and removes its job, however the test ends.
    let temp = teardown::Tree::create();
    // On the internal disk, and never the copy in the workspace: a worker a service manager starts
    // is its own privacy identity, and one that opened a path on the external volume would stop
    // for a dialog. Started once here, where nothing is timed, so the operating system's check of
    // a new executable is not paid inside the create's rendezvous.
    let worker = temp.root().join("kr-worker");
    kr_ipc::testing::place_and_start_once(&worker_build, &worker, &["--version"]);
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    let secrets = environment.secrets_dir();
    let presenter = RefusingTerminal::default();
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
        supervisor: temp.supervisor(kr_controller::supervision::detect(&environment, &worker)),
        worker_program: worker,
        build_id: build(),
        release: "0".to_owned(),
        shell_packages: None,
        terminal: Box::new(presenter.clone()),
    })
    .await
    .expect("the daemon starts");
    // Its sessions run a login shell: they are given a home inside the tree, not the person's.
    controller.set_host_environment(StartedEnvironment::within(temp.root()).host_variables());
    let endpoint = environment.controller_endpoint().expect("an endpoint");
    let listener = Listener::bind(&endpoint).expect("binds the endpoint");
    let serving = tokio::spawn(Arc::clone(&controller).serve_clients(listener));
    let rendezvous = Listener::bind(&environment.rendezvous_endpoint().expect("an endpoint"))
        .expect("binds the rendezvous");
    let rendezvous_serving = tokio::spawn(Arc::clone(&controller).serve_rendezvous(rendezvous));
    let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");

    let mut request = create(environment_id, ShellMode::NativeCompat, Some("/bin/sh"));
    // A create that is shown takes its creator's snapshot and nothing of the daemon's, so the
    // snapshot gives the shell the home of the tree; an invisible create carries none.
    request.presentation = Presentation::Terminal;
    request.environment_snapshot = StartedEnvironment::within(temp.root()).snapshot_home();
    request.cwd = Nullable::some(temp.root().display().to_string());
    let mutation = client
        .compose(
            Method::SessionCreate,
            ActionId::new(kr_ipc::new_uuid()),
            target(environment_id),
            &request,
        )
        .await
        .expect("composes the request");
    let created: kr_protocol::session::SessionCreateResult = client
        .repeat(&mutation)
        .await
        .expect("reaches the daemon")
        .expect("the session is created whether or not a window opened")
        .to_typed()
        .expect("decodes");
    assert!(!created.deduplicated, "the first ask makes the session");

    let refusal = created
        .presentation_error
        .0
        .expect("a terminal that did not open is reported");
    assert_eq!(refusal.code, ErrorCode::TerminalUnavailable);
    assert_eq!(
        created.session.state,
        kr_protocol::session::SessionState::Live,
        "the session is available: only the window is missing"
    );
    assert!(
        created.endpoint.0.is_some(),
        "and it can be attached to without another call"
    );

    // Exactly one, and the window it would have opened names the session's own identifier and its
    // environment rather than a display number.
    let asked: Vec<PresentationRequest> = presenter
        .asked
        .lock()
        .expect("the record is not poisoned")
        .clone();
    assert_eq!(asked.len(), 1, "a presentation is attempted once");
    let (requested, command) = &asked[0];
    assert_eq!(requested.as_deref(), None);
    assert!(command.contains(&"attach".to_owned()));
    assert!(command.contains(&created.session.session_id.to_string()));
    assert!(command.contains(&environment_id.to_string()));
    assert!(
        !command.contains(&created.session.display_number.to_string()),
        "a window opened on a display number would attach to whichever environment resolved it"
    );

    // The create is asked again. It is the same action, so the daemon answers from what the first
    // came to: it names the same session and says again that no window opened, and the presenter
    // is not asked a second time.
    let again: kr_protocol::session::SessionCreateResult = client
        .repeat(&mutation)
        .await
        .expect("reaches the daemon")
        .expect("the repeat is answered")
        .to_typed()
        .expect("decodes");
    assert!(again.deduplicated, "the repeat is marked as one");
    assert_eq!(
        again.session.session_id, created.session.session_id,
        "and it is the same session"
    );
    assert_eq!(
        again.presentation_error.0.map(|error| error.code),
        Some(ErrorCode::TerminalUnavailable),
        "which still says no window opened"
    );
    assert_eq!(
        presenter
            .asked
            .lock()
            .expect("the record is not poisoned")
            .len(),
        1,
        "a retry asks for no second window"
    );

    let listed: kr_protocol::session::SessionListResult = client
        .request(
            Method::SessionList,
            &kr_protocol::session::SessionListParams {
                environment_id: Nullable::some(environment_id),
                include_closed: false,
            },
        )
        .await
        .expect("reaches the daemon")
        .expect("lists")
        .to_typed()
        .expect("decodes");
    assert_eq!(
        listed.sessions.len(),
        1,
        "neither a failed presentation nor a retry of the create produces a duplicate session"
    );

    let _: kr_protocol::session::SessionCloseResult = client
        .mutate(
            Method::SessionClose,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget {
                environment_id,
                session_id: Nullable::some(created.session.session_id),
                session_epoch: Nullable::some(created.session.session_epoch),
                application_instance_id: Nullable::null(),
                agent_binding_revision: Nullable::null(),
            },
            &kr_protocol::session::SessionCloseParams {
                session_id: created.session.session_id,
            },
        )
        .await
        .expect("reaches the daemon")
        .expect("closes")
        .to_typed()
        .expect("decodes");
    serving.abort();
    rendezvous_serving.abort();
}

// --------------------------------------------------------------------------------------------
// The environment a session's shell is started with.
// --------------------------------------------------------------------------------------------

/// A daemon that starts real workers, on a tree of its own, and the environment it runs in.
///
/// The environment is the case's own, on purpose: the cases are about which variables reach a
/// session's shell, and one gives the daemon the account's home by leaving its own out. The
/// sessions run a placed script that reports its environment and then a shell that is not a login
/// shell, so no startup file is read whichever home a case gives.
#[cfg(unix)]
struct Daemon {
    controller: Option<Arc<Controller>>,
    endpoint: kr_ipc::paths::Endpoint,
    environment_id: EnvironmentId,
    serving: Vec<tokio::task::JoinHandle<kr_controller::Result<()>>>,
    worker: std::path::PathBuf,
    /// The environment the daemon runs in, which a daemon started again on the tree runs in too.
    host_environment: Vec<(String, String)>,
    /// Where the daemon looks for qualified shell packages, when the case has installed some.
    shell_packages: Option<std::path::PathBuf>,
    // Declared last: the directory is removed after every field above has let go of its files.
    tree: teardown::Tree,
}

/// A session a [`Daemon`] started and left running, and what its shell reports of its environment.
#[cfg(unix)]
struct Started {
    environment: std::collections::BTreeMap<String, String>,
    created: kr_protocol::session::SessionCreateResult,
}

#[cfg(unix)]
impl Daemon {
    /// Starts a daemon whose own process environment is `environment`, as a daemon started by a
    /// person from a terminal, or by a service manager, has one.
    async fn start(environment: &[(&str, String)]) -> Self {
        Self::start_with_additions(environment, &[]).await
    }

    /// As [`Self::start`], with `additions` in the host's configuration document: the variables its
    /// owner has written down for the sessions started with the host's environment.
    async fn start_with_additions(
        environment: &[(&str, String)],
        additions: &[(&str, &str)],
    ) -> Self {
        Self::start_in(environment, additions, None).await
    }

    /// As [`Self::start`], with the qualified shell packages the daemon is configured with under
    /// `packages`, which a managed create resolves against.
    async fn start_with_packages(environment: &[(&str, String)], packages: &Path) -> Self {
        Self::start_in(environment, &[], Some(packages.to_path_buf())).await
    }

    async fn start_in(
        environment: &[(&str, String)],
        additions: &[(&str, &str)],
        shell_packages: Option<std::path::PathBuf>,
    ) -> Self {
        let worker_build = worker_beside_this_test();
        let tree = teardown::Tree::create();
        let worker = tree.root().join("kr-worker");
        kr_ipc::testing::place_and_start_once(&worker_build, &worker, &["--version"]);
        let paths = tree.environment();
        if !additions.is_empty() {
            let mut document = kr_protocol::hostinfo::configuration::ConfigurationDocument::empty();
            document.preferences.environment_additions = Nullable::some(
                additions
                    .iter()
                    .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                    .collect(),
            );
            kr_ipc::paths::write_owner_only_file(
                &kr_worker::config::document_path(&paths),
                kr_protocol::hostinfo::configuration::contents(&document).as_bytes(),
            )
            .expect("the host's configuration document");
        }
        let mut daemon = Self {
            endpoint: paths.controller_endpoint().expect("an endpoint"),
            environment_id: tree.environment_id(),
            tree,
            controller: None,
            serving: Vec::new(),
            worker,
            shell_packages,
            host_environment: environment
                .iter()
                .map(|(name, value)| ((*name).to_owned(), value.clone()))
                .collect(),
        };
        daemon.run().await;
        daemon
    }

    /// Starts the daemon on the tree, serving its clients and its workers' rendezvous.
    async fn run(&mut self) {
        let paths = self.tree.environment();
        let environment_id = self.environment_id;
        let secrets = paths.secrets_dir();
        let controller = Controller::start(ControllerSetup {
            paths: paths.clone(),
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
            supervisor: self.tree.supervisor(kr_controller::supervision::detect(
                &self.tree.environment(),
                &self.worker,
            )),
            worker_program: self.worker.clone(),
            build_id: build(),
            release: "0".to_owned(),
            shell_packages: self.shell_packages.clone(),
            terminal: Box::new(RefusingTerminal::default()),
        })
        .await
        .expect("the daemon starts");
        // The environment this daemon runs in is the one it is given, and not this test's own:
        // the tests of one binary share a process, and none of them may change its environment.
        controller.set_host_environment(self.host_environment.iter().cloned());
        let listener = Listener::bind(&self.endpoint).expect("binds the endpoint");
        let rendezvous = Listener::bind(&paths.rendezvous_endpoint().expect("an endpoint"))
            .expect("binds the rendezvous");
        self.serving.push(tokio::spawn(
            Arc::clone(&controller).serve_clients(listener),
        ));
        self.serving.push(tokio::spawn(
            Arc::clone(&controller).serve_rendezvous(rendezvous),
        ));
        self.controller = Some(controller);
    }

    /// Stops the daemon and starts another on the same tree, the way a restart of the host does:
    /// every durable record stays, nothing held in memory does, and the workers go on running.
    async fn restart(&mut self) {
        for serving in self.serving.drain(..) {
            serving.abort();
            let _ = serving.await;
        }
        let controller = self.controller.take().expect("a daemon");
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while Arc::strong_count(&controller) > 1 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the stopped daemon is still held in {} places",
                Arc::strong_count(&controller) - 1
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        drop(controller);
        self.run().await;
    }

    /// Creates a session through a client that declares itself `kind`, and returns the
    /// environment its shell reports for itself, or what the daemon answered instead.
    ///
    /// The shell is a small script in `scratch` that writes `env` to a file and then becomes an
    /// ordinary interactive shell: so what comes back is exactly what the shell was started with,
    /// whether or not that includes a home to read a startup file from.
    async fn session_environment(
        &self,
        kind: LocalClientKind,
        presentation: Presentation,
        snapshot: Vec<EnvironmentVariable>,
        scratch: &Path,
    ) -> Result<std::collections::BTreeMap<String, String>, kr_protocol::error::ProtocolError> {
        let started = self
            .start_session(kind, presentation, snapshot, scratch, true)
            .await?;
        let environment = started.environment.clone();
        self.close_session(started).await;
        Ok(environment)
    }

    /// As [`Self::session_environment`], and the session is left running. `named_directory` is
    /// whether the request names `scratch` as the directory the shell starts in.
    async fn start_session(
        &self,
        kind: LocalClientKind,
        presentation: Presentation,
        snapshot: Vec<EnvironmentVariable>,
        scratch: &Path,
        named_directory: bool,
    ) -> Result<Started, kr_protocol::error::ProtocolError> {
        let report = scratch.join("env-report.txt");
        let pending = scratch.join("env-report.partial");
        let _ = std::fs::remove_file(&report);
        let script = scratch.join("report-then-shell.sh");
        kr_ipc::testing::place_script(
            &script,
            format!(
                "#!/bin/sh\n/usr/bin/env > '{}'\n/bin/mv '{}' '{}'\nexec /bin/sh -i\n",
                pending.display(),
                pending.display(),
                report.display()
            ),
        );
        let mut client = LocalClient::connect(&self.endpoint, kind, build())
            .await
            .expect("connects");
        let mut request = create(
            self.environment_id,
            ShellMode::NativeCompat,
            Some(&script.display().to_string()),
        );
        request.presentation = presentation;
        request.cwd = if named_directory {
            Nullable::some(scratch.display().to_string())
        } else {
            Nullable::null()
        };
        request.environment_snapshot = snapshot;
        request.launch_profile.startup = kr_protocol::session::ShellStartup::Interactive;
        let answered = client
            .mutate(
                Method::SessionCreate,
                ActionId::new(kr_ipc::new_uuid()),
                target(self.environment_id),
                &request,
            )
            .await
            .expect("reaches the daemon");
        let created: kr_protocol::session::SessionCreateResult =
            answered?.to_typed().expect("decodes");
        // Until the shell has written what it was started with: a condition, and not a delay.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let text = loop {
            if let Ok(text) = std::fs::read_to_string(&report) {
                break text;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the shell wrote no environment: it did not start"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        };
        Ok(Started {
            environment: text
                .lines()
                .filter_map(|line| line.split_once('='))
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .collect(),
            created,
        })
    }

    /// Closes a session this daemon, or the one it replaced, started.
    async fn close_session(&self, started: Started) {
        let _: kr_protocol::session::SessionCloseResult = self
            .client()
            .await
            .mutate(
                Method::SessionClose,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget {
                    environment_id: self.environment_id,
                    session_id: Nullable::some(started.created.session.session_id),
                    session_epoch: Nullable::some(started.created.session.session_epoch),
                    application_instance_id: Nullable::null(),
                    agent_binding_revision: Nullable::null(),
                },
                &kr_protocol::session::SessionCloseParams {
                    session_id: started.created.session.session_id,
                },
            )
            .await
            .expect("reaches the daemon")
            .expect("closes")
            .to_typed()
            .expect("decodes");
    }

    /// Where the environment of each session this daemon lists came from, as the list says it.
    async fn listed_sources(
        &self,
    ) -> Vec<(
        kr_protocol::session::DisplayNumber,
        Option<kr_protocol::session::SessionEnvironmentSources>,
    )> {
        self.listed()
            .await
            .sessions
            .into_iter()
            .map(|session| (session.display_number, session.environment_sources))
            .collect()
    }

    /// The live sessions this daemon lists.
    async fn listed(&self) -> kr_protocol::session::SessionListResult {
        self.client()
            .await
            .request(
                Method::SessionList,
                &kr_protocol::session::SessionListParams {
                    environment_id: Nullable::some(self.environment_id),
                    include_closed: false,
                },
            )
            .await
            .expect("reaches the daemon")
            .expect("lists")
            .to_typed()
            .expect("decodes")
    }

    async fn client(&self) -> LocalClient {
        LocalClient::connect(&self.endpoint, LocalClientKind::Cli, build())
            .await
            .expect("connects")
    }

    fn stop(mut self) {
        for task in &self.serving {
            task.abort();
        }
        drop(self.controller.take());
        drop(self.tree);
    }
}

/// A home with nothing in it but what a test writes, on the internal disk with the rest of the
/// tree.
#[cfg(unix)]
fn a_home(daemon: &Daemon, name: &str) -> std::path::PathBuf {
    let home = daemon.tree.root().join(name);
    std::fs::create_dir_all(&home).expect("a home");
    home
}

#[cfg(unix)]
fn variable(name: &str, value: &str) -> EnvironmentVariable {
    EnvironmentVariable {
        name: name.to_owned(),
        value: value.to_owned(),
    }
}

/// KR-REQ-07.25, KR-REQ-07.26: a session an app creates is started with the environment of the
/// execution context the host runs in, and not with nothing: its shell has the person's `PATH`,
/// `HOME` and locale, and none of what a daemon started from a terminal happens to hold besides
/// (a credential, an agent socket, the terminal's own identity).
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_an_app_creates_gets_the_hosts_environment_and_none_of_the_daemons_secrets() {
    let scratch = tempfile::tempdir().expect("a directory");
    let home = scratch.path().to_path_buf();
    let daemon = Daemon::start(&[
        ("PATH", "/opt/kr-test-host/bin:/usr/bin:/bin".to_owned()),
        ("HOME", home.display().to_string()),
        ("LANG", "en_ZA.UTF-8".to_owned()),
        ("TZ", "Africa/Johannesburg".to_owned()),
        ("OPENAI_API_KEY", "sk-planted-credential".to_owned()),
        ("SSH_AUTH_SOCK", "/tmp/planted-agent.sock".to_owned()),
        ("ITERM_SESSION_ID", "w0t0p0:PLANTED".to_owned()),
    ])
    .await;

    let environment = daemon
        .session_environment(
            LocalClientKind::App,
            Presentation::Invisible,
            Vec::new(),
            &home,
        )
        .await
        .expect("an app's create is served");
    assert_eq!(
        environment.get("PATH").map(String::as_str),
        Some("/opt/kr-test-host/bin:/usr/bin:/bin")
    );
    assert_eq!(
        environment.get("HOME").map(String::as_str),
        Some(home.display().to_string().as_str())
    );
    assert_eq!(
        environment.get("LANG").map(String::as_str),
        Some("en_ZA.UTF-8")
    );
    assert_eq!(
        environment.get("TZ").map(String::as_str),
        Some("Africa/Johannesburg")
    );
    assert_eq!(
        environment.get("TERM").map(String::as_str),
        Some("xterm-256color")
    );
    for name in ["OPENAI_API_KEY", "SSH_AUTH_SOCK", "ITERM_SESSION_ID"] {
        assert!(
            !environment.contains_key(name),
            "{name} is the daemon's and not the session's: {environment:?}"
        );
    }
    assert!(
        !environment.values().any(|value| value.contains("planted")),
        "nothing the daemon held outside the allowlist reached the shell: {environment:?}"
    );

    // What the app declares decides it, and not what the session is shown as: a session an app
    // creates for a terminal is started with the host's environment too, where the command line's
    // would be started with its own.
    let visible = daemon
        .session_environment(
            LocalClientKind::App,
            Presentation::Terminal,
            Vec::new(),
            &home,
        )
        .await
        .expect("an app's visible create is served");
    assert_eq!(
        visible.get("PATH").map(String::as_str),
        Some("/opt/kr-test-host/bin:/usr/bin:/bin")
    );
    assert_eq!(
        visible.get("HOME").map(String::as_str),
        Some(home.display().to_string().as_str())
    );
    let refused_visible = daemon
        .session_environment(
            LocalClientKind::App,
            Presentation::Terminal,
            vec![variable("PATH", "/an/apps/own")],
            &home,
        )
        .await
        .expect_err("a snapshot from an app is refused whatever the session is shown as");
    assert_eq!(refused_visible.code, ErrorCode::InvalidArgument);

    // An app is told when it sends the variables of an environment of its own: it has none to
    // send, and the host does not read a snapshot as one.
    let refused = daemon
        .session_environment(
            LocalClientKind::App,
            Presentation::Invisible,
            vec![variable("PATH", "/an/apps/own")],
            &home,
        )
        .await
        .expect_err("a snapshot from an app is refused");
    assert_eq!(refused.code, ErrorCode::InvalidArgument, "{refused:?}");
    assert!(!refused.message.contains("/an/apps/own"), "{refused:?}");
    daemon.stop();
}

/// KR-REQ-07.25: a session the host starts with its own environment has an absolute `HOME`
/// whatever login the daemon was started from: a daemon that was given a `HOME` that is not an
/// absolute path, or none, gives its sessions the account's own home, as a bridge's helper does for
/// the sessions it creates, and a root where the system has no home for the account.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_the_host_starts_has_an_absolute_home_whatever_login_the_daemon_has() {
    let scratch = tempfile::tempdir().expect("a directory");
    let directory = scratch.path().to_path_buf();
    // What the system records as this account's home, so a daemon that gave its sessions the root
    // where the account has a home is seen to. The lookup itself is checked in `kr-ipc`.
    let account_home = kr_ipc::paths::passwd_entry()
        .and_then(|entry| entry.home)
        .filter(|home| home.starts_with('/'))
        .unwrap_or_else(|| "/".to_owned());
    for (login, given) in [
        ("a relative HOME", Some("relative/home")),
        ("no HOME", None),
    ] {
        let mut host = vec![("PATH", "/usr/bin:/bin".to_owned())];
        host.extend(given.map(|home| ("HOME", home.to_owned())));
        let daemon = Daemon::start(&host).await;
        let environment = daemon
            .session_environment(
                LocalClientKind::App,
                Presentation::Invisible,
                Vec::new(),
                &directory,
            )
            .await
            .expect("an app's create is served");
        let home = environment
            .get("HOME")
            .unwrap_or_else(|| panic!("{login}: the shell has no HOME: {environment:?}"));
        assert!(
            home.starts_with('/'),
            "{login}: the shell's HOME is not an absolute path: {home:?}"
        );
        assert_eq!(
            home, &account_home,
            "{login}: the shell's HOME is not the account's own"
        );
        daemon.stop();
    }
}

/// KR-REQ-07.25, KR-REQ-07.26: the variables the host's owner has written down are given to a
/// session started with the host's environment beside it, an addition wins over the host's own
/// value of the same name, and a session started with the command line's environment is given none
/// of them.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_owners_configured_additions_join_the_hosts_environment_and_only_there() {
    let scratch = tempfile::tempdir().expect("a directory");
    let home = scratch.path().to_path_buf();
    let daemon = Daemon::start_with_additions(
        &[
            ("PATH", "/opt/kr-test-host/bin:/usr/bin:/bin".to_owned()),
            ("HOME", home.display().to_string()),
            ("LANG", "en_ZA.UTF-8".to_owned()),
        ],
        &[
            ("EDITOR", "hx-from-the-configuration"),
            ("PATH", "/opt/kr-test-added/bin:/usr/bin:/bin"),
        ],
    )
    .await;

    let environment = daemon
        .session_environment(
            LocalClientKind::App,
            Presentation::Invisible,
            Vec::new(),
            &home,
        )
        .await
        .expect("an app's create is served");
    assert_eq!(
        environment.get("EDITOR").map(String::as_str),
        Some("hx-from-the-configuration")
    );
    assert_eq!(
        environment.get("PATH").map(String::as_str),
        Some("/opt/kr-test-added/bin:/usr/bin:/bin"),
        "an addition wins over the host's own value of the same name"
    );
    assert_eq!(
        environment.get("LANG").map(String::as_str),
        Some("en_ZA.UTF-8")
    );

    // The control: the command line's own session is its own environment, and the host's owner's
    // additions are not added to it.
    let own = daemon
        .session_environment(
            LocalClientKind::Cli,
            Presentation::Terminal,
            vec![variable("PATH", "/opt/kr-test-cli/bin")],
            &a_home(&daemon, "cli"),
        )
        .await
        .expect("a visible create from the command line is served");
    assert_eq!(
        own.get("PATH").map(String::as_str),
        Some("/opt/kr-test-cli/bin")
    );
    assert!(!own.contains_key("EDITOR"), "{own:?}");
    daemon.stop();
}

/// KR-REQ-07.25, KR-REQ-07.26: a session says where its `PATH`, its locale and its directory came
/// from, in closed words and none of what the person or the owner typed, and the list of sessions
/// carries them: the host's own, the owner's addition over it, the command line's, and the
/// root directory where a request names none.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_reports_where_its_path_its_locale_and_its_directory_came_from() {
    use kr_protocol::session::{
        EnvironmentSource, SessionEnvironmentSources, WorkingDirectorySource,
    };

    let scratch = tempfile::tempdir().expect("a directory");
    let home = scratch.path().to_path_buf();
    let daemon = Daemon::start_with_additions(
        &[
            ("PATH", "/opt/kr-test-host/bin:/usr/bin:/bin".to_owned()),
            ("HOME", home.display().to_string()),
            ("LANG", "en_ZA.UTF-8".to_owned()),
        ],
        &[
            ("EDITOR", "hx-planted-value"),
            ("PATH", "/opt/kr-test-added/bin:/usr/bin:/bin"),
        ],
    )
    .await;

    let app = daemon
        .start_session(
            LocalClientKind::App,
            Presentation::Invisible,
            Vec::new(),
            &home,
            true,
        )
        .await
        .expect("an app's create is served");
    let own = daemon
        .start_session(
            LocalClientKind::Cli,
            Presentation::Terminal,
            vec![
                variable("PATH", "/opt/kr-test-cli/bin"),
                variable("LANG", "en_GB.UTF-8"),
            ],
            &a_home(&daemon, "cli"),
            true,
        )
        .await
        .expect("a visible create from the command line is served");
    let unseen = daemon
        .start_session(
            LocalClientKind::Cli,
            Presentation::Invisible,
            Vec::new(),
            &a_home(&daemon, "unseen"),
            false,
        )
        .await
        .expect("an invisible create from the command line is served");

    let listed: std::collections::BTreeMap<_, _> =
        daemon.listed_sources().await.into_iter().collect();
    let sources_of = |started: &Started| {
        listed
            .get(&started.created.session.display_number)
            .copied()
            .expect("the session is listed")
    };
    assert_eq!(
        sources_of(&app),
        Some(SessionEnvironmentSources {
            path: EnvironmentSource::ConfiguredAddition,
            locale: EnvironmentSource::HostContext,
            cwd: WorkingDirectorySource::CreateRequest,
        }),
        "the owner's PATH is over the host's, and the host's LANG is the host's"
    );
    assert_eq!(
        sources_of(&own),
        Some(SessionEnvironmentSources {
            path: EnvironmentSource::CreatorSnapshot,
            locale: EnvironmentSource::CreatorSnapshot,
            cwd: WorkingDirectorySource::CreateRequest,
        }),
        "the command line's own environment is its own, and no addition is over it"
    );
    assert_eq!(
        sources_of(&unseen),
        Some(SessionEnvironmentSources {
            path: EnvironmentSource::ConfiguredAddition,
            locale: EnvironmentSource::HostContext,
            cwd: WorkingDirectorySource::WorkerDefault,
        }),
        "a session nobody sees takes the host's, and a request that names no directory starts \
         the shell in the root"
    );
    // The words are all there is: nothing the daemon, the command line or the owner held.
    let said = serde_json::to_string(&daemon.listed().await).expect("the list serialises");
    for private in ["planted", "kr-test", "EDITOR", "en_ZA", "en_GB"] {
        assert!(!said.contains(private), "{private} is in: {said}");
    }
    for started in [app, own, unseen] {
        daemon.close_session(started).await;
    }
    daemon.stop();
}

/// KR-REQ-07.25: the sources a session reports are its worker's, so a daemon started again on the
/// same tree, which never heard the worker's ready report, lists them as the first one did; a
/// variable nobody supplied is said to be unset, and a locale a configured variable decides is the
/// owner's.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_daemon_started_again_lists_the_sources_its_workers_hold() {
    use kr_protocol::session::{
        EnvironmentSource, SessionEnvironmentSources, WorkingDirectorySource,
    };

    let scratch = tempfile::tempdir().expect("a directory");
    let home = scratch.path().to_path_buf();
    // No `PATH` in this daemon's environment, an empty `LC_ALL` that decides nothing, and the
    // owner's `LC_CTYPE` that does.
    let mut daemon = Daemon::start_with_additions(
        &[
            ("HOME", home.display().to_string()),
            ("LANG", "en_ZA.UTF-8".to_owned()),
            ("LC_ALL", String::new()),
        ],
        &[("LC_CTYPE", "C.UTF-8")],
    )
    .await;
    let started = daemon
        .start_session(
            LocalClientKind::App,
            Presentation::Invisible,
            Vec::new(),
            &home,
            true,
        )
        .await
        .expect("an app's create is served");
    let expected = vec![(
        started.created.session.display_number,
        Some(SessionEnvironmentSources {
            path: EnvironmentSource::Unset,
            locale: EnvironmentSource::ConfiguredAddition,
            cwd: WorkingDirectorySource::CreateRequest,
        }),
    )];
    assert_eq!(daemon.listed_sources().await, expected);

    daemon.restart().await;
    assert_eq!(
        daemon.listed_sources().await,
        expected,
        "the daemon that started again lists what the worker holds"
    );
    daemon.close_session(started).await;
    daemon.stop();
}

/// KR-REQ-07.25: a session the command line creates for a terminal is started with that command
/// line's own environment, filtered: its `PATH` is the person's, the terminal's identity is
/// replaced by the host's own and a variable of the host's is never preloaded. The daemon's
/// environment is not part of it, and a snapshot that is empty is not read as a request for the
/// daemon's.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_visible_session_the_command_line_creates_keeps_its_own_environment_filtered() {
    let scratch = tempfile::tempdir().expect("a directory");
    let home = scratch.path().to_path_buf();
    let daemon = Daemon::start(&[
        ("PATH", "/opt/kr-test-host/bin:/usr/bin:/bin".to_owned()),
        ("HOME", "/nonexistent/the-daemons-home".to_owned()),
        ("LANG", "en_ZA.UTF-8".to_owned()),
    ])
    .await;

    let snapshot = vec![
        variable("PATH", "/opt/kr-test-cli/bin:/usr/bin:/bin"),
        variable("HOME", &home.display().to_string()),
        variable("LANG", "C.UTF-8"),
        variable("ITERM_SESSION_ID", "w0t0p0:FROM-THE-CLI"),
        variable("KR_SESSION", "preloaded"),
        variable("SSH_TTY", "/dev/ttys099"),
        variable("OPENAI_API_KEY", "sk-the-clis-own"),
    ];
    let environment = daemon
        .session_environment(
            LocalClientKind::Cli,
            Presentation::Terminal,
            snapshot,
            &home,
        )
        .await
        .expect("a visible create from the command line is served");
    assert_eq!(
        environment.get("PATH").map(String::as_str),
        Some("/opt/kr-test-cli/bin:/usr/bin:/bin"),
        "the command line's PATH, not the daemon's"
    );
    assert_eq!(environment.get("LANG").map(String::as_str), Some("C.UTF-8"));
    for name in ["ITERM_SESSION_ID", "SSH_TTY"] {
        assert!(
            !environment.contains_key(name),
            "{name} describes the command line's terminal, not this session's"
        );
    }
    assert_ne!(
        environment.get("KR_SESSION").map(String::as_str),
        Some("preloaded"),
        "a reserved variable comes from the worker and never from a snapshot"
    );
    // A credential the command line passes is the session's own, and is named nowhere.
    assert_eq!(
        environment.get("OPENAI_API_KEY").map(String::as_str),
        Some("sk-the-clis-own")
    );

    // The control for emptiness: a command line that sends nothing gets nothing of the daemon's.
    let empty = daemon
        .session_environment(
            LocalClientKind::Cli,
            Presentation::Terminal,
            Vec::new(),
            &a_home(&daemon, "empty"),
        )
        .await
        .expect("a visible create from the command line is served");
    for name in ["HOME", "LANG"] {
        assert!(
            !empty.contains_key(name),
            "{name} is the daemon's: a snapshot that is empty is not a request for it: {empty:?}"
        );
    }
    assert_ne!(
        empty.get("PATH").map(String::as_str),
        Some("/opt/kr-test-host/bin:/usr/bin:/bin")
    );
    daemon.stop();
}

/// KR-REQ-07.25, KR-REQ-07.26: what decides whose environment a session gets is where it is
/// created and what for, and never whether a snapshot is empty. A session that is invisible takes
/// the host's environment even from the command line, and the command line that sends a snapshot
/// with it is told so rather than ignored.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_invisible_session_takes_the_hosts_environment_even_from_the_command_line() {
    let scratch = tempfile::tempdir().expect("a directory");
    let home = scratch.path().to_path_buf();
    let daemon = Daemon::start(&[
        ("PATH", "/opt/kr-test-host/bin:/usr/bin:/bin".to_owned()),
        ("HOME", home.display().to_string()),
    ])
    .await;

    let environment = daemon
        .session_environment(
            LocalClientKind::Cli,
            Presentation::Invisible,
            Vec::new(),
            &home,
        )
        .await
        .expect("an invisible create from the command line is served");
    assert_eq!(
        environment.get("PATH").map(String::as_str),
        Some("/opt/kr-test-host/bin:/usr/bin:/bin")
    );
    let refused = daemon
        .session_environment(
            LocalClientKind::Cli,
            Presentation::Invisible,
            vec![variable("PATH", "/opt/kr-test-cli/bin")],
            &home,
        )
        .await
        .expect_err("a snapshot sent with an invisible create is refused");
    assert_eq!(refused.code, ErrorCode::InvalidArgument, "{refused:?}");
    assert!(!refused.message.contains("/opt/kr-test-cli"), "{refused:?}");
    daemon.stop();
}

/// A connection that declares itself a worker is no source of a create. (One that declares itself
/// the control daemon waits for a worker's challenge before it can send anything, so it is
/// refused by the rule alone: see the table of origins beside the create.)
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_connection_that_declares_itself_a_worker_is_no_source_of_a_create() {
    let scratch = tempfile::tempdir().expect("a directory");
    let home = scratch.path().to_path_buf();
    let daemon = Daemon::start(&[("HOME", home.display().to_string())]).await;
    let refused = daemon
        .session_environment(
            LocalClientKind::Worker,
            Presentation::Invisible,
            Vec::new(),
            &home,
        )
        .await
        .expect_err("no session is created for it");
    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    let listed: kr_protocol::session::SessionListResult =
        LocalClient::connect(&daemon.endpoint, LocalClientKind::Cli, build())
            .await
            .expect("connects")
            .request(
                Method::SessionList,
                &kr_protocol::session::SessionListParams {
                    environment_id: Nullable::some(daemon.environment_id),
                    include_closed: true,
                },
            )
            .await
            .expect("reaches the daemon")
            .expect("lists")
            .to_typed()
            .expect("decodes");
    assert!(
        listed.sessions.is_empty(),
        "nothing was created: {listed:?}"
    );
    daemon.stop();
}

/// Returns the worker binary beside this test's own.
///
/// # Panics
///
/// Panics, naming where the worker should be and how to build it, when the build has not produced
/// one. A test that returned early instead would report a pass for a session it never started. A
/// test run of the whole workspace builds the worker, because the worker's own tests launch it.
fn worker_beside_this_test() -> std::path::PathBuf {
    let mut directory = std::env::current_exe().expect("the test binary");
    directory.pop();
    if directory.file_name().is_some_and(|name| name == "deps") {
        directory.pop();
    }
    let worker = directory.join(if cfg!(windows) {
        "kr-worker.exe"
    } else {
        "kr-worker"
    });
    assert!(
        worker.is_file(),
        "this test starts a worker process and there is none at {}; build it with \
         `cargo build -p kr-worker`, or run the whole workspace's tests, which build it",
        worker.display()
    );
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    if let Some(why) = built_from_another_tree(&worker, &repository) {
        panic!(
            "{} was not built from this tree: {why}; build it again with `cargo build --locked -p \
             kr-worker`",
            worker.display()
        );
    }
    worker
}

/// Why `worker`, built into a target directory, is not one built from the checkout at `repository`
/// as it is now, or `None` when it is.
///
/// A build of a program by name (`cargo build -p ...`) writes beside it a file that lists each source
/// it was built from. A worker older than any of them was built before the tree changed, as one left
/// in a target directory by an earlier run is, and a worker whose list names the worker crate's
/// sources in another checkout was built there: a session started with either would run what this
/// tree does not. This is Cargo's own rule for a stale build, applied before a case relies on the
/// program.
///
/// What it does not judge: a worker with no such list, or with a list older than the program. A run
/// that builds the programs only to test writes no list of its own, so there is nothing to tell that
/// worker by and it is used as it is. That is every run of this target in CI, where a test build
/// makes the worker last, and any worker a test build makes in a local run, a mutant's among them.
/// What it does catch is a worker that `cargo build -p kr-worker` made and the tree then changed, or
/// one built from the sources of another checkout. A file that a crate includes from outside its
/// sources is named through `..` from inside them; it is read as the path it comes to, as the update
/// harness does.
fn built_from_another_tree(worker: &Path, repository: &Path) -> Option<String> {
    let listing = worker.with_extension("d");
    let text = match std::fs::read_to_string(&listing) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => return Some(format!("{} cannot be read: {error}", listing.display())),
    };
    let modified = |path: &Path| std::fs::metadata(path).and_then(|about| about.modified());
    let built = match modified(worker) {
        Ok(built) => built,
        Err(error) => return Some(format!("its time cannot be read: {error}")),
    };
    // Cargo writes the list after the program it describes, so the list of the same build is never
    // the older of the two.
    if modified(&listing).is_ok_and(|listed| listed < built) {
        return None;
    }
    // Makefile syntax: the program, a colon, then each source, a space escaped with a backslash.
    let Some((_, after)) = text.split_once(": ") else {
        return Some(format!("{} is not a dependency file", listing.display()));
    };
    let after = after.replace("\\\n", " ").replace("\\ ", "\u{0}");
    let own = Path::new("crates/kr-worker/src");
    let here = std::fs::canonicalize(repository.join(own)).unwrap_or(repository.join(own));
    let mut found = false;
    for source in after
        .split_whitespace()
        .map(|source| source.replace('\u{0}', " "))
    {
        let path = Path::new(&source);
        let changed = match modified(path) {
            Ok(changed) => changed,
            // A source that is listed and cannot be looked at is one the tree no longer has.
            Err(error) => return Some(format!("{source} cannot be looked at: {error}")),
        };
        // A file that a crate includes from outside its sources is named through `..` from inside
        // them; it is read as the path it comes to, and is one of the crate's sources only if that
        // is.
        let mut resolved = std::path::PathBuf::new();
        for component in path.components() {
            match component {
                std::path::Component::ParentDir => {
                    resolved.pop();
                }
                other => resolved.push(other),
            }
        }
        let named = resolved.to_string_lossy().replace('\\', "/");
        if named.contains("crates/kr-worker/src/") {
            let there = std::fs::canonicalize(&resolved).unwrap_or(resolved);
            if !there.starts_with(&here) {
                return Some(format!("it was built from the sources at {source}"));
            }
            found = true;
        }
        if changed > built {
            return Some(format!("{source} has changed since it was built"));
        }
    }
    (!found).then(|| {
        format!(
            "{} lists none of the sources of kr-worker",
            listing.display()
        )
    })
}

/// A worker is told apart by its build list: one built before a source it lists changed, or from
/// the worker's sources in another checkout, is not one built from this tree, and one with no list
/// or with a list older than itself is used as it is.
#[test]
fn a_worker_built_before_the_tree_changed_or_elsewhere_is_told_apart() {
    use std::time::{Duration, SystemTime};

    let directory = tempfile::tempdir().expect("a directory");
    let place = |path: &Path| {
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("a directory");
        std::fs::write(path, "x").expect("a file");
    };
    let dated = |path: &Path, time: SystemTime| {
        std::fs::File::options()
            .write(true)
            .open(path)
            .expect("opens the file")
            .set_modified(time)
            .expect("sets the time");
    };
    let repository = directory.path().join("repository");
    let source = repository.join("crates/kr-worker/src/main.rs");
    let elsewhere = directory.path().join("other/crates/kr-worker/src/main.rs");
    let unrelated = directory.path().join("repository/crates/kr-ipc/src/lib.rs");
    let included = repository.join("crates/kr-worker/src/broker/connectors.rs");
    let fixture = repository.join("fixtures/connector.json");
    let through =
        repository.join("crates/kr-worker/src/broker/../../../../fixtures/connector.json");
    let worker = directory.path().join("target/kr-worker");
    for path in [
        &source, &elsewhere, &unrelated, &included, &fixture, &worker,
    ] {
        place(path);
    }
    let listing = worker.with_extension("d");
    let list = |sources: &[&Path]| {
        let sources: Vec<String> = sources
            .iter()
            .map(|source| source.display().to_string().replace(' ', "\\ "))
            .collect();
        std::fs::write(
            &listing,
            format!("{}: {}\n", worker.display(), sources.join(" ")),
        )
        .expect("writes the list");
    };
    let now = SystemTime::now();
    let earlier = now - Duration::from_secs(3600);
    let later = now + Duration::from_secs(3600);
    for path in [&source, &elsewhere, &unrelated, &included, &fixture] {
        dated(path, earlier);
    }
    dated(&worker, now);

    assert_eq!(
        built_from_another_tree(&worker, &repository),
        None,
        "a worker with no list is used as it is"
    );

    list(&[&source, &unrelated]);
    dated(&listing, later);
    assert_eq!(
        built_from_another_tree(&worker, &repository),
        None,
        "sources as old as the build are this tree's"
    );

    // A file the worker's `testing` build includes from outside its sources is named through `..`
    // from inside them. It comes to a fixture of this tree, so it is not a source of another
    // checkout.
    list(&[&source, &included, &through]);
    dated(&listing, later);
    assert_eq!(
        built_from_another_tree(&worker, &repository),
        None,
        "a file included through `..` from the worker's sources is read as the path it comes to"
    );

    dated(&source, later);
    let why = built_from_another_tree(&worker, &repository).expect("a source changed since");
    assert!(why.contains("has changed since it was built"), "{why}");

    dated(&listing, earlier);
    assert_eq!(
        built_from_another_tree(&worker, &repository),
        None,
        "a list older than the program is the list of an earlier build"
    );

    list(&[&elsewhere]);
    dated(&listing, later);
    let why = built_from_another_tree(&worker, &repository).expect("another checkout");
    assert!(why.contains("it was built from the sources at"), "{why}");

    list(&[&unrelated]);
    dated(&listing, later);
    let why = built_from_another_tree(&worker, &repository).expect("no source of the worker");
    assert!(
        why.contains("lists none of the sources of kr-worker"),
        "{why}"
    );
}

// --------------------------------------------------------------------------------------------
// The built packages, when this run has them.
// --------------------------------------------------------------------------------------------

/// The module the PSReadLine package binds into the person's own editor, which is its reader
/// bridge.
const POWERSHELL_BRIDGE_MODULE: &str = "KalaReach.ShellBridge";

/// Says whether a package's record names the reader changes behind it, in the form its kind has
/// them.
///
/// Section 7 makes the reader bridge part of every qualified package, in one of two forms. The
/// Zsh, Bash and Fish packages rebuild their shell with a published reader patch, so a record of
/// theirs that names no patch names nothing the managed contract rests on. The PSReadLine package
/// rebuilds nothing and patches nothing: its bridge is a module of its own that binds into the
/// editor the person already has. Its record therefore names no patch, and names that module at
/// the editor ABI it was qualified against; what it was qualified against beyond that, the
/// PSReadLine range and the version it found, is the package's own record and the package suite
/// checks it.
fn reader_changes_recorded(package: &ShellPackage) -> Result<(), String> {
    let identity = package.identity();
    match identity.kind {
        ShellKind::Zsh | ShellKind::Bash | ShellKind::Fish => {
            if identity.patches.is_empty() {
                return Err(format!(
                    "the {} package rebuilds its shell with a reader patch and its record names \
                     none",
                    identity.kind.as_str()
                ));
            }
        }
        ShellKind::PowerShell => {
            if !identity.patches.is_empty() {
                return Err(format!(
                    "the PowerShell package patches nothing and its record names patches: {:?}",
                    identity.patches
                ));
            }
            if !identity.modules.iter().any(|module| {
                module.name == POWERSHELL_BRIDGE_MODULE && module.editor_abi == identity.editor_abi
            }) {
                return Err(format!(
                    "the PowerShell package's bridge is the {POWERSHELL_BRIDGE_MODULE} module at \
                     its editor ABI {}, and its record's module tree is {:?}",
                    identity.editor_abi, identity.modules
                ));
            }
        }
    }
    Ok(())
}

/// KR-REQ-07.16, KR-REQ-07.85: the packages a build produced.
///
/// It needs built packages, which only a run that built them has, so an ordinary run leaves it out.
/// A run that built them names their root in [`PACKAGE_ROOT_VARIABLE`] and runs it with
/// `--ignored`, as the build box's verification does after it builds this tree's packages; run
/// without that variable, it fails and says so.
#[test]
#[ignore = "needs the built shell packages that KR_SHELL_PACKAGES names; it runs with --ignored in a run that has built them, as the build box's verification does"]
fn the_built_packages_are_qualified_where_this_run_has_them() {
    // What this run was told to use, and nothing else: the machine's own installation is not this
    // suite's to depend on.
    let root = std::env::var_os(PACKAGE_ROOT_VARIABLE).unwrap_or_else(|| {
        panic!(
            "{PACKAGE_ROOT_VARIABLE} names no directory, so there are no built packages for this \
             check to read; build them and name their root in it"
        )
    });
    let set = PackageSet::discover(Path::new(&root)).expect("reads the built packages");
    assert!(
        !set.packages().is_empty(),
        "{PACKAGE_ROOT_VARIABLE} named {root:?} and it holds no package record"
    );
    for package in set.packages() {
        assert!(
            package.executable().is_file(),
            "{} names an executable that is not installed",
            package.directory.display()
        );
        let identity = package.identity();
        assert!(!identity.editor_abi.is_empty());
        assert!(!identity.integration_version.is_empty());
        reader_changes_recorded(package).unwrap_or_else(|reason| {
            panic!(
                "{}: a qualified package records the reader changes behind it: {reason}",
                package.directory.display()
            )
        });
    }
}

/// KR-REQ-07.85: a package's record names its reader changes in the form its kind has them.
///
/// A patched package whose record names no patch is refused. The PSReadLine package, which patches
/// nothing, is qualified with no patch and its bridge module at its editor ABI, and refused with a
/// patch, without that module, or with the module at another ABI.
#[test]
fn a_package_that_patches_nothing_is_qualified_only_as_the_psreadline_package() {
    use kr_shell_integration::contract::transport::{ModuleEntry, PatchRevision};

    let package = |kind: ShellKind,
                   editor_abi: &str,
                   patches: Vec<PatchRevision>,
                   modules: Vec<ModuleEntry>| ShellPackage {
        manifest: PackageManifest {
            identity: "identity-1".to_owned(),
            shell: PackageShell {
                kind,
                executable: std::path::PathBuf::from("bin/shell"),
                upstream_version: "1".to_owned(),
                editor_abi: editor_abi.to_owned(),
                integration_version: "1".to_owned(),
                patches,
                modules,
            },
            startup_entry: PackageStartupEntry {
                file: "startup/entry".to_owned(),
            },
            flags: kr_shell_integration::host::package::PackageFlags::section_seven(kind),
            launch: kr_shell_integration::host::package::PackageLaunch::default(),
        },
        directory: std::path::PathBuf::from("/nonexistent/package"),
    };
    let patch = || PatchRevision {
        name: "reader-mailbox".to_owned(),
        upstream_revision: "upstream-1".to_owned(),
        revision: "1".to_owned(),
    };
    let module = |name: &str, editor_abi: &str| ModuleEntry {
        name: name.to_owned(),
        search_path: "modules".to_owned(),
        editor_abi: editor_abi.to_owned(),
    };

    for kind in [ShellKind::Zsh, ShellKind::Bash, ShellKind::Fish] {
        assert_eq!(
            reader_changes_recorded(&package(kind, "reader-1", vec![patch()], Vec::new())),
            Ok(()),
            "a patched {kind:?} package that names its patch"
        );
        assert!(
            reader_changes_recorded(&package(kind, "reader-1", Vec::new(), Vec::new())).is_err(),
            "a patched {kind:?} package whose record names no patch"
        );
    }

    let bridge = || vec![module(POWERSHELL_BRIDGE_MODULE, "psreadline-2.4")];
    assert_eq!(
        reader_changes_recorded(&package(
            ShellKind::PowerShell,
            "psreadline-2.4",
            Vec::new(),
            bridge()
        )),
        Ok(()),
        "the PSReadLine package is qualified with no patch and its bridge module"
    );
    for (what, patches, modules) in [
        ("with a patch", vec![patch()], bridge()),
        ("without its bridge module", Vec::new(), Vec::new()),
        (
            "with another module only",
            Vec::new(),
            vec![module("PSReadLine", "psreadline-2.4")],
        ),
        (
            "with its bridge module at another editor ABI",
            Vec::new(),
            vec![module(POWERSHELL_BRIDGE_MODULE, "psreadline-2.3")],
        ),
    ] {
        assert!(
            reader_changes_recorded(&package(
                ShellKind::PowerShell,
                "psreadline-2.4",
                patches,
                modules
            ))
            .is_err(),
            "the PSReadLine package {what} is refused"
        );
    }
}

// --------------------------------------------------------------------------------------------
// Section 7 paragraph 4: a worker proves nothing for a session whose integration has never
// qualified, and the session is found again when it does.
// --------------------------------------------------------------------------------------------

/// A daemon that restarts mid-qualification finds the session again once the reader comes up.
///
/// The worker's endpoint is open before its integration is live, so a session still being created
/// is reachable. What it will not do is answer a daemon's proof: a worker that has never qualified
/// would otherwise be published as a live session before its reader existed. That refusal leaves
/// the claim unresolved, so the next request that goes looking for the session looks again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a managed shell here is a zsh, bash or fish package placed from /bin/cat, and the root shell is /bin/sh, which this platform has not got"
)]
async fn a_worker_that_has_not_qualified_proves_nothing_and_is_found_when_it_does() {
    use kr_controller::registry::{LaunchPhase, Registry};
    use kr_protocol::hello::PROTOCOL_VERSION;
    use kr_protocol::ids::{ActorId, SessionEpoch};
    use kr_protocol::scalars::Digest256;
    use kr_protocol::session::SessionState;
    use kr_shell_integration::contract::events::{BridgeEvent, EofGesture, HooksActivated};
    use kr_shell_integration::contract::fence::LeaseView;
    use kr_shell_integration::contract::transport::{HandshakeOutcome, WorkerExpectation};
    use kr_shell_integration::host::endpoint::HostEndpoint;
    use kr_shell_integration::host::scripted::{ReferenceShell, ScriptedBridge, qualified_hello};
    use kr_worker::fence::FenceDriver;
    use kr_worker::runtime::SessionRuntime;
    use kr_worker::service::{ServiceBinding, WorkerService};
    use kr_worker::session::{Session, SessionConfig};

    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
    let process = kr_ipc::identity::current_process_start_identity().expect("a process identity");

    // What a create that got as far as the claim leaves behind: a reservation this daemon will find
    // when it starts, naming a worker it has not adopted.
    let actor_id = ActorId::new("local:test").expect("a principal");
    let reservation = {
        let mut registry =
            Registry::open(environment.registry_database(), environment_id).expect("a registry");
        let admission = registry
            .reserve(
                &actor_id,
                kr_ipc::new_uuid(),
                Digest256::from_bytes([0x5c; 32]),
                b"an intent",
                kr_ipc::now_ms(),
            )
            .expect("reserves");
        let reservation_id = admission.reservation.reservation_id;
        registry
            .record_launch(reservation_id, &process)
            .expect("records the launcher");
        registry
            .set_phase(reservation_id, LaunchPhase::Spawned)
            .expect("spawned");
        admission.reservation
    };
    let session_id = reservation.session_id;
    // The endpoint the daemon will look for this worker on is the one its own reservation names.
    let display = reservation.display_number;

    // The worker: a managed session whose bridge has registered and whose hooks are not live yet.
    let identity = Arc::new(
        kr_ipc::verify::WorkerIdentity::generate(
            session_id,
            SessionEpoch::V1,
            boot.clone(),
            process.clone(),
            PROTOCOL_VERSION,
        )
        .expect("a session key"),
    );
    {
        let mut registry =
            Registry::open(environment.registry_database(), environment_id).expect("a registry");
        registry
            .claim_rendezvous(reservation.reservation_id, *identity.public_key())
            .expect("claims");
    }
    let host_endpoint = HostEndpoint::open_for_session(
        environment.runtime_root(),
        environment.runtime_dir(),
        session_id,
    )
    .expect("binds the bridge");
    let address = host_endpoint.address().clone();
    let secret = host_endpoint.secret().clone();
    let mut session = Session::open(SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id,
        display_number: display,
        shell: kr_worker::pty::ShellCommand {
            program: "/bin/cat".to_owned(),
            arguments: Vec::new(),
            cwd: "/".to_owned(),
            environment: Vec::new(),
            expected_start: None,
        },
        shell_mode: ShellMode::Managed,
        worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
        desktop: kr_protocol::identity::DesktopBinding::none(),
        dimensions: kr_protocol::session::Dimensions::new(80, 24),
        journal_path: Some(environment.journal_database(session_id)),
        spool_directory: Some(environment.session_spool(session_id)),
        worker_endpoint: None,
        send_queue_bytes: 8 * 1024 * 1024,
        resident_bytes: 1024 * 1024,
        time: kr_worker::action::time::TimeSources::system(),
        launch_profile: kr_protocol::session::LaunchProfile::default(),
    })
    .expect("opens the session");
    session.launch().expect("launches the shell");
    session.install_fence(FenceDriver::new(
        session_id,
        LeaseView::unheld(kr_protocol::ids::InputLeaseEpoch::new(0)),
        Arc::new(kr_transport::clock::SystemContinuousClock::new()),
    ));
    let runtime = Arc::new(
        SessionRuntime::start(session, Arc::new(kr_ipc::clock::SystemSharedClock))
            .expect("starts the runtime"),
    );
    let worker_endpoint = environment.worker_endpoint(display).expect("an endpoint");
    let worker_listener = Listener::bind(&worker_endpoint).expect("binds the worker endpoint");
    let bridge_task = tokio::spawn(
        kr_worker::fence::bridge::BridgeServer::new(
            Arc::clone(&runtime),
            host_endpoint,
            WorkerExpectation {
                session_id,
                root_process: process.clone(),
                supported_editor_abis: vec!["zle-5.9".to_owned()],
                supported_integration_versions: vec!["1".to_owned()],
                launched_package: None,
                already_registered: false,
                gesture: EofGesture::default(),
            },
        )
        .serve(),
    );
    let controller_identity = {
        let secrets = environment.secrets_dir();
        let store = open_store_in(&secrets).expect("a secret store");
        ControllerIdentity::open(store.store.as_ref(), environment_id, false).expect("an identity")
    };
    let service = Arc::new(
        WorkerService::new(
            Arc::clone(&runtime),
            identity,
            worker_endpoint.clone(),
            ServiceBinding {
                environment_id,
                boot_identity: boot,
                controller_public_key: *controller_identity.public_key(),
                controller_generation: kr_protocol::ids::ControllerGeneration::new(1),
                build_id: build(),
                journal_path: Some(environment.journal_database(session_id)),
            },
        )
        .expect("a service"),
    );
    let serving = tokio::spawn(Arc::clone(&service).serve(worker_listener));

    let hello = qualified_hello(
        &ReferenceShell::new(ShellKind::Zsh, "/bin/cat", "5.9", "zle-5.9"),
        session_id,
        &address,
        process,
        &secret,
    )
    .expect("a hello");
    let (mut bridge, outcome) = ScriptedBridge::connect(&address, &hello)
        .await
        .expect("connects");
    assert!(
        matches!(outcome, HandshakeOutcome::Accepted(_)),
        "{outcome:?}"
    );

    // The daemon starts on this environment and finds the claim. The worker has registered and has
    // not qualified, so it proves nothing and the claim stays where it was.
    let controller = Controller::start(ControllerSetup {
        paths: environment.clone(),
        environment_id,
        identity: Box::new({
            let secrets = environment.secrets_dir();
            move || {
                let store = open_store_in(&secrets).expect("a secret store");
                Ok(
                    ControllerIdentity::open(store.store.as_ref(), environment_id, false)
                        .expect("an identity"),
                )
            }
        }),
        secret_store: StoreSelection::File,
        boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
        supervisor: Box::new(NoWorkers),
        worker_program: std::path::PathBuf::from("/nonexistent/kr-worker"),
        build_id: build(),
        release: "0".to_owned(),
        shell_packages: None,
        terminal: Box::new(kr_controller::supervision::NoTerminal),
    })
    .await
    .expect("the daemon starts");
    let controller_client_endpoint = environment.controller_endpoint().expect("an endpoint");
    let clients = Listener::bind(&controller_client_endpoint).expect("binds the client endpoint");
    let controller_serving = tokio::spawn(Arc::clone(&controller).serve_clients(clients));
    let mut client =
        LocalClient::connect(&controller_client_endpoint, LocalClientKind::Cli, build())
            .await
            .expect("connects");
    let unknown = client
        .request(
            Method::SessionRead,
            &kr_protocol::session::SessionReadParams { session_id },
        )
        .await
        .expect("reaches the daemon")
        .expect_err("a session whose worker proves nothing is not published");
    assert_eq!(unknown.code, ErrorCode::UnknownSession, "{unknown}");

    // The user's startup files finish and the reader's hooks come up. The next read looks again.
    bridge
        .send_event(BridgeEvent::HooksActivated(HooksActivated {
            session_id,
            prompt_generation: kr_protocol::root::PromptGeneration::new(1),
            modules: Vec::new(),
        }))
        .await
        .expect("reports");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let found = loop {
        let answer = client
            .request(
                Method::SessionRead,
                &kr_protocol::session::SessionReadParams { session_id },
            )
            .await
            .expect("reaches the daemon");
        if let Ok(value) = answer {
            break value;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the qualified session was never found again"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    };
    let read: kr_protocol::session::SessionReadResult = found.to_typed().expect("decodes");
    assert_eq!(read.session.session_id, session_id);
    assert_eq!(read.session.state, SessionState::Live);

    // A list is the other way somebody finds a session, and it sees the same one.
    let listed: kr_protocol::session::SessionListResult = client
        .request(
            Method::SessionList,
            &kr_protocol::session::SessionListParams {
                environment_id: Nullable::some(environment_id),
                include_closed: false,
            },
        )
        .await
        .expect("reaches the daemon")
        .expect("lists")
        .to_typed()
        .expect("decodes");
    assert!(
        listed
            .sessions
            .iter()
            .any(|summary| summary.session_id == session_id),
        "the recovered session is in the list too"
    );

    runtime
        .close(kr_protocol::session::ClosureReason::CloseRequested)
        .1
        .release();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(30), runtime.wait_closed()).await;
    bridge_task.abort();
    serving.abort();
    controller_serving.abort();
}
