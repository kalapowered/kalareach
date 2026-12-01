//! What a managed zsh session with a command typed into it queues in the description host.
//!
//! The daemon runs in this process with no description model and no inference program on the
//! machine, so the host pauses because the model's files are not here and nothing is ever loaded;
//! a description job queues in every pause state. Five managed zsh sessions each have the writer's
//! command line typed into the shell, which is how the shell's own hook reports a command and its
//! directory to the host, and one session that only echoes has no integration. Each session is
//! read through `session.describe`, and the host's own counts are printed beside them.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kr_controller::service::{Controller, ControllerSetup};
use kr_controller::supervision::DetachedSupervisor;
use kr_crypto::store::{StoreSelection, open_store_in};
use kr_ipc::client::LocalClient;
use kr_ipc::endpoint::Listener;
use kr_ipc::paths::Endpoint;
use kr_ipc::testing::started_environment::StartedEnvironment;
use kr_ipc::verify::ControllerIdentity;
use kr_protocol::attachment::{
    AttachMode, AttachmentCapability, SessionAttachParams, SessionAttachResult,
};
use kr_protocol::describe::{SessionDescribeParams, SessionDescribeResult};
use kr_protocol::envelope::{ActionTarget, ControlFrame};
use kr_protocol::ids::{
    ActionId, AttachmentId, BuildId, EnvironmentId, InputLeaseEpoch, InputSequence, SessionEpoch,
    SessionId,
};
use kr_protocol::input::{InputAcquireParams, InputAcquireResult, InputContent, InputWriteParams};
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::Method;
use kr_protocol::recovery::{EventStream, EventsSubscribeParams};
use kr_protocol::scalars::{Bytes, CanonicalSet, Nullable};
use kr_protocol::session::{Presentation, SessionCreateParams, SessionCreateResult, ShellMode};
use kr_shell_integration::contract::qualification::ShellKind;
use kr_shell_integration::host::package::PackageSet;
use kr_shell_integration::host::startup::{ENTRY_WRITTEN, EntryRecord, HomeLayout, entry, install};

#[path = "../../../crates/kr-controller/tests/teardown/mod.rs"]
mod teardown;

/// How many managed sessions have the writer typed into them.
const MANAGED_SESSIONS: usize = 5;

/// The rate, in bytes a second, the typed command line gives the writer.
const WRITER_RATE: u64 = 1024;

/// The name the writer's program has, which a title that names it contains.
const WRITER_NAME: &str = "kr-perf-writer";

/// How long any single call to the daemon may take.
const LIVENESS: Duration = Duration::from_secs(120);

/// How long, after the last create, every managed session is given to show a queued job.
const QUEUED_WITHIN: Duration = Duration::from_secs(60);

/// Two of the host's debounce periods, which the sessions are then left for before they are read
/// again.
const SETTLE: Duration = Duration::from_secs(5);

/// The root program of the session that only echoes: it reads what it is sent and writes it back,
/// with no shell and so no shell integration.
const ECHO_ROOT: &str = "#!/bin/sh\nstty raw -echo\nprintf 'kr-ready.'\nexec cat\n";

fn build() -> BuildId {
    BuildId::new("kr-perf/0").expect("a build identifier")
}

/// Waits for `future` for at most [`LIVENESS`], so a daemon that holds a connection open without
/// answering ends the case with a named failure and its cleanup still runs.
async fn within<T>(
    what: &str,
    future: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    tokio::time::timeout(LIVENESS, future)
        .await
        .map_err(|_| format!("{what} did not answer within {LIVENESS:?}"))?
}

/// Finds one of the release build's programs beside this test.
fn built(name: &str) -> PathBuf {
    let mut directory = std::env::current_exe().expect("this test's own path");
    directory.pop();
    if directory.file_name().is_some_and(|last| last == "deps") {
        directory.pop();
    }
    let program = directory.join(name);
    assert!(
        program.is_file(),
        "{} is not built: build the release profile's programs first",
        program.display()
    );
    program
}

