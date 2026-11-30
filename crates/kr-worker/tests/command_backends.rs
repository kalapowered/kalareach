//! The backend an integrated invocation is given before it runs.
//!
//! Each case establishes backends the way the session does when the root shell asks to resolve an
//! invocation, from a Claude Code connector installed in the catalogue store's layout. What is
//! checked here is what establishing creates, what it refuses before creating anything, and when a
//! backend no launch took is retired. The launch that presents itself to a backend is proved with
//! the real launcher in `kr-hook`'s own suite. On Windows a fixture plays the launcher in a few
//! cases, and those cases run the program it creates. The launcher and the application a case
//! stands in for are copies of a program the machine has: `sleep` on Unix and `cmd.exe` on
//! Windows.

use std::path::PathBuf;
use std::sync::Arc;

use kr_protocol::identity::ProcessStartIdentity;
use kr_protocol::ids::{EnvironmentId, SessionId};
use kr_protocol::root::{CwdRevision, PromptGeneration};
use kr_protocol::scalars::Uuid;
use kr_protocol::session::CommandIntegration;
use kr_worker::broker::Broker;
#[cfg(windows)]
use kr_worker::broker::catalogue::{Admissions, testing};
use kr_worker::broker::commands::{CommandBackends, CommandBackendsConfig, EstablishRequest};
use kr_worker::broker::connectors::{ConnectorRefusal, ConnectorSource, ConnectorSources, fixture};
use kr_worker::persistence::JournalHealth;

/// The launcher a Windows case plays over the real frames until the Windows launcher presents
/// itself to a backend, which needs a program of its own: this one, started again.
#[cfg(windows)]
#[path = "support/windows_launcher.rs"]
mod windows_launcher;

fn session() -> SessionId {
    SessionId::new(Uuid::from_bytes([1; 16]))
}

/// A short private directory, because a socket path has a small bound on every Unix.
fn private_directory(prefix: &str) -> PathBuf {
    let name: String = kr_ipc::new_uuid()
        .to_string()
        .chars()
        .filter(char::is_ascii_hexdigit)
        .take(8)
        .collect();
    let directory = std::env::temp_dir().join(format!("{prefix}{name}"));
    kr_ipc::paths::create_private_directory(&directory).expect("a private directory");
    directory
}

/// How long the runtime directory of one environment is on a Mac by default: the user's temporary
/// directory, which macOS names with 49 bytes including the separator that ends it, then
/// `kalareach`, a separator and the environment's eight-character prefix.
const A_MACS_DEFAULT_RUNTIME_DIRECTORY_BYTES: usize = 49 + "kalareach/".len() + 8;

/// A directory a case made, removed when the case ends.
struct Removed(PathBuf);

impl Drop for Removed {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A private directory as long as a Mac's default runtime directory, or longer where this machine's
/// temporary directory already is.
fn as_long_as_a_macs_default_runtime_directory() -> Removed {
    a_private_directory_of(A_MACS_DEFAULT_RUNTIME_DIRECTORY_BYTES)
}

/// A private directory whose path is `bytes` long, or longer where this machine's temporary
/// directory already is.
fn a_private_directory_of(bytes: usize) -> Removed {
    let unique: String = kr_ipc::new_uuid()
        .to_string()
        .chars()
        .filter(char::is_ascii_hexdigit)
        .take(8)
        .collect();
    let temporary = std::env::temp_dir();
    let short = bytes.saturating_sub(temporary.join(&unique).as_os_str().len());
    let directory = temporary.join(format!("{unique}{}", "k".repeat(short)));
    kr_ipc::paths::create_private_directory(&directory).expect("a private directory");
    Removed(directory)
}

/// The program a case's launcher and application are copies of: one every machine of the platform
/// has, which only the Windows cases that play the launcher run.
fn stand_in_program() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(std::env::var_os("SystemRoot").expect("a system directory"))
            .join("System32")
            .join("cmd.exe")
    } else {
        PathBuf::from("/bin/sleep")
    }
}

