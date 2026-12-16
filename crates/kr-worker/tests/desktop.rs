//! The desktop execution context, the two profiles, their lifetimes and the host power setting.
//!
//! Section 3 separates where a session is shown from where its processes run. These tests hold
//! that separation to its consequences with real daemons, real workers and real shells: the
//! identity a desktop is bound by, what survives an attachment going and a daemon restarting, what
//! a logout and a reboot end, what may actually be done on a desktop, and what the host is allowed
//! to do to its own sleep policy.
//!
//! Each test names the requirement it closes.
//!
//! Every path here is on the internal disk and the worker is copied there before it is started. A
//! process a service manager launches is its own identity to the operating system, and one that
//! reaches a removable volume asks the person at the machine for permission; a test must never do
//! that.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use kr_controller::desktop::power::{self, Demand, Inhibitor};
use kr_controller::service::{Controller, ControllerSetup};
#[cfg(not(windows))]
use kr_controller::supervision::DetachedSupervisor;
use kr_crypto::store::{StoreSelection, open_store_in};
use kr_ipc::client::LocalClient;
use kr_ipc::endpoint::Listener;
use kr_ipc::testing::started_environment::StartedEnvironment;
use kr_ipc::verify::ControllerIdentity;
use kr_protocol::desktop::{
    CapabilityEvidenceSource, CapabilityState, ContainerEnvironment, DesktopAvailability,
    DesktopSessionKind, DisplayServer, InhibitionReason, LogoutPersistence, PowerSource,
    SleepInhibitionSetting, capabilities,
};
use kr_protocol::envelope::ActionTarget;
use kr_protocol::hostinfo::HostInfoResult;
use kr_protocol::identity::{DesktopBinding, WorkerProfile};
use kr_protocol::ids::{
    ActionId, BuildId, CapabilityRevision, EnvironmentId, SessionEpoch, SessionId,
};
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::{Method, REGISTRY};
use kr_protocol::scalars::{Nullable, Uuid};
use kr_protocol::session::{
    ClosureReason, Dimensions, DisplayNumber, Presentation, SessionCloseParams, SessionCloseResult,
    SessionCreateParams, SessionCreateResult, SessionListParams, SessionListResult,
    SessionReadParams, SessionReadResult, SessionState, ShellMode,
};
use kr_worker::desktop;
use kr_worker::runtime::SessionRuntime;
use kr_worker::session::{Session, SessionConfig};

#[path = "../../kr-controller/tests/teardown/mod.rs"]
#[allow(
    clippy::disallowed_methods,
    reason = "the shared teardown says its progress on the test's own error output"
)]
mod teardown;

/// Moves this test process out of the checkout, once.
///
/// A worker is launched with the daemon's working directory, and here that daemon is this test
/// process, whose own directory is the crate it was built from. The workspace can be on a
/// removable volume, and a process a launcher starts is a new identity to the operating system, so
/// one that holds a directory there makes the machine ask the person in front of it for permission
/// and waits for the answer. The temporary directory is on the internal disk and outlives every
/// test here, so it is what the process holds instead.
fn start_outside_the_workspace() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        std::env::set_current_dir(std::env::temp_dir()).expect("a directory off the workspace");
    });
}

/// A host tree on the internal disk, with the worker beside it.
/// The configuration document that records one sleep policy.
///
/// The setting is a section of the versioned per-user host configuration rather than a document of
/// its own, so a test that wants the host to have chosen one writes the whole document.
fn power_document(setting: SleepInhibitionSetting) -> String {
    use kr_protocol::hostinfo::configuration;

    let mut document = configuration::ConfigurationDocument::empty();
    document.preferences.sleep_inhibition = kr_protocol::scalars::Nullable::some(setting);
    configuration::contents(&document)
}

struct Host {
    /// The host tree, which ends every worker its daemon started before it goes.
    temp: teardown::Tree,
    /// The environment's scheduled task, through which a Windows daemon here starts each worker.
    /// Declared after the tree, so it is removed once the tree has ended what was started.
    #[cfg(windows)]
    task: kr_controller::supervision::windows::testing::TestTask,
    worker: PathBuf,
    environment_id: EnvironmentId,
}

impl Host {
    fn create() -> Self {
        start_outside_the_workspace();
        let temp = teardown::Tree::create();
        let environment_id = temp.environment_id();
        let worker = temp.root().join(if cfg!(windows) {
            "kr-worker.exe"
        } else {
            "kr-worker"
        });
        // Started once here, where nothing is timed, so the operating system's check of a new
        // executable is not paid inside a create's rendezvous.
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
            temp,
            #[cfg(windows)]
            task,
            worker,
            environment_id,
        }
    }

    fn paths(&self) -> kr_ipc::paths::EnvironmentPaths {
        self.temp.environment()
    }

    /// The supervisor this host's daemon starts workers through.
    ///
    /// On Windows, the one the shipping daemon chooses: the environment's scheduled task, whose
    /// starter creates each worker outside the job this daemon runs in, which kills its members
    /// when it closes and forbids breakaway under `cargo test`. Elsewhere, a detached process of
    /// the daemon's own.
    fn platform_supervisor(&self) -> Box<dyn kr_controller::supervision::WorkerSupervisor> {
        #[cfg(windows)]
        return self.task.product_supervisor(&self.paths());
        #[cfg(not(windows))]
        Box::new(DetachedSupervisor::new())
    }

    async fn start(&self) -> RunningDaemon {
        let environment = self.paths();
        let environment_id = self.environment_id;
        // The daemon this one replaces may not have let go of the environment yet, which the start
        // waits out: what a restart test asserts is that the replacement takes the environment
        // over, not how soon the runtime drops the last reference to the one before it. Anything
        // else fails at once.
        let started = std::time::Instant::now();
        let controller = kr_controller::testing::taken_over(|| {
            let secrets = environment.secrets_dir();
            Controller::start(ControllerSetup {
                paths: environment.clone(),
                environment_id,
                identity: Box::new(move || {
                    let store = open_store_in(&secrets).expect("a secret store");
                    Ok(
                        ControllerIdentity::open(store.store.as_ref(), environment_id, false)
                            .expect("an identity"),
                    )
                }),
                // A suite's own store, in its own directory: nothing here touches the login
                // keychain, which is one file for the whole login and which every other suite on
                // this machine would queue behind.
                secret_store: StoreSelection::File,
                boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
                supervisor: self.temp.supervisor(self.platform_supervisor()),
                worker_program: self.worker.clone(),
                build_id: build(),
                release: "0".to_owned(),
                shell_packages: None,
                terminal: Box::new(kr_controller::supervision::NoTerminal),
            })
        })
        .await
        .unwrap_or_else(|error| {
            panic!(
                "the daemon did not start in {:.1?}: {error}",
                started.elapsed()
            )
        });
        // Its sessions run a login shell: they are given a home inside the tree, not the person's.
        controller
            .set_host_environment(StartedEnvironment::within(self.temp.root()).host_variables());
        let rendezvous = Listener::bind(&environment.rendezvous_endpoint().expect("an endpoint"))
            .expect("binds the rendezvous");
        let clients = Listener::bind(&environment.controller_endpoint().expect("an endpoint"))
            .expect("binds the client endpoint");
        let serving = vec![
            tokio::spawn(Arc::clone(&controller).serve_rendezvous(rendezvous)),
            tokio::spawn(Arc::clone(&controller).serve_clients(clients)),
        ];
        RunningDaemon {
            controller,
            serving,
        }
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

/// A control daemon that is running, and the tasks serving for it.
struct RunningDaemon {
    controller: Arc<Controller>,
    serving: Vec<tokio::task::JoinHandle<kr_controller::Result<()>>>,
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
    }
}

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

/// A create request for one session, in one execution context.
/// The session works in `root`, the host's tree, and has the home folder that tree holds.
fn create_params(
    environment_id: EnvironmentId,
    root: &Path,
    presentation: Presentation,
    profile: WorkerProfile,
) -> SessionCreateParams {
    SessionCreateParams {
        environment_id,
        presentation,
        shell: Nullable::some(kr_worker::testing::posix_shell()),
        shell_mode: ShellMode::NativeCompat,
        cwd: Nullable::some(root.display().to_string()),
        dimensions: Nullable::null(),
        worker_profile: profile,
        palette: Nullable::null(),
        // A session nobody is shown takes the host's environment and carries none of its own.
        environment_snapshot: if presentation == Presentation::Invisible {
            Vec::new()
        } else {
            vec![
                kr_protocol::session::EnvironmentVariable {
                    name: "PATH".to_owned(),
                    value: "/usr/bin:/bin:/sbin:/usr/sbin".to_owned(),
                },
                kr_protocol::session::EnvironmentVariable {
                    name: "PS1".to_owned(),
                    value: String::new(),
                },
                // A creator's snapshot cannot give a session a desktop. These are here so the tests
                // below establish that rather than assume it.
                kr_protocol::session::EnvironmentVariable {
                    name: "DISPLAY".to_owned(),
                    value: ":99".to_owned(),
                },
                kr_protocol::session::EnvironmentVariable {
                    name: "WAYLAND_DISPLAY".to_owned(),
                    value: "wayland-99".to_owned(),
                },
            ]
            .into_iter()
            .chain(StartedEnvironment::within(root).snapshot_home())
            .collect()
        },
        launch_profile: kr_protocol::session::LaunchProfile::default(),
        terminal: Nullable::null(),
    }
}

async fn create(
    client: &mut LocalClient,
    host: &Host,
    presentation: Presentation,
    profile: WorkerProfile,
) -> SessionCreateResult {
    let outcome = client
        .mutate(
            Method::SessionCreate,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            &create_params(host.environment_id, host.temp.root(), presentation, profile),
        )
        .await
        .expect("the call reaches the daemon");
    outcome
        .map(|value| value.to_typed().expect("decodes"))
        .unwrap_or_else(|error| panic!("the create failed: {error}"))
}

