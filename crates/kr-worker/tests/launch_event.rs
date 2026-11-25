//! The launch surface against a real worker: what a read says while a connection's attachment list
//! is held, and what the stream of events says as the editor and the input move.

use std::sync::Arc;
use std::time::Duration;

use kr_ipc::client::LocalClient;
use kr_ipc::endpoint::Listener;
use kr_ipc::verify::{ControllerIdentity, WorkerIdentity};
use kr_protocol::attachment::{AttachMode, AttachmentCapability, SessionAttachParams};
use kr_protocol::envelope::ActionTarget;
use kr_protocol::hello::PROTOCOL_VERSION;
use kr_protocol::identity::{DesktopBinding, WorkerProfile};
use kr_protocol::ids::{
    ActionId, AttachmentId, BuildId, ControllerGeneration, InputLeaseEpoch, InputSequence,
    SessionEpoch, SessionId,
};
use kr_protocol::input::{InputAcquireParams, InputContent, InputWriteParams, InputWriteResult};
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::Method;
use kr_protocol::recovery::{EventStream, EventsSubscribeParams};
use kr_protocol::root::{LaunchInput, ShellLaunchSurfaceParams, ShellLaunchSurfaceResult};
use kr_protocol::scalars::{Bytes, CanonicalSet, Nullable};
use kr_protocol::session::{Dimensions, DisplayNumber, ShellMode};
use kr_shell_integration::contract::events::{BridgeEvent, HooksActivated};
use kr_shell_integration::contract::fence::LeaseView;
use kr_shell_integration::contract::qualification::ShellKind;
use kr_worker::fence::FenceDriver;
use kr_worker::pty::ShellCommand;
use kr_worker::runtime::SessionRuntime;
use kr_worker::service::{ServiceBinding, WorkerService};
use kr_worker::session::{Session, SessionConfig};

/// How long a case waits for something that is meant to happen.
const BOUND: Duration = Duration::from_secs(20);

fn build() -> BuildId {
    BuildId::new("kr-launch-event/0").expect("a build identifier")
}

/// A managed session with the root editor's fence machine registered and qualified without a
/// bridge, behind a worker service that serves its endpoint.
struct Hosted {
    service: Arc<WorkerService>,
    session_id: SessionId,
    environment_id: kr_protocol::ids::EnvironmentId,
    endpoint: kr_ipc::paths::Endpoint,
    // Declared last: the directory is removed after every field above has let go of its files.
    _temp: kr_ipc::testing::TempHost,
}

impl Hosted {
    fn target(&self) -> ActionTarget {
        ActionTarget {
            environment_id: self.environment_id,
            session_id: Nullable::some(self.session_id),
            session_epoch: Nullable::some(SessionEpoch::V1),
            application_instance_id: Nullable::null(),
            agent_binding_revision: Nullable::null(),
        }
    }
}

async fn managed() -> Hosted {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
    let process = kr_ipc::identity::current_process_start_identity().expect("a process identity");
    let identity = Arc::new(
        WorkerIdentity::generate(
            session_id,
            SessionEpoch::V1,
            boot.clone(),
            process,
            PROTOCOL_VERSION,
        )
        .expect("a session key"),
    );
    let store =
        kr_crypto::store::open_store_in(&environment.secrets_dir()).expect("a secret store");
    let controller = ControllerIdentity::initialise(store.store.as_ref(), environment_id)
        .expect("a controller identity");
    let config = SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id,
        display_number: DisplayNumber::new(1),
        shell: ShellCommand {
            program: "/bin/sh".to_owned(),
            arguments: vec!["-c".to_owned(), "stty raw -echo; exec cat".to_owned()],
            cwd: "/".to_owned(),
            environment: vec![
                ("TERM".to_owned(), "xterm-256color".to_owned()),
                ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
                ("PS1".to_owned(), String::new()),
            ],
        },
        shell_mode: ShellMode::Managed,
        worker_profile: WorkerProfile::HeadlessUser,
        desktop: DesktopBinding::none(),
        dimensions: Dimensions::new(80, 24),
        journal_path: Some(environment.journal_database(session_id)),
        spool_directory: Some(environment.session_spool(session_id)),
        worker_endpoint: None,
        send_queue_bytes: 8 * 1024 * 1024,
        resident_bytes: 1024 * 1024,
        time: kr_worker::action::time::TimeSources::system(),
        launch_profile: kr_protocol::session::LaunchProfile::default(),
    };
    let mut session = Session::open(config).expect("opens the session");
    session.launch().expect("launches the shell");
    session.install_fence(FenceDriver::new(
        session_id,
        LeaseView::unheld(InputLeaseEpoch::new(0)),
        Arc::new(kr_transport::clock::ManualClock::new()),
    ));
    let mut driver = session.fence_mut().expect("a driver");
    assert!(driver.registered(ShellKind::Zsh, "zle-5.9"));
    let _ = driver.bridge_event(
        kr_protocol::ids::RequestId::new(1),
        &BridgeEvent::HooksActivated(HooksActivated {
            session_id,
            prompt_generation: kr_protocol::root::PromptGeneration::new(1),
            modules: Vec::new(),
        }),
    );
    assert!(driver.phase().reports_ready());
    drop(driver);
    let runtime = Arc::new(
        SessionRuntime::start(session, Arc::new(kr_ipc::clock::SystemSharedClock))
            .expect("starts the runtime"),
    );
    let endpoint = environment
        .worker_endpoint(DisplayNumber::new(1))
        .expect("an endpoint");
    let listener = Listener::bind(&endpoint).expect("binds the endpoint");
    let service = Arc::new(
        WorkerService::new(
            Arc::clone(&runtime),
            identity,
            endpoint.clone(),
            ServiceBinding {
                environment_id,
                boot_identity: boot,
                controller_public_key: *controller.public_key(),
                controller_generation: ControllerGeneration::new(1),
                build_id: build(),
                journal_path: None,
            },
        )
        .expect("a worker service"),
    );
    tokio::spawn(Arc::clone(&service).serve(listener));
    Hosted {
        service,
        session_id,
        environment_id,
        endpoint,
        _temp: temp,
    }
}