/// An executable's file name on this platform.
fn executable_name(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// Says that the endpoint a launch record names is gone.
///
/// A socket's file is removed as the backend is retired, so it is gone when `establish` returns. A
/// pipe is gone when the last handle to it closes, which is when the listener's task has been
/// dropped, and that task is dropped by the runtime and not by the caller that retired the backend,
/// so there it is waited for, within the liveness bound.
async fn endpoint_goes(endpoint: &str) {
    if cfg!(unix) {
        assert!(
            !endpoint_exists(endpoint),
            "the earlier line's endpoint is gone"
        );
        return;
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while endpoint_exists(endpoint) {
        assert!(
            std::time::Instant::now() < deadline,
            "the earlier line's endpoint is gone"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// Whether the endpoint a launch record names exists: a socket's path on Unix, and a pipe in the
/// system's list of them on Windows, which is read without connecting to any.
fn endpoint_exists(endpoint: &str) -> bool {
    match endpoint.strip_prefix(r"\\.\pipe\") {
        Some(name) => std::fs::read_dir(r"\\.\pipe\").is_ok_and(|mut pipes| {
            pipes.any(|pipe| pipe.is_ok_and(|pipe| pipe.file_name().to_string_lossy() == name))
        }),
        None => std::path::Path::new(endpoint).exists(),
    }
}

/// Everything one case needs: a store with the connector installed, a launcher and an executable
/// on the internal disk, and the session's backends.
struct Setup {
    directory: PathBuf,
    backends: CommandBackends,
    broker: Arc<Broker>,
    executable: PathBuf,
    runtime: PathBuf,
    /// The installed package, kept for a case that hands it over as the worker's admissions.
    #[cfg(windows)]
    source: ConnectorSource,
}

impl Setup {
    fn new() -> Self {
        Self::with(|config| config)
    }

    fn with(adjust: impl FnOnce(CommandBackendsConfig) -> CommandBackendsConfig) -> Self {
        Self::shaped(&fixture::Shape::claude_code(), &["bin", "claude"], adjust)
    }

    /// A store with a package of `shape` installed, and its executable at `executable` inside the
    /// case's own directory.
    fn shaped(
        shape: &fixture::Shape,
        executable: &[&str],
        adjust: impl FnOnce(CommandBackendsConfig) -> CommandBackendsConfig,
    ) -> Self {
        let (setup, refused) = Self::installing(shape, executable, adjust);
        assert!(
            refused.is_empty(),
            "the connector is installed: {refused:?}"
        );
        setup
    }

    /// The same, and the packages the store refused with what it said, asserting nothing: a case
    /// that expects the installation states its own expectation.
    fn installing(
        shape: &fixture::Shape,
        executable: &[&str],
        adjust: impl FnOnce(CommandBackendsConfig) -> CommandBackendsConfig,
    ) -> (Self, Vec<(ConnectorSource, ConnectorRefusal)>) {
        let directory = private_directory("kcb");
        let bin = directory.join("bin");
        std::fs::create_dir_all(&bin).expect("a bin directory");
        let launcher = bin.join(executable_name("kr-hook"));
        let executable = executable
            .iter()
            .fold(directory.clone(), |path, part| path.join(part));
        let executable = executable.with_file_name(executable_name(
            &executable
                .file_name()
                .expect("a file name")
                .to_string_lossy(),
        ));
        std::fs::create_dir_all(executable.parent().expect("a directory"))
            .expect("the executable's directory");
        std::fs::copy(stand_in_program(), &launcher).expect("a launcher stands in");
        std::fs::copy(stand_in_program(), &executable).expect("an executable stands in");
        let sources = Arc::new(ConnectorSources::new());
        let store = directory.join("store");
        std::fs::create_dir_all(&store).expect("a store");
        let source = fixture::package(&store, &launcher, shape).expect("the package");
        #[cfg(windows)]
        let installed = source.clone();
        let refused = sources.replace(vec![source]);
        // The case's own directory, so a backend's socket path stays inside the bound it has on
        // macOS: the session root and the backend's directory add two short levels below it.
        let runtime = directory.clone();
        let broker = Arc::new(
            Broker::open(None, session(), JournalHealth::shared()).expect("the broker opens"),
        );
        let config = adjust(CommandBackendsConfig {
            session_id: session(),
            environment_id: EnvironmentId::new(Uuid::from_bytes([4; 16])),
            os_user: "someone".to_owned(),
            runtime_dir: runtime.clone(),
            sources,
            registered_forwarder: Some(launcher.clone()),
            launcher: Some(launcher),
        });
        let backends = CommandBackends::new(
            Arc::clone(&broker),
            config,
            tokio::runtime::Handle::current(),
        );
        (
            Self {
                directory,
                backends,
                broker,
                executable,
                runtime,
                #[cfg(windows)]
                source: installed,
            },
            refused,
        )
    }

    /// Hands the installed package over as the admissions this worker holds, so that the connector
    /// a launch binds to has the frame it came from, as it has in a running worker. A package
    /// installed with `ConnectorSources::replace` alone has none, and a launch cannot bind.
    #[cfg(windows)]
    fn admit(&self) {
        let admissions = Admissions::new();
        let _frame = testing::admit(
            &admissions,
            self.backends.sources(),
            &self.broker,
            vec![testing::admitted(&self.source)],
            1,
        );
    }

    fn integration() -> CommandIntegration {
        CommandIntegration {
            plugin_id: kr_protocol::ids::PluginId::new("kalareach/claude-code")
                .expect("a plugin identifier"),
            command: fixture::COMMAND.to_owned(),
            flags: fixture::FLAGS
                .iter()
                .map(|flag| (*flag).to_owned())
                .collect(),
            enabled: true,
        }
    }

    /// The directories established so far, in the session's root, which the first establish makes.
    fn established(&self) -> Vec<PathBuf> {
        let Some(root) = self.backends.root() else {
            return Vec::new();
        };
        match std::fs::read_dir(root) {
            Ok(entries) => entries
                .map(|entry| entry.expect("an entry").path())
                .collect(),
            Err(_) => Vec::new(),
        }
    }
}

/// Removes `directory` once whatever holds a file in it has let go, trying for at most a minute.
///
/// A backend's task holds the file of its program's image until the runtime drops the task, which
/// is after the case's body, on the failure path as well as the passing one: this thread waits for
/// that, and the case does not.
#[cfg(windows)]
fn remove_when_let_go(directory: PathBuf) {
    std::thread::spawn(move || {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while directory.exists() && std::time::Instant::now() < until {
            if std::fs::remove_dir_all(&directory).is_ok() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    });
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = self.backends.close();
        #[cfg(unix)]
        let _ = std::fs::remove_dir_all(&self.directory);
        #[cfg(windows)]
        if std::fs::remove_dir_all(&self.directory).is_err() {
            remove_when_let_go(self.directory.clone());
        }
    }
}

fn root_shell() -> ProcessStartIdentity {
    kr_ipc::identity::current_process_start_identity().expect("this process")
}

fn words(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

struct Invocation {
    typed: Vec<String>,
    arguments: Vec<String>,
    added: Vec<String>,
}

fn invocation(typed: &[&str]) -> Invocation {
    invocation_adding(typed, &fixture::FLAGS)
}

/// An invocation the shell answered by adding `added` after what was typed.
fn invocation_adding(typed: &[&str], added: &[&str]) -> Invocation {
    let added = words(added);
    let mut arguments = words(typed);
    arguments.extend(added.iter().cloned());
    Invocation {
        typed: words(typed),
        arguments,
        added,
    }
}

fn gemini(flags: &[&str]) -> CommandIntegration {
    CommandIntegration {
        plugin_id: kr_protocol::ids::PluginId::new("kalareach/gemini-cli")
            .expect("a plugin identifier"),
        command: "gemini".to_owned(),
        flags: words(flags),
        enabled: true,
    }
}

fn registration_name(answer: &kr_protocol::root::CommandBackend) -> String {
    PathBuf::from(&answer.environment[0].value)
        .file_name()
        .and_then(|name| name.to_str())
        .expect("a registration's name")
        .to_owned()
}

fn request<'a>(
    setup: &'a Setup,
    invocation: &'a Invocation,
    integration: &'a CommandIntegration,
    generation: u64,
) -> EstablishRequest<'a> {
    EstablishRequest {
        prompt_generation: PromptGeneration::new(generation),
        typed: &invocation.typed,
        arguments: &invocation.arguments,
        added: &invocation.added,
        integration,
        executable: setup.executable.to_str().expect("a text path"),
        cwd: setup.directory.to_str().expect("a text path"),
        cwd_revision: CwdRevision::new(1),
        root_shell: root_shell(),
    }
}

/// KR-REQ-12.07: an integrated resolve is answered with a backend whose endpoint, credential and
/// launch record exist before the answer does, and which reserves nothing yet.
#[tokio::test]
async fn kr_req_12_07_an_integrated_invocation_gets_a_backend_that_exists_before_the_answer() {
    let setup = Setup::new();
    let integration = Setup::integration();
    let claude = invocation(&["claude", "--resume"]);
    let answer = setup
        .backends
        .establish(&request(&setup, &claude, &integration, 5))
        .expect("a backend is established");
    assert_eq!(answer.session_id, session());
    assert_eq!(answer.prompt_generation, PromptGeneration::new(5));
    assert!(
        answer.launcher.ends_with(&executable_name("kr-hook")),
        "{}",
        answer.launcher
    );
    assert_eq!(
        answer.environment.len(),
        1,
        "one variable, the registration's path"
    );
    let variable = &answer.environment[0];
    assert_eq!(variable.name, "KR_REGISTRATION");
    let registration = PathBuf::from(&variable.value);
    assert_eq!(
        registration.file_name().and_then(|name| name.to_str()),
        Some("registration.2.2"),
        "the registration's name says the two added flags start at index 2"
    );
    let directory = registration
        .parent()
        .expect("the backend's directory")
        .to_path_buf();
    assert_eq!(setup.established(), vec![directory.clone()]);
    assert!(
        !registration.exists(),
        "no registration exists before a launch presents itself"
    );
    // Read as the host reads it: a file another account can read, by its mode or by its access
    // list, is refused and not read.
    kr_ipc::paths::read_owner_only_file(&directory.join("credential"), 4096)
        .expect("the credential is owner-only")
        .expect("a credential");
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(directory.join("launch")).expect("a launch record"))
            .expect("the record is JSON");
    assert_eq!(
        record.as_object().map(|record| record.len()),
        Some(3),
        "the record says where to connect, where the credential is and which variables the \
         package declares, and nothing else: {record}"
    );
    assert_eq!(
        record["variables"],
        serde_json::json!([]),
        "Claude Code's integration declares no variable"
    );
    let endpoint = record["endpoint"].as_str().expect("an endpoint");
    assert!(
        endpoint_exists(endpoint),
        "the endpoint is bound before the answer"
    );
    assert_eq!(
        PathBuf::from(record["credential"].as_str().expect("a credential path")),
        directory.join("credential")
    );
}

/// KR-REQ-11.44: a launch of a package that declares hook events writes them beside the credential,
/// owner-only, before any registration exists, and a launch of one that declares none writes no
/// file.
#[tokio::test]
async fn kr_req_11_44_a_launch_publishes_the_hook_events_its_package_declares() {
    let place = |names: &[&str]| {
        serde_json::json!({"segments": names.iter()
            .map(|name| serde_json::json!({"type": "member", "name": name}))
            .collect::<Vec<_>>()})
    };
    let declared = serde_json::json!({
        "event": place(&["event", "name"]),
        "thread": place(&["thread", "id"]),
        "events": [{"name": "session_open", "report": "session_started"}],
    });
    let setup = Setup::shaped(
        &fixture::Shape {
            hook_events: Some(declared.clone()),
            ..fixture::Shape::claude_code()
        },
        &["bin", "claude"],
        |config| config,
    );
    let answer = setup
        .backends
        .establish(&request(
            &setup,
            &invocation(&["claude", "--resume"]),
            &Setup::integration(),
            5,
        ))
        .expect("a backend is established");
    let registration = PathBuf::from(&answer.environment[0].value);
    let directory = registration.parent().expect("the backend's directory");
    let written =
        kr_ipc::paths::read_owner_only_file(&directory.join("hook-events.json"), 16 * 1024)
            .expect("the events are owner-only");
    assert!(written.is_some(), "the events are there");
    let written = written.unwrap_or_default();
    let expected: kr_plugin_sdk::hook_events::HookEvents =
        serde_json::from_value(declared).expect("the declared events read");
    assert_eq!(
        serde_json::from_slice::<kr_plugin_sdk::hook_events::HookEvents>(&written)
            .expect("the file holds hook events"),
        expected
    );
    assert!(
        !registration.exists(),
        "the events come before any registration"
    );

    let plain = Setup::new();
    let answer = plain
        .backends
        .establish(&request(
            &plain,
            &invocation(&["claude", "--resume"]),
            &Setup::integration(),
            5,
        ))
        .expect("a backend is established");
    let directory = PathBuf::from(&answer.environment[0].value)
        .parent()
        .expect("the backend's directory")
        .to_path_buf();
    assert!(
        !directory.join("hook-events.json").exists(),
        "a package that declares none has no file"
    );
}

/// KR-REQ-12.07: a backend is established where a Mac's default runtime directory puts it: the
/// socket path its directories and endpoint add below that directory fits the 103 bytes a socket
/// path may have on macOS, so the endpoint binds and the answer is not a bypass.
#[tokio::test]
async fn kr_req_12_07_a_backend_is_established_under_a_macs_default_runtime_directory() {
    let runtime = as_long_as_a_macs_default_runtime_directory();
    let setup = Setup::with(|config| CommandBackendsConfig {
        runtime_dir: runtime.0.clone(),
        ..config
    });
    let answer = setup
        .backends
        .establish(&request(
            &setup,
            &invocation(&["claude", "--resume"]),
            &Setup::integration(),
            1,
        ))
        .expect("a backend is established");
    let directory = PathBuf::from(&answer.environment[0].value)
        .parent()
        .expect("the backend's directory")
        .to_path_buf();
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(directory.join("launch")).expect("a launch record"))
            .expect("the record is JSON");
    let endpoint = record["endpoint"].as_str().expect("an endpoint");
    assert!(
        endpoint_exists(endpoint),
        "the endpoint is bound: {endpoint}"
    );
}

/// KR-REQ-12.07: a runtime directory with no room for the socket a backend binds below it is
/// refused before anything is created, and the refusal names the directory. One with exactly the
/// room establishes, so the refusal is made at the platform's own limit and not before it.
///
/// What a backend adds below its runtime directory is read from one that is established, as the
/// difference between the endpoint it was given and the directory it was made under.
#[cfg(unix)]
#[tokio::test]
async fn kr_req_12_07_a_runtime_directory_too_long_for_a_backends_socket_establishes_nothing() {
    let establish = |runtime: &std::path::Path| {
        let setup = Setup::with(|config| CommandBackendsConfig {
            runtime_dir: runtime.to_path_buf(),
            ..config
        });
        let answer = setup.backends.establish(&request(
            &setup,
            &invocation(&["claude", "--resume"]),
            &Setup::integration(),
            1,
        ));
        (setup, answer)
    };
    let endpoint_of = |answer: &kr_protocol::root::CommandBackend| -> String {
        let directory = PathBuf::from(&answer.environment[0].value)
            .parent()
            .expect("the backend's directory")
            .to_path_buf();
        let record: serde_json::Value = serde_json::from_slice(
            &std::fs::read(directory.join("launch")).expect("a launch record"),
        )
        .expect("the record is JSON");
        record["endpoint"].as_str().expect("an endpoint").to_owned()
    };

    let probe = as_long_as_a_macs_default_runtime_directory();
    let (_probed, answer) = establish(&probe.0);
    let added =
        endpoint_of(&answer.expect("a backend is established")).len() - probe.0.as_os_str().len();
    let room = kr_ipc::paths::MAX_SOCKET_PATH_LEN - added;

    let fits = a_private_directory_of(room);
    assert_eq!(
        fits.0.as_os_str().len(),
        room,
        "a directory of the length the room allows"
    );
    let (_fitted, answer) = establish(&fits.0);
    let endpoint =
        endpoint_of(&answer.expect("a runtime directory with just the room establishes"));
    assert_eq!(
        endpoint.len(),
        kr_ipc::paths::MAX_SOCKET_PATH_LEN,
        "and its socket is as long as a socket path may be"
    );
    assert!(endpoint_exists(&endpoint), "bound: {endpoint}");

    // The same directory named with a separator at its end is the same place, and the same room.
    let with_a_separator = PathBuf::from(format!("{}/", fits.0.display()));
    let (_separated, answer) = establish(&with_a_separator);
    answer.expect("a separator at the end of the runtime directory takes no room");

    let too_long = a_private_directory_of(room + 1);
    let (setup, answer) = establish(&too_long.0);
    let refusal = answer.expect_err("a runtime directory one byte too long for the socket");
    assert!(
        refusal.contains(&too_long.0.display().to_string()),
        "the refusal names the runtime directory: {refusal}"
    );
    assert!(
        setup.backends.root().is_none(),
        "no directory was made for the session"
    );
    assert!(
        std::fs::read_dir(&too_long.0)
            .expect("the runtime directory")
            .next()
            .is_none(),
        "nothing was made in the runtime directory"
    );
}

/// KR-REQ-12.07: on Windows a runtime directory with no room for the gateway's socket below it is
/// refused before anything is created, and the refusal names the socket's path and how long it
/// may be. One with exactly the room is not refused for it, so the refusal is made at the
/// platform's own limit and not before it. The bound is the 107 bytes of a Unix-domain socket's
/// path, and only the gateway's socket is measured: a launch's bridge is a pipe there.
///
/// What the gateway adds below its runtime directory is read from the refusal of a runtime
/// directory that is certainly too long, as the difference between the socket path's length the
/// refusal states and the directory's. A Windows host establishes no gateway here, so there is no
/// endpoint to read it from; the refusal a gateway's route ends with, which is reached only after
/// the room is judged, shows that a directory with the room was let through.
#[cfg(windows)]
#[tokio::test]
async fn kr_req_12_07_a_runtime_directory_too_long_for_a_gateways_socket_establishes_nothing() {
    // Windows holds a socket's path in the 108 bytes of `sun_path`, and the last is the terminator.
    const LIMIT: usize = 107;
    kr_worker::windows::uds::gateway_socket_names_its_peers()
        .expect("this Windows build names a socket's peers, which is judged before the room");

    let integration = codex_integration();
    let launch = invocation_adding(&["codex"], &["--remote", "{gateway}"]);
    let establish = |runtime: &std::path::Path| {
        let setup = Setup::shaped(
            &fixture::Shape::codex_backend(),
            &["bin", "codex"],
            |config| CommandBackendsConfig {
                runtime_dir: runtime.to_path_buf(),
                ..config
            },
        );
        let answer = setup
            .backends
            .establish(&request(&setup, &launch, &integration, 1));
        (setup, answer)
    };
    let refused_for_room = |why: &str| why.contains("a socket's path is at most");
    let stated_length = |why: &str| -> usize {
        why.split(" bytes, and a socket's path is at most ")
            .next()
            .and_then(|before| before.rsplit(' ').next())
            .and_then(|digits| digits.parse().ok())
            .unwrap_or_else(|| panic!("the refusal states the socket path's length: {why}"))
    };

    let probe = a_private_directory_of(LIMIT + 1);
    let (_probed, answer) = establish(&probe.0);
    let why = answer.expect_err("a runtime directory certainly too long for the socket");
    assert!(
        why.contains(&format!(
            "a socket's path is at most {LIMIT} on this platform"
        )),
        "the refusal states the limit: {why}"
    );
    let added = stated_length(&why) - probe.0.as_os_str().len();
    let room = LIMIT - added;

    let fits = a_private_directory_of(room);
    assert_eq!(
        fits.0.as_os_str().len(),
        room,
        "a directory of the length the room allows"
    );
    let (_fitted, answer) = establish(&fits.0);
    let why = answer.expect_err("a gateway's route ends in a refusal on this platform");
    assert!(
        !refused_for_room(&why) && why.contains("this platform runs none"),
        "a runtime directory with just the room is let through to the route's last refusal: {why}"
    );

    // The same directory named with a separator at its end is the same place, and the same room.
    let with_a_separator = PathBuf::from(format!("{}\\", fits.0.display()));
    let (_separated, answer) = establish(&with_a_separator);
    let why = answer.expect_err("a gateway's route ends in a refusal on this platform");
    assert!(
        !refused_for_room(&why) && why.contains("this platform runs none"),
        "a separator at the end of the runtime directory takes no room: {why}"
    );

    let too_long = a_private_directory_of(room + 1);
    let (setup, answer) = establish(&too_long.0);
    let why = answer.expect_err("a runtime directory one byte too long for the socket");
    assert!(
        refused_for_room(&why) && !why.contains("this platform runs none"),
        "the refusal is the room's: {why}"
    );
    assert_eq!(
        stated_length(&why),
        LIMIT + 1,
        "the socket's path is one byte over: {why}"
    );
    assert!(
        why.contains(&too_long.0.display().to_string()),
        "the refusal names the runtime directory: {why}"
    );
    assert!(
        why.ends_with("so this invocation runs as typed"),
        "the invocation runs as typed: {why}"
    );
    assert!(
        setup.backends.root().is_none(),
        "no directory was made for the session"
    );
    assert!(
        setup.established().is_empty(),
        "a refusal creates nothing: {:?}",
        setup.established()
    );
    assert!(
        std::fs::read_dir(&too_long.0)
            .expect("the runtime directory")
            .next()
            .is_none(),
        "nothing was made in the runtime directory"
    );
}

/// KR-REQ-12.07: a session's entry names the package it was created with. Where another package
/// integrates the command here, even one that declares the same flags, the entry establishes
/// nothing, so a package whose integration the configuration never turned on is never taken for
/// the one it did. Control: the entry for the package itself establishes.
#[tokio::test]
async fn kr_req_12_07_an_entry_for_another_package_establishes_nothing() {
    let setup = Setup::new();
    let claude = invocation(&["claude"]);
    let another = CommandIntegration {
        plugin_id: kr_protocol::ids::PluginId::new("someone/claude-code")
            .expect("a plugin identifier"),
        ..Setup::integration()
    };
    setup
        .backends
        .establish(&request(&setup, &claude, &another, 1))
        .expect_err("another package integrates claude here");
    assert!(setup.backends.root().is_none(), "nothing was created");
    setup
        .backends
        .establish(&request(&setup, &claude, &Setup::integration(), 2))
        .expect("the package the session was created with");
}

/// KR-REQ-12.07: every bypass is decided before anything is created.
#[tokio::test]
async fn kr_req_12_07_a_bypassed_invocation_creates_nothing() {
    let setup = Setup::new();
    let integration = Setup::integration();

    let codex = invocation(&["codex"]);
    let other = CommandIntegration {
        command: "codex".to_owned(),
        ..Setup::integration()
    };
    setup
        .backends
        .establish(&request(&setup, &codex, &other, 1))
        .expect_err("no installed connector integrates codex");

    let stale = CommandIntegration {
        flags: words(&["--older-flag"]),
        ..Setup::integration()
    };
    let claude = invocation(&["claude"]);
    setup
        .backends
        .establish(&request(&setup, &claude, &stale, 2))
        .expect_err("flags the installed connector does not declare");

    let relative = EstablishRequest {
        executable: "bin/claude",
        ..request(&setup, &claude, &integration, 3)
    };
    setup
        .backends
        .establish(&relative)
        .expect_err("a relative executable");

    assert!(
        setup.backends.root().is_none(),
        "no bypass made a directory, an endpoint or a credential"
    );

    let without_launcher = Setup::with(|config| CommandBackendsConfig {
        launcher: None,
        registered_forwarder: None,
        ..config
    });
    without_launcher
        .backends
        .establish(&request(&without_launcher, &claude, &integration, 1))
        .expect_err("an installation with no launcher");
    assert!(without_launcher.established().is_empty());
}

/// On a platform that cannot prove a file closed to other accounts, nothing is established and
/// nothing is created.
///
/// KR-REQ-12.07, the part about where a backend cannot be served: an integrated invocation
/// establishes nothing there.
#[tokio::test]
async fn a_platform_that_cannot_publish_a_credential_file_establishes_nothing() {
    let setup = Setup::new();
    let integration = Setup::integration();
    let claude = invocation(&["claude"]);
    let gated = CommandBackends::new(
        Arc::clone(&setup.broker),
        CommandBackendsConfig {
            session_id: session(),
            environment_id: EnvironmentId::new(Uuid::from_bytes([4; 16])),
            os_user: "someone".to_owned(),
            runtime_dir: setup.runtime.clone(),
            sources: Arc::clone(setup.backends.sources()),
            launcher: Some(setup.directory.join("bin").join(executable_name("kr-hook"))),
            registered_forwarder: Some(
                setup.directory.join("bin").join(executable_name("kr-hook")),
            ),
        },
        tokio::runtime::Handle::current(),
    )
    .as_if_without_credential_files();
    gated
        .establish(&request(&setup, &claude, &integration, 1))
        .expect_err("refused before anything is made");
    assert!(gated.root().is_none(), "not even the session's root");
}

/// KR-REQ-12.07: one line runs one integrated invocation. A retry of the same invocation gets the
/// backend it was given; another invocation in the line runs as typed; a later line retires the
/// earlier line's backend no launch took, launch record and all.
#[tokio::test]
async fn kr_req_12_07_one_line_runs_one_integrated_invocation() {
    let setup = Setup::new();
    let integration = Setup::integration();
    let first = invocation(&["claude", "a"]);
    let answer = setup
        .backends
        .establish(&request(&setup, &first, &integration, 7))
        .expect("the first invocation gets a backend");
    let retried = setup
        .backends
        .establish(&request(&setup, &first, &integration, 7))
        .expect("a retry of the same invocation");
    assert_eq!(retried, answer, "the retry gets the backend it was given");

    let second = invocation(&["claude", "b"]);
    setup
        .backends
        .establish(&request(&setup, &second, &integration, 7))
        .expect_err("another invocation in the line runs as typed");
    let moved = EstablishRequest {
        cwd_revision: CwdRevision::new(2),
        ..request(&setup, &first, &integration, 7)
    };
    setup
        .backends
        .establish(&moved)
        .expect_err("the same words from another directory revision are another invocation");
    assert_eq!(setup.established().len(), 1);

    let directory = PathBuf::from(&answer.environment[0].value)
        .parent()
        .expect("the directory")
        .to_path_buf();
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(directory.join("launch")).expect("a launch record"))
            .expect("JSON");
    let endpoint = record["endpoint"].as_str().expect("an endpoint").to_owned();
    setup
        .backends
        .establish(&request(&setup, &first, &integration, 8))
        .expect("the next line's invocation gets its own backend");
    endpoint_goes(&endpoint).await;
    assert!(!directory.join("credential").exists(), "and its credential");
    assert!(
        !directory.join("launch").exists(),
        "and its launch record: a launcher that looks late runs what was typed, which the \
         variable's file name says"
    );
}