async fn close(client: &mut LocalClient, host: &Host, session_id: SessionId) {
    let outcome = client
        .mutate(
            Method::SessionClose,
            ActionId::new(kr_ipc::new_uuid()),
            session_target(host.environment_id, session_id),
            &SessionCloseParams { session_id },
        )
        .await
        .expect("the call reaches the daemon");
    let _: SessionCloseResult = outcome
        .map(|value| value.to_typed().expect("decodes"))
        .unwrap_or_else(|error| panic!("the close failed: {error}"));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while tokio::time::Instant::now() < deadline {
        if closed(client, session_id).await.is_some() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the session did not finish closing");
}

async fn closed(
    client: &mut LocalClient,
    session_id: SessionId,
) -> Option<kr_protocol::session::SessionSummary> {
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
    listed
        .sessions
        .into_iter()
        .find(|summary| summary.session_id == session_id && summary.state == SessionState::Closed)
}

fn session_target(environment_id: EnvironmentId, session_id: SessionId) -> ActionTarget {
    ActionTarget {
        environment_id,
        session_id: Nullable::some(session_id),
        session_epoch: Nullable::some(SessionEpoch::V1),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    }
}

/// Whether this host has a graphical login session to bind a session to.
fn has_desktop() -> bool {
    let context = desktop::context(
        WorkerProfile::DesktopBound,
        kr_ipc::identity::boot_identity().expect("a boot identity"),
    );
    context.is_desktop() && context.graphic_access
}

/// The desktop this host has, where it has one.
fn live_desktop() -> Option<desktop::Login> {
    match desktop::current() {
        desktop::Reading::Desktop(login) => Some(login),
        desktop::Reading::None | desktop::Reading::Unavailable => None,
    }
}

/// The profile a session is created with on this host.
///
/// A host with no graphical login has no desktop to bind to, so the tests that are about a desktop
/// say what they could not establish rather than failing on a machine that has none.
fn profile_here() -> WorkerProfile {
    if has_desktop() {
        WorkerProfile::DesktopBound
    } else {
        WorkerProfile::HeadlessUser
    }
}

/// Returns the process group of one process, as the operating system reports it.
fn process_group(pid: u32) -> Option<u32> {
    let output = std::process::Command::new("/bin/ps")
        .args(["-o", "pgid=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().parse().ok())
        .flatten()
}

/// KR-REQ-03.18: the desktop context binds the user, the platform login-session identifier, the
/// host boot identity and the login-session generation, and a reused platform session number is
/// not the same desktop.
#[test]
fn the_desktop_identity_binds_the_user_the_platform_session_the_boot_and_the_generation() {
    let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
    let reading = desktop::current();
    let live = match &reading {
        desktop::Reading::Desktop(login) => login.clone(),
        // The platform answered that there is no graphical login, or would not answer at all.
        // Either way there is no identity on this host to read, and the identity's own rules are
        // established by the assertions below on a reading taken from the platform's own shape.
        desktop::Reading::None | desktop::Reading::Unavailable => {
            // A host whose platform does describe a graphical login must produce a complete
            // identity from it. Anything else is this reader failing, not this host lacking a
            // desktop, and the test says which by asking the platform itself.
            #[cfg(target_os = "macos")]
            assert!(
                !kr_ipc::testing::account_launchd::command(&[
                    "print",
                    &format!("gui/{}", kr_ipc::paths::current_uid())
                ])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|status| status.success()),
                "this host has a graphical login domain and no complete desktop identity was read"
            );
            #[cfg(windows)]
            assert!(
                kr_ipc::starter::current_session().is_ok_and(|session| session == 0),
                "this process runs in a user session and no complete desktop identity was read"
            );
            let context = desktop::context(WorkerProfile::DesktopBound, boot);
            assert!(!context.is_desktop());
            assert_eq!(context.kind, DesktopSessionKind::None);
            assert!(!context.graphic_access);
            return;
        }
    };

    // A reading that describes a login session describes all four parts of the identity, or it is
    // not a desktop at all.
    assert!(live.is_desktop(), "{live:?}");
    assert_ne!(
        live.generation_source,
        kr_protocol::desktop::DesktopGenerationSource::Unavailable,
        "and says what the generation was read from"
    );
    // Windows names no process an account can open, so its generation is the session's logon time.
    #[cfg(not(windows))]
    {
        assert!(
            live.anchor.is_some(),
            "the reading names the process that owns the login session: {live:?}"
        );
        assert_eq!(
            live.generation,
            live.anchor.as_ref().map(|anchor| anchor.start_value.get()),
            "the generation is that process's own start value"
        );
    }
    #[cfg(windows)]
    assert!(
        live.anchor.is_none() && live.generation.is_some_and(|logon| logon > 0),
        "the generation is the session's logon time and no process owns it: {live:?}"
    );

    let context = desktop::from_login(&live, WorkerProfile::DesktopBound, boot.clone());
    let name = context
        .desktop_session_id
        .as_ref()
        .expect("a desktop has a name")
        .to_string();
    let uid = context.uid.as_ref().expect("a user").get();
    assert!(name.contains(&format!("uid={uid}")), "{name}");
    assert!(
        name.contains(&format!("user={}", context.os_user)),
        "{name}"
    );
    assert!(
        name.contains(
            context
                .platform_session
                .as_ref()
                .expect("the platform names its login session")
        ),
        "{name}"
    );
    assert!(name.contains("boot="), "{name}");
    assert!(
        name.contains(&format!(
            "generation={}",
            context
                .login_generation
                .as_ref()
                .expect("a generation")
                .get()
        )),
        "{name}"
    );
    assert_eq!(
        context.boot_identity, boot,
        "the boot is part of the identity"
    );

    // The same platform session number in a later login is a different desktop, because the
    // generation moved with it.
    let mut relogin = live.clone();
    relogin.generation = live.generation.map(|value| value.wrapping_add(1));
    let later = desktop::from_login(&relogin, WorkerProfile::DesktopBound, boot.clone());
    assert_eq!(later.platform_session, context.platform_session);
    assert!(
        !later.is_same_desktop(&context),
        "a reused platform session number is not the same desktop"
    );

    // And the same reading in another boot is a different desktop again.
    let mut other_boot = boot;
    other_boot.value = kr_protocol::scalars::Bytes::new(b"another boot".to_vec());
    let rebooted = desktop::from_login(&live, WorkerProfile::DesktopBound, other_boot);
    assert!(!rebooted.is_same_desktop(&context));

    // A reading with no generation is not an identity at all, whatever else it carries.
    let mut nameless = live;
    nameless.generation = None;
    nameless.anchor = None;
    let incomplete = desktop::from_login(
        &nameless,
        WorkerProfile::DesktopBound,
        context.boot_identity.clone(),
    );
    assert!(
        !incomplete.is_desktop(),
        "a platform session number without a generation is not a desktop"
    );
}

/// KR-REQ-01.10, KR-REQ-03.19: an invisible session keeps the selected desktop's graphical access,
/// and the presentation neither migrates execution nor changes its permission context.
/// Asks a watch what it wants, takes that reading and folds it in.
///
/// What the supervision does, with the reading taken between the two calls rather than inside
/// either: a watch that wants nothing right now reports what it is already holding.
fn probed(watch: &mut desktop::Watch, now: std::time::Instant) -> bool {
    match watch.due(now) {
        Some(probe) => {
            let sample = probe.take();
            watch.apply(now, &probe, &sample)
        }
        None => watch.lost(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_invisible_session_keeps_the_desktop_and_the_presentation_changes_nothing_else() {
    let host = Host::create();
    let daemon = host.start().await;
    let mut client = host.client().await;
    let profile = profile_here();

    let invisible = create(&mut client, &host, Presentation::Invisible, profile).await;
    let terminal = create(&mut client, &host, Presentation::Terminal, profile).await;

    // The same execution context, whatever the presentation. This is the whole of KR-REQ-03.19:
    // changing where a session is shown moves nothing about where it runs.
    assert_eq!(invisible.session.worker_profile, profile);
    assert_eq!(terminal.session.worker_profile, profile);
    assert_eq!(
        invisible.session.desktop.desktop_session_id, terminal.session.desktop.desktop_session_id,
        "two presentations of the same execution context name the same desktop"
    );
    assert_eq!(
        invisible.session.desktop.login_generation,
        terminal.session.desktop.login_generation
    );

    if profile == WorkerProfile::DesktopBound {
        // KR-REQ-01.10: the invisible session is in the graphical login session, so a command
        // inside it has that desktop's access. The platform is asked from inside the session's own
        // execution context rather than assumed from the absence of a terminal.
        assert!(
            invisible.session.desktop.desktop_session_id.is_present(),
            "an invisible session created in a desktop context keeps that desktop"
        );
        let context = desktop::context(
            WorkerProfile::DesktopBound,
            kr_ipc::identity::boot_identity().expect("a boot identity"),
        );
        assert!(
            context.graphic_access,
            "the execution context these sessions were created in has graphical access"
        );
        assert_eq!(
            context.desktop_session_id, invisible.session.desktop.desktop_session_id,
            "and it is the desktop the invisible session records"
        );
    }

    close(&mut client, &host, invisible.session.session_id).await;
    close(&mut client, &host, terminal.session.session_id).await;
    daemon.stop().await;
}

/// KR-REQ-03.23, KR-REQ-07.58: a desktop-bound session survives every attachment going and the
/// control daemon restarting, and the service manager rather than the daemon owns its worker.
/// KR-REQ-07.02: an invisible create makes a session with no terminal attached to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_desktop_bound_session_survives_no_attachments_and_a_daemon_restart() {
    let host = Host::create();
    let first = host.start().await;
    let mut client = host.client().await;
    let created = create(&mut client, &host, Presentation::Attach, profile_here()).await;
    let session_id = created.session.session_id;
    if has_desktop() {
        assert_eq!(
            created.session.worker_profile,
            WorkerProfile::DesktopBound,
            "this host has a desktop, so this is the profile the test is about"
        );
        assert!(
            created.session.desktop.desktop_session_id.is_present(),
            "and the session is bound to it"
        );
    }
    assert_eq!(created.session.attachment_count.get(), 0, "no attachment");
    let root = created
        .session
        .root_process
        .as_ref()
        .cloned()
        .expect("the session names its root shell");

    // The worker is not in this process's own process group, which is what keeps it out of
    // anything aimed at the daemon that started it.
    let worker_group = process_group(u32::try_from(root.pid.get()).expect("a process identifier"));
    if let Some(worker_group) = worker_group {
        assert_ne!(
            Some(worker_group),
            process_group(std::process::id()),
            "a worker's lifetime does not belong to the daemon that asked for it"
        );
    }

    drop(client);
    first.stop().await;
    let second = host.start().await;
    assert_eq!(
        kr_ipc::identity::process_state(&root),
        kr_ipc::identity::ProcessState::Running,
        "the shell is still running after the daemon restarted"
    );

    let mut client = host.client().await;
    let summary: SessionReadResult = client
        .request(Method::SessionRead, &SessionReadParams { session_id })
        .await
        .expect("the call reaches the daemon")
        .expect("the read succeeds")
        .to_typed()
        .expect("decodes");
    assert_eq!(summary.session.state, SessionState::Live);
    assert_eq!(
        summary.session.worker_profile,
        profile_here(),
        "the replacement daemon reports the execution context the session was created with"
    );

    close(&mut client, &host, session_id).await;
    second.stop().await;
}

/// KR-REQ-03.23: a desktop-bound session closes with `desktop_lost` when the login session it was
/// bound to ends.
///
/// The login session is ended in the harness rather than on the machine: the session is bound to a
/// desktop that is not the one this host is in, which is what a worker sees the moment its own
/// login has gone.
#[tokio::test(flavor = "multi_thread")]
async fn a_desktop_bound_session_closes_with_desktop_lost_when_its_login_ends() {
    let host = kr_ipc::testing::TempHost::create();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let config = SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id: host.environment_id(),
        display_number: DisplayNumber::new(1),
        shell: kr_worker::testing::posix_script("exec cat"),
        shell_mode: ShellMode::NativeCompat,
        worker_profile: WorkerProfile::DesktopBound,
        // A desktop no host is in: another user, another session, another generation, another
        // boot. Every part of the identity differs, so this is a login that has ended.
        desktop: DesktopBinding {
            desktop_session_id: Nullable::some(
                kr_protocol::ids::DesktopSessionId::new(
                    "macos_security_session:uid=0:session=0:generation=0:boot=00",
                )
                .expect("a name"),
            ),
            login_generation: Nullable::some(kr_protocol::scalars::U64::new(0)),
        },
        dimensions: Dimensions::new(80, 24),
        journal_path: Some(host.environment().journal_database(session_id)),
        spool_directory: Some(host.environment().session_spool(session_id)),
        worker_endpoint: None,
        send_queue_bytes: 8 * 1024 * 1024,
        resident_bytes: 1024 * 1024,
        time: kr_worker::action::time::TimeSources::system(),
        launch_profile: kr_protocol::session::LaunchProfile::default(),
    };
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let runtime = SessionRuntime::start(
        session,
        std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
    )
    .expect("starts");

    let record = tokio::time::timeout(Duration::from_secs(30), runtime.wait_closed())
        .await
        .expect("the session closes when its desktop ends");
    assert_eq!(
        record.reason,
        ClosureReason::DesktopLost,
        "the closure names the desktop rather than the shell"
    );

    // The control that makes the case above mean something: a watch bound to the desktop this
    // host is actually in is not lost, however often it is asked.
    if let Some(live) = live_desktop() {
        let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
        let context = desktop::from_login(&live, WorkerProfile::DesktopBound, boot);
        let mut watch =
            desktop::Watch::bind(WorkerProfile::DesktopBound, &desktop::binding(&context));
        let now = std::time::Instant::now();
        assert!(
            !probed(&mut watch, now),
            "a session bound to this host's own desktop has not lost it"
        );
        assert!(
            !probed(&mut watch, now + desktop::RECHECK_INTERVAL * 3),
            "and asking again does not change that"
        );
        assert_eq!(
            watch.bound_name(),
            context.desktop_session_id.as_ref(),
            "the watch is bound to the desktop the record names"
        );
    }
}

/// KR-REQ-03.23, KR-REQ-07.58: a graphical job the service manager tears down ends the processes
/// in it, which is what a logout does to a desktop-bound worker on this platform.
///
/// The job is this test's own, bootstrapped into the user's graphical domain and booted out of it
/// again. Nothing belonging to the person at the machine is touched, and the machine is never
/// logged out: what is demonstrated is the mechanism, and `docs/host/platforms.md` records what a
/// real logout does with it.
///
/// It needs a graphical login: a person logged in at the console, as on a macOS workstation and
/// the hosted macOS runners. Where there is none it fails and says so.
#[cfg(target_os = "macos")]
#[test]
fn a_graphical_job_torn_down_by_the_service_manager_ends_the_processes_in_it() {
    if kr_ipc::testing::account_launchd::stands_down("a launchd job") {
        return;
    }
    let host = kr_ipc::testing::TempHost::create();
    let uid = kr_ipc::paths::current_uid();
    let domain = format!("gui/{uid}");
    assert!(
        kr_ipc::testing::account_launchd::command(&["print", &domain])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success()),
        "this host has no graphical login domain {domain}, so there is no teardown to observe and \
         this check cannot run here"
    );
    let label = format!("kr-test-desktop-{}", std::process::id());
    let job = host.root().join(format!("{label}.plist"));
    // The program is the platform's own sleep, which is on the internal disk. A job that reached
    // the workspace volume would ask the person at the machine for permission.
    let document = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\"><dict>\
         <key>Label</key><string>{label}</string>\
         <key>ProgramArguments</key><array><string>/bin/sleep</string><string>600</string></array>\
         <key>RunAtLoad</key><false/><key>KeepAlive</key><false/>\
         </dict></plist>\n"
    );
    std::fs::write(&job, document).expect("writes the job definition");
    let bootstrap = kr_ipc::testing::account_launchd::command(&[
        "bootstrap",
        &domain,
        &job.display().to_string(),
    ])
    .output()
    .expect("runs the service manager");
    assert!(
        bootstrap.status.success(),
        "the job is bootstrapped into the graphical domain: {}",
        String::from_utf8_lossy(&bootstrap.stderr)
    );
    let started = kr_ipc::testing::account_launchd::command(&[
        "kickstart",
        "-p",
        &format!("{domain}/{label}"),
    ])
    .output()
    .expect("runs the service manager");
    let printed = String::from_utf8_lossy(&started.stdout).into_owned();
    let pid = printed
        .split_whitespace()
        .rev()
        .find_map(|word| word.trim_end_matches('.').parse::<u32>().ok());
    let identity = pid.and_then(|pid| {
        // The job's own process, by identity rather than by identifier: this test ends only what
        // it started.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(identity) = kr_ipc::identity::process_start_identity(pid) {
                return Some(identity);
            }
            if std::time::Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    let identity = identity.expect("the service manager reported the process it started");
    assert_eq!(
        kr_ipc::identity::process_state(&identity),
        kr_ipc::identity::ProcessState::Running,
        "the job is running in the graphical domain"
    );

    // The teardown a logout performs on every job in the graphical domain, performed on this
    // test's own job and no other.
    let booted_out =
        kr_ipc::testing::account_launchd::command(&["bootout", &format!("{domain}/{label}")])
            .output()
            .expect("runs the service manager");
    assert!(
        booted_out.status.success(),
        "the job is booted out: {}",
        String::from_utf8_lossy(&booted_out.stderr)
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        if kr_ipc::identity::process_state(&identity) == kr_ipc::identity::ProcessState::Ended {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "tearing the job down ended the process in it"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// KR-REQ-03.23: a transient locked or otherwise unavailable desktop is reported separately from
/// process life.
#[test]
fn a_locked_or_unavailable_desktop_is_reported_separately_from_process_life() {
    let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
    // What this host measured, where it has a desktop to measure. macOS and Linux each publish a
    // lock state; a platform that publishes none says `unknown` rather than claiming the screen is
    // there for the taking.
    if let Some(live) = live_desktop() {
        assert!(
            matches!(
                live.availability,
                DesktopAvailability::Available
                    | DesktopAvailability::Locked
                    | DesktopAvailability::Background
                    | DesktopAvailability::Unknown
            ),
            "{:?}",
            live.availability
        );
        #[cfg(target_os = "macos")]
        assert_ne!(
            live.availability,
            DesktopAvailability::Unknown,
            "this platform publishes a lock state, so the reading is a measurement"
        );
    }
    let mut login = live_desktop().unwrap_or_else(desktop::Login::none);
    if !login.is_desktop() {
        // Stand in a reading for a host that has no desktop of its own, so the distinction is
        // still established here.
        login = desktop::Login {
            kind: DesktopSessionKind::LinuxLogind,
            platform_session: Some("2".to_owned()),
            generation: Some(7),
            generation_source: kr_protocol::desktop::DesktopGenerationSource::LinuxSessionLeader,
            anchor: None,
            graphic_access: true,
            remote: false,
            availability: DesktopAvailability::Available,
            display_server: DisplayServer::Wayland,
            compositor: Some("sway".to_owned()),
        };
    }
    for (availability, present) in [
        (DesktopAvailability::Available, true),
        (DesktopAvailability::Locked, true),
        (DesktopAvailability::Background, true),
        (DesktopAvailability::Ended, false),
    ] {
        let mut reading = login.clone();
        reading.availability = availability;
        let context = desktop::from_login(&reading, WorkerProfile::DesktopBound, boot.clone());
        assert_eq!(context.availability, availability);
        assert_eq!(
            context.availability.is_present(),
            present,
            "{} is the desktop's own state, not the session's",
            availability.as_str()
        );
        let report = desktop::capability::report(
            EnvironmentId::new(Uuid::from_bytes([1; 16])),
            None,
            context,
            CapabilityRevision::new(1),
        );
        let capture = report
            .record(capabilities::SCREEN_CAPTURE)
            .expect("a record per capability");
        if availability == DesktopAvailability::Locked {
            assert_eq!(
                capture.state,
                CapabilityState::TemporarilyUnavailable,
                "a locked desktop refuses the screen"
            );
            assert!(
                capture.disabled_reason.as_ref().is_some_and(|reason| reason
                    .as_str()
                    .contains("processes it owns are unaffected")),
                "and says the session is unaffected"
            );
        }
    }
}

/// KR-REQ-03.23: a reboot ends the live executions of both profiles, and a boot identity that is
/// not this one closes them on startup with the reason that says so.
///
/// The boot is changed where the host records it, in its own state directory, which is the record
/// a real reboot leaves behind: a runtime directory and the descriptors in it are cleared with the
/// boot they belonged to, so a daemon that compared those would find nothing to compare after
/// exactly the event it was looking for. The workers of the first daemon are ended before the
/// second one starts, as a reboot ends them: a worker the kernel says is running is not one an
/// earlier boot left, and its session is not closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_boot_that_is_not_this_one_closes_the_live_executions_of_both_profiles() {
    let host = Host::create();
    let first = host.start().await;
    let mut client = host.client().await;
    let headless = create(
        &mut client,
        &host,
        Presentation::Attach,
        WorkerProfile::HeadlessUser,
    )
    .await;
    let bound = if has_desktop() {
        Some(
            create(
                &mut client,
                &host,
                Presentation::Attach,
                WorkerProfile::DesktopBound,
            )
            .await,
        )
    } else {
        None
    };
    // Each worker's recorded process is kept so that this test can end what it started, as a
    // reboot does, and see that it ended.
    let mut workers = Vec::new();
    for entry in kr_ipc::descriptor::read_all(&host.paths()).expect("reads the descriptors") {
        let descriptor = entry.descriptor.expect("a descriptor");
        workers.push((
            descriptor.session_id,
            descriptor.process_start_identity.clone(),
        ));
    }
    assert!(!workers.is_empty(), "the sessions published descriptors");
    drop(client);
    first.stop().await;

    let recorded = host
        .paths()
        .state_dir()
        .join(kr_controller::service::BOOT_FILE);
    assert!(
        recorded.exists(),
        "the daemon recorded the boot it was running in"
    );

    // A damaged record is a damaged record. This runs first, while the sessions are still live,
    // because what it establishes is that nothing was closed on the strength of one.
    kr_ipc::paths::write_owner_only_file(&recorded, b"not a boot identity").expect("writes");
    let damaged = host.start().await;
    let mut client = host.client().await;
    for session_id in [headless.session.session_id] {
        assert!(
            closed(&mut client, session_id).await.is_none(),
            "a damaged boot record closed a live session"
        );
    }
    let written = std::fs::read(&recorded).expect("reads the record");
    let named: kr_protocol::identity::BootIdentity =
        kr_cbor::from_canonical_slice(&written, &kr_cbor::Limits::DEFAULT)
            .expect("a damaged record is replaced with a good one");
    assert_eq!(
        named,
        kr_ipc::identity::boot_identity().expect("a boot identity"),
        "and the good one names the boot this host is running"
    );
    drop(client);
    damaged.stop().await;
    // A boot identity this host is not running, in the form the record holds: a damaged file is a
    // damaged file rather than evidence of a reboot, so the test writes a real one.
    let another = kr_protocol::identity::BootIdentity {
        source: kr_protocol::identity::BootIdentitySource::BootTime,
        value: kr_protocol::scalars::Bytes::new(b"a boot this host is not running".to_vec()),
    };
    let encoded = kr_cbor::to_canonical_vec(&another).expect("encodes");
    kr_ipc::paths::write_owner_only_file(&recorded, &encoded).expect("records another boot");
    // A reboot ends every process of the boot it ends, and the record of the boot is not the only
    // thing it changes: the workers the first daemon started are gone. A worker the kernel says is
    // running is not one an earlier boot left, whatever the record says, and the daemon that
    // starts over it leaves its session alone.
    for (_, process) in &workers {
        let stopped = kr_ipc::identity::stop_process(process, kr_ipc::identity::Stop::Kill);
        assert!(
            matches!(
                stopped,
                kr_ipc::identity::Stopped::Signalled | kr_ipc::identity::Stopped::Gone
            ),
            "the worker was not ended: {stopped:?}"
        );
    }
    let waiting = wait_for_the_workers_to_end(&workers).await;
    assert!(
        waiting.is_empty(),
        "workers this test ended had not ended {WORKER_EXIT_DEADLINE:?} after: {}",
        waiting.join(", ")
    );

    let second = host.start().await;
    let mut client = host.client().await;
    let mut expected = vec![headless.session.session_id];
    if let Some(bound) = bound.as_ref() {
        expected.push(bound.session.session_id);
    }
    for session_id in expected {
        let summary = closed(&mut client, session_id)
            .await
            .expect("a session from an earlier boot is closed on startup");
        let closure = summary.closure.as_ref().expect("a closure record");
        assert_eq!(
            closure.reason,
            ClosureReason::HostShutdown,
            "the record says the host restarted"
        );
    }
    // And the record now names this boot, so a second start closes nothing again.
    let written = std::fs::read(&recorded).expect("reads the record");
    let named: kr_protocol::identity::BootIdentity =
        kr_cbor::from_canonical_slice(&written, &kr_cbor::Limits::DEFAULT).expect("decodes");
    assert_eq!(
        named,
        kr_ipc::identity::boot_identity().expect("a boot identity"),
        "the daemon recorded the boot it is actually running in"
    );

    drop(client);
    second.stop().await;
}

/// Waits for the kernel to say that each recorded worker has ended, and returns what is still
/// waited for when the bound passes, each with what the kernel said.
///
/// What says a worker has gone is the kernel's answer about the process the descriptor recorded,
/// not an endpoint that stopped answering: a worker that dropped its socket and stayed would pass
/// that. A worker is a child of whatever process runs the daemon, which here is this test, so each
/// one is collected here as well: until a child is collected the operating system keeps its entry,
/// and on Linux that entry still carries the start value the descriptor recorded, so the identity
/// alone would go on answering that the worker is running. Collecting is what establishes the
/// end; the identity is what answers for a process this test is not the parent of. A query the
/// operating system would not answer establishes nothing either way, so it keeps waiting and is
/// named with what it said if the bound passes.
async fn wait_for_the_workers_to_end(
    workers: &[(SessionId, kr_protocol::identity::ProcessStartIdentity)],
) -> Vec<String> {
    let deadline = std::time::Instant::now() + WORKER_EXIT_DEADLINE;
    let mut ended = vec![false; workers.len()];
    let mut waiting: Vec<String> = Vec::new();
    loop {
        waiting.clear();
        for (index, (session_id, process)) in workers.iter().enumerate() {
            if ended[index] {
                continue;
            }
            let pid = process.pid.get();
            if collected(pid) {
                ended[index] = true;
                continue;
            }
            match kr_ipc::identity::process_state(process) {
                kr_ipc::identity::ProcessState::Ended => ended[index] = true,
                kr_ipc::identity::ProcessState::Running => {
                    waiting.push(format!("{session_id} as {pid}, still running"));
                }
                kr_ipc::identity::ProcessState::Unknown { detail } => {
                    waiting.push(format!("{session_id} as {pid}, unanswered: {detail}"));
                }
            }
        }
        if waiting.is_empty() || std::time::Instant::now() >= deadline {
            return waiting;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Collects one child of this test process, without waiting for it.
///
/// Returns whether that child has run to its end and was collected here. It never blocks: a child
/// that is still running is reported as one, and so is a process this test is not the parent of,
/// which the caller then asks the identity reader about instead. Only a child that ended is
/// reported, because nothing here asks to hear about one that merely stopped.
#[cfg(unix)]
fn collected(pid: u64) -> bool {
    let Ok(raw) = i32::try_from(pid) else {
        return false;
    };
    let Some(pid) = rustix::process::Pid::from_raw(raw) else {
        return false;
    };
    matches!(
        rustix::process::waitpid(Some(pid), rustix::process::WaitOptions::NOHANG),
        Ok(Some(_))
    )
}

#[cfg(not(unix))]
const fn collected(_pid: u64) -> bool {
    false
}

/// How long a worker this test closed is given to end.
const WORKER_EXIT_DEADLINE: Duration = Duration::from_secs(60);

/// KR-REQ-03.23: the desktop a session was created on outlives its worker, so a host that finds
/// the worker gone can say whether the desktop went with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_desktop_a_session_was_created_on_is_readable_after_its_worker_has_gone() {
    let host = Host::create();
    let daemon = host.start().await;
    let mut client = host.client().await;
    let created = create(&mut client, &host, Presentation::Attach, profile_here()).await;
    let session_id = created.session.session_id;
    close(&mut client, &host, session_id).await;

    // The worker's own journal, read the way a daemon reads it after the worker has gone.
    let journal =
        kr_worker::journal::Journal::open_read_only(host.paths().journal_database(session_id))
            .expect("the journal outlives the worker");
    let recorded = journal
        .read_session(session_id)
        .expect("the journal is readable")
        .expect("the worker recorded what its session was");
    assert_eq!(
        recorded.worker_profile, created.session.worker_profile,
        "the record says which execution context the session ran in"
    );
    assert_eq!(
        recorded.desktop.desktop_session_id, created.session.desktop.desktop_session_id,
        "and which desktop it was bound to, which is what a later daemon compares"
    );
    assert!(
        recorded.environment_sources.is_some(),
        "and where its environment came from, which a daemon that reads it after the worker has \
         gone can say"
    );
    assert_eq!(
        recorded.environment_sources, created.session.environment_sources,
        "the same as its ready report said"
    );
    if profile_here() == WorkerProfile::DesktopBound {
        assert!(
            recorded.desktop.desktop_session_id.is_present(),
            "a desktop-bound session records the desktop it was created on"
        );
        let live = live_desktop().expect("this host has a desktop");
        assert_eq!(
            desktop::describes(&live, &recorded.desktop),
            Some(true),
            "and that record still describes the desktop this host is in"
        );
        // The question a host asks about a worker that has gone is about the login session that
        // worker was created on, asked of the platform by name. This desktop is still here, so the
        // answer is that it is present: the session ended for some other reason.
        assert_eq!(
            desktop::recorded_presence(&recorded.desktop),
            desktop::Presence::Present,
            "the recorded login session is still there, whatever became of its worker"
        );
        // A record naming a login session this platform does not have is that desktop gone, and it
        // is a different answer from the one above although the host and its desktop are the same.
        // The name is the recorded one with a session identifier no platform here hands out.
        let elsewhere = kr_protocol::identity::DesktopBinding {
            desktop_session_id: Nullable::some(
                kr_protocol::ids::DesktopSessionId::new(
                    recorded
                        .desktop
                        .desktop_session_id
                        .as_ref()
                        .expect("a name")
                        .as_str()
                        .replace(":session=", ":session=99"),
                )
                .expect("a name"),
            ),
            login_generation: recorded.desktop.login_generation,
        };
        assert_eq!(
            desktop::recorded_presence(&elsewhere),
            desktop::Presence::Ended,
            "a login session this platform does not have is one that has ended"
        );
    }
    daemon.stop().await;
}

/// KR-REQ-03.24, KR-REQ-07.59: a headless session is bound to no desktop and inherits none of a
/// desktop's handles, and this host reports whether its configured per-user service survives
/// logout rather than assuming it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_headless_session_inherits_no_graphical_access_and_logout_is_reported_per_platform() {
    if kr_ipc::testing::account_launchd::stands_down("a service check through launchd") {
        return;
    }
    let host = Host::create();
    let daemon = host.start().await;
    let mut client = host.client().await;
    let created = create(
        &mut client,
        &host,
        Presentation::Attach,
        WorkerProfile::HeadlessUser,
    )
    .await;
    assert_eq!(created.session.worker_profile, WorkerProfile::HeadlessUser);
    assert!(
        !created.session.desktop.desktop_session_id.is_present(),
        "a headless session is bound to no desktop"
    );
    assert!(
        !created.session.desktop.login_generation.is_present(),
        "and to no login generation"
    );

    // The creator's own snapshot carried a display and a compositor socket. Neither reaches the
    // session: the execution context supplies those or nothing does.
    let context = kr_worker::environment::ExecutionContext::resolve(WorkerProfile::HeadlessUser);
    assert!(
        context.variables.is_empty(),
        "a headless context supplies no desktop variable"
    );
    let built = kr_worker::environment::build(
        &create_params(
            host.environment_id,
            host.temp.root(),
            Presentation::Attach,
            WorkerProfile::HeadlessUser,
        )
        .environment_snapshot,
        kr_protocol::worker::EnvironmentOrigin::CreatorSnapshot,
        &[],
        &context,
        &kr_worker::testing::posix_shell(),
        "0",
        created.session.session_id,
    );
    for name in kr_worker::environment::DESKTOP_VARIABLES {
        assert!(
            !built.variables.contains_key(*name),
            "{name} reached a headless session from the creator's snapshot"
        );
        assert!(
            built.removed.iter().any(|removed| removed == name)
                || !create_params(
                    host.environment_id,
                    host.temp.root(),
                    Presentation::Attach,
                    WorkerProfile::HeadlessUser
                )
                .environment_snapshot
                .iter()
                .any(|variable| variable.name == *name),
            "{name} is removed rather than quietly dropped"
        );
    }

    // The launch context, not only the variables. A headless worker that was started inside the
    // graphical login would have that login's access however little of its environment it was
    // given, so the supervisor this host would use says which context each profile gets.
    let supervisor = kr_controller::supervision::detect(&host.paths(), &host.worker).describe();
    #[cfg(target_os = "macos")]
    if has_desktop() {
        assert!(
            supervisor.contains("background") && supervisor.contains("graphical"),
            "the service manager starts the two profiles in different login contexts: {supervisor}"
        );
    }
    assert!(!supervisor.is_empty());

    // What logout does to each profile is this platform's answer, reported with the mechanism it
    // is about. A claim that a headless session survives logout has to name what makes it survive.
    let reported = kr_controller::desktop::persistence(supervisor);
    let headless = reported
        .iter()
        .find(|entry| entry.profile == WorkerProfile::HeadlessUser)
        .expect("the headless profile is reported");
    assert!(!headless.mechanism().as_str().is_empty());
    assert!(!headless.detail().as_str().is_empty());
    match headless.persistence {
        LogoutPersistence::SurvivesLogout => assert!(
            headless
                .detail()
                .as_str()
                .to_ascii_lowercase()
                .contains("linger"),
            "a survival claim names the explicit choice behind it: {}",
            headless.detail()
        ),
        LogoutPersistence::AvailableByChoice => assert!(
            headless
                .detail()
                .as_str()
                .to_ascii_lowercase()
                .contains("explicit"),
            "an available-by-choice answer says the choice is explicit: {}",
            headless.detail()
        ),
        LogoutPersistence::NotEstablished => assert!(
            headless
                .detail()
                .as_str()
                .to_ascii_lowercase()
                .contains("not established"),
            "an answer this host has not established says so: {}",
            headless.detail()
        ),
        LogoutPersistence::EndsAtLogout | LogoutPersistence::NoServiceManager => {}
    }
    let bound = reported
        .iter()
        .find(|entry| entry.profile == WorkerProfile::DesktopBound)
        .expect("the desktop profile is reported");
    assert_eq!(bound.persistence, LogoutPersistence::EndsAtLogout);
    assert!(bound.detail().as_str().contains("desktop_lost"));

    close(&mut client, &host, created.session.session_id).await;
    daemon.stop().await;
}

/// KR-REQ-03.25: the default execution context is this host's own, the create receipt records the
/// choice, and a lost desktop is never rebound to a new login.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_default_context_is_the_hosts_own_and_the_receipt_records_what_was_used() {
    let host = Host::create();
    let daemon = host.start().await;
    let mut client = host.client().await;

    // What the host says it will use, before anything is created.
    let info: HostInfoResult = client
        .request(Method::HostInfo, &())
        .await
        .expect("the call reaches the daemon")
        .expect("the read succeeds")
        .to_typed()
        .expect("decodes");
    assert_eq!(
        info.default_worker_profile,
        profile_here(),
        "a desktop host defaults to its desktop and a headless one to its user context"
    );

    // An invisible presentation is not an implicit headless mode: the receipt records the
    // execution context the host said it would use.
    let created = create(
        &mut client,
        &host,
        Presentation::Attach,
        info.default_worker_profile,
    )
    .await;
    assert_eq!(created.session.worker_profile, info.default_worker_profile);
    if info.default_worker_profile == WorkerProfile::DesktopBound {
        assert!(
            created.session.desktop.desktop_session_id.is_present(),
            "the receipt records the desktop the session was bound to"
        );
    }

    // A lost desktop is never rebound. The watch answers for a session bound to a desktop that is
    // not this host's, and it goes on answering the same way however often it is asked.
    let mut watch = desktop::Watch::bind(
        WorkerProfile::DesktopBound,
        &DesktopBinding {
            desktop_session_id: Nullable::some(
                kr_protocol::ids::DesktopSessionId::new(
                    "macos_security_session:uid=0:session=0:generation=0:boot=00",
                )
                .expect("a name"),
            ),
            login_generation: Nullable::some(kr_protocol::scalars::U64::new(0)),
        },
    );
    let now = std::time::Instant::now();
    assert!(probed(&mut watch, now));
    assert!(
        probed(&mut watch, now + desktop::REREAD_INTERVAL * 4),
        "a new login is a different desktop and nothing is rebound to it"
    );

    close(&mut client, &host, created.session.session_id).await;
    daemon.stop().await;
}

/// KR-REQ-08.41: a session the daemon creates through a real worker reads the worker's private
/// terminfo database, keeps the creator's own directories behind it, and the worker's diagnostics
/// say which database it selected and what it kept.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_created_sessions_shell_reads_the_private_database_and_the_worker_says_so() {
    let host = Host::create();
    let daemon = host.start().await;
    let mut client = host.client().await;

    // A shell that says what its terminfo library reads, once, and then waits.
    let seen = host.temp.root().join("terminfo-seen.txt");
    let shell = host.temp.root().join("terminfo-shell.sh");
    kr_ipc::testing::place_script(
        &shell,
        format!(
            "#!/bin/sh\n\
             {{\n\
             echo \"TERMINFO=$TERMINFO\"\n\
             echo \"TERMINFO_DIRS=$TERMINFO_DIRS\"\n\
             echo \"file=$(infocmp -x xterm-256color | head -n 1)\"\n\
             if tput -T xterm-256color Tc >/dev/null 2>&1; then echo tc=yes; else echo tc=no; fi\n\
             }} > {seen}.part && mv {seen}.part {seen}\n\
             exec cat\n",
            seen = kr_worker::testing::shell_quoted(&seen)
        ),
    );

    let mut params = create_params(
        host.environment_id,
        host.temp.root(),
        Presentation::Attach,
        WorkerProfile::HeadlessUser,
    );
    params.shell = Nullable::some(shell.display().to_string());
    params
        .environment_snapshot
        .push(kr_protocol::session::EnvironmentVariable {
            name: "TERMINFO".to_owned(),
            value: "/creators/own/terminfo".to_owned(),
        });
    params
        .environment_snapshot
        .push(kr_protocol::session::EnvironmentVariable {
            name: "TERMINFO_DIRS".to_owned(),
            value: "/creators/more".to_owned(),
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
        .unwrap_or_else(|error| panic!("the create failed: {error}"))
        .to_typed()
        .expect("decodes");

    // The shell writes its file once, when it starts: waiting for it is waiting for a condition.
    let started = std::time::Instant::now();
    let text = loop {
        if let Ok(text) = std::fs::read_to_string(&seen) {
            break text;
        }
        assert!(
            started.elapsed() < Duration::from_secs(120),
            "waited {:?} for the shell to say what it reads",
            started.elapsed()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let value = |key: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(key))
            .unwrap_or_else(|| panic!("no {key} in {text:?}"))
            .to_owned()
    };
    let private_root = host.paths().state_dir().join("terminfo");
    let private = value("TERMINFO=");
    assert!(
        Path::new(&private).starts_with(&private_root),
        "TERMINFO names a directory in the worker's state directory: {private}"
    );
    assert_eq!(
        value("TERMINFO_DIRS="),
        "/creators/own/terminfo:/creators/more",
        "the creator's own directories follow the private one, in the order they had"
    );
    assert!(
        value("file=").contains(&format!("from file: {private}/")),
        "the library read xterm-256color from the private database: {text:?}"
    );
    assert_eq!(
        value("tc="),
        "yes",
        "the private entry has the truecolour flag"
    );

    // The worker's own log, which is the job's diagnostics file, says the same.
    let diagnostics = std::fs::read_dir(host.paths().jobs_dir())
        .expect("the jobs directory")
        .map(|entry| entry.expect("an entry").path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "diagnostics")
        })
        .map(|path| std::fs::read_to_string(path).unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    let line = diagnostics
        .lines()
        .find(|line| line.contains("terminfo: private database"))
        .unwrap_or_else(|| {
            panic!("the worker's diagnostics say nothing of terminfo: {diagnostics:?}")
        });
    assert!(line.contains(&private), "{line}");
    // The log says which of the creator's variables were kept and never what they held.
    assert!(line.contains("(TERMINFO, TERMINFO_DIRS)"), "{line}");
    assert!(!line.contains("/creators/"), "{line}");
    assert!(line.contains("follow it"), "{line}");

    close(&mut client, &host, created.session.session_id).await;
    daemon.stop().await;
}

/// Returns whether one entry of a method's authority is the automation right.
fn requires_automation(required: &kr_protocol::authority::RequiredRight) -> bool {
    matches!(
        required.authority,
        kr_protocol::authority::RequiredAuthority::Right {
            right: kr_protocol::rights::ActionRight::AutomationManage
        }
    )
}

/// KR-REQ-03.26: no method in the registry controls a desktop, and `automation.manage` is about
/// workflow definitions.
#[test]
fn no_method_in_the_registry_controls_a_desktop() {
    // A desktop-control surface would live in one of these namespaces. None of them exists,
    // because desktop automation means the user's own tools running in the selected context under
    // the permissions the operating system actually granted, not an interface this host offers.
    const CONTROL_NAMESPACES: &[&str] = &[
        "desktop.",
        "screen.",
        "display.",
        "pointer.",
        "mouse.",
        "keyboard.",
        "window.",
        "gui.",
        "app.",
        "ui.",
    ];
    for entry in REGISTRY {
        for namespace in CONTROL_NAMESPACES {
            assert!(
                !entry.name.starts_with(namespace),
                "{} is in the {namespace} namespace, and there is no such surface",
                entry.name
            );
        }
        // The only input any method carries is bytes to a session's own pseudo-terminal, under the
        // single input lease. That is not a desktop's keyboard, and there is nothing else.
        if entry.name == "input.paste_read" {
            assert_eq!(entry.effect, kr_protocol::authority::EffectClass::Read);
            assert_eq!(
                entry.ingress,
                &[kr_protocol::actor::ActorIngress::PairedDevice]
            );
        }
        if entry.name.starts_with("input.") {
            assert!(
                matches!(
                    entry.name,
                    "input.acquire"
                        | "input.release"
                        | "input.interrupt"
                        | "input.write"
                        | "input.paste_path"
                        | "input.paste_read"
                ),
                "{} is an input method outside the terminal lease surface",
                entry.name
            );
        }
        if entry.name.starts_with("terminal.") {
            assert!(
                matches!(
                    entry.name,
                    "terminal.resize" | "terminal.geometry.transfer" | "terminal.palette.set"
                ),
                "{} is a terminal method outside the geometry and palette surface",
                entry.name
            );
        }
        if entry.name.starts_with("input.") || entry.name.starts_with("terminal.") {
            assert!(
                !entry.required_rights.iter().any(requires_automation),
                "{} is a terminal method and does not borrow the automation right",
                entry.name
            );
        }
    }
    assert!(
        kr_protocol::rights::ActionRight::AutomationManage
            .as_str()
            .starts_with("automation."),
        "the automation right names automation"
    );
    // Every method that requires it is an automation definition or run, never a desktop action.
    for entry in REGISTRY {
        if entry.required_rights.iter().any(requires_automation) {
            assert!(
                entry.name.starts_with("automation.")
                    || entry.name.starts_with("workflow.")
                    || entry.name.starts_with("plugin.action."),
                "{} requires the automation right and is not an automation definition",
                entry.name
            );
        }
    }
}

/// KR-REQ-03.26, KR-REQ-03.22: a capability record per desktop in the shared shape, produced by
/// bounded disclosed probes; selecting a desktop alone never reports capture or injection as
/// available; and a container or WSL environment cannot control the desktop of the machine hosting
/// it.
#[test]
fn a_capability_record_per_desktop_says_what_produced_it_and_refuses_a_container() {
    let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
    let environment_id = EnvironmentId::new(Uuid::from_bytes([2; 16]));
    let context = desktop::context(WorkerProfile::DesktopBound, boot.clone());
    let report = desktop::capability::report(
        environment_id,
        None,
        context.clone(),
        CapabilityRevision::new(3),
    );
    let names = [
        capabilities::ACCESSIBILITY,
        capabilities::APPLICATION_LAUNCH,
        capabilities::DISPLAY_SERVER,
        capabilities::INPUT_INJECTION,
        capabilities::SCREEN_CAPTURE,
    ];
    for name in names {
        let record = report.record(name).expect("a record per capability");
        assert_eq!(record.revision, CapabilityRevision::new(3));
        assert_eq!(record.subject.environment_id, environment_id);
        assert_eq!(
            record.subject.desktop_session_id, context.desktop_session_id,
            "the record names the desktop it is about"
        );
        assert!(
            record.state.is_available() || record.disabled_reason.is_present(),
            "{name} is either available or says why it is not"
        );
        assert!(
            !record.invalidation.is_empty(),
            "{name} says what makes it stale"
        );
    }
    for name in [capabilities::SCREEN_CAPTURE, capabilities::INPUT_INJECTION] {
        let record = report.record(name).expect("a record");
        assert!(
            !record.state.is_available(),
            "{name} was reported available on a desktop selection alone"
        );
        // What produced the answer depends on the platform: a refusal the platform itself
        // establishes is a platform query, and everything else is an answer nothing has run.
        assert!(
            matches!(
                record.evidence_source,
                CapabilityEvidenceSource::NotProbed | CapabilityEvidenceSource::PlatformQuery
            ),
            "{name} claims evidence nothing produced: {record:?}"
        );
        if record.evidence_source == CapabilityEvidenceSource::PlatformQuery {
            // Windows runs every one of a user's processes in that user's own interactive session,
            // so for the headless profile its query says nothing is established, not that the
            // desktop cannot be reached.
            let says_nothing_is_established =
                cfg!(windows) && record.state == CapabilityState::NotTested;
            assert!(
                says_nothing_is_established
                    || matches!(
                        record.state,
                        CapabilityState::PermissionRequired
                            | CapabilityState::MissingInstallation
                            | CapabilityState::TemporarilyUnavailable
                            | CapabilityState::Incompatible
                    ),
                "a platform query can only refuse: {record:?}"
            );
        }
    }
    // The display server is its own answer, which on Linux distinguishes X11 from Wayland and
    // names the compositor beside it.
    let server = report
        .record(capabilities::DISPLAY_SERVER)
        .expect("a record");
    if context.is_desktop() {
        assert!(server.state.is_available());
        assert_ne!(context.display_server, DisplayServer::None);
    }

    // A container reaches no desktop, whatever a login session it can see says.
    for inside in [ContainerEnvironment::Container, ContainerEnvironment::Wsl] {
        let mut contained = desktop::from_login(
            &desktop::Login {
                kind: DesktopSessionKind::LinuxLogind,
                platform_session: Some("2".to_owned()),
                generation: Some(1),
                generation_source:
                    kr_protocol::desktop::DesktopGenerationSource::LinuxSessionLeader,
                anchor: None,
                graphic_access: true,
                remote: false,
                availability: DesktopAvailability::Available,
                display_server: DisplayServer::X11,
                compositor: Some("i3".to_owned()),
            },
            WorkerProfile::DesktopBound,
            boot.clone(),
        );
        contained.container = inside;
        let report = desktop::capability::report(
            environment_id,
            None,
            contained,
            CapabilityRevision::new(4),
        );
        for record in &report.records {
            assert!(
                !record.state.is_available(),
                "{} was available inside a {}",
                record.capability,
                inside.as_str()
            );
            assert!(
                record
                    .disabled_reason
                    .as_ref()
                    .is_some_and(|reason| reason.as_str().contains("machine hosting it")),
                "the answer says a container does not reach the parent desktop"
            );
        }
    }
    // And whatever this host is, the context it reports and the capabilities it answers agree
    // about it: a container or a distribution reaches no parent desktop, and a host reaches its
    // own.
    assert!(!ContainerEnvironment::Container.reaches_parent_desktop());
    assert!(!ContainerEnvironment::Wsl.reaches_parent_desktop());
    assert!(ContainerEnvironment::Host.reaches_parent_desktop());
    if !context.container.reaches_parent_desktop() {
        for record in &report.records {
            assert!(
                !record.state.is_available(),
                "{} was available inside a {}",
                record.capability,
                context.container.as_str()
            );
        }
    }
}

/// KR-REQ-03.27, KR-REQ-07.69: the power setting is off until it is chosen, appears in host status
/// with its reason, and a host's sleep policy is never changed silently.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_power_setting_is_off_until_chosen_and_host_status_reports_it() {
    let host = Host::create();
    let daemon = host.start().await;
    let mut client = host.client().await;

    let info: HostInfoResult = client
        .request(Method::HostInfo, &())
        .await
        .expect("the call reaches the daemon")
        .expect("the read succeeds")
        .to_typed()
        .expect("decodes");
    assert_eq!(
        info.power.setting,
        SleepInhibitionSetting::Off,
        "installing a host does not change its sleep policy"
    );
    assert!(!info.power.active, "and nothing is held");
    assert!(
        info.power.describe().contains("unchanged"),
        "host status says so in words: {}",
        info.power.describe()
    );
    assert!(
        !kr_worker::config::document_path(&host.paths()).exists(),
        "no configuration document is created by starting a host"
    );

    // The owner's explicit choice, written the way the command writes it.
    kr_ipc::paths::write_owner_only_file(
        &kr_worker::config::document_path(&host.paths()),
        power_document(SleepInhibitionSetting::MainsOnly).as_bytes(),
    )
    .expect("writes the setting");
    let info: HostInfoResult = client
        .request(Method::HostInfo, &())
        .await
        .expect("the call reaches the daemon")
        .expect("the read succeeds")
        .to_typed()
        .expect("decodes");
    assert_eq!(info.power.setting, SleepInhibitionSetting::MainsOnly);
    assert!(
        !info.power.active,
        "an enabled setting with nothing outstanding holds nothing"
    );
    assert!(
        info.power.withheld_reason.is_present(),
        "and says why: {}",
        info.power.describe()
    );

    // Turning it off again releases whatever was held and says the policy is unchanged.
    kr_ipc::paths::write_owner_only_file(
        &kr_worker::config::document_path(&host.paths()),
        power_document(SleepInhibitionSetting::Off).as_bytes(),
    )
    .expect("writes the setting");
    let info: HostInfoResult = client
        .request(Method::HostInfo, &())
        .await
        .expect("the call reaches the daemon")
        .expect("the read succeeds")
        .to_typed()
        .expect("decodes");
    assert_eq!(info.power.setting, SleepInhibitionSetting::Off);
    assert!(!info.power.active);

    daemon.stop().await;
}

/// KR-REQ-03.27: the assertion is held only while verified foreground work or pending requests
/// exist, names its reason, and is released when that condition ends.
#[test]
fn an_assertion_is_held_for_admitted_work_and_released_when_it_ends() {
    let mut inhibitor = Inhibitor::new();
    // Work alone is not enough: the setting decides.
    let off = inhibitor.evaluate(
        SleepInhibitionSetting::Off,
        Demand {
            sessions_with_work: 2,
            pending_requests: 1,
        },
        PowerSource::Mains,
    );
    assert!(
        !off.active,
        "a host whose owner chose nothing holds nothing"
    );

    let held = inhibitor.evaluate(
        SleepInhibitionSetting::BatteryToo,
        Demand {
            sessions_with_work: 0,
            pending_requests: 1,
        },
        PowerSource::Battery,
    );
    // This platform has the facility, so an assertion is what the answer has to be.
    #[cfg(target_os = "macos")]
    assert!(
        held.active,
        "this platform holds power-management assertions: {held:?}"
    );
    if !held.active {
        // A platform with no assertion facility says so rather than claiming one.
        assert!(held.withheld_reason.is_present());
        return;
    }
    assert_eq!(
        held.reason.as_ref().copied(),
        Some(InhibitionReason::PendingRequests),
        "the reason is the condition that justified it"
    );
    assert!(
        held.holder.is_present(),
        "the assertion names itself so a person can find it in the platform's own listing"
    );
    assert!(held.describe().contains("sleep inhibited"));

    let released = inhibitor.evaluate(
        SleepInhibitionSetting::BatteryToo,
        Demand::default(),
        PowerSource::Battery,
    );
    assert!(
        !released.active,
        "the assertion is released when its condition ends"
    );

    // And a mains-only choice holds nothing on battery, or on a host that will not say.
    let mut inhibitor = Inhibitor::new();
    for source in [PowerSource::Battery, PowerSource::Unknown] {
        let state = inhibitor.evaluate(
            SleepInhibitionSetting::MainsOnly,
            Demand {
                sessions_with_work: 1,
                pending_requests: 0,
            },
            source,
        );
        assert!(
            !state.active,
            "mains-only held an assertion on {}",
            source.as_str()
        );
    }
}

/// KR-REQ-03.27: lid closure, forced sleep and an operating-system override are a possible loss of
/// reachability, and waking never revives expired authority.
#[test]
fn waking_from_a_suspension_does_not_revive_an_expired_action_window() {
    use kr_transport::clock::{ContinuousClock, ManualClock};
    use kr_transport::window::{ActionWindowIssuer, WindowRefusal};

    let clock = ManualClock::new();
    let shared: Arc<dyn ContinuousClock> = Arc::new(clock.clone());
    let issuer = ActionWindowIssuer::new(Arc::clone(&shared), Duration::from_secs(30));
    let connection_id = kr_protocol::ids::ConnectionId::new(kr_ipc::new_uuid());
    let boot_epoch =
        kr_ipc::identity::boot_epoch(&kr_ipc::identity::boot_identity().expect("a boot identity"))
            .expect("a boot epoch");
    let window = issuer
        .issue(connection_id, boot_epoch)
        .expect("a window is issued");
    assert!(
        issuer
            .validate(&window.action_window_id, connection_id, boot_epoch)
            .is_ok(),
        "the window admits a request while it is valid"
    );

    // The machine sleeps: a closed lid, a forced sleep, or a platform policy that overrode the
    // host's request not to. Every deadline is measured on the suspend-aware continuous clock, so
    // the time spent suspended is time spent.
    clock.advance(Duration::from_secs(3_600));
    assert_eq!(
        issuer.validate(&window.action_window_id, connection_id, boot_epoch),
        Err(WindowRefusal::Expired),
        "waking up does not bring an expired window back"
    );
    assert!(power::expired_at_wake(
        &shared,
        shared
            .now()
            .checked_add(Duration::ZERO)
            .expect("an instant")
    ));
}

/// KR-REQ-07.58, KR-REQ-07.69: per-user startup uses the platform's own service mechanism and says
/// which, and what a logout does to it is reported rather than assumed. This starts no worker and
/// no daemon, so it does not show that startup leaves the sleep policy alone; what it shows of
/// sleep is that a host tree nobody has configured holds no sleep setting and inhibits nothing.
#[test]
fn per_user_startup_names_the_platform_service_mechanism_and_reports_what_a_logout_does_to_it() {
    let temp = kr_ipc::testing::TempHost::create();
    let supervisor =
        kr_controller::supervision::detect(&temp.environment(), Path::new("kr-controller"));
    let described = supervisor.describe();
    assert!(
        !described.is_empty(),
        "the host says which service mechanism starts its workers"
    );
    #[cfg(target_os = "macos")]
    assert!(
        described.contains("launchd") || described.contains("detached"),
        "{described}"
    );
    #[cfg(target_os = "linux")]
    assert!(
        described.contains("systemd") || described.contains("detached"),
        "{described}"
    );

    // What logout does to that mechanism is reported rather than assumed, and a claim that a
    // headless session survives logout names the configuration that makes it survive.
    let persistence = kr_controller::desktop::headless_persistence(described);
    assert!(!persistence.mechanism().as_str().is_empty());
    assert!(!persistence.detail().as_str().is_empty());
    if persistence.persistence == LogoutPersistence::SurvivesLogout {
        assert!(
            persistence
                .detail()
                .as_str()
                .to_ascii_lowercase()
                .contains("linger"),
            "{}",
            persistence.detail()
        );
    }
    // The report is about the mechanism this host selected, and none names another: launchd, the
    // refusing supervisor of a daemon for which launchd did not confirm a domain when it started,
    // or the detached process of a build made for tests. A Mac has launchd whichever its daemon
    // chose, so every answer leaves what a logout does to a headless worker not established.
    #[cfg(target_os = "macos")]
    {
        let detached = described == kr_controller::supervision::DETACHED_DESCRIPTION;
        let none = described == kr_controller::supervision::NO_DOMAIN_DESCRIPTION;
        assert_eq!(
            persistence.mechanism().as_str().contains("detached"),
            detached,
            "{}",
            persistence.mechanism()
        );
        assert_eq!(
            persistence.mechanism().as_str().contains("nothing"),
            none,
            "{}",
            persistence.mechanism()
        );
        assert_eq!(
            persistence.mechanism().as_str().contains("launchd"),
            !detached && !none,
            "{}",
            persistence.mechanism()
        );
        assert_eq!(
            persistence.persistence,
            LogoutPersistence::NotEstablished,
            "this host does not read how long a logout leaves a headless worker running"
        );
    }

    // A host tree nobody has configured has no power setting and no configuration document.
    let host = kr_ipc::testing::TempHost::create();
    assert_eq!(
        power::read(&host.environment()),
        SleepInhibitionSetting::Off,
        "a host with no chosen setting inhibits nothing"
    );
    assert!(
        !kr_worker::config::document_path(&host.environment()).exists(),
        "and no document was written to say otherwise"
    );
}

/// The goldens of `fixtures/capability-record/producers.json`, parsed.
fn capability_goldens() -> serde_json::Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/capability-record/producers.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&text).expect("the goldens parse")
}

/// The bytes that a lower-case hexadecimal text spells.
fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hexadecimal"))
        .collect()
}