/// The managed zsh package this machine has.
struct ManagedZsh {
    /// The prefix the package is installed under, which the daemon is told to resolve from.
    prefix: PathBuf,
    /// The build the prefix's pointer names.
    identity: String,
}

/// The prefix packages are installed under: `KR_SHELL_PACKAGES`, then `KR_SHELL_PREFIX`, then the
/// default for this platform.
fn package_prefix() -> PathBuf {
    for variable in ["KR_SHELL_PACKAGES", "KR_SHELL_PREFIX"] {
        if let Some(value) = std::env::var_os(variable).filter(|value| !value.is_empty()) {
            return PathBuf::from(value);
        }
    }
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    if let Some(cache) = std::env::var_os("XDG_CACHE_HOME").filter(|value| !value.is_empty()) {
        PathBuf::from(cache).join("kalareach/shells")
    } else {
        home.join(".cache/kalareach/shells")
    }
}

/// Finds the managed zsh package: its pointer, its identity record and the binary the record names.
fn managed_zsh() -> Result<ManagedZsh, String> {
    let prefix = package_prefix();
    let pointer = prefix.join("zsh").join("current");
    let identity = std::fs::read_to_string(&pointer)
        .map_err(|error| format!("{}: {error}", pointer.display()))?
        .trim()
        .to_owned();
    let record_path = prefix
        .join("zsh")
        .join(&identity)
        .join("kr-shell-identity.json");
    let record: serde_json::Value = std::fs::read(&record_path)
        .map_err(|error| format!("{}: {error}", record_path.display()))
        .and_then(|bytes| {
            serde_json::from_slice(&bytes)
                .map_err(|error| format!("{}: {error}", record_path.display()))
        })?;
    let executable = record["shell"]["executable"]
        .as_str()
        .map(PathBuf::from)
        .ok_or_else(|| format!("{} names no executable", record_path.display()))?;
    if !executable.is_file() {
        return Err(format!("{} is not installed", executable.display()));
    }
    Ok(ManagedZsh { prefix, identity })
}

/// Records the install of zsh's startup entry for the sessions' home, as `kr shell install` leaves
/// it: the entry in the home's `.zshrc`, which sources the package's own startup file, and that
/// file in the installation's record. A managed create is refused without it, because a shell that
/// never read the entry would never open its bridge to the session.
fn install_the_startup_entry(tree: &teardown::Tree, shell_packages: &Path) {
    let packages = PackageSet::discover_release(shell_packages).expect("the installed packages");
    let package = packages.select(Some("zsh")).expect("the zsh package");
    let layout = HomeLayout {
        home: StartedEnvironment::within(tree.root()).home().to_path_buf(),
        zdotdir: None,
        xdg_config_home: None,
        powershell: None,
    };
    let targets = layout.targets(ShellKind::Zsh);
    let files: Vec<PathBuf> = targets.iter().map(|target| target.path.clone()).collect();
    let record = EntryRecord::in_state_directory(tree.environment().state_root());
    let root = tree.root();
    let writers =
        kr_ipc::install::hold_writers(&kr_ipc::install::Writing::in_roots(root, root), &mut || {})
            .expect("a test outside a store holds nothing");
    let permit = writers.permit(&ENTRY_WRITTEN).expect("permitted");
    let held = record.hold(&permit).expect("holds the record");
    held.add(ShellKind::Zsh, &files).expect("records the files");
    for target in &targets {
        let body = entry(target, &package.startup_entry(), false).expect("the path is text");
        install(&target.path, &body, &target.placement, &record).expect("the entry goes in");
    }
}

struct Host {
    /// The host tree, which ends every process its daemon started before it goes. Declared first,
    /// so it goes before the daemon does.
    temp: teardown::Tree,
    environment_id: EnvironmentId,
    controller: Arc<Controller>,
    writer: PathBuf,
    echo_root: PathBuf,
}