/// A finished command block ends its line, and a backend no launch took for it is retired.
///
/// KR-REQ-12.07, the part about a backend retired by the end of its line: its credential, its
/// launch record and its directory are gone, and an earlier line's ending leaves the backend where
/// it is.
#[tokio::test]
async fn a_finished_line_retires_its_unbound_backend() {
    let setup = Setup::new();
    let integration = Setup::integration();
    let claude = invocation(&["claude"]);
    let answer = setup
        .backends
        .establish(&request(&setup, &claude, &integration, 3))
        .expect("a backend");
    let directory = PathBuf::from(&answer.environment[0].value)
        .parent()
        .expect("the directory")
        .to_path_buf();
    setup.backends.line_ended(PromptGeneration::new(2));
    assert!(
        directory.join("credential").exists(),
        "an earlier line ending leaves this line's backend"
    );
    setup.backends.line_ended(PromptGeneration::new(3));
    assert!(!directory.join("credential").exists());
    assert!(!directory.join("launch").exists());
    assert!(
        !directory.exists(),
        "and its directory, so a session's names are used up only by the backends it still holds"
    );
}

/// KR-REQ-12.07: two sessions whose identifiers share their first eight digits get roots of their
/// own, so closing one leaves the other's backend where it is.
#[tokio::test]
async fn kr_req_12_07_each_session_has_a_root_of_its_own() {
    let setup = Setup::new();
    let integration = Setup::integration();
    let claude = invocation(&["claude"]);
    let mut neighbour_id = [1_u8; 16];
    neighbour_id[4..].fill(9);
    let neighbour = CommandBackends::new(
        Arc::clone(&setup.broker),
        CommandBackendsConfig {
            session_id: SessionId::new(Uuid::from_bytes(neighbour_id)),
            environment_id: EnvironmentId::new(Uuid::from_bytes([4; 16])),
            os_user: "someone".to_owned(),
            runtime_dir: setup.runtime.clone(),
            sources: Arc::clone(setup.backends.sources()),
            launcher: Some(setup.directory.join("bin").join(executable_name("kr-hook"))),
            registered_forwarder: Some(
                setup.directory.join("bin").join(executable_name("kr-hook")),
            ),
        },
        tokio::runtime::Handle::current(),
    );
    assert_eq!(
        session().to_string().get(..8),
        SessionId::new(Uuid::from_bytes(neighbour_id))
            .to_string()
            .get(..8),
        "the two identifiers share their first eight digits"
    );
    let mine = setup
        .backends
        .establish(&request(&setup, &claude, &integration, 1))
        .expect("a backend for this session");
    let theirs = neighbour
        .establish(&request(&setup, &claude, &integration, 1))
        .expect("a backend for the other");
    assert_ne!(setup.backends.root(), neighbour.root(), "separate roots");
    let _ = setup.backends.close();
    let their_directory = PathBuf::from(&theirs.environment[0].value)
        .parent()
        .expect("the directory")
        .to_path_buf();
    assert!(
        their_directory.join("credential").exists() && their_directory.join("launch").exists(),
        "closing one session leaves the other's backend"
    );
    assert!(
        !PathBuf::from(&mine.environment[0].value)
            .parent()
            .expect("the directory")
            .exists(),
        "and removes its own"
    );
    let _ = neighbour.close();
}