/// One desktop capability golden of `producers.json`: the record's JSON and its canonical CBOR bytes.
fn capability_golden(name: &str) -> (serde_json::Value, Vec<u8>) {
    let file = capability_goldens();
    assert!(file["records"][name].is_object(), "no golden {name}");
    let wire = file["records"][name]["cbor"]
        .as_str()
        .unwrap_or_else(|| panic!("no canonical bytes in golden {name}"));
    (file["records"][name]["json"].clone(), unhex(wire))
}

/// One export golden of `producers.json`: the JSON of an exported record. The support bundle
/// carries JSON, so an export has no canonical bytes.
fn export_golden(name: &str) -> serde_json::Value {
    let file = capability_goldens();
    assert!(file["records"][name].is_object(), "no golden {name}");
    file["records"][name]["json"].clone()
}

/// The report `report` builds for a desktop on `server`, as it leaves: the host's clock, its derived
/// session name and its search path are in it, and the cases check each before they fix it.
fn built_report(
    server: DisplayServer,
    availability: DesktopAvailability,
) -> kr_protocol::desktop::DesktopCapabilityReport {
    let login = desktop::Login {
        kind: DesktopSessionKind::LinuxLogind,
        platform_session: Some("2".to_owned()),
        generation: Some(7),
        generation_source: kr_protocol::desktop::DesktopGenerationSource::LinuxSessionLeader,
        anchor: None,
        graphic_access: true,
        remote: false,
        availability,
        display_server: server,
        compositor: Some("sway".to_owned()),
    };
    let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
    let context = desktop::from_login(&login, WorkerProfile::DesktopBound, boot);
    desktop::capability::report(
        EnvironmentId::new(Uuid::from_bytes([5; 16])),
        None,
        context,
        CapabilityRevision::new(2),
    )
}