/// Starts the daemon in this process, with the managed packages under `shell_packages`, with no
/// model and no inference program placed.
async fn host(shell_packages: PathBuf) -> Host {
    let temp = teardown::Tree::create();
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    // Every program on the internal disk, and each started once here, so the operating system's
    // check of a new executable is in no wait below.
    let worker = temp.root().join("kr-worker");
    kr_ipc::testing::place_and_start_once(&built("kr-worker"), &worker, &["--version"]);
    let writer = temp.root().join(WRITER_NAME);
    kr_ipc::testing::place_and_start_once(&built(WRITER_NAME), &writer, &["--version"]);
    let echo_root = temp.root().join("echo-root");
    kr_ipc::testing::place_script(&echo_root, ECHO_ROOT);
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
        supervisor: temp.supervisor(Box::new(DetachedSupervisor::new())),
        worker_program: worker,
        build_id: build(),
        release: "0".to_owned(),
        shell_packages: Some(shell_packages.clone()),
        terminal: Box::new(kr_controller::supervision::NoTerminal),
    })
    .await
    .expect("the daemon starts");
    let rendezvous = Listener::bind(&environment.rendezvous_endpoint().expect("an endpoint"))
        .expect("binds the rendezvous");
    let clients = Listener::bind(&environment.controller_endpoint().expect("an endpoint"))
        .expect("binds the client endpoint");
    tokio::spawn(Arc::clone(&controller).serve_rendezvous(rendezvous));
    tokio::spawn(Arc::clone(&controller).serve_clients(clients));
    install_the_startup_entry(&temp, &shell_packages);
    Host {
        temp,
        environment_id,
        controller,
        writer,
        echo_root,
    }
}

impl Host {
    fn daemon(&self) -> Result<Endpoint, String> {
        self.temp
            .environment()
            .controller_endpoint()
            .map_err(|error| format!("the daemon's endpoint: {error}"))
    }

    fn target(&self, session_id: SessionId) -> ActionTarget {
        ActionTarget {
            environment_id: self.environment_id,
            session_id: Nullable::some(session_id),
            session_epoch: Nullable::some(SessionEpoch::V1),
            application_instance_id: Nullable::null(),
            agent_binding_revision: Nullable::null(),
        }
    }

    /// Creates a session whose root program is `shell`, in `mode`.
    async fn create(&self, mode: ShellMode, shell: &str) -> Result<SessionCreateResult, String> {
        let endpoint = self.daemon()?;
        within("a session create", async {
            let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
                .await
                .map_err(|error| format!("connect to the daemon: {error}"))?;
            client
                .mutate(
                    Method::SessionCreate,
                    ActionId::new(kr_ipc::new_uuid()),
                    ActionTarget::environment(self.environment_id),
                    &SessionCreateParams {
                        environment_id: self.environment_id,
                        presentation: Presentation::Attach,
                        shell: Nullable::some(shell.to_owned()),
                        shell_mode: mode,
                        cwd: Nullable::some(self.temp.root().display().to_string()),
                        dimensions: Nullable::null(),
                        worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
                        palette: Nullable::null(),
                        environment_snapshot: vec![kr_protocol::session::EnvironmentVariable {
                            name: "PATH".to_owned(),
                            value: "/usr/bin:/bin".to_owned(),
                        }]
                        .into_iter()
                        .chain(StartedEnvironment::within(self.temp.root()).snapshot_home())
                        .collect(),
                        launch_profile: kr_protocol::session::LaunchProfile::default(),
                        terminal: Nullable::null(),
                    },
                )
                .await
                .map_err(|error| format!("the create call: {error}"))?
                .map_err(|error| format!("the daemon refused a create: {error}"))?
                .to_typed()
                .map_err(|error| format!("the create result: {error}"))
        })
        .await
    }