/// The variables a backend's launch record names, in order, for the launcher to set once the launch
/// is committed.
fn recorded_variables(answer: &kr_protocol::root::CommandBackend) -> Vec<(String, String)> {
    let directory = PathBuf::from(&answer.environment[0].value)
        .parent()
        .expect("the backend's directory")
        .to_path_buf();
    let record: serde_json::Value = serde_json::from_slice(
        &std::fs::read(directory.join("launch")).expect("the launch record"),
    )
    .expect("the launch record is JSON");
    record["variables"]
        .as_array()
        .expect("the record names the variables")
        .iter()
        .map(|variable| {
            (
                variable["name"].as_str().expect("a name").to_owned(),
                variable["value"].as_str().expect("a value").to_owned(),
            )
        })
        .collect()
}

/// KR-REQ-12.20: a package that declares the variable its integration sets, in the `launch_variables`
/// member of its connector table, is installed, and a launch of it records exactly the declared
/// pair for the launcher and exports nothing but the registration.
#[tokio::test]
async fn a_launch_of_a_package_that_declares_a_variable_carries_it_in_the_launch_record_and_nothing_else()
 {
    let (setup, refused) = Setup::installing(
        &fixture::Shape::gemini_cli_declaring(),
        &["bin", "gemini"],
        |config| config,
    );
    assert!(
        refused.is_empty(),
        "a package that declares its variable is installed: {refused:?}"
    );
    let answer = setup
        .backends
        .establish(&request(
            &setup,
            &invocation_adding(&["gemini"], &[]),
            &gemini(&[]),
            1,
        ))
        .expect("a backend is established");
    let exported: Vec<&str> = answer
        .environment
        .iter()
        .map(|variable| variable.name.as_str())
        .collect();
    assert_eq!(exported, ["KR_REGISTRATION"]);
    assert_eq!(
        recorded_variables(&answer),
        [("GEMINI_CLI_NO_RELAUNCH".to_owned(), "1".to_owned())]
    );
}