/// A record as the cases pin it: the clock's reading and the host's derived session name, which
/// the case has checked as `report` wrote them, replaced by fixed values. Nothing else changes.
fn fixed(
    mut record: kr_protocol::desktop::CapabilityRecord,
) -> kr_protocol::desktop::CapabilityRecord {
    record.observed_at_ms = kr_protocol::scalars::TimestampMs::new(1_760_000_000_000);
    record.subject.desktop_session_id = kr_protocol::scalars::Nullable::some(
        kr_protocol::ids::DesktopSessionId::new("desktop-1").expect("an identifier"),
    );
    record
}

/// KR-REQ-11.15: the records `report` builds are pinned as they leave, with the triggers in the
/// order they are written (not sorted), the display server's own subject and its absent identity,
/// and the application launch that has not been checked.
#[test]
fn the_desktop_report_is_pinned_with_its_triggers_in_the_order_it_writes_them() {
    let locked = built_report(DisplayServer::Quartz, DesktopAvailability::Locked);
    let x11 = built_report(DisplayServer::X11, DesktopAvailability::Available);
    for report in [&locked, &x11] {
        // A host inside a container has no desktop to name, and then there is no name to compare.
        if desktop::container_environment().reaches_parent_desktop() {
            assert!(
                report.desktop.desktop_session_id.0.is_some(),
                "a login on this host has a derived desktop session name"
            );
        }
        for record in &report.records {
            let name = record.capability.as_str();
            assert_ne!(
                record.observed_at_ms.get(),
                0,
                "{name}: read from the clock"
            );
            assert_eq!(
                record.subject.desktop_session_id, report.desktop.desktop_session_id,
                "{name}: the record names the desktop the report is about"
            );
        }
    }
    let by = |report: &kr_protocol::desktop::DesktopCapabilityReport, name: &str| {
        report
            .records
            .iter()
            .find(|record| record.capability.as_str() == name)
            .cloned()
            .map(fixed)
            .unwrap_or_else(|| panic!("a record for {name}"))
    };
    let capture = by(&locked, capabilities::SCREEN_CAPTURE);
    assert_eq!(
        capture.invalidation,
        vec![
            kr_protocol::desktop::CapabilityInvalidation::DesktopGeneration,
            kr_protocol::desktop::CapabilityInvalidation::WorkerProfile,
            kr_protocol::desktop::CapabilityInvalidation::OsPermission,
            kr_protocol::desktop::CapabilityInvalidation::BinaryIdentity,
        ],
        "the written order is on the wire"
    );
    let server = by(&locked, capabilities::DISPLAY_SERVER);
    let launch = by(&x11, capabilities::APPLICATION_LAUNCH);
    for (name, record) in [
        ("desktop-report-quartz-locked-screen-capture", &capture),
        ("desktop-report-quartz-locked-display-server", &server),
        ("desktop-report-x11-application-launch", &launch),
    ] {
        let (json, wire) = capability_golden(name);
        assert_eq!(
            serde_json::to_value(record).expect("serialises"),
            json,
            "{name}: the record report builds is its golden"
        );
        assert_eq!(
            kr_cbor::to_canonical_vec(record).expect("encodes"),
            wire,
            "{name}: and encodes to its canonical bytes"
        );
    }
}