    /// Reads one session's title and description at the daemon's local socket.
    async fn describe(
        &self,
        client: &mut LocalClient,
        session_id: SessionId,
    ) -> Result<SessionDescribeResult, String> {
        within("a session describe", async {
            client
                .request(
                    Method::SessionDescribe,
                    &SessionDescribeParams { session_id },
                )
                .await
                .map_err(|error| format!("the describe call: {error}"))?
                .map_err(|error| format!("the describe was refused: {error}"))?
                .to_typed()
                .map_err(|error| format!("the describe result: {error}"))
        })
        .await
    }
}

/// One attachment to one session, subscribed to its output, holding the session's input lease.
struct View {
    client: LocalClient,
    session_id: SessionId,
    attachment_id: AttachmentId,
    lease: InputLeaseEpoch,
    sequence: u64,
}

impl View {
    /// Attaches to the session `created` names, subscribes to its output and takes its input.
    async fn attach(host: &Host, created: &SessionCreateResult) -> Result<Self, String> {
        let session_id = created.session.session_id;
        let endpoint = Endpoint::from_path(
            created
                .endpoint
                .as_ref()
                .ok_or_else(|| "a live session has an endpoint".to_owned())?,
        )
        .map_err(|error| format!("a session's endpoint: {error}"))?;
        let target = host.target(session_id);
        within("an attachment", async {
            let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
                .await
                .map_err(|error| format!("connect to a worker: {error}"))?;
            let mut requested = CanonicalSet::new();
            requested.insert(AttachmentCapability::ObserveTerminal);
            requested.insert(AttachmentCapability::Input);
            let attached: SessionAttachResult = client
                .mutate(
                    Method::SessionAttach,
                    ActionId::new(kr_ipc::new_uuid()),
                    target.clone(),
                    &SessionAttachParams {
                        session_id,
                        mode: AttachMode::Terminal,
                        claim_geometry: false,
                        dimensions: Nullable::some(
                            kr_protocol::session::INVISIBLE_DEFAULT_DIMENSIONS,
                        ),
                        terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                        requested,
                    },
                )
                .await
                .map_err(|error| format!("the attach call: {error}"))?
                .map_err(|error| format!("the attach failed: {error}"))?
                .to_typed()
                .map_err(|error| format!("the attach result: {error}"))?;
            let attachment_id = attached.attachment.attachment_id;
            let mut streams = CanonicalSet::new();
            streams.insert(EventStream::Output);
            client
                .request(
                    Method::EventsSubscribe,
                    &EventsSubscribeParams {
                        session_id,
                        attachment_id,
                        streams,
                        from_cursor: Nullable::null(),
                    },
                )
                .await
                .map_err(|error| format!("the subscribe call: {error}"))?
                .map_err(|error| format!("the subscription failed: {error}"))?;
            let acquired: InputAcquireResult = client
                .mutate(
                    Method::InputAcquire,
                    ActionId::new(kr_ipc::new_uuid()),
                    target.clone(),
                    &InputAcquireParams {
                        session_id,
                        attachment_id,
                        expected_epoch: Nullable::null(),
                    },
                )
                .await
                .map_err(|error| format!("the input call: {error}"))?
                .map_err(|error| format!("the input lease was refused: {error}"))?
                .to_typed()
                .map_err(|error| format!("the input lease: {error}"))?;
            Ok(Self {
                client,
                session_id,
                attachment_id,
                lease: acquired.lease.epoch,
                sequence: 0,
            })
        })
        .await
    }