/// KR-REQ-12.07, KR-REQ-12.20: a package that declares flags and a variable establishes with both:
/// the flags stand where the shell added them, the answer exports the registration alone, and the
/// launch record names the variable, in the order the package declares, for the launcher to set
/// once the launch is committed. Gemini CLI's own declaration adds no flag and records its variable
/// all the same.
#[tokio::test]
async fn kr_req_12_07_a_declared_package_establishes_with_its_flags_and_variables() {
    let setup = Setup::shaped(
        &fixture::Shape::gemini_cli(&["--kalareach-probe"]),
        &["bin", "gemini"],
        |config| config,
    );
    let integration = gemini(&["--kalareach-probe"]);
    let resumed = invocation_adding(&["gemini", "--resume"], &["--kalareach-probe"]);
    let answer = setup
        .backends
        .establish(&request(&setup, &resumed, &integration, 3))
        .expect("a backend is established");
    let exported: Vec<&str> = answer
        .environment
        .iter()
        .map(|variable| variable.name.as_str())
        .collect();
    assert_eq!(
        exported,
        ["KR_REGISTRATION"],
        "the shell exports the registration alone"
    );
    assert_eq!(
        recorded_variables(&answer),
        [("GEMINI_CLI_NO_RELAUNCH".to_owned(), "true".to_owned())]
    );
    assert_eq!(registration_name(&answer), "registration.2.1");

    let only = Setup::shaped(
        &fixture::Shape::gemini_cli(&[]),
        &["bin", "gemini"],
        |config| config,
    );
    let plain = invocation_adding(&["gemini"], &[]);
    let answer = only
        .backends
        .establish(&request(&only, &plain, &gemini(&[]), 1))
        .expect("a backend is established");
    let names: Vec<&str> = answer
        .environment
        .iter()
        .map(|variable| variable.name.as_str())
        .collect();
    assert_eq!(names, ["KR_REGISTRATION"]);
    assert_eq!(
        recorded_variables(&answer),
        [("GEMINI_CLI_NO_RELAUNCH".to_owned(), "true".to_owned())]
    );
    assert_eq!(registration_name(&answer), "registration.0.0");

    // A package that declares no variable records none.
    let claude = Setup::new();
    let answer = claude
        .backends
        .establish(&request(
            &claude,
            &invocation(&["claude"]),
            &Setup::integration(),
            1,
        ))
        .expect("a backend is established");
    assert!(recorded_variables(&answer).is_empty());
}

/// KR-REQ-12.07: the session's entry is checked against the package the installation verified:
/// flags other than the declared ones, or the declared ones in another order, establish nothing.
#[tokio::test]
async fn kr_req_12_07_a_session_entry_whose_flags_are_not_the_package_s_establishes_nothing() {
    let setup = Setup::new();
    let claude = invocation(&["claude"]);
    for flags in [
        vec![fixture::FLAGS[0]],
        vec![fixture::FLAGS[1], fixture::FLAGS[0]],
        vec![fixture::FLAGS[0], fixture::FLAGS[1], "--more"],
    ] {
        let entry = CommandIntegration {
            flags: words(&flags),
            ..Setup::integration()
        };
        setup
            .backends
            .establish(&request(&setup, &claude, &entry, 1))
            .expect_err("flags the installed package does not declare");
    }
    assert!(setup.backends.root().is_none(), "nothing was created");
}

fn qoder(flags: Vec<String>) -> CommandIntegration {
    CommandIntegration {
        plugin_id: kr_protocol::ids::PluginId::new("kalareach/qoder-cli")
            .expect("a plugin identifier"),
        command: "qodercli".to_owned(),
        flags,
        enabled: true,
    }
}