/// The facilities the cases below plant, each as the capability it serves, the file name that the
/// X11 lookup finds it under, the bytes it holds and the golden of the record built for it. The
/// input injection holds the bytes whose digest the export golden has always carried.
const FACILITIES: [(&str, &str, &[u8], &str); 3] = [
    (
        capabilities::ACCESSIBILITY,
        "dbus-send",
        b"an accessibility facility the report names",
        "desktop-report-x11-facility-accessibility",
    ),
    (
        capabilities::INPUT_INJECTION,
        "xdotool",
        b"a facility the identity names",
        "desktop-report-x11-facility-input-injection",
    ),
    (
        capabilities::SCREEN_CAPTURE,
        "maim",
        b"a screen capture facility the report names",
        "desktop-report-x11-facility-screen-capture",
    ),
];

/// Where the child process of the cases below writes what `report` built for it.
const FACILITY_REPORT_OUT: &str = "KR_FACILITY_REPORT_OUT";

/// The inner half of `report_with_facilities`: in the process that the outer half starts, it builds
/// the report of an X11 desktop and writes each record as `report` left it, with the same record
/// fixed, encoded and exported beside it. The record is read back through JSON for the second
/// export. It is not a case of its own: where nobody asked for the file, it does nothing.
///
/// The lookup of a facility reads the process's search path, and a case cannot change that in
/// place, because every other case in this binary shares it.
#[test]
fn the_facility_report_child_writes_what_report_builds() {
    use kr_protocol::hostinfo::export::ForExport as _;

    let Some(out) = std::env::var_os(FACILITY_REPORT_OUT) else {
        return;
    };
    let report = built_report(DisplayServer::X11, DesktopAvailability::Available);
    let mut written = Vec::new();
    for record in report.records {
        let raw = serde_json::to_value(&record).expect("serialises");
        let read_at = record.observed_at_ms.get();
        let mut pinned = fixed(record);
        // The path of a planted facility is the one thing the folder it is in decides, so the pin
        // names it as a facility of a fixed place. The case checks the real path before this.
        if let Some(tool) = FACILITIES
            .iter()
            .find(|(capability, ..)| *capability == pinned.capability.as_str())
            .map(|(_, tool, ..)| tool)
            && pinned.identity.binary.0.is_some()
        {
            pinned.identity.binary = Nullable::some(format!("/usr/bin/{tool}"));
        }
        let read_back: kr_protocol::desktop::CapabilityRecord =
            serde_json::from_value(serde_json::to_value(&pinned).expect("serialises"))
                .expect("reads");
        let wire: String = kr_cbor::to_canonical_vec(&pinned)
            .expect("encodes")
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        written.push(serde_json::json!({
            "capability": pinned.capability.as_str(),
            "read_at_ms": read_at,
            "raw": raw,
            "json": serde_json::to_value(&pinned).expect("serialises"),
            "cbor": wire,
            "export_composed": serde_json::to_value(pinned.clone().for_export())
                .expect("serialises"),
            "export_read_back": serde_json::to_value(read_back.for_export()).expect("serialises"),
        }));
    }
    let file = serde_json::json!({
        "desktop_session_id": serde_json::to_value(&report.desktop.desktop_session_id)
            .expect("serialises"),
        "records": written,
    });
    std::fs::write(out, serde_json::to_vec(&file).expect("serialises")).expect("writes the report");
}