    /// Writes `bytes` as input, as a person typing them would.
    #[expect(
        dead_code,
        reason = "the helper that types the writer's command line does not send it yet"
    )]
    async fn type_in(&mut self, bytes: &[u8]) -> Result<(), String> {
        let params = InputWriteParams {
            session_id: self.session_id,
            attachment_id: self.attachment_id,
            epoch: self.lease,
            sequence: InputSequence::new(self.sequence),
            input: InputContent::Bytes {
                bytes: Bytes::new(bytes.to_vec()),
            },
        };
        self.sequence += 1;
        within("an input write", async {
            self.client
                .request(Method::InputWrite, &params)
                .await
                .map_err(|error| format!("the write call: {error}"))?
                .map_err(|error| format!("the write was refused: {error}"))
                .map(|_| ())
        })
        .await
    }

    /// Reads everything the session sends this view until the connection ends, as a terminal
    /// attached to the session does, so that the view never holds the session back.
    fn read_all(mut self) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            while let Ok(frame) = self.client.recv().await {
                let _: ControlFrame = frame;
            }
        })
    }
}

/// The command line that starts the writer, as a person types it into a shell.
fn writer_command(writer: &Path) -> String {
    format!("'{}' {WRITER_RATE}\n", writer.display())
}

/// Types the writer's command line into the shell `view` is attached to, and returns the line.
async fn type_the_writer(_view: &mut View, writer: &Path) -> Result<String, String> {
    Ok(writer_command(writer))
}

/// One session as `session.describe` shows it.
struct Standing {
    kind: &'static str,
    session_id: SessionId,
    described: SessionDescribeResult,
}

impl Standing {
    fn queued(&self) -> bool {
        self.described.queued_age_ms.0.is_some()
    }

    fn line(&self) -> String {
        let described = &self.described;
        format!(
            "{} session {}: queued_age_ms {:?}, title {:?} ({:?}), provenance {:?}, state {:?}, paused {:?}",
            self.kind,
            self.session_id,
            described.queued_age_ms.0.map(|age| age.get()),
            described.title,
            described.source,
            described.provenance.0,
            described.state,
            described.paused.0,
        )
    }
}