/// KR-REQ-12.22: a package whose flags name the forwarder by the placeholder is compared with the
/// session's flags after the same replacement: the session's entry, which the daemon wrote with the
/// installed forwarder's path, establishes, and the answer adds those flags. An entry holding the
/// package's text as declared, the path of another forwarder, or a worker that can name no
/// forwarder, establishes nothing.
///
/// KR-REQ-12.07, the part about a session entry whose flags are not the package's: an entry holding
/// the package's text as declared, the path of another forwarder, or a worker that can name no
/// forwarder establishes nothing, while the entry the daemon wrote with the installed forwarder's
/// path establishes.
#[tokio::test]
async fn kr_req_12_22_flags_that_name_the_forwarder_are_compared_after_it_is_written() {
    let setup = Setup::shaped(
        &fixture::Shape::qoder_cli(),
        &["bin", "qodercli"],
        |config| config,
    );
    let forwarder = setup.directory.join("bin").join(executable_name("kr-hook"));
    let declared = fixture::qoder_flags();
    let written = kr_plugin_sdk::forwarder::expand_flags(&declared, Some(&forwarder))
        .expect("the flags are written with the forwarder");
    assert_ne!(written, declared, "the placeholder is replaced");

    let answered = invocation_adding(
        &["qodercli"],
        &written.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    setup
        .backends
        .establish(&request(&setup, &answered, &qoder(written.clone()), 1))
        .expect("the entry the daemon wrote establishes");
    assert_eq!(
        registration_name(
            &setup
                .backends
                .establish(&request(&setup, &answered, &qoder(written.clone()), 1))
                .expect("a retry gets the backend it was given")
        ),
        "registration.1.2"
    );

    for (why, entry) in [
        ("the package's text as declared", qoder(declared.clone())),
        (
            "another forwarder's path",
            qoder(
                kr_plugin_sdk::forwarder::expand_flags(
                    &declared,
                    Some(
                        &setup
                            .directory
                            .join("elsewhere")
                            .join(executable_name("kr-hook")),
                    ),
                )
                .expect("written"),
            ),
        ),
    ] {
        let later = invocation_adding(
            &["qodercli"],
            &entry.flags.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        setup
            .backends
            .establish(&request(&setup, &later, &entry, 2))
            .expect_err(why);
    }

    let without = Setup::shaped(
        &fixture::Shape::qoder_cli(),
        &["bin", "qodercli"],
        |config| CommandBackendsConfig {
            registered_forwarder: None,
            ..config
        },
    );
    without
        .backends
        .establish(&request(&without, &answered, &qoder(written), 1))
        .expect_err("a worker that can name no forwarder cannot write the flags");
    assert!(without.backends.root().is_none(), "and nothing is created");
}

/// KR-REQ-12.22: flags that name the forwarder by its own name, as the packages written before the
/// placeholder do, are integrated where a program is found by the search path, and not on Windows,
/// where an application may look in its own working directory first: there they establish nothing
/// and the invocation runs as typed, whatever the spelling of the name. The control is the same
/// package's flags with the forwarder's path, which the test above establishes.
#[tokio::test]
async fn kr_req_12_22_flags_that_name_the_forwarder_itself_are_not_integrated_on_windows() {
    let declared = fixture::qoder_flags();
    for spelling in ["kr-hook", "kr-hook.exe", "KR-HOOK"] {
        let named: Vec<String> = declared
            .iter()
            .map(|flag| flag.replace(kr_plugin_sdk::forwarder::PLACEHOLDER, spelling))
            .collect();
        assert_ne!(named, declared, "the placeholder is replaced");
        let mut shape = fixture::Shape::qoder_cli();
        shape.integration.as_mut().expect("an integration")["flags"] = serde_json::json!(named);
        let setup = Setup::shaped(&shape, &["bin", "qodercli"], |config| config);
        let answered = invocation_adding(
            &["qodercli"],
            &named.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        let established =
            setup
                .backends
                .establish(&request(&setup, &answered, &qoder(named.clone()), 1));
        if cfg!(windows) {
            let why = established.expect_err(spelling);
            assert!(why.contains("its own name"), "{spelling}: {why}");
            assert!(setup.backends.root().is_none(), "nothing was created");
        } else {
            established.unwrap_or_else(|why| panic!("{spelling}: {why}"));
        }
    }
}

/// KR-REQ-12.07: where the shell finds a shim and not a program, the invocation establishes nothing
/// and the reason names it: `first hit is <the shim>`. A `.cmd`, a `.bat` and a `.ps1` are run by an
/// interpreter whose identity is not the agent's, so no launch of one could name the agent. Where
/// names are exact there are no shims and the same files are programs. The control on every platform
/// is the program itself.
#[tokio::test]
async fn kr_req_12_07_a_shim_is_the_first_hit_and_establishes_nothing() {
    let setup = Setup::new();
    let integration = Setup::integration();
    let claude = invocation(&["claude"]);
    setup
        .backends
        .establish(&request(&setup, &claude, &integration, 1))
        .expect("the program establishes");
    setup.backends.line_ended(PromptGeneration::new(1));

    for (generation, name) in ["claude.cmd", "claude.bat", "claude.ps1"]
        .into_iter()
        .enumerate()
    {
        let shim = setup.directory.join("bin").join(name);
        std::fs::copy(stand_in_program(), &shim).expect("a shim stands in");
        let asked = EstablishRequest {
            executable: shim.to_str().expect("a text path"),
            ..request(&setup, &claude, &integration, 10 + generation as u64)
        };
        let answered = setup.backends.establish(&asked);
        if cfg!(windows) {
            let why = answered.expect_err(name);
            assert!(
                why.starts_with(&format!("first hit is {}", shim.display())),
                "{name}: {why}"
            );
        } else {
            answered.expect(name);
            setup
                .backends
                .line_ended(PromptGeneration::new(10 + generation as u64));
        }
    }
}

/// KR-REQ-12.07: a command is looked up by the name its platform gives the file: on Windows
/// `CLAUDE`, `Claude.EXE` and `claude.com` are the integrated `claude`, and the vector the answer
/// runs keeps what was typed; where names are exact they are other commands and nothing is
/// established.
#[tokio::test]
async fn kr_req_12_07_a_command_is_looked_up_by_the_name_its_platform_gives_the_file() {
    let setup = Setup::new();
    let integration = Setup::integration();
    for (generation, typed) in ["CLAUDE", "Claude.EXE", "claude.com"]
        .into_iter()
        .enumerate()
    {
        let spelt = invocation(&[typed, "--resume"]);
        let asked = request(&setup, &spelt, &integration, 1 + generation as u64);
        let answered = setup.backends.establish(&asked);
        if cfg!(windows) {
            let backend = answered.unwrap_or_else(|why| panic!("{typed}: {why}"));
            assert!(
                backend.launcher.ends_with(&executable_name("kr-hook")),
                "{typed}"
            );
            assert_eq!(
                registration_name(&backend),
                "registration.2.2",
                "{typed}: the flags stand after what was typed"
            );
            setup
                .backends
                .line_ended(PromptGeneration::new(1 + generation as u64));
        } else {
            answered.expect_err(typed);
        }
    }
    assert!(
        cfg!(windows) || setup.backends.root().is_none(),
        "a command of another name creates nothing"
    );
}

/// KR-REQ-12.07: a package whose rule names a program with a `.com` file stem recognises it by the
/// name it declares and by the name a command is looked up by, though the lookup takes the `.com` off.
#[cfg(windows)]
#[tokio::test]
async fn kr_req_12_07_a_rule_whose_file_stem_ends_in_com_recognises_the_command_it_names() {
    let shape = fixture::Shape {
        executable: "agent.com",
        integration: Some(fixture::declaration("agent.com", &fixture::FLAGS, &[])),
        native_bridge: false,
        ..fixture::Shape::claude_code()
    };
    let setup = Setup::shaped(&shape, &["bin", "agent"], |config| config);
    let program = setup.directory.join("bin").join("agent.com");
    std::fs::copy(stand_in_program(), &program).expect("a program stands in");
    let integration = CommandIntegration {
        command: "agent.com".to_owned(),
        ..Setup::integration()
    };
    for (generation, typed) in ["agent.com", "agent", "AGENT"].into_iter().enumerate() {
        let spelt = invocation(&[typed]);
        let asked = EstablishRequest {
            executable: program.to_str().expect("a text path"),
            ..request(&setup, &spelt, &integration, 1 + generation as u64)
        };
        setup
            .backends
            .establish(&asked)
            .unwrap_or_else(|why| panic!("{typed}: {why}"));
        setup
            .backends
            .line_ended(PromptGeneration::new(1 + generation as u64));
    }
    // The shell finds `agent.com.exe` for the typed `agent.com` where no `agent.com` is beside it.
    let other = setup.directory.join("other");
    std::fs::create_dir_all(&other).expect("a directory");
    let found = other.join("agent.com.exe");
    std::fs::copy(stand_in_program(), &found).expect("a program stands in");
    let spelt = invocation(&["agent.com"]);
    let asked = EstablishRequest {
        executable: found.to_str().expect("a text path"),
        ..request(&setup, &spelt, &integration, 9)
    };
    setup
        .backends
        .establish(&asked)
        .unwrap_or_else(|why| panic!("agent.com found as agent.com.exe: {why}"));
}

/// KR-REQ-12.07: two packages whose integrated commands the platform reads as one name are both left
/// out, as two that spell it alike are, so a package cannot take a command another integrates by
/// spelling it another way. The control is a pair of packages whose commands are two names, which
/// both integrate.
#[cfg(windows)]
#[test]
fn kr_req_12_07_two_packages_whose_commands_are_one_name_integrate_neither() {
    let directory = private_directory("kcn");
    let launcher = directory.join(executable_name("kr-hook"));
    std::fs::copy(stand_in_program(), &launcher).expect("a launcher stands in");
    let package = |pair: &str, name: &'static str, executable: &'static str, command: &str| {
        let root = directory.join(pair).join(name);
        std::fs::create_dir_all(&root).expect("a store");
        fixture::package(
            &root,
            &launcher,
            &fixture::Shape {
                plugin_name: name,
                executable,
                integration: Some(fixture::declaration(command, &fixture::FLAGS, &[])),
                native_bridge: false,
                ..fixture::Shape::claude_code()
            },
        )
        .expect("the package is written")
    };

    let two_names = ConnectorSources::new();
    let refused = two_names.replace(vec![
        package("two", "claude-code", "claude", "claude"),
        package("two", "codex-cli", "codex", "codex"),
    ]);
    assert!(refused.is_empty(), "two commands integrate: {refused:?}");
    assert!(two_names.for_command("Claude.EXE").is_some());
    assert!(two_names.for_command("codex").is_some());

    let one_name = ConnectorSources::new();
    let refused = one_name.replace(vec![
        package("one", "claude-code", "claude", "claude"),
        package("one", "claude-shadow", "claude.exe", "claude.exe"),
    ]);
    assert_eq!(refused.len(), 2, "both packages are left out");
    assert!(one_name.for_command("claude").is_none());
    assert!(one_name.for_command("CLAUDE.exe").is_none());
    let _ = std::fs::remove_dir_all(&directory);
}

/// KR-REQ-12.07: the integration's flags are added whole or not at all. A run that leaves one out,
/// as the shell's answer does when the person typed that one, establishes nothing, so the command
/// runs as typed; one the person typed whole establishes with nothing added.
#[tokio::test]
async fn kr_req_12_07_the_flags_are_added_whole_or_not_at_all() {
    let setup = Setup::new();
    let integration = Setup::integration();
    let split = invocation_adding(&["claude", fixture::FLAGS[0]], &[fixture::FLAGS[1]]);
    setup
        .backends
        .establish(&request(&setup, &split, &integration, 1))
        .expect_err("a value added without its flag");
    assert!(setup.backends.root().is_none(), "nothing was created");
    let typed = invocation_adding(&["claude", fixture::FLAGS[0], fixture::FLAGS[1]], &[]);
    let answer = setup
        .backends
        .establish(&request(&setup, &typed, &integration, 2))
        .expect("the person typed the flags themselves");
    assert_eq!(registration_name(&answer), "registration.0.0");
}

/// A match rule that names the directory an executable is in holds the resolved executable to
/// it: the same name anywhere else establishes nothing.
///
/// KR-REQ-12.07, the part about an executable no match rule recognises: it establishes nothing, and
/// nothing is created for it.
#[tokio::test]
async fn an_executable_outside_the_directory_its_match_rule_names_establishes_nothing() {
    let shape = fixture::Shape {
        directory: &[".claude-local", "bin"],
        ..fixture::Shape::claude_code()
    };
    let integration = Setup::integration();
    let claude = invocation(&["claude"]);
    let inside = Setup::shaped(&shape, &[".claude-local", "bin", "claude"], |config| config);
    inside
        .backends
        .establish(&request(&inside, &claude, &integration, 1))
        .expect("the executable where the rule names it");
    let outside = Setup::shaped(&shape, &["bin", "claude"], |config| config);
    outside
        .backends
        .establish(&request(&outside, &claude, &integration, 1))
        .expect_err("the executable in a directory the rule does not name");
    assert!(outside.backends.root().is_none(), "nothing was created");
}

/// KR-REQ-12.07: a bypassed invocation exports nothing. The answer for an absolute path, a
/// disabled integration or an unmanaged shell names no backend, and so no variable, whatever the
/// worker established for the same words; an invocation the worker refuses gets no answer to
/// export from.
#[tokio::test]
async fn kr_req_12_07_a_bypassed_invocation_exports_nothing() {
    use kr_shell_integration::host::command::{InvocationContext, resolve};

    let setup = Setup::shaped(
        &fixture::Shape::gemini_cli(&["--kalareach-probe"]),
        &["bin", "gemini"],
        |config| config,
    );
    let integration = gemini(&["--kalareach-probe"]);
    let established = setup
        .backends
        .establish(&request(
            &setup,
            &invocation_adding(&["gemini"], &["--kalareach-probe"]),
            &integration,
            1,
        ))
        .expect("a backend is established");
    assert_eq!(
        recorded_variables(&established),
        [("GEMINI_CLI_NO_RELAUNCH".to_owned(), "true".to_owned())]
    );
    let managed = InvocationContext {
        managed_root_shell: true,
        interactive: true,
    };
    let disabled = CommandIntegration {
        enabled: false,
        ..integration.clone()
    };
    for (entry, context, argv) in [
        (&integration, managed, words(&["/usr/local/bin/gemini"])),
        (&disabled, managed, words(&["gemini"])),
        (
            &integration,
            InvocationContext {
                managed_root_shell: false,
                interactive: true,
            },
            words(&["gemini"]),
        ),
    ] {
        let resolution = resolve(std::slice::from_ref(entry), context, &argv);
        assert!(!resolution.establishes_backend(), "{argv:?}");
        let answer = resolution.to_answer(Some(established.clone()));
        assert!(
            answer.backend.0.is_none(),
            "{argv:?}: no backend, so no variable"
        );
        assert!(answer.added.is_empty(), "{argv:?}");
        assert!(answer.bypass.0.is_some(), "{argv:?}");
    }
    setup
        .backends
        .establish(&request(
            &setup,
            &invocation_adding(&["gemini"], &["--other"]),
            &gemini(&["--other"]),
            2,
        ))
        .expect_err("an invocation the worker refuses has nothing to export");
}

/// The session's entry for the Codex-shaped package: its command, and the flags it adds as it
/// declares them, the gateway's address among them.
fn codex_integration() -> CommandIntegration {
    CommandIntegration {
        plugin_id: kr_protocol::ids::PluginId::new("kalareach/codex").expect("a plugin identifier"),
        command: "codex".to_owned(),
        flags: words(&["--remote", "{gateway}"]),
        enabled: true,
    }
}

/// KR-REQ-12.07: an integration that declares a backend establishes nothing where it cannot be
/// served: a launch the package does not serve (an option typed, a word it does not list) is
/// refused by a reason that names it, and a plain launch is refused where no session holds the
/// server it would run, so each invocation runs as typed and nothing is created. The rule itself
/// is the package contract's, shown in the SDK; this is the worker's use of it.
#[tokio::test]
async fn kr_req_12_07_an_integration_that_declares_a_backend_establishes_nothing_and_says_why() {
    let setup = Setup::shaped(
        &fixture::Shape::codex_backend(),
        &["bin", "codex"],
        |config| config,
    );
    let integration = codex_integration();
    let refused = |typed: &[&str]| {
        let launch = invocation_adding(typed, &["--remote", "{gateway}"]);
        setup
            .backends
            .establish(&request(&setup, &launch, &integration, 1))
            .expect_err("no backend is established")
    };
    let why = refused(&["codex", "-c", "model=x"]);
    assert!(why.contains("\"-c\" is typed"), "{why}");
    assert!(why.ends_with("so this invocation runs as typed"), "{why}");
    let why = refused(&["codex", "exec", "task"]);
    assert!(
        why.contains("\"exec\" is not a word the integration applies to"),
        "{why}"
    );
    // A plain launch is served by a gateway where the host can run the server; these backends
    // belong to no session that could hold it, or are on a platform that runs none.
    for typed in [
        &["codex"][..],
        &["codex", "resume"],
        &["codex", "fork", "abc"],
    ] {
        let why = refused(typed);
        let reason = if cfg!(unix) {
            "keeps no record of its processes"
        } else {
            "this platform runs none"
        };
        assert!(why.contains(reason), "{typed:?}: {why}");
    }
    assert!(
        setup.established().is_empty(),
        "a refusal creates nothing: {:?}",
        setup.established()
    );
}

/// KR-REQ-07.45: a Windows build that cannot name the process at the other end of a Unix-domain
/// socket establishes nothing for an integration that declares a backend, and says why by name
/// before anything is made: the invocation runs as typed. The control call's failure is forced
/// here, so the case shows what a build that does not answer it does on a build that does, in the
/// words the probe itself writes.
#[cfg(windows)]
#[tokio::test]
async fn kr_req_07_45_a_build_that_cannot_name_a_sockets_peer_establishes_nothing_and_says_so() {
    let setup = Setup::shaped(
        &fixture::Shape::codex_backend(),
        &["bin", "codex"],
        |config| config,
    );
    let integration = codex_integration();
    let _forced = kr_worker::windows::uds::force_the_ioctl_to_fail("the answer names no process");
    let names_in = |directory: &std::path::Path| {
        let mut names: Vec<_> = std::fs::read_dir(directory)
            .expect("the runtime directory")
            .map(|entry| entry.expect("an entry").file_name())
            .collect();
        names.sort();
        names
    };
    let before = names_in(&setup.runtime);
    let launch = invocation_adding(&["codex"], &["--remote", "{gateway}"]);
    let why = setup
        .backends
        .establish(&request(&setup, &launch, &integration, 1))
        .expect_err("no backend is established where the build names no peer");
    assert!(why.contains("SIO_AF_UNIX_GETPEERPID"), "{why}");
    assert!(
        why.contains(&format!(
            "this Windows build ({})",
            kr_worker::windows::uds::windows_build()
        )),
        "{why}"
    );
    assert!(why.ends_with("so this invocation runs as typed"), "{why}");
    assert!(
        setup.backends.root().is_none(),
        "no directory was made for the session"
    );
    assert!(
        setup.established().is_empty(),
        "a refusal creates nothing: {:?}",
        setup.established()
    );
    assert_eq!(
        names_in(&setup.runtime),
        before,
        "nothing was made in the runtime directory"
    );
}

/// KR-REQ-07.45: an establish reads the answer the worker's own check kept, and runs no probe of its
/// own. The worker's start reads the process's one answer first, as a Windows worker does; the
/// count of probes that ran is then the same after an establish, and the establish's refusal, where
/// it has one, is not the probe's.
#[cfg(windows)]
#[tokio::test]
async fn kr_req_07_45_an_establish_reads_the_answer_the_workers_check_kept() {
    let setup = Setup::shaped(
        &fixture::Shape::codex_backend(),
        &["bin", "codex"],
        |config| config,
    );
    let integration = codex_integration();
    assert_eq!(
        kr_worker::peer_check::PeerCheck::start().report().await,
        Some(kr_protocol::worker::GatewayPeerCheck::Passed),
        "the worker's check read the build's answer"
    );
    let kept = kr_worker::windows::uds::probe_runs();
    assert_eq!(kept, 1, "one probe ran for the process");
    let launch = invocation_adding(&["codex"], &["--remote", "{gateway}"]);
    let why = setup
        .backends
        .establish(&request(&setup, &launch, &integration, 1))
        .expect_err("no gateway is run on this platform yet");
    assert_eq!(
        why,
        format!(
            "{} declares a backend, and this platform runs none, so this invocation runs as typed",
            integration.plugin_id
        ),
        "the answer the check kept was a pass, so the refusal is the platform's and not the probe's"
    );
    assert_eq!(
        kr_worker::windows::uds::probe_runs(),
        kept,
        "an establish reads the kept answer and runs no probe"
    );
}

/// Gives the program a launcher is started from the role it plays; it does nothing in an ordinary
/// run.
#[cfg(windows)]
#[test]
fn the_launcher_fixture_plays_its_role() {
    windows_launcher::play_when_asked();
}

/// The file the program a launcher fixture creates leaves in its directory when it runs.
#[cfg(windows)]
const RAN: &str = "ran";

/// The file the program leaves when it has been released and has ended on its own.
#[cfg(windows)]
const DONE: &str = "done";

/// The file the case makes to release the program, which goes on until it is there.
#[cfg(windows)]
const RELEASE: &str = "release";

/// How long a held program is watched for a sign that it has run, which has to stay well inside the
/// backend's own wait for the launcher to say it started the program.
#[cfg(windows)]
const HELD_FOR: std::time::Duration = std::time::Duration::from_secs(1);

/// How long the backend is held after it has read `going`, so that the commit comes after a time
/// the case chose.
#[cfg(windows)]
const BACKEND_PAUSE: std::time::Duration = std::time::Duration::from_millis(500);

/// The launcher fixture connects to the backend's launch record address, presents itself with an
/// environment, is admitted, creates a program held and names it in `going`, and reads the backend's
/// commit under its own clock, counted from before `going` was written. The backend is held for a
/// time the case chose after it reads `going`, and the clock counts that time. The program has not
/// run when the commit is read, runs once the fixture starts it, goes on until the case releases
/// it, and the launcher, which waits for it, ends when it does.
#[cfg(windows)]
#[tokio::test]
async fn the_fixture_reads_a_commit_on_the_launchers_clock() {
    use windows_launcher::{Admission, Answer, COMMIT_DEADLINE, Launch, Launcher};

    let setup = Setup::new();
    setup.admit();
    let integration = Setup::integration();
    let claude = invocation(&["claude", "--resume"]);
    let answer = setup
        .backends
        .establish(&request(&setup, &claude, &integration, 1))
        .expect("a backend is established");
    let registration = PathBuf::from(&answer.environment[0].value);
    let mut launch = Launch::new(&registration, &setup.executable, &claude.arguments);
    launch.directory.clone_from(&setup.directory);
    launch
        .environment
        .push(("KR_FIXTURE_PRESENTED".to_owned(), "yes".to_owned()));
    // When it runs, the program leaves a file in its directory, goes on until the case makes the
    // release file, and then leaves a second file.
    launch.program_arguments = Some(vec![
        "/d".to_owned(),
        "/c".to_owned(),
        format!(
            "copy NUL {RAN} & (for /L %i in (1,1,600) do @if not exist {RELEASE} ping -n 2 127.0.0.1 > NUL) & copy NUL {DONE}"
        ),
    ]);
    let mark = setup.directory.join(RAN);
    let released = setup.directory.join(RELEASE);
    let done = setup.directory.join(DONE);

    // The backend is held after it reads `going`, and let go after a time the case chose. A
    // launcher that is over before the backend has come goes on to the checks below.
    let (arrived, release) = setup.backends.pause_before_showing();
    let mut launcher = Launcher::start(&launch);
    let played = {
        let played = launcher.played();
        tokio::pin!(played);
        tokio::select! {
            played = &mut played => played,
            reached = arrived => {
                reached.expect("the launch reaches the backend and waits there");
                tokio::time::sleep(BACKEND_PAUSE).await;
                release.send(()).expect("the backend is let go");
                played.await
            }
        }
    };
    assert_eq!(played.admission, Admission::Admitted, "{played:?}");
    assert_eq!(
        played.answer,
        Some(Answer::Committed),
        "{played:?}; the backend recorded: {:?}",
        setup.backends.launch_failure_of(PromptGeneration::new(1))
    );
    assert!(
        played.after >= BACKEND_PAUSE,
        "the launcher's clock counted the time the backend was held: {played:?}"
    );
    assert!(
        played.in_time(),
        "the commit was read within the launcher's {COMMIT_DEADLINE:?}: {played:?}"
    );

    // The program the fixture created and named is held: it exists, and it has not run.
    let program = played.program.expect("the fixture named a program");
    let identity = kr_ipc::identity::process_start_identity(program).expect("a process");
    assert_eq!(
        kr_ipc::identity::process_state(&identity),
        kr_ipc::identity::ProcessState::Running,
        "the program was created and is held, so it has not ended"
    );
    let watched = std::time::Instant::now() + HELD_FOR;
    while std::time::Instant::now() < watched {
        assert!(
            !mark.exists(),
            "the program ran before the launcher started it, so it was not held"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    // It runs once the launcher starts it.
    launcher.resume().await;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !mark.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the program ran after the launcher started it"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    // The launcher waits for the program it started, and ends when the program does.
    assert!(
        !launcher.has_ended(),
        "the launcher waits for the program it started"
    );

    // The case releases the program, which ends on its own, and the launcher ends when it does.
    std::fs::write(&released, b"").expect("the program is released");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !done.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the program ended on its own once it was released"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !launcher.has_ended() {
        assert!(
            std::time::Instant::now() < deadline,
            "the launcher ended when the program it waited for did"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        kr_ipc::identity::process_state(&identity),
        kr_ipc::identity::ProcessState::Ended,
        "the program the launcher waited for has ended"
    );
    launcher.end().await;
}

/// A program a case watches and has to leave ended: it is ended by its identity, which the system
/// checks against its start, when this is dropped, and waited for at most ten seconds, so that a
/// case that fails leaves nothing running.
#[cfg(windows)]
struct EndsWhenDropped(ProcessStartIdentity);

#[cfg(windows)]
impl Drop for EndsWhenDropped {
    fn drop(&mut self) {
        let _ = kr_ipc::identity::stop_process(&self.0, kr_ipc::identity::Stop::Kill);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while kr_ipc::identity::process_state(&self.0) != kr_ipc::identity::ProcessState::Ended
            && std::time::Instant::now() < until
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

/// A launcher that stops after it created its program and before the backend has shown the program
/// leaves no held program: the program ends with the launcher, because its job is all that can end
/// it. The backend is held where it has read the program's name and not yet looked at it, so nothing
/// of the backend's can end the program.
#[cfg(windows)]
#[tokio::test]
async fn a_program_the_fixture_created_ends_with_the_launcher_when_the_backend_never_showed_it() {
    use windows_launcher::{Launch, Launcher};

    let setup = Setup::new();
    setup.admit();
    let integration = Setup::integration();
    let claude = invocation(&["claude", "--resume"]);
    let answer = setup
        .backends
        .establish(&request(&setup, &claude, &integration, 1))
        .expect("a backend is established");
    let registration = PathBuf::from(&answer.environment[0].value);
    let mut launch = Launch::new(&registration, &setup.executable, &claude.arguments);
    launch.directory.clone_from(&setup.directory);
    let (arrived, release) = setup.backends.pause_before_showing();

    let mut launcher = Launcher::start(&launch);
    let program = launcher.program().await;
    let identity = kr_ipc::identity::process_start_identity(program).expect("a process");
    // Ended after the check below, whatever it finds. The check is that the launcher's job ended
    // the program, so nothing here ends it before then.
    let _ends = EndsWhenDropped(identity.clone());
    tokio::time::timeout(std::time::Duration::from_secs(60), arrived)
        .await
        .expect("the launch reaches the backend before its program is shown")
        .expect("and waits there");
    assert_eq!(
        kr_ipc::identity::process_state(&identity),
        kr_ipc::identity::ProcessState::Running,
        "the program was created and is held, so it has not ended"
    );

    launcher.kill();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while kr_ipc::identity::process_state(&identity) != kr_ipc::identity::ProcessState::Ended {
        assert!(
            std::time::Instant::now() < deadline,
            "the program ended with the launcher that created it, which only its job could end"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    // The backend goes on and finishes with the program, which has ended, so that it holds nothing
    // of the case's folder when the case ends.
    let _ = release.send(());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while setup
        .backends
        .launch_failure_of(PromptGeneration::new(1))
        .is_none()
    {
        assert!(
            std::time::Instant::now() < deadline,
            "the backend recorded why the launch of a program that had ended did not go"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let directory = setup.directory.clone();
    drop(setup);
    // The backend lets go of the file it holds as its tasks end, which is after the setup has closed
    // it, and the setup's thread removes the folder when they have.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while directory.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the case removed what it made in the temporary folder"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// A program that was created held and has no job yet is ended and collected when what holds it is
/// dropped, as it is when its placement in a job fails.
#[cfg(windows)]
#[test]
fn a_held_program_that_no_job_took_is_ended_when_it_is_dropped() {
    let mut command = std::process::Command::new(stand_in_program());
    command
        .args(["/d", "/c", "ping -n 60 127.0.0.1 > NUL"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let held =
        windows_launcher::HeldProgram::start(&mut command).expect("the program is created held");
    let identity = kr_ipc::identity::process_start_identity(held.id()).expect("a process");
    // Ended after the checks below if the guard did not end it.
    let _ends = EndsWhenDropped(identity.clone());
    assert_eq!(
        kr_ipc::identity::process_state(&identity),
        kr_ipc::identity::ProcessState::Running,
        "the program was created and is held, so it has not ended"
    );

    drop(held);
    assert_eq!(
        kr_ipc::identity::process_state(&identity),
        kr_ipc::identity::ProcessState::Ended,
        "the program was ended and collected when what held it was dropped"
    );
}

/// A backend that refuses what a launcher presents tells the launcher why, in place of its admission,
/// once the launcher's credential has authenticated, and the fixture says so: it presents an argument
/// vector the backend did not answer and reads the frame that says the launch is not committed, with
/// the reason the backend keeps in its own record, creates nothing and goes no further. The backend
/// writes the frame before it lets the connection go, so the frame is what the launcher reads first.
/// A refusal to an authenticated launcher is written within its bound of 250 ms, and this fixture,
/// which answers at once, must see it; a write that fails or waits longer leaves the launcher a
/// closed connection, as one that did not authenticate gets from the start.
#[cfg(windows)]
#[tokio::test]
async fn the_fixture_reads_the_reason_when_the_backend_refuses_its_hello() {
    use windows_launcher::{Admission, Launch, Launcher};

    let setup = Setup::new();
    let integration = Setup::integration();
    let claude = invocation(&["claude", "--resume"]);
    let answer = setup
        .backends
        .establish(&request(&setup, &claude, &integration, 1))
        .expect("a backend is established");
    let registration = PathBuf::from(&answer.environment[0].value);
    let mut arguments = claude.arguments.clone();
    arguments.push("--another".to_owned());
    let launch = Launch::new(&registration, &setup.executable, &arguments);

    let mut launcher = Launcher::start(&launch);
    let played = launcher.played().await;
    let reason = "the argument vector presented is not the one this backend answered";
    assert_eq!(
        played.admission,
        Admission::Refused(reason.to_owned()),
        "{played:?}"
    );
    assert_eq!(
        setup
            .backends
            .launch_failure_of(PromptGeneration::new(1))
            .as_deref(),
        Some(reason),
        "the backend's own record says why"
    );
    assert_eq!(
        played.program, None,
        "no program is created for a launcher that was refused"
    );
    assert_eq!(played.answer, None);
}

/// The code a failed file operation reports when the file is shared for readers only.
#[cfg(windows)]
const SHARING_VIOLATION: i32 = 32;

/// A Windows launch is held to the file object that was hashed, so the executable is held before the
/// directory is opened and before the file is hashed: while the reading waits to open the
/// directory, nothing can rename, delete, write or copy over the executable.
///
/// The case stops the reading where it opens the directory, which comes after the hold and before
/// the hash, and tries each of those on the executable from another handle. A file beside it that is
/// not held takes the same operations, so what refused the executable is the hold.
#[cfg(windows)]
#[tokio::test]
async fn a_windows_backend_holds_its_executable_before_it_opens_the_directory() {
    let setup = Setup::new();
    // A connector granted the files of the directory the launch is resolved in, so that the reading
    // opens that directory.
    let reading = fixture::reading(setup.source.clone());
    let refused = setup.backends.sources().replace(vec![reading]);
    assert!(
        refused.is_empty(),
        "the connector is installed again: {refused:?}"
    );
    // The file beside the executable is made before the backend is, so that only the operations on
    // the executable itself come after the reading has reached the directory.
    let beside = setup.executable.with_file_name("beside.exe");
    std::fs::copy(stand_in_program(), &beside).expect("a file beside the executable");
    let integration = Setup::integration();
    let claude = invocation(&["claude", "--resume"]);
    let (arrived, release) = setup.backends.pause_before_opening_the_directory();
    setup
        .backends
        .establish(&request(&setup, &claude, &integration, 1))
        .expect("a backend is established");
    arrived
        .recv_timeout(std::time::Duration::from_secs(60))
        .expect("the reading comes to the directory's open");

    assert!(
        std::fs::rename(&beside, &setup.executable).is_err(),
        "a rename over the executable is refused"
    );
    let refused_for_sharing = |result: std::io::Result<()>| {
        result
            .expect_err("the held executable is refused")
            .raw_os_error()
            == Some(SHARING_VIOLATION)
    };
    assert!(
        refused_for_sharing(std::fs::remove_file(&setup.executable)),
        "a delete of the executable is refused"
    );
    assert!(
        refused_for_sharing(
            std::fs::OpenOptions::new()
                .write(true)
                .open(&setup.executable)
                .map(drop)
        ),
        "a write of the executable is refused"
    );
    // Control: the file beside it is not held, and a rename lands on it.
    let moved = setup.executable.with_file_name("moved.exe");
    std::fs::rename(&beside, &moved).expect("a file that is not held moves");
    release.send(()).expect("the reading is let go");
}