/// The report of an X11 desktop that `report` builds in a process whose search path holds the three
/// facilities of `FACILITIES` and nothing else, and no display: the folder holding them, what the
/// process printed, and what it wrote.
///
/// The process is this test binary again, started for one case, because the search path that the
/// lookup reads is the process's own.
fn report_with_facilities() -> (tempfile::TempDir, std::process::Output, serde_json::Value) {
    let home = tempfile::tempdir().expect("a directory");
    let bin = home.path().join("bin");
    std::fs::create_dir(&bin).expect("a directory for the facilities");
    for (_, tool, bytes, _) in FACILITIES {
        let path = bin.join(tool);
        std::fs::write(&path, bytes).expect("a facility");
        // A Unix host finds a facility only where a file has an execute bit; any other host
        // takes the file as it is.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                .expect("a facility that runs");
        }
    }
    let out = home.path().join("report.json");
    let output = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args([
            "--exact",
            "the_facility_report_child_writes_what_report_builds",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(FACILITY_REPORT_OUT, &out)
        .env("PATH", &bin)
        .env_remove("DISPLAY")
        .output()
        .expect("starts the case's second half in a process of its own");
    let written = std::fs::read(&out)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(serde_json::Value::Null);
    (home, output, written)
}

/// KR-REQ-11.15: the records `report` builds for facilities it found are pinned as they leave: the
/// path of the facility in `binary`, the words of its digest in `identity.version`, the desktop's
/// own session name and the clock's reading, each checked as written before the case fixes the
/// ones the host decides.
#[test]
fn the_desktop_report_of_a_host_with_its_facilities_is_pinned_with_their_identities() {
    let (home, output, written) = report_with_facilities();
    assert!(
        output.status.success() && written["records"].is_array(),
        "the second half of the case ran: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let records = written["records"].as_array().expect("records");
    assert_eq!(records.len(), 5, "one record for each capability");
    for entry in records {
        let name = entry["capability"].as_str().expect("a capability");
        assert_ne!(
            entry["read_at_ms"].as_u64().expect("a reading"),
            0,
            "{name}: read from the clock"
        );
        assert_eq!(
            entry["raw"]["subject"]["desktop_session_id"], written["desktop_session_id"],
            "{name}: the record names the desktop the report is about"
        );
    }
    for (capability, tool, _, golden) in FACILITIES {
        let entry = records
            .iter()
            .find(|entry| entry["capability"] == capability)
            .unwrap_or_else(|| panic!("a record for {capability}"));
        assert_eq!(
            entry["raw"]["identity"]["binary"],
            home.path().join("bin").join(tool).to_str().expect("a path"),
            "{golden}: the record names the facility the lookup found"
        );
        let (json, wire) = capability_golden(golden);
        assert_eq!(
            entry["json"], json,
            "{golden}: the record report builds is its golden"
        );
        assert_eq!(
            unhex(entry["cbor"].as_str().expect("hexadecimal")),
            wire,
            "{golden}: and encodes to its canonical bytes"
        );
    }
    for name in [
        capabilities::APPLICATION_LAUNCH,
        capabilities::DISPLAY_SERVER,
    ] {
        let entry = records
            .iter()
            .find(|entry| entry["capability"] == name)
            .unwrap_or_else(|| panic!("a record for {name}"));
        assert!(
            entry["raw"]["identity"]["binary"].is_null()
                && entry["raw"]["identity"]["version"].is_null(),
            "{name}: a record that names no facility carries no identity of one"
        );
    }
}

/// KR-REQ-11.15: the support bundle's export of a record `report` built from a facility it found,
/// with its reason and the facility's identity, keeps the words this build composed; the same
/// record read back leaves as the class and length of its sentences, because a sentence that is
/// read is not this build's own. Nothing replaces `identity.version`, which is the digest that
/// `report` wrote; the child run fixes `identity.binary` to a path of a fixed place, after the
/// facility case above has checked the real one.
#[test]
fn the_support_bundle_export_of_a_report_record_is_pinned_composed_and_read_back() {
    let (_home, output, written) = report_with_facilities();
    assert!(
        output.status.success() && written["records"].is_array(),
        "the second half of the case ran: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let entry = written["records"]
        .as_array()
        .expect("records")
        .iter()
        .find(|entry| entry["capability"] == capabilities::INPUT_INJECTION)
        .expect("a record for input injection");
    assert!(
        entry["raw"]["identity"]["version"].is_string(),
        "a facility identity, written by report"
    );
    assert!(entry["raw"]["disabled_reason"].is_string(), "and a reason");
    let composed = &entry["export_composed"];
    let read = &entry["export_read_back"];
    assert_eq!(
        *composed,
        export_golden("desktop-export-composed"),
        "the record this build composed leaves as its words"
    );
    assert_eq!(
        *read,
        export_golden("desktop-export-read-back"),
        "the record that was read leaves as class and length"
    );
    assert_ne!(composed["identity"]["version"], read["identity"]["version"]);
    assert_ne!(composed["disabled_reason"], read["disabled_reason"]);
}