/// Attaches a terminal and subscribes its stream. It may type when `input` is set.
async fn attached(hosted: &Hosted, input: bool) -> (LocalClient, AttachmentId) {
    let mut client = LocalClient::connect(&hosted.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    if input {
        requested.insert(AttachmentCapability::Input);
    }
    let attached: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            hosted.target(),
            &SessionAttachParams {
                session_id: hosted.session_id,
                mode: AttachMode::Terminal,
                claim_geometry: false,
                dimensions: Nullable::some(Dimensions::new(80, 24)),
                terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                requested,
            },
        )
        .await
        .expect("reaches the worker")
        .expect("attaches")
        .to_typed()
        .expect("decodes");
    let attachment_id = attached.attachment.attachment_id;
    let mut streams = CanonicalSet::new();
    streams.insert(EventStream::Output);
    client
        .request(
            Method::EventsSubscribe,
            &EventsSubscribeParams {
                session_id: hosted.session_id,
                attachment_id,
                streams,
                from_cursor: Nullable::null(),
            },
        )
        .await
        .expect("reaches the worker")
        .expect("subscribes");
    (client, attachment_id)
}

/// Attaches a terminal that holds the input lease, and returns its client, identifier and epoch.
async fn controlling(hosted: &Hosted) -> (LocalClient, AttachmentId, InputLeaseEpoch) {
    let (mut client, attachment_id) = attached(hosted, true).await;
    let lease: kr_protocol::input::InputAcquireResult = client
        .mutate(
            Method::InputAcquire,
            ActionId::new(kr_ipc::new_uuid()),
            hosted.target(),
            &InputAcquireParams {
                session_id: hosted.session_id,
                attachment_id,
                expected_epoch: Nullable::null(),
            },
        )
        .await
        .expect("reaches the worker")
        .expect("acquires")
        .to_typed()
        .expect("decodes");
    (client, attachment_id, lease.lease.epoch)
}

/// Writes `bytes` to the terminal as the holder of the lease.
async fn write(
    session_id: SessionId,
    client: &mut LocalClient,
    attachment_id: AttachmentId,
    epoch: InputLeaseEpoch,
    sequence: u64,
    bytes: &[u8],
) -> Result<InputWriteResult, String> {
    let params = InputWriteParams {
        session_id,
        attachment_id,
        epoch,
        sequence: InputSequence::new(sequence),
        input: InputContent::Bytes {
            bytes: Bytes::new(bytes.to_vec()),
        },
    };
    client
        .request(Method::InputWrite, &params)
        .await
        .map_err(|error| format!("the write did not reach the worker: {error}"))?
        .map_err(|error| format!("the write was refused: {}", error.message))?
        .to_typed()
        .map_err(|error| format!("the answer did not decode: {error}"))
}

/// Asks the worker for the launch surface over `client`.
async fn surface_over(client: &mut LocalClient, session_id: SessionId) -> ShellLaunchSurfaceResult {
    client
        .request(
            Method::ShellLaunchSurface,
            &ShellLaunchSurfaceParams { session_id },
        )
        .await
        .expect("reaches the worker")
        .expect("reads")
        .to_typed()
        .expect("decodes")
}

/// A keystroke is not held back by a read that waits for a connection's attachment list: the
/// read has let the input domain go before it asks.
#[tokio::test(flavor = "multi_thread", worker_threads = 16)]
async fn a_keystroke_is_accepted_while_a_launch_surface_read_waits_for_the_attachment_list() {
    let hosted = managed().await;
    let (mut typist, typing, epoch) = controlling(&hosted).await;
    let (mut reader, watching) = attached(&hosted, false).await;
    let held = hosted
        .service
        .hold_attachment_list(watching)
        .expect("the reader's connection owns its attachment");
    let session_id = hosted.session_id;
    let read = tokio::spawn(async move {
        let surface = surface_over(&mut reader, session_id).await;
        (surface, reader)
    });
    let started = std::time::Instant::now();
    while held.waits() == 0 {
        assert!(
            started.elapsed() < BOUND,
            "the read did not reach the attachment list"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (sent, accepted) = std::sync::mpsc::channel();
    tokio::spawn(async move {
        let written = write(session_id, &mut typist, typing, epoch, 0, b"a").await;
        let _ = sent.send(written.is_ok());
    });
    assert_eq!(
        accepted.recv_timeout(BOUND),
        Ok(true),
        "the keystroke was not accepted while the read waited for the attachment list"
    );
    drop(held);
    let (surface, _reader) = tokio::time::timeout(BOUND, read)
        .await
        .expect("the read ended once the list was let go")
        .expect("the read task ran");
    assert_eq!(
        surface.input,
        LaunchInput::HeldElsewhere,
        "the connection that does not own the holder is told it is held elsewhere"
    );
}