/// Reads every session in `sessions` once.
async fn read_all(
    host: &Host,
    client: &mut LocalClient,
    sessions: &[(&'static str, SessionId)],
) -> Result<Vec<Standing>, String> {
    let mut standings = Vec::with_capacity(sessions.len());
    for &(kind, session_id) in sessions {
        standings.push(Standing {
            kind,
            session_id,
            described: host.describe(client, session_id).await?,
        });
    }
    Ok(standings)
}

/// The sessions' lines and the host's own counts, as one block of text.
fn table(host: &Host, standings: &[Standing]) -> String {
    let mut text = String::new();
    for standing in standings {
        text.push_str(&standing.line());
        text.push('\n');
    }
    let figures = host
        .controller
        .descriptions()
        .figures()
        .expect("the daemon runs the description host");
    text.push_str(&format!(
        "host: jobs.replaced {}, jobs.dropped_answers {}, sessions {}, jobs {:?}\n",
        figures.jobs.replaced, figures.jobs.dropped_answers, figures.sessions, figures.jobs
    ));
    text
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "starts a daemon and real shells; runs on the build host in a namespace of its own"]
async fn a_managed_session_with_a_typed_writer_queues_one_description_job() {
    if cfg!(target_os = "macos") {
        println!("not run here: this host does not run the inference program");
        return;
    }
    let package = match managed_zsh() {
        Ok(package) => package,
        Err(reason) => {
            assert!(
                std::env::var("KR_REQUIRE_SHELL_PACKAGES").is_ok_and(|value| value == "1"),
                "the managed zsh package is required and is not here: {reason}"
            );
            println!("skipped: no managed zsh package");
            println!("({reason})");
            return;
        }
    };
    println!(
        "probe: managed zsh package prefix {} (build {})",
        package.prefix.display(),
        package.identity
    );

    let host = host(package.prefix.clone()).await;
    println!(
        "probe: conditions as the daemon reads them: {:?}",
        kr_describe::resource::platform::read_conditions()
    );

    // Five managed zsh sessions, then the one that echoes.
    let mut managed = Vec::with_capacity(MANAGED_SESSIONS);
    for _ in 0..MANAGED_SESSIONS {
        managed.push(
            host.create(ShellMode::Managed, "zsh")
                .await
                .unwrap_or_else(|failure| panic!("a managed session: {failure}")),
        );
    }
    let echo_root = host.echo_root.display().to_string();
    let echoing = host
        .create(ShellMode::NativeCompat, &echo_root)
        .await
        .unwrap_or_else(|failure| panic!("the echoing session: {failure}"));

    // Each managed session gets a view and the writer's command line typed into its shell; the
    // echoing session gets a view and nothing typed. Every view then reads what it is sent.
    let mut readers = Vec::new();
    let mut typed = String::new();
    for created in &managed {
        let mut view = View::attach(&host, created)
            .await
            .unwrap_or_else(|failure| panic!("a managed session's view: {failure}"));
        typed = type_the_writer(&mut view, &host.writer)
            .await
            .unwrap_or_else(|failure| panic!("typing the writer: {failure}"));
        readers.push(view.read_all());
    }
    readers.push(
        View::attach(&host, &echoing)
            .await
            .unwrap_or_else(|failure| panic!("the echoing session's view: {failure}"))
            .read_all(),
    );
    println!("probe: writer command line as typed: {typed:?}");

    let mut sessions: Vec<(&'static str, SessionId)> = managed
        .iter()
        .map(|created| ("managed", created.session.session_id))
        .collect();
    sessions.push(("echoing", echoing.session.session_id));
    let mut client = LocalClient::connect(
        &host.daemon().expect("the daemon's endpoint"),
        LocalClientKind::Cli,
        build(),
    )
    .await
    .expect("connect to the daemon");

    // Up to a minute for every managed session to show a queued job, then two debounce periods,
    // then the same reading again.
    let began = Instant::now();
    let mut first = read_all(&host, &mut client, &sessions)
        .await
        .unwrap_or_else(|failure| panic!("reading the sessions: {failure}"));
    while !first
        .iter()
        .filter(|standing| standing.kind == "managed")
        .all(Standing::queued)
        && began.elapsed() < QUEUED_WITHIN
    {
        tokio::time::sleep(Duration::from_millis(250)).await;
        first = read_all(&host, &mut client, &sessions)
            .await
            .unwrap_or_else(|failure| panic!("reading the sessions: {failure}"));
    }
    println!(
        "probe: first reading, {:?} after the sessions were made:\n{}",
        began.elapsed(),
        table(&host, &first)
    );
    tokio::time::sleep(SETTLE).await;
    let last = read_all(&host, &mut client, &sessions)
        .await
        .unwrap_or_else(|failure| panic!("reading the sessions: {failure}"));
    let shown = table(&host, &last);
    println!("probe: second reading, {SETTLE:?} later:\n{shown}");

    // Everything the case started ends through the host tree's own teardown.
    for reader in &readers {
        reader.abort();
    }

    let unqueued: Vec<SessionId> = last
        .iter()
        .filter(|standing| standing.kind == "managed" && !standing.queued())
        .map(|standing| standing.session_id)
        .collect();
    assert!(
        unqueued.is_empty(),
        "STOP: managed sessions {unqueued:?} hold no queued job when the guard ends\n{shown}"
    );
    let untitled: Vec<SessionId> = last
        .iter()
        .filter(|standing| {
            standing.kind == "managed" && !standing.described.title.contains(WRITER_NAME)
        })
        .map(|standing| standing.session_id)
        .collect();
    assert!(
        untitled.is_empty(),
        "STOP: the titles of managed sessions {untitled:?} do not name the writer\n{shown}"
    );
    let echo_queued = last
        .iter()
        .any(|standing| standing.kind == "echoing" && standing.queued());
    assert!(
        !echo_queued,
        "STOP: the echoing session holds a queued job\n{shown}"
    );
}
