//! The snapshot and delta protocol, over the worker's own endpoint.
//!
//! A projected attachment used to be sent a rendering of the whole screen after every batch of
//! output. Section 8 forbids exactly that, and these tests are the evidence for what replaced it:
//! one snapshot, its rows in bounded pages, and then one bounded update per batch, each naming the
//! base it continues from.
//!
//! Everything here runs end to end — a real shell writing real sequences into a real
//! pseudo-terminal, and a real client reading notifications off a socket — because the properties
//! at stake are properties of what arrives at a client, not of a function's return value.

use std::sync::Arc;
use std::time::Duration;

use kr_ipc::client::{BoundLink, Client, Codec, LocalClient};
use kr_ipc::endpoint::Listener;
use kr_ipc::verify::WorkerIdentity;
use kr_protocol::attachment::{
    AttachMode, AttachmentCapability, PresentationReason, SessionAttachParams,
    TerminalPresentationMode,
};
use kr_protocol::envelope::{ActionTarget, ControlFrame};
use kr_protocol::hello::PROTOCOL_VERSION;
use kr_protocol::identity::{DesktopBinding, WorkerProfile};
use kr_protocol::ids::{
    ActionId, AttachmentId, BuildId, ControllerGeneration, SessionEpoch, SessionId,
};
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::Method;
use kr_protocol::projection::{
    MAX_PROJECTION_PAGE_ROWS, PaletteProvenance, ProjectedBuffer, ProjectedHyperlink,
    ProjectionDelta, ProjectionReset, ProjectionResetReason, ProjectionRowPage, ProjectionSnapshot,
};
use kr_protocol::recovery::{EventStream, EventsSubscribeParams, EventsSubscribeResult};
use kr_protocol::root::LAUNCH_SURFACE_CHANGED_EVENT;
use kr_protocol::scalars::{Bytes, CanonicalSet, Nullable};
use kr_protocol::session::{Dimensions, DisplayNumber, ShellMode};
use kr_worker::runtime::SessionRuntime;
use kr_worker::service::{ServiceBinding, WorkerService};
use kr_worker::session::{Session, SessionConfig};
use kr_worker::snapshot::PaletteChoice;

mod common;
#[cfg(unix)]
#[path = "common/shutdown.rs"]
mod shutdown;

use common::{LIVENESS_DEADLINE, carries, produced, produced_after, retained};

/// The session's own size. An attachment of exactly this size takes the stream directly.
const CANONICAL: (u64, u64) = (80, 24);

/// A terminal of another size, which is therefore projected.
const SMALLER: (u64, u64) = (40, 10);

struct Host {
    #[cfg(unix)]
    shutdown: shutdown::Shutdown,
    #[cfg(not(unix))]
    _serving: kr_ipc::testing::Serving,
    _service: Arc<WorkerService>,
    runtime: Arc<SessionRuntime>,
    session_id: SessionId,
    environment_id: kr_protocol::ids::EnvironmentId,
    endpoint: kr_ipc::paths::Endpoint,
    /// The control daemon's identity, to forward a paired device's requests as the daemon does.
    controller: Arc<kr_ipc::verify::ControllerIdentity>,
    /// The boot the daemon proves its generation against.
    boot: kr_protocol::identity::BootIdentity,
    // Declared last: the directory is removed after every field above has let go of its files.
    _temp: kr_ipc::testing::TempHost,
}

impl Host {
    /// Closes the session the way a request does, and waits for it to finish closing.
    ///
    /// A test whose application stops by itself does not need this. One whose application prints
    /// until something stops it does, and this is the ordinary way to stop it: a close, the grace
    /// period, the forced stop and the drain. The wait is bounded so a closure that never finishes
    /// fails this test rather than holding the binary.
    async fn end(&self) {
        self.runtime
            .close(kr_protocol::session::ClosureReason::CloseRequested)
            .1
            .release();
        tokio::time::timeout(LIVENESS_DEADLINE, self.runtime.wait_closed())
            .await
            .expect("the session finishes closing");
    }
}

// On Unix the shared guard also runs during unwinding. Forcing the peer closed
// again would start a new ownership writer after the guard joined the first.
#[cfg(not(unix))]
impl Drop for Host {
    /// Stops the shell this fixture started, however the test ended.
    ///
    /// Nothing else reliably does. A session's shell runs in a terminal of its own, and whether
    /// closing the last handle to that terminal hangs it up depends on what the session's own
    /// tasks are still holding, so a test that returned early - because it finished, or because an
    /// assertion failed part of the way through - cannot count on it. None of these applications
    /// ends by itself: each one waits on its terminal for a line, or prints until something stops
    /// it, and a process left waiting or forking a hundred times a second is what the next run of
    /// this binary would be competing with.
    ///
    /// Nothing is named by number here. `Session::force_close` is the host's own forced stop, and
    /// it signals through the handle the session holds, under the lock that keeps the session from
    /// collecting the shell at the same moment. A number can be given to another process the
    /// instant its first owner is collected, so a fixture that read a number, asked whether it was
    /// still the shell and then signalled it would have a window between the answer and the signal
    /// however few calls it made. Going through the owner closes that window rather than narrowing
    /// it, and the session already refuses to signal anything it cannot still confirm.
    ///
    /// This is an attempt rather than a guarantee, and two things can end it without stopping
    /// anything. A session whose lock is poisoned cannot be reached at all: an earlier panic left
    /// the state it holds untrustworthy, which is exactly when `session()` refuses to hand it
    /// over, and that refusal is caught here rather than raised, because a panic inside a drop
    /// that is already unwinding would take the whole test binary down and tell nobody why. And
    /// `force_close` itself answers with an error when it cannot ask about or signal what it
    /// holds. Neither is acted on, because there is nothing a fixture being dropped can do about
    /// either, and because a test that has already failed is the wrong place to raise a second
    /// complaint.
    fn drop(&mut self) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = self.runtime.session().force_close();
        }));
    }
}

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

async fn host(script: &str) -> Host {
    host_with(
        script,
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await
}

async fn host_with(
    script: &str,
    canonical: Dimensions,
    palette: Option<PaletteChoice>,
    send_queue_bytes: usize,
) -> Host {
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
    let controller = Arc::new(
        kr_ipc::verify::ControllerIdentity::initialise(store.store.as_ref(), environment_id)
            .expect("a controller identity"),
    );

    let config = SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id,
        display_number: DisplayNumber::new(1),
        shell: kr_worker::testing::posix_script(script),
        shell_mode: ShellMode::NativeCompat,
        worker_profile: WorkerProfile::HeadlessUser,
        desktop: DesktopBinding::none(),
        dimensions: canonical,
        journal_path: Some(environment.journal_database(session_id)),
        spool_directory: Some(environment.session_spool(session_id)),
        worker_endpoint: None,
        send_queue_bytes,
        resident_bytes: 1024 * 1024,
        time: kr_worker::action::time::TimeSources::system(),
        launch_profile: kr_protocol::session::LaunchProfile::default(),
    };
    let mut session = Session::open(config).expect("opens the session");
    // The palette is chosen at creation, before anything has been produced. That is the only
    // moment it can be chosen honestly, which is why the seam is here and not on an attachment.
    if let Some(choice) = palette {
        session
            .set_initial_palette(choice)
            .expect("the palette is chosen before the session produces anything");
    }
    session.launch().expect("launches the shell");
    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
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
                boot_identity: boot.clone(),
                controller_public_key: *controller.public_key(),
                controller_generation: ControllerGeneration::new(1),
                build_id: build(),
                journal_path: None,
            },
        )
        .expect("a worker service"),
    );
    let serving = kr_ipc::testing::Serving::spawn(Arc::clone(&service).serve(listener));
    Host {
        #[cfg(unix)]
        shutdown: shutdown::Shutdown::new(&temp, &runtime, Some(serving)),
        #[cfg(not(unix))]
        _serving: serving,
        _temp: temp,
        _service: service,
        runtime,
        session_id,
        environment_id,
        endpoint,
        controller,
        boot,
    }
}

fn target(host: &Host) -> ActionTarget {
    ActionTarget {
        environment_id: host.environment_id,
        session_id: Nullable::some(host.session_id),
        session_epoch: Nullable::some(SessionEpoch::V1),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    }
}

/// One attachment and the connection it lives on.
struct Attached {
    client: LocalClient,
    attachment_id: AttachmentId,
    presentation: Option<TerminalPresentationMode>,
    subscribed: EventsSubscribeResult,
}

async fn attach(host: &Host, dimensions: Dimensions, profile: Option<&str>) -> Attached {
    let mut client = LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    let attached: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            target(host),
            &SessionAttachParams {
                session_id: host.session_id,
                mode: AttachMode::Terminal,
                claim_geometry: false,
                dimensions: Nullable::some(dimensions),
                terminal_profile_id: Nullable(profile.map(str::to_owned)),
                requested,
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the attach succeeds")
        .to_typed()
        .expect("decodes");
    let presentation = attached.attachment.presentation.as_ref().copied();
    let attachment_id = attached.attachment.attachment_id;
    let mut streams = CanonicalSet::new();
    streams.insert(EventStream::Output);
    let subscribed: EventsSubscribeResult = client
        .request(
            Method::EventsSubscribe,
            &EventsSubscribeParams {
                session_id: host.session_id,
                attachment_id,
                streams,
                from_cursor: Nullable::null(),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the subscription succeeds")
        .to_typed()
        .expect("decodes");
    Attached {
        client,
        attachment_id,
        presentation,
        subscribed,
    }
}

/// Attaches a client that claims the session's size, which is how a live resize happens.
///
/// A resize is not a client's own window changing: it is the *session's* geometry moving, which
/// every other attachment then sees. Only the owner can move it, so a test that wants a live resize
/// has to take the geometry first.
async fn attach_claiming(host: &Host, dimensions: Dimensions, profile: Option<&str>) -> Attached {
    let mut client = LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    // The claim needs the right as well as the flag: a terminal that asked to own the size and was
    // not granted the capability is not an owner, which is the rule this helper has to satisfy to
    // move the session's geometry at all.
    requested.insert(AttachmentCapability::Geometry);
    let attached: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            target(host),
            &SessionAttachParams {
                session_id: host.session_id,
                mode: AttachMode::Terminal,
                claim_geometry: true,
                dimensions: Nullable::some(dimensions),
                terminal_profile_id: Nullable(profile.map(str::to_owned)),
                requested,
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the attach succeeds")
        .to_typed()
        .expect("decodes");
    let presentation = attached.attachment.presentation.as_ref().copied();
    let attachment_id = attached.attachment.attachment_id;
    let mut streams = CanonicalSet::new();
    streams.insert(EventStream::Output);
    let subscribed: EventsSubscribeResult = client
        .request(
            Method::EventsSubscribe,
            &EventsSubscribeParams {
                session_id: host.session_id,
                attachment_id,
                streams,
                from_cursor: Nullable::null(),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the subscription succeeds")
        .to_typed()
        .expect("decodes");
    Attached {
        client,
        attachment_id,
        presentation,
        subscribed,
    }
}

/// Attaches a client that may type, which is what holding the input lease needs.
async fn attach_with_input(host: &Host, dimensions: Dimensions) -> Attached {
    let mut client = LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    requested.insert(AttachmentCapability::Input);
    let attached: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            target(host),
            &SessionAttachParams {
                session_id: host.session_id,
                mode: AttachMode::Terminal,
                claim_geometry: false,
                dimensions: Nullable::some(dimensions),
                terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                requested,
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the attach succeeds")
        .to_typed()
        .expect("decodes");
    let presentation = attached.attachment.presentation.as_ref().copied();
    let attachment_id = attached.attachment.attachment_id;
    let mut streams = CanonicalSet::new();
    streams.insert(EventStream::Output);
    let subscribed: EventsSubscribeResult = client
        .request(
            Method::EventsSubscribe,
            &EventsSubscribeParams {
                session_id: host.session_id,
                attachment_id,
                streams,
                from_cursor: Nullable::null(),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the subscription succeeds")
        .to_typed()
        .expect("decodes");
    Attached {
        client,
        attachment_id,
        presentation,
        subscribed,
    }
}

/// One thing a projected client received, decoded.
#[derive(Debug)]
enum Event {
    Reset(ProjectionReset),
    Snapshot(Box<ProjectionSnapshot>),
    Rows(ProjectionRowPage),
    Delta(Box<ProjectionDelta>),
    Resync(kr_protocol::recovery::ResyncRequired),
    /// Anything else the session published, named so a test can prove it did not arrive.
    Other(String),
}

/// Section 8's live-forwarding handoff window, which an attachment mid-sequence outlives.
///
/// This is the one wait in this file measured against the clock, because the product's own window
/// is what it is about: passing it must not start forwarding the middle of a sequence. Only the
/// lower bound matters. The test that waits it out holds the parser mid-sequence itself, so
/// overshooting on a busy machine strengthens the assertion rather than racing it, and the margin
/// over the 250 ms is there so a coarse timer cannot come up short.
const HANDOFF_WINDOW: Duration = Duration::from_millis(400);

/// Decodes one notification into the thing a client was sent.
fn decode(notification: kr_protocol::envelope::Notification) -> Event {
    match notification.event_type.as_str() {
        "session.projection.reset" => notification
            .payload
            .to_typed()
            .map(Event::Reset)
            .unwrap_or_else(|error| Event::Other(error.to_string())),
        "session.projection.snapshot" => notification
            .payload
            .to_typed()
            .map(|header| Event::Snapshot(Box::new(header)))
            .unwrap_or_else(|error| Event::Other(error.to_string())),
        "session.projection.rows" => notification
            .payload
            .to_typed()
            .map(Event::Rows)
            .unwrap_or_else(|error| Event::Other(error.to_string())),
        "session.projection.delta" => notification
            .payload
            .to_typed()
            .map(|delta| Event::Delta(Box::new(delta)))
            .unwrap_or_else(|error| Event::Other(error.to_string())),
        "session.resync" => notification
            .payload
            .to_typed()
            .map(Event::Resync)
            .unwrap_or_else(|error| Event::Other(error.to_string())),
        other => Event::Other(other.to_owned()),
    }
}

/// Collects what a client receives until `enough` is satisfied by everything collected so far.
///
/// The condition is asked of the whole run rather than of each event, because what a test waits for
/// is usually a relationship between several of them: a screen and then an update carrying a line,
/// or a reset followed by the snapshot naming the buffer it switched to. `what` is what the failure
/// says the test was waiting for.
async fn collect_until(
    client: &mut LocalClient,
    what: &str,
    mut enough: impl FnMut(&[Event]) -> bool,
) -> Vec<Event> {
    let started = tokio::time::Instant::now();
    let deadline = started + LIVENESS_DEADLINE;
    let mut seen = Vec::new();
    while !enough(&seen) {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let frame = match tokio::time::timeout(remaining, client.recv()).await {
            Ok(Ok(frame)) => frame,
            Ok(Err(error)) => {
                panic!("the connection ended while waiting for {what}: {error}: {seen:?}")
            }
            Err(_) => panic!("waited {:?} for {what}: {seen:?}", started.elapsed()),
        };
        if let ControlFrame::Notification(notification) = frame {
            seen.push(decode(notification));
        }
    }
    seen
}

/// Collects until the snapshot's last row page has arrived, which is one whole screen.
///
/// A client holds nothing until the page saying `more: false` reaches it, so this is the condition
/// every test that reads an installed screen waits for.
async fn collect_until_installed(client: &mut LocalClient) -> Vec<Event> {
    collect_until(client, "a screen to finish installing", |seen| {
        seen.iter()
            .any(|event| matches!(event, Event::Rows(page) if !page.more))
    })
    .await
}

/// Collects until this client is told to resynchronise, and returns what it was sent before that.
async fn collect_until_resync(client: &mut LocalClient, what: &str) -> Vec<Event> {
    collect_until(client, what, |seen| {
        seen.iter().any(|event| matches!(event, Event::Resync(_)))
    })
    .await
}

/// Collects until `enough` is satisfied, or until this client is told to resynchronise instead.
///
/// Those are the only two answers there are for a subscriber the session is keeping up with or has
/// given up on, and a test that waited only for the first would wait out its whole deadline for the
/// second. The second is read from the socket rather than from the session, because the marker is
/// queued behind whatever the subscriber has not read yet: a client whose queue has just filled is
/// still owed every delivery already in it, and the session's own flag is set before those arrive.
/// Which of the two answers came is then the caller's assertion rather than this wait's.
async fn collect_until_drawn_or_told(
    client: &mut LocalClient,
    what: &str,
    mut enough: impl FnMut(&[Event]) -> bool,
) -> Vec<Event> {
    collect_until(client, what, |seen| {
        enough(seen) || seen.iter().any(|event| matches!(event, Event::Resync(_)))
    })
    .await
}

/// Returns the resynchronisation marker a run of events carries.
fn resync_of(events: &[Event]) -> kr_protocol::recovery::ResyncRequired {
    events
        .iter()
        .find_map(|event| match event {
            Event::Resync(marker) => Some(*marker),
            _ => None,
        })
        .unwrap_or_else(|| panic!("a resynchronisation marker: {events:?}"))
}

/// Returns the text of every row an update in this run carried.
fn updated_text(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Delta(delta) => Some(delta.as_ref()),
            _ => None,
        })
        .flat_map(|delta| {
            delta.rows.iter().map(|row| {
                row.runs
                    .iter()
                    .map(|run| run.text.as_str())
                    .collect::<String>()
            })
        })
        .collect()
}

/// Subscribes again from a cursor, which is what a client does when it is told to resynchronise.
async fn resubscribe(host: &Host, attached: &mut Attached, from: u64) -> EventsSubscribeResult {
    let mut streams = CanonicalSet::new();
    streams.insert(EventStream::Output);
    attached
        .client
        .request(
            Method::EventsSubscribe,
            &EventsSubscribeParams {
                session_id: host.session_id,
                attachment_id: attached.attachment_id,
                streams,
                from_cursor: Nullable::some(kr_protocol::scalars::U64::new(from)),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the subscription succeeds")
        .to_typed()
        .expect("decodes")
}

/// Returns the bytes of a run of output batches, end to end.
///
/// A marker a test is waiting for is a property of the stream rather than of one delivery, and a
/// host that split it across two batches would be answering correctly; a condition that looked
/// inside each batch on its own would wait for ever for something that had already arrived.
fn joined(batches: &[(u64, Vec<u8>)]) -> Vec<u8> {
    batches
        .iter()
        .flat_map(|(_, bytes)| bytes.iter().copied())
        .collect()
}

/// Collects the output batches a client receives until `enough` is satisfied, with their cursors.
async fn collect_output_until(
    client: &mut LocalClient,
    what: &str,
    mut enough: impl FnMut(&[(u64, Vec<u8>)]) -> bool,
) -> Vec<(u64, Vec<u8>)> {
    let started = tokio::time::Instant::now();
    let deadline = started + LIVENESS_DEADLINE;
    let mut seen = Vec::new();
    while !enough(&seen) {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let frame = match tokio::time::timeout(remaining, client.recv()).await {
            Ok(Ok(frame)) => frame,
            Ok(Err(error)) => {
                panic!("the connection ended while waiting for {what}: {error}: {seen:?}")
            }
            Err(_) => panic!("waited {:?} for {what}: {seen:?}", started.elapsed()),
        };
        let ControlFrame::Notification(notification) = frame else {
            continue;
        };
        if notification.event_type.as_str() != "session.output" {
            continue;
        }
        if let Ok(event) = notification
            .payload
            .to_typed::<kr_protocol::recovery::OutputEvent>()
        {
            seen.push((event.cursor.get(), event.bytes.as_slice().to_vec()));
        }
    }
    seen
}

/// Collects the output batches a client receives until `enough` is satisfied, and fails at once if
/// the session tells it to begin again first.
///
/// What a test waits for here is the stream going on reaching a terminal. A terminal that is told
/// to begin again is sent nothing more until it subscribes, so a wait for the next output would run
/// out its whole deadline before saying what went wrong.
async fn collect_output_unless_told(
    client: &mut LocalClient,
    what: &str,
    mut enough: impl FnMut(&[(u64, Vec<u8>)]) -> bool,
) -> Vec<(u64, Vec<u8>)> {
    let started = tokio::time::Instant::now();
    let deadline = started + LIVENESS_DEADLINE;
    let mut seen = Vec::new();
    while !enough(&seen) {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let frame = match tokio::time::timeout(remaining, client.recv()).await {
            Ok(Ok(frame)) => frame,
            Ok(Err(error)) => {
                panic!("the connection ended while waiting for {what}: {error}: {seen:?}")
            }
            Err(_) => panic!("waited {:?} for {what}: {seen:?}", started.elapsed()),
        };
        let ControlFrame::Notification(notification) = frame else {
            continue;
        };
        assert!(
            notification.event_type.as_str() != "session.resync",
            "the session told the client to begin again while it waited for {what}: {seen:?}"
        );
        if notification.event_type.as_str() != "session.output" {
            continue;
        }
        if let Ok(event) = notification
            .payload
            .to_typed::<kr_protocol::recovery::OutputEvent>()
        {
            seen.push((event.cursor.get(), event.bytes.as_slice().to_vec()));
        }
    }
    seen
}

/// A client that holds the input lease, which is how a test makes an application write.
///
/// Nothing here waits for an application to reach a point by itself. A fixture that prints on its
/// own timetable and a test that hopes to attach between two of its lines are two clocks racing,
/// and the machine decides which wins; a fixture that waits for a keystroke is not a clock at all.
/// This is the keystroke, sent over the product's own input path.
struct Typist {
    client: LocalClient,
    attachment_id: AttachmentId,
    epoch: kr_protocol::ids::InputLeaseEpoch,
    sequence: u64,
}

/// Attaches a client that may type and takes the input lease for it.
///
/// It subscribes to nothing. Its part is to make the application write, and a subscription nobody
/// reads is a queue that fills for a reason no test here is about.
async fn typist(host: &Host) -> Typist {
    let mut client = LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    requested.insert(AttachmentCapability::Input);
    let attached: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            target(host),
            &SessionAttachParams {
                session_id: host.session_id,
                mode: AttachMode::Terminal,
                claim_geometry: false,
                dimensions: Nullable::some(Dimensions::new(CANONICAL.0, CANONICAL.1)),
                terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                requested,
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the attach succeeds")
        .to_typed()
        .expect("decodes");
    let attachment_id = attached.attachment.attachment_id;
    let lease: kr_protocol::input::InputAcquireResult = client
        .mutate(
            Method::InputAcquire,
            ActionId::new(kr_ipc::new_uuid()),
            target(host),
            &kr_protocol::input::InputAcquireParams {
                session_id: host.session_id,
                attachment_id,
                expected_epoch: Nullable::null(),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the lease is granted")
        .to_typed()
        .expect("decodes");
    Typist {
        client,
        attachment_id,
        epoch: lease.lease.epoch,
        sequence: 0,
    }
}

impl Typist {
    /// Types `bytes` into the application, and waits until the host has taken all of them.
    async fn type_bytes(&mut self, host: &Host, bytes: &[u8]) {
        let accepted: kr_protocol::input::InputWriteResult = self
            .client
            .request(
                Method::InputWrite,
                &kr_protocol::input::InputWriteParams {
                    session_id: host.session_id,
                    attachment_id: self.attachment_id,
                    epoch: self.epoch,
                    sequence: kr_protocol::ids::InputSequence::new(self.sequence),
                    input: kr_protocol::input::InputContent::Bytes {
                        bytes: Bytes::new(bytes.to_vec()),
                    },
                },
            )
            .await
            .expect("the call reaches the worker")
            .expect("the keystrokes are accepted")
            .to_typed()
            .expect("decodes");
        assert_eq!(
            accepted.forwarded_bytes.get(),
            bytes.len() as u64,
            "the host took every byte of {} rather than holding any back",
            String::from_utf8_lossy(bytes).escape_debug()
        );
        self.sequence += 1;
    }

    /// Releases the next step of an application that is waiting for a line.
    async fn release(&mut self, host: &Host) {
        self.type_bytes(host, b"\n").await;
    }
}

fn text_of(page: &ProjectionRowPage) -> Vec<String> {
    page.rows
        .iter()
        .map(|row| row.runs.iter().map(|run| run.text.as_str()).collect())
        .collect()
}

/// KR-REQ-08.78 and KR-REQ-08.83: a snapshot carries the whole of what a screen is, then its rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console draws the screen itself, so the output the session retains is its rendering and not the sequences the application wrote"
)]
async fn a_snapshot_carries_the_state_of_a_screen_and_then_its_rows_in_pages() {
    // A screen in a state of its own, so that what the snapshot carries is the session's answer
    // rather than the defaults agreeing with the defaults: a window title and one pushed onto the
    // stack, a saved cursor, a scroll region, a mode the application turned on, a tab stop it set,
    // and the alternate character set designated as G1.
    let host = host(
        "printf 'hello from the session\\r\\n'; \
         printf '\\033]2;a session with a title\\033\\134'; \
         printf '\\033[22;2t'; \
         printf '\\033]2;the title on top\\033\\134'; \
         printf '\\0337'; \
         printf '\\033[3;18r'; \
         printf '\\033[?1000h'; \
         printf '\\033[5;1H\\033H'; \
         printf '\\033)0'; \
         read -r _",
    )
    .await;
    // The last of those sequences, waited for rather than allowed a while: what the snapshot has
    // to carry is a screen this application has finished making.
    produced(&host.runtime, b"\x1b)0").await;
    let mut attached = attach(
        &host,
        Dimensions::new(SMALLER.0, SMALLER.1),
        Some("xterm-256color"),
    )
    .await;
    assert_eq!(
        attached.presentation,
        Some(TerminalPresentationMode::Viewport),
        "a terminal of another size is projected"
    );
    let events = collect_until_installed(&mut attached.client).await;

    let Some(Event::Reset(reset)) = events.first() else {
        panic!("the first thing a projected client receives is a reset: {events:?}");
    };
    assert_eq!(
        reset.reason,
        ProjectionResetReason::Attached,
        "and it says why"
    );

    let Some(Event::Snapshot(header)) = events.get(1) else {
        panic!("then the state of the screen: {events:?}");
    };
    assert_eq!(
        header.projection_generation, reset.projection_generation,
        "the snapshot belongs to the generation the reset named"
    );
    assert_eq!(
        header.output_cursor.get(),
        attached.subscribed.from_cursor.get(),
        "and it describes the cursor the subscription starts from"
    );
    assert_eq!(header.active_buffer, ProjectedBuffer::Primary);
    assert_eq!(
        header.dimensions,
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        "the canonical dimensions are the session's, not this client's"
    );
    assert_eq!(
        header.viewport.columns.get(),
        SMALLER.0,
        "and the viewport is this client's own window on them"
    );
    assert_eq!(header.viewport.rows.get(), SMALLER.1);
    assert!(
        header.modes.iter().any(|mode| mode.mode.get() == 7),
        "the mode state is carried: a client that did not know about autowrap could not put a \
         terminal back into it"
    );
    assert!(
        !header.tab_stops.is_empty(),
        "so are the tab stops, which a restoration has to reproduce"
    );
    assert!(
        header.cursor.column.get() <= CANONICAL.0,
        "the cursor is a canonical position"
    );
    // And every other field the requirement names, against a session that set each of them. A
    // snapshot that carried the defaults would pass an assertion that only checked a field was
    // present.
    assert_eq!(
        header.title.window, "the title on top",
        "the title the application set is the title the snapshot carries"
    );
    assert!(
        header
            .title_stack
            .iter()
            .any(|entry| entry.window.0.as_deref() == Some("a session with a title")),
        "and the stack it pushed one onto, which a restoration cannot rebuild from the screen: \
         {:?}",
        header.title_stack
    );
    assert_eq!(
        (header.margins.top.get(), header.margins.bottom.get()),
        (2, 17),
        "the scroll region is the one the application set, zero-based"
    );
    let saved = header
        .saved_cursors
        .iter()
        .find(|saved| saved.buffer == ProjectedBuffer::Primary)
        .expect("the cursor this session saved");
    assert_eq!(
        (saved.column.get(), saved.row.get()),
        (0, 1),
        "the cursor this session saved is carried where it was saved, because nothing on the \
         screen says where that was: the application printed one line and saved the cursor after \
         it"
    );
    assert!(
        header
            .modes
            .iter()
            .any(|mode| mode.mode.get() == 1000 && mode.enabled),
        "a mode the application turned on is carried as on: {:?}",
        header.modes
    );
    assert!(
        header.tab_stops.iter().any(|stop| stop.get() == 0),
        "the tab stop it set is among them: {:?}",
        header.tab_stops
    );
    assert_eq!(
        header.charsets.g1, "DecLineDrawing",
        "and the character set it designated, which decides what its next output means"
    );

    let pages: Vec<&ProjectionRowPage> = events
        .iter()
        .filter_map(|event| match event {
            Event::Rows(page) => Some(page),
            _ => None,
        })
        .collect();
    assert!(!pages.is_empty(), "the rows follow the state: {events:?}");
    assert!(
        pages
            .iter()
            .all(|page| page.rows.len() as u64 <= MAX_PROJECTION_PAGE_ROWS),
        "every page is inside the row bound"
    );
    assert!(
        pages.iter().take(pages.len() - 1).all(|page| page.more),
        "every page but the last says more follow"
    );
    assert!(
        !pages[pages.len() - 1].more,
        "and the last one says the screen is complete"
    );
    assert!(
        pages
            .iter()
            .all(|page| page.output_cursor == header.output_cursor),
        "every page belongs to the snapshot it completes"
    );
    let drawn: Vec<String> = pages
        .iter()
        .filter(|page| page.buffer == ProjectedBuffer::Primary)
        .flat_map(|page| text_of(page))
        .collect();
    assert!(
        drawn
            .iter()
            .any(|row| row.contains("hello from the session")),
        "the rows carry what the application wrote: {drawn:?}"
    );
    let ordered: Vec<u64> = pages
        .iter()
        .filter(|page| page.buffer == ProjectedBuffer::Primary)
        .flat_map(|page| page.rows.iter().map(|row| row.row.get()))
        .collect();
    let mut sorted = ordered.clone();
    sorted.sort_unstable();
    assert_eq!(ordered, sorted, "rows arrive in stable-identifier order");
    assert!(
        pages
            .iter()
            .any(|page| page.buffer == ProjectedBuffer::Alternate),
        "both buffers are carried, so leaving a full-screen application finds the shell as it was"
    );
}

/// KR-REQ-08.57, KR-REQ-08.83: ordinary output is a bounded update, never a repaint per batch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_projected_attachment_receives_bounded_updates_rather_than_a_repaint_per_batch() {
    // Separate batches. Nothing here is spaced by a timer: the application writes a line when this
    // test types one, and the test types the next only once the update carrying the previous one
    // has arrived, so no two of them can be one production however slow the machine is.
    //
    // The last line is a fence rather than a batch under test. Every assertion below is about the
    // whole of what this client was sent, and a repaint the session queued behind the third
    // batch's update would escape a run that stopped at that update; the fence's own update cannot
    // arrive before anything queued in front of it.
    let host = host("stty -echo -echonl || exit 1; printf 'first\\r\\n'; exec cat").await;
    produced(&host.runtime, b"first\r\r\n").await;
    let mut typist = typist(&host).await;
    let mut attached = attach(
        &host,
        Dimensions::new(SMALLER.0, SMALLER.1),
        Some("xterm-256color"),
    )
    .await;
    let mut events = collect_until_installed(&mut attached.client).await;
    for batch in ["second", "third", "kr-fence"] {
        typist
            .type_bytes(&host, format!("{batch}\n").as_bytes())
            .await;
        // The whole line, ending included, before the next one is typed. A line ending still on
        // its way would be read with the line after it, and whatever that batch then produced
        // would be behind the next fence rather than inside it.
        produced(&host.runtime, format!("{batch}\r\n").as_bytes()).await;
        events.extend(
            collect_until(
                &mut attached.client,
                "the update carrying this batch",
                |seen| updated_text(seen).iter().any(|row| row.contains(batch)),
            )
            .await,
        );
    }

    let snapshots = events
        .iter()
        .filter(|event| matches!(event, Event::Snapshot(_)))
        .count();
    assert_eq!(
        snapshots, 1,
        "one snapshot installs the client, and nothing repaints it afterwards: {events:?}"
    );
    let deltas: Vec<&ProjectionDelta> = events
        .iter()
        .filter_map(|event| match event {
            Event::Delta(delta) => Some(delta.as_ref()),
            _ => None,
        })
        .collect();
    assert!(
        deltas.len() >= 2,
        "the batches after the snapshot arrive as updates: {events:?}"
    );
    for delta in &deltas {
        assert!(
            (delta.rows.len() as u64) < CANONICAL.1,
            "an update carries the rows that changed, not the screen: {} of {} rows",
            delta.rows.len(),
            CANONICAL.1
        );
    }
    // And they carry the application's output rather than being empty messages with a valid cursor
    // chain: each batch's text is in the rows of one of them.
    let carried = updated_text(&events);
    for batch in ["second", "third"] {
        assert!(
            carried.iter().any(|row| row.contains(batch)),
            "the {batch} batch reached the client as an update: {carried:?}"
        );
    }
    // The updates chain: each one continues from the cursor the previous one ended at.
    let mut held = events
        .iter()
        .find_map(|event| match event {
            Event::Snapshot(header) => Some(header.output_cursor.get()),
            _ => None,
        })
        .expect("a snapshot");
    for delta in &deltas {
        assert_eq!(
            delta.base_cursor.get(),
            held,
            "every update names the base it continues from"
        );
        held = delta.next_cursor.get();
    }
}

/// KR-REQ-08.80: a client subscribes from a cursor, and the state it is given is the state there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn subscribing_returns_the_state_at_a_cursor_and_queues_what_follows() {
    // The two halves of this are ordered by the test rather than by two sleeps hoping to land
    // between them: the application writes what came before this client when it is typed, and the
    // line that follows only once the subscription has been answered.
    let host = host("stty -echo -echonl || exit 1; printf 'kr-ready\\r\\n'; exec cat").await;
    produced(&host.runtime, b"kr-ready\r\r\n").await;
    let mut typist = typist(&host).await;
    typist.type_bytes(&host, b"before anybody attached\n").await;
    produced(&host.runtime, b"before anybody attached\r\n").await;

    let mut attached = attach(
        &host,
        Dimensions::new(SMALLER.0, SMALLER.1),
        Some("xterm-256color"),
    )
    .await;
    let at = attached.subscribed.from_cursor.get();
    assert!(
        at > 0,
        "the session had produced output before this client arrived"
    );
    // Asked for before the screen is read, which is the half of this requirement a client
    // attaching to a quiet session never reaches: what follows the cursor has to be queued behind
    // the screen rather than folded into it or dropped for arriving too early. Where the
    // application gets to it is the machine's business; what this orders is the request.
    typist.type_bytes(&host, b"after\n").await;
    let events = collect_until(
        &mut attached.client,
        "the screen at the cursor and the update for the output that followed it",
        |seen| {
            seen.iter()
                .any(|event| matches!(event, Event::Rows(page) if !page.more))
                && updated_text(seen).iter().any(|row| row.contains("after"))
        },
    )
    .await;
    let header = events
        .iter()
        .find_map(|event| match event {
            Event::Snapshot(header) => Some(header.as_ref()),
            _ => None,
        })
        .expect("a snapshot");
    assert_eq!(
        header.output_cursor.get(),
        at,
        "the state is the state at the cursor the subscription named"
    );
    let first = events
        .iter()
        .find_map(|event| match event {
            Event::Delta(delta) => Some(delta.as_ref()),
            _ => None,
        })
        .expect("an update for the output that followed");
    assert_eq!(
        first.base_cursor.get(),
        at,
        "and what followed is queued after it, with nothing in between"
    );
    let pages: Vec<&ProjectionRowPage> = events
        .iter()
        .filter_map(|event| match event {
            Event::Rows(page) => Some(page),
            _ => None,
        })
        .collect();
    let drawn: Vec<String> = pages.iter().flat_map(|page| text_of(page)).collect();
    assert!(
        drawn
            .iter()
            .any(|row| row.contains("before anybody attached")),
        "the screen it is given is the screen as it is, not the bytes that made it: {drawn:?}"
    );
    // And what followed the cursor arrived as rows, not merely as a delta with the right base: a
    // subscription that named the state at a cursor and then delivered nothing of what came after
    // it would satisfy every assertion above.
    let updated = updated_text(&events);
    assert!(
        updated.iter().any(|row| row.contains("after")),
        "the output that followed the cursor was delivered as the rows it changed: {updated:?}"
    );
}

/// KR-REQ-08.83: a buffer switch replaces the screen, so it sends an explicit projection reset.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_buffer_switch_sends_an_explicit_projection_reset() {
    // The application takes the screen when this test asks it to, rather than a fixed moment after
    // it started that an attachment has to be squeezed in before.
    let host = host(
        "stty -echo -echonl || exit 1; printf 'the shell\\r\\n'; read -r _; \
         printf '\\033[?1049h'; printf 'the application\\r\\n'; read -r _",
    )
    .await;
    produced(&host.runtime, b"the shell\r\r\n").await;
    let mut typist = typist(&host).await;
    let mut attached = attach(
        &host,
        Dimensions::new(SMALLER.0, SMALLER.1),
        Some("xterm-256color"),
    )
    .await;
    // Installed on the shell's own screen first, so the switch is something this client is shown
    // rather than something it was attached after.
    let mut events = collect_until_installed(&mut attached.client).await;
    typist.release(&host).await;
    events.extend(
        collect_until(
            &mut attached.client,
            "the reset carrying the buffer switch and the screen that replaced it",
            |seen| {
                seen.iter().any(|event| {
                    matches!(event, Event::Reset(reset)
                    if reset.reason == ProjectionResetReason::BufferSwitch)
                }) && seen.iter().any(|event| {
                    matches!(event, Event::Snapshot(header)
                        if header.active_buffer == ProjectedBuffer::Alternate)
                })
            },
        )
        .await,
    );

    let resets: Vec<&ProjectionReset> = events
        .iter()
        .filter_map(|event| match event {
            Event::Reset(reset) => Some(reset),
            _ => None,
        })
        .collect();
    assert!(
        resets
            .iter()
            .any(|reset| reset.reason == ProjectionResetReason::BufferSwitch),
        "the switch into the alternate buffer is a reset and says so: {events:?}"
    );
    let generations: Vec<u64> = resets
        .iter()
        .map(|reset| reset.projection_generation.get())
        .collect();
    assert!(
        generations.windows(2).all(|pair| pair[1] > pair[0]),
        "and each reset is a new generation, so the same cursor cannot name two screens: \
         {generations:?}"
    );
    let switched = events
        .iter()
        .filter_map(|event| match event {
            Event::Snapshot(header) => Some(header.as_ref()),
            _ => None,
        })
        .next_back()
        .expect("a snapshot after the switch");
    assert_eq!(
        switched.active_buffer,
        ProjectedBuffer::Alternate,
        "the fresh snapshot says which buffer is showing"
    );
}

/// KR-REQ-08.82: restoration emits rendering only, whatever the history contained.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console draws the screen itself, so the output the session retains is its rendering and not the sequences the application wrote"
)]
async fn a_projection_carries_no_side_effect_the_history_contained() {
    // A bell, a clipboard write, a desktop notification, a title change, a hyperlink and a query,
    // all before anybody attaches. Only two of those are state; the rest happened.
    let host = host(
        "printf '\\a'; printf '\\033]52;c;c2VjcmV0\\033\\134'; printf '\\033]99;;hello\\033\\134'; \
         printf '\\033]2;a title\\033\\134'; printf '\\033]8;;https://example.invalid/g\\033\\134linked\\033]8;;\\033\\134\\r\\n'; \
         printf '\\033[c'; read -r _",
    )
    .await;
    produced(&host.runtime, b"\x1b[c").await;
    let mut attached = attach(
        &host,
        Dimensions::new(SMALLER.0, SMALLER.1),
        Some("xterm-256color"),
    )
    .await;
    let events = collect_until_installed(&mut attached.client).await;

    // Nothing but the four projection events arrives. There is no variant that can ring, copy,
    // notify, download, launch or ask anything, so the closure is the proof.
    for event in &events {
        assert!(
            matches!(
                event,
                Event::Reset(_) | Event::Snapshot(_) | Event::Rows(_) | Event::Delta(_)
            ),
            "a projected client receives projection events and nothing else: {event:?}"
        );
    }
    let header = events
        .iter()
        .find_map(|event| match event {
            Event::Snapshot(header) => Some(header.as_ref()),
            _ => None,
        })
        .expect("a snapshot");
    assert_eq!(
        header.title.window, "a title",
        "a title is state, so it is restored"
    );
    let linked: Vec<ProjectedHyperlink> = events
        .iter()
        .filter_map(|event| match event {
            Event::Rows(page) => Some(page),
            _ => None,
        })
        .flat_map(|page| {
            page.rows.iter().flat_map(|row| {
                row.runs
                    .iter()
                    .filter_map(|run| run.hyperlink.as_ref().cloned())
            })
        })
        .collect();
    assert_eq!(
        linked,
        vec![link("https://example.invalid/g", "")],
        "a hyperlink is inert metadata on the cells it covers, restored so a later click works"
    );
}

/// KR-REQ-08.29: links to one target with different identifiers reach a client as different
/// links, in the rows of the screen it is installed from and in the updates after it.
///
/// A client that was sent only the target would take two links an application kept apart for one,
/// and a link that wraps for two.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console draws the screen itself, so the output the session retains is its rendering and not the sequences the application wrote"
)]
async fn links_to_one_target_with_different_identifiers_reach_a_client_as_different_links() {
    let target = "https://example.invalid/guide";
    let host = host(&format!(
        "stty -echo -echonl || exit 1; \
         printf '\\033]8;id=a;{target}\\033\\134one\\033]8;;\\033\\134\\r\\n'; \
         printf '\\033]8;id=b:name=x;{target}\\033\\134two\\033]8;;\\033\\134\\r\\n'; exec cat"
    ))
    .await;
    produced(&host.runtime, b"two\x1b]8;;\x1b\\\r\r\n").await;
    let mut typist = typist(&host).await;
    let mut attached = attach(
        &host,
        Dimensions::new(SMALLER.0, SMALLER.1),
        Some("xterm-256color"),
    )
    .await;
    let installed = collect_until_installed(&mut attached.client).await;
    let linked: Vec<ProjectedHyperlink> = installed
        .iter()
        .filter_map(|event| match event {
            Event::Rows(page) => Some(page),
            _ => None,
        })
        .flat_map(|page| page.rows.iter())
        .flat_map(|row| {
            row.runs
                .iter()
                .filter_map(|run| run.hyperlink.as_ref().cloned())
        })
        .collect();
    assert_eq!(
        linked,
        vec![link(target, "id=a"), link(target, "id=b:name=x")],
        "each run carries the link it is inside, with its parameters in key order"
    );

    // A link opened and closed around some text, and then one left open: the ranges of the update
    // that carries the text, and the link the next character belongs to.
    typist
        .type_bytes(
            &host,
            format!("\x1b]8;id=c;{target}\x1b\\three\x1b]8;;\x1b\\\n").as_bytes(),
        )
        .await;
    produced(&host.runtime, b"three\x1b]8;;\x1b\\\r\n").await;
    typist
        .type_bytes(&host, format!("\x1b]8;id=d;{target}\x1b\\\n").as_bytes())
        .await;
    produced(
        &host.runtime,
        format!("\x1b]8;id=d;{target}\x1b\\\r\n").as_bytes(),
    )
    .await;
    let updates = collect_until(
        &mut attached.client,
        "the updates that carry the two links",
        |seen| {
            let (ranges, open) = update_links(seen);
            ranges.contains(&link(target, "id=c")) && open.contains(&link(target, "id=d"))
        },
    )
    .await;
    let (ranges, open) = update_links(&updates);
    assert!(
        ranges.contains(&link(target, "id=c")),
        "the range an update carries names its link, parameters and all: {ranges:?}"
    );
    assert!(
        open.contains(&link(target, "id=d")),
        "and so does the link an update says is open: {open:?}"
    );
}

/// A cursor saved while the locking shift selected the shift-out set is sent with that shift, which
/// is not the shift the session is in now: a restore puts the one back that was saved.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console draws the screen itself, so the output the session retains is its rendering and not the sequences the application wrote"
)]
async fn a_saved_cursor_reaches_a_client_with_the_shift_it_was_saved_under() {
    let host = host(
        "stty -echo -echonl || exit 1; \
         printf '\\033)0\\016\\0337\\017'; read -r _",
    )
    .await;
    produced(&host.runtime, b"\x1b7\x0f").await;
    let mut attached = attach(
        &host,
        Dimensions::new(SMALLER.0, SMALLER.1),
        Some("xterm-256color"),
    )
    .await;
    let events = collect_until_installed(&mut attached.client).await;
    let Some(Event::Snapshot(header)) = events.get(1) else {
        panic!("the state of the screen follows the reset: {events:?}");
    };
    assert!(
        !header.charsets.shift_out,
        "the session has shifted back in since it saved"
    );
    let saved = header
        .saved_cursors
        .iter()
        .find(|saved| saved.buffer == ProjectedBuffer::Primary)
        .expect("the cursor this session saved");
    assert_eq!(saved.charsets.g1, "DecLineDrawing");
    assert!(
        saved.charsets.shift_out,
        "the saved cursor says the shifted-out set was selected when it was saved"
    );
}

/// The links the ranges of the updates among `events` carry, and the links they open.
fn update_links(events: &[Event]) -> (Vec<ProjectedHyperlink>, Vec<ProjectedHyperlink>) {
    let deltas = events.iter().filter_map(|event| match event {
        Event::Delta(delta) => Some(delta.as_ref()),
        _ => None,
    });
    let mut ranges = Vec::new();
    let mut open = Vec::new();
    for delta in deltas {
        ranges.extend(delta.hyperlinks.iter().map(|range| range.link.clone()));
        if let Some(change) = delta.hyperlink.0.as_ref()
            && let Some(opened) = change.link.0.as_ref()
        {
            open.push(opened.clone());
        }
    }
    (ranges, open)
}

fn link(uri: &str, params: &str) -> ProjectedHyperlink {
    ProjectedHyperlink {
        uri: uri.to_owned(),
        params: params.to_owned(),
    }
}

/// KR-ACC-002: a hyperlink is still there, and still inert, after a reconnection and a resize.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console draws the screen itself, so the output the session retains is its rendering and not the sequences the application wrote"
)]
async fn a_hyperlink_survives_a_reconnection_and_a_resize() {
    let host = host(
        "printf '\\033]8;;https://example.invalid/guide\\033\\134the guide\\033]8;;\\033\\134\\r\\n'; read -r _",
    )
    .await;
    produced(&host.runtime, b"the guide\x1b]8;;\x1b\\\r\r\n").await;

    let link_of = |events: &[Event]| -> Vec<(u64, u64, u64, ProjectedHyperlink)> {
        events
            .iter()
            .filter_map(|event| match event {
                Event::Rows(page) => Some(page),
                _ => None,
            })
            .flat_map(|page| {
                page.rows.iter().flat_map(|row| {
                    let id = row.row.get();
                    row.runs.iter().filter_map(move |run| {
                        run.hyperlink.as_ref().map(|link| {
                            (
                                id,
                                run.column.get(),
                                run.column.get() + run.cells.get(),
                                link.clone(),
                            )
                        })
                    })
                })
            })
            .collect()
    };

    let mut first = attach(
        &host,
        Dimensions::new(SMALLER.0, SMALLER.1),
        Some("xterm-256color"),
    )
    .await;
    let before = collect_until_installed(&mut first.client).await;
    let ranges = link_of(&before);
    assert_eq!(ranges.len(), 1, "the link covers its own cells: {ranges:?}");
    assert_eq!(ranges[0].3, link("https://example.invalid/guide", ""));
    drop(first);

    // A different size, on a new connection: the reconnection.
    let mut second = attach(&host, Dimensions::new(30, 8), Some("xterm-256color")).await;
    let after = collect_until_installed(&mut second.client).await;
    let again = link_of(&after);
    assert_eq!(
        again, ranges,
        "the same range over the same cells of the same row, which is what an activation needs"
    );

    // And a live resize: the *session's* geometry moves under a client that is already watching.
    // Wider and taller, so nothing rewraps and the cells the link covers are the cells it covered:
    // a link that moved with a reflow would be a different question from a link that survived.
    let owner = attach_claiming(
        &host,
        Dimensions::new(CANONICAL.0 + 10, CANONICAL.1 + 4),
        Some("xterm-256color"),
    )
    .await;
    let resized = collect_until_installed(&mut second.client).await;
    assert!(
        resized
            .iter()
            .any(|event| matches!(event, Event::Reset(reset)
                if reset.reason == ProjectionResetReason::Geometry)),
        "the watching client is told the geometry moved, rather than left to infer it: {resized:?}"
    );
    let header = resized
        .iter()
        .find_map(|event| match event {
            Event::Snapshot(header) => Some(header.as_ref()),
            _ => None,
        })
        .expect("a fresh screen follows the reset");
    assert_eq!(
        header.dimensions,
        Dimensions::new(CANONICAL.0 + 10, CANONICAL.1 + 4),
        "the screen it is given is the session's new size"
    );
    let after_resize = link_of(&resized);
    assert_eq!(
        after_resize, ranges,
        "and the link is over the same cells of the same row afterwards"
    );
    let _ = owner;
}

/// KR-REQ-08.83: a resize draws every client's fresh screen for the window that client has now.
///
/// The owner's own window is one of the things a resize changes, and the screen it is then given is
/// drawn for a window: a fresh screen built before the new window was recorded would carry the new
/// grid inside the old window, and for an idle application nothing would ever correct it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resize_draws_the_owners_fresh_screen_for_its_new_window() {
    let host = host("printf 'before the resize\r\n'; read -r _").await;
    produced(&host.runtime, b"before the resize\r\r\n").await;
    // An owner with no declared profile: it owns the size and is still projected, because nothing
    // qualifies it to be handed the stream. That is the attachment whose window a resize moves.
    let mut owner = attach_claiming(&host, Dimensions::new(CANONICAL.0, CANONICAL.1), None).await;
    assert_eq!(
        owner.presentation,
        Some(TerminalPresentationMode::Viewport),
        "a terminal that declared no profile is projected, whatever it owns"
    );
    let installed = collect_until_installed(&mut owner.client).await;
    let epoch = installed
        .iter()
        .find_map(|event| match event {
            Event::Snapshot(header) => Some(header.viewport.columns.get()),
            _ => None,
        })
        .expect("a screen");
    assert_eq!(epoch, CANONICAL.0, "at the size it attached with");

    // The terminal's window changed, which is what a resize is.
    let geometry: kr_protocol::attachment::GeometryResult = owner
        .client
        .mutate(
            Method::TerminalResize,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &kr_protocol::attachment::TerminalResizeParams {
                attachment_id: owner.attachment_id,
                dimensions: Dimensions::new(CANONICAL.0 + 10, CANONICAL.1 + 4),
                expected_geometry_epoch: kr_protocol::ids::GeometryEpoch::new(1),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the resize succeeds")
        .to_typed()
        .expect("decodes");
    assert_eq!(
        geometry.geometry.dimensions,
        Dimensions::new(CANONICAL.0 + 10, CANONICAL.1 + 4),
        "the session took the size"
    );
    let after = collect_until_installed(&mut owner.client).await;
    let header = after
        .iter()
        .find_map(|event| match event {
            Event::Snapshot(header) => Some(header.as_ref()),
            _ => None,
        })
        .expect("a fresh screen after the resize");
    assert_eq!(
        header.dimensions,
        Dimensions::new(CANONICAL.0 + 10, CANONICAL.1 + 4),
        "the canonical size is the new one"
    );
    assert_eq!(
        (header.viewport.columns.get(), header.viewport.rows.get()),
        (CANONICAL.0 + 10, CANONICAL.1 + 4),
        "and so is the window it is drawn for"
    );
}

/// KR-REQ-08.83: succession moves the size, and every remaining client is drawn for its own window.
///
/// The owner leaving is a resize nobody asked for: the next attachment in the order becomes the
/// owner and its size becomes the session's. A client that was not told would keep drawing a screen
/// of the size that left, and for an idle application nothing would ever correct it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn succession_draws_the_remaining_client_for_the_size_it_inherits() {
    let host = host("printf 'before the succession\r\n'; read -r _").await;
    produced(&host.runtime, b"before the succession\r\r\n").await;
    // Two claiming attachments with no declared profile: the first owns the size, the second is
    // next in the order, and both are projected because nothing qualifies either for the stream.
    let owner = attach_claiming(&host, Dimensions::new(100, 30), None).await;
    let mut next = attach_claiming(&host, Dimensions::new(70, 20), None).await;
    let installed = collect_until_installed(&mut next.client).await;
    let first = installed
        .iter()
        .find_map(|event| match event {
            Event::Snapshot(header) => Some(header.as_ref()),
            _ => None,
        })
        .expect("a screen");
    assert_eq!(
        first.dimensions,
        Dimensions::new(100, 30),
        "the session is the first owner's size while it is here"
    );

    // The owner leaves, asked for by a third connection. It has to be a third: a request and the
    // notifications share one connection, and a client waiting for its own answer reads past
    // whatever arrived while it waited.
    let mut elsewhere = LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let detached: kr_protocol::attachment::SessionDetachResult = elsewhere
        .mutate(
            Method::SessionDetach,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &kr_protocol::attachment::SessionDetachParams {
                attachment_id: kr_protocol::scalars::Nullable::some(owner.attachment_id),
                line_token: Nullable::null(),
                after_input: None,
                fenced_report: false,
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the detach succeeds")
        .to_typed()
        .expect("decodes");
    assert_eq!(
        detached.geometry.dimensions,
        Dimensions::new(70, 20),
        "the size the survivor claimed is the session's now"
    );

    let after = collect_until_installed(&mut next.client).await;
    assert!(
        after.iter().any(|event| matches!(event, Event::Reset(reset)
                if reset.reason == ProjectionResetReason::Geometry)),
        "the survivor is told the geometry moved: {after:?}"
    );
    let header = after
        .iter()
        .find_map(|event| match event {
            Event::Snapshot(header) => Some(header.as_ref()),
            _ => None,
        })
        .expect("a fresh screen");
    assert_eq!(
        header.dimensions,
        Dimensions::new(70, 20),
        "and the screen it is given is the session's new size"
    );
    assert_eq!(
        (header.viewport.columns.get(), header.viewport.rows.get()),
        (70, 20),
        "drawn for the window it has"
    );
}

/// KR-REQ-08.44: the palette's provenance is recorded at creation and succession never moves it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_palette_source_is_recorded_at_creation_and_succession_does_not_change_it() {
    let host = host_with(
        "read -r _",
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        Some(PaletteChoice::DarkPreset),
        1024 * 1024,
    )
    .await;

    let mut first = attach(
        &host,
        Dimensions::new(SMALLER.0, SMALLER.1),
        Some("xterm-256color"),
    )
    .await;
    let before = collect_until_installed(&mut first.client).await;
    let mine = before
        .iter()
        .find_map(|event| match event {
            Event::Snapshot(header) => Some(header.palette.clone()),
            _ => None,
        })
        .expect("a snapshot");
    assert_eq!(
        mine.source,
        PaletteProvenance::DarkPreset,
        "the preset chosen at creation is what the session reports"
    );
    drop(first);

    // A second attachment, a different terminal, a different size. Section 8: attachment
    // succession does not silently change the palette.
    let mut second = attach(&host, Dimensions::new(30, 8), Some("xterm-kitty")).await;
    let after = collect_until_installed(&mut second.client).await;
    let theirs = after
        .iter()
        .find_map(|event| match event {
            Event::Snapshot(header) => Some(header.palette.clone()),
            _ => None,
        })
        .expect("a snapshot");
    assert_eq!(
        theirs, mine,
        "the session's palette and its provenance are what every client is shown"
    );
}

/// KR-REQ-08.44: each form a creation can name records its own provenance, and every client is
/// shown the session's canonical palette rather than its own terminal's.
///
/// The palette is chosen through the seam a launch applies it at, and read from the screen every
/// client is installed with. `kr-worker/tests/session.rs` carries the other half: that a create
/// request's own field reaches that seam.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_palette_a_creation_can_name_is_recorded_as_what_it_was() {
    let shared = (
        kr_term::palette::Rgb::new(0xd0, 0xd4, 0xd8),
        kr_term::palette::Rgb::new(0x10, 0x12, 0x18),
    );
    for (choice, expected) in [
        (PaletteChoice::LightPreset, PaletteProvenance::LightPreset),
        (PaletteChoice::DarkPreset, PaletteProvenance::DarkPreset),
        (
            PaletteChoice::Shared {
                foreground: shared.0,
                background: shared.1,
            },
            PaletteProvenance::ClientPreference,
        ),
        (
            PaletteChoice::ProfileDefault,
            PaletteProvenance::ProfileDefault,
        ),
    ] {
        let host = host_with(
            "read -r _",
            Dimensions::new(CANONICAL.0, CANONICAL.1),
            Some(choice),
            1024 * 1024,
        )
        .await;
        let mut watcher = attach(
            &host,
            Dimensions::new(SMALLER.0, SMALLER.1),
            Some("xterm-256color"),
        )
        .await;
        let seen = collect_until_installed(&mut watcher.client).await;
        let palette = seen
            .iter()
            .find_map(|event| match event {
                Event::Snapshot(header) => Some(header.palette.clone()),
                _ => None,
            })
            .expect("a snapshot");
        assert_eq!(
            palette.source, expected,
            "the form the creation named is the provenance the session records"
        );
        if matches!(choice, PaletteChoice::Shared { .. }) {
            assert_eq!(
                (
                    palette.foreground.red,
                    palette.foreground.green,
                    palette.foreground.blue
                ),
                (shared.0.r, shared.0.g, shared.0.b),
                "and the colours the client shared are the session's own"
            );
            assert_eq!(
                (
                    palette.background.red,
                    palette.background.green,
                    palette.background.blue
                ),
                (shared.1.r, shared.1.g, shared.1.b)
            );
        }
    }
}

/// KR-ACC-007 and KR-REQ-08.80: a slow projected client resynchronises and holds nothing up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_projected_client_is_resynchronised_and_the_session_carries_on() {
    // A queue small enough that a screen and a few updates fill it, and an application producing
    // output steadily. The slow client never reads; the quick one does.
    //
    // The stream outlasts this test, and it does so by never ending rather than by printing a
    // fixed number of lines and waiting. What is under test is that the session keeps reading
    // after the slow client's queue fills, and an application that had stopped printing by then
    // stands still for a reason that has nothing to do with the session: everything before the
    // reading - attaching, the first collection, waiting for a queue to fill - takes as long as
    // the machine takes, and a producer with a life measured in seconds is a race against it. This
    // one stops when the session does, which is at the end of this test.
    let host = host_with(
        "i=0; while :; do printf 'line %d of a steady stream\\r\\n' $i; i=$((i+1)); \
         sleep 0.01; done",
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        16 * 1024,
    )
    .await;
    let slow = attach(
        &host,
        Dimensions::new(SMALLER.0, SMALLER.1),
        Some("xterm-256color"),
    )
    .await;
    let mut quick = attach(&host, Dimensions::new(30, 8), Some("xterm-256color")).await;

    // The quick client keeps reading while the slow one does not read at all.
    let seen = collect_until_drawn_or_told(
        &mut quick.client,
        "an update for the client that keeps up",
        |seen| seen.iter().any(|event| matches!(event, Event::Delta(_))),
    )
    .await;
    assert!(
        seen.iter().any(|event| matches!(event, Event::Delta(_))),
        "the session kept publishing to the client that was keeping up: {} events",
        seen.len()
    );

    // The queue for the client that is not reading has filled, which is the condition this test is
    // about. The session knows, and it is asked rather than the client's own socket being read:
    // reading from that client is the one thing that would let the read loop off the hook.
    let mut slow = slow;
    let overflowed = {
        let deadline = std::time::Instant::now() + LIVENESS_DEADLINE;
        let mut seen = false;
        while std::time::Instant::now() < deadline {
            if host
                .runtime
                .session()
                .is_resynchronising(slow.attachment_id)
            {
                seen = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        seen
    };
    assert!(
        overflowed,
        "the session is holding this subscriber's place rather than waiting for it"
    );
    let at_overflow = host.runtime.session().output_cursor();
    // The client that is still reading is read until one of the two things that can reach it does:
    // the session draws it, or the session tells it to resynchronise. Both are answers, and
    // neither is a length of time.
    let after = collect_until_drawn_or_told(
        &mut quick.client,
        "this client to be drawn the session or told it had fallen behind too",
        |seen| {
            seen.iter()
                .any(|event| matches!(event, Event::Delta(_) | Event::Rows(_) | Event::Snapshot(_)))
        },
    )
    .await;
    // That the cursor moves is the assertion; how long it takes to move is the machine's business.
    // A window measured in seconds would be a second race beside the first one.
    let afterwards = {
        let deadline = std::time::Instant::now() + LIVENESS_DEADLINE;
        let mut reached = host.runtime.session().output_cursor();
        while reached <= at_overflow && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
            reached = host.runtime.session().output_cursor();
        }
        reached
    };
    assert!(
        afterwards > at_overflow,
        "the terminal was still being read after the queue filled: the output cursor stood at \
         {at_overflow} and is at {afterwards}"
    );
    // And what became of the client that was reading, named rather than inferred. A host that
    // delivers faster than this client reads puts it behind too: the same rule then applies to it
    // and its own queue is the reason. What it must never be is a client left with a hole and no
    // word, which is why being told to resynchronise is an answer here and not a failure.
    let told = host
        .runtime
        .session()
        .is_resynchronising(quick.attachment_id);
    assert!(
        after
            .iter()
            .any(|event| matches!(event, Event::Delta(_) | Event::Rows(_) | Event::Snapshot(_)))
            || told,
        "the client that was reading was still being drawn the session, or had fallen behind too \
         and been told so: {} events",
        after.len()
    );

    // Only now is the silent client read, and what it finds is the marker rather than a hole it
    // was never told about.
    let theirs = collect_until_resync(
        &mut slow.client,
        "the slow client to be told to resynchronise rather than waited for",
    )
    .await;
    let marker = resync_of(&theirs);
    assert_eq!(
        marker.reason,
        kr_protocol::recovery::ResyncReason::SendQueueFull,
        "and it says why"
    );

    // And it recovers: a client that asks again is given a whole screen, which is what the marker
    // is for. Being told to resynchronise and then never being served would be the same hole by
    // another name.
    let again = resubscribe(&host, &mut slow, marker.cursor.get()).await;
    let _ = again;
    let recovered = collect_until_installed(&mut slow.client).await;
    assert!(
        recovered
            .iter()
            .any(|event| matches!(event, Event::Snapshot(_))),
        "it is given a fresh screen: {} events",
        recovered.len()
    );
    assert!(
        recovered
            .iter()
            .any(|event| matches!(event, Event::Rows(page) if !page.more)),
        "and the screen completes, so it is holding one"
    );
    assert_eq!(
        host.runtime.state(),
        kr_protocol::session::SessionState::Live,
        "while the session itself carried on"
    );

    // The application above prints until something stops it, so this is what stops it. A test that
    // left it running would hand the next run of this binary a process forking a hundred times a
    // second, and the next run's answer would depend on this one.
    host.end().await;
}

/// KR-REQ-08.83: the viewport names the first row of the visible page, which a scroll moves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_viewport_names_the_first_row_of_the_page_and_a_scroll_moves_it() {
    // More lines than the grid has rows, so the page has moved off the first row.
    let host =
        host("i=0; while [ $i -lt 60 ]; do printf 'row %d\\r\\n' $i; i=$((i+1)); done; read -r _")
            .await;
    produced(&host.runtime, b"row 59\r\r\n").await;
    let mut attached = attach(
        &host,
        Dimensions::new(SMALLER.0, SMALLER.1),
        Some("xterm-256color"),
    )
    .await;
    let events = collect_until_installed(&mut attached.client).await;
    let header = events
        .iter()
        .find_map(|event| match event {
            Event::Snapshot(header) => Some(header.as_ref()),
            _ => None,
        })
        .expect("a snapshot");
    let first_visible = events
        .iter()
        .filter_map(|event| match event {
            Event::Rows(page) if page.buffer == ProjectedBuffer::Primary => Some(page),
            _ => None,
        })
        .flat_map(|page| page.rows.iter().map(|row| row.row.get()))
        .min()
        .expect("the rows of the page");
    assert_eq!(
        header.viewport.top_row.get(),
        first_visible,
        "the window is anchored to the page's own first row"
    );
    assert!(
        first_visible > 0,
        "and the page has moved off the first row the session ever had"
    );
    assert!(
        header.oldest_retained_row.get() <= first_visible,
        "the snapshot states the oldest row that the buffer that is showing still holds"
    );
}

/// Waits until the session says this attachment is being served the presentation named.
///
/// The presentation moves when the session next settles the handoff, which is where output arrives
/// rather than where a test asks, so the answer is waited for rather than read once.
async fn presented_as(
    host: &Host,
    client: &mut LocalClient,
    attachment_id: AttachmentId,
    expected: TerminalPresentationMode,
    what: &str,
) {
    let started = tokio::time::Instant::now();
    let deadline = started + LIVENESS_DEADLINE;
    // The whole loop is bounded, the answers inside it included: a request that is never answered
    // is a hung test like any other, and a deadline checked only between two answers would never
    // be reached.
    let waited = tokio::time::timeout_at(deadline, async {
        loop {
            let reported = reported_presentation(host, client, attachment_id).await;
            if reported == Some(expected) {
                return reported;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(waited.is_ok(), "waited {:?} for {what}", started.elapsed());
}

/// Reads what the session says about one attachment right now.
async fn reported_presentation(
    host: &Host,
    client: &mut LocalClient,
    attachment_id: AttachmentId,
) -> Option<TerminalPresentationMode> {
    reported(host, client, attachment_id).await.0
}

/// Reads how the session says one attachment is presented right now, and the reason it gives.
async fn reported(
    host: &Host,
    client: &mut LocalClient,
    attachment_id: AttachmentId,
) -> (Option<TerminalPresentationMode>, Option<PresentationReason>) {
    let snapshot: kr_protocol::recovery::EventsSnapshotResult = client
        .request(
            Method::EventsSnapshot,
            &kr_protocol::recovery::EventsSnapshotParams {
                session_id: host.session_id,
                agent_resources_from: kr_protocol::scalars::Nullable::null(),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the snapshot succeeds")
        .to_typed()
        .expect("decodes");
    snapshot
        .attachments
        .iter()
        .find(|summary| summary.attachment_id == attachment_id)
        .map_or((None, None), |summary| {
            (
                summary.presentation.as_ref().copied(),
                summary.presentation_reason,
            )
        })
}

/// Waits until the session gives this reason for how the attachment is presented.
///
/// A reason changes when the session next settles what the attachment is served, which is where
/// output arrives rather than where a test asks, so it is waited for rather than read once.
async fn reported_as(
    host: &Host,
    client: &mut LocalClient,
    attachment_id: AttachmentId,
    expected: (Option<TerminalPresentationMode>, Option<PresentationReason>),
    what: &str,
) {
    let started = tokio::time::Instant::now();
    let waited = tokio::time::timeout_at(started + LIVENESS_DEADLINE, async {
        loop {
            if reported(host, client, attachment_id).await == expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(waited.is_ok(), "waited {:?} for {what}", started.elapsed());
}

/// KR-REQ-08.81: asking for a screen is beginning again, and beginning again meets a boundary.
///
/// An attachment that is already forwarding and subscribes afresh is not a continuous stream: what
/// it is given is a screen and a cursor, and those two have to name the same boundary however it
/// was being served a moment before. Without that, the one case the rule exists for - the middle
/// of a control sequence - reaches a terminal through the back door.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console draws the screen itself, so the output the session retains is its rendering and not the sequences the application wrote"
)]
async fn subscribing_again_while_the_parser_is_mid_sequence_is_served_a_projection() {
    // Complete output first, so the attachment is forwarded the stream, and then a sequence that
    // stays open while this test subscribes again. Each step waits for a line this test types, so
    // the sequence is open for exactly as long as the test needs it open.
    let host = host(
        "stty -echo -echonl || exit 1; printf 'settled\\r\\n'; read -r _; \
         printf 'open\\033[1'; read -r _; printf 'm-closed\\r\\n'; read -r _",
    )
    .await;
    produced(&host.runtime, b"settled\r\r\n").await;
    let mut attached = attach(
        &host,
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        Some("xterm-256color"),
    )
    .await;
    assert_eq!(
        attached.presentation,
        Some(TerminalPresentationMode::Direct),
        "a terminal of the session's own size on a settled stream is handed the stream"
    );

    // The application leaves the parser inside a sequence. This attachment is still forwarding.
    let mut typist = typist(&host).await;
    typist.release(&host).await;
    produced(&host.runtime, b"open\x1b[1").await;
    let mut reader = LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    // It asks for a screen, the way a client does after a decode failure of its own. What it is
    // given cannot be the middle of that sequence.
    let again = resubscribe(&host, &mut attached, 0).await;
    assert!(
        again.from_cursor.get() > 0,
        "the subscription starts where the session is"
    );
    assert_eq!(
        reported_presentation(&host, &mut reader, attached.attachment_id).await,
        Some(TerminalPresentationMode::Viewport),
        "and it is served a projection until the parser reaches ground"
    );
    let events = collect_until(&mut attached.client, "the canonical grid", |seen| {
        seen.iter()
            .any(|event| matches!(event, Event::Snapshot(_) | Event::Rows(_) | Event::Delta(_)))
    })
    .await;
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::Snapshot(_) | Event::Rows(_) | Event::Delta(_))),
        "the screen it is given is the canonical grid: {events:?}"
    );

    // The sequence completes, and the attachment may forward again.
    typist.release(&host).await;
    presented_as(
        &host,
        &mut reader,
        attached.attachment_id,
        TerminalPresentationMode::Direct,
        "once the parser is on ground it takes the stream back",
    )
    .await;
}

/// KR-REQ-08.78 and KR-REQ-08.18: a soft reset redraws every terminal that was being handed the
/// stream, and a terminal drawn with a wrap pending is shown a projection, because a redraw cannot
/// leave a wrap pending and the next character would land in the wrong cell. On the same screen
/// with no wrap pending, the reset leaves the terminal on the stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_soft_reset_with_a_wrap_pending_leaves_a_direct_terminal_shown_a_projection() {
    let narrow = Dimensions::new(4, 5);
    for (printed, expected) in [
        (
            "|",
            (
                Some(TerminalPresentationMode::Viewport),
                Some(PresentationReason::RestorationIncomplete),
            ),
        ),
        ("", (Some(TerminalPresentationMode::Direct), None)),
    ] {
        // Three of the four columns are written, so no wrap is pending when the terminal attaches.
        // The fourth is written by a step of its own, or not at all, and the soft reset by the next.
        // A Windows pseudo-console has been seen to deliver a soft reset ahead of the character
        // written with it, so a character and a reset written together can reach the session in
        // either order; the reset is not sent until the character has been retained. The
        // character is one a Windows path cannot hold, so a title that is a path cannot satisfy
        // the wait for it.
        let host = host_with(
            &format!(
                "stty -echo -echonl || exit 1; printf 'abc'; read -r _; printf '{printed}'; \
                 read -r _; printf '\\033[!p'; read -r _"
            ),
            narrow,
            None,
            1024 * 1024,
        )
        .await;
        produced(&host.runtime, b"abc").await;
        let mut typist = typist(&host).await;
        let mut attached = attach(&host, narrow, Some("xterm-256color")).await;
        assert_eq!(
            attached.presentation,
            Some(TerminalPresentationMode::Direct),
            "a terminal of the session's own size on a settled stream is handed the stream"
        );
        let already = retained(&host.runtime).len();
        typist.release(&host).await;
        if !printed.is_empty() {
            produced_after(&host.runtime, printed.as_bytes(), already).await;
        }
        typist.release(&host).await;
        let events = collect_until_resync(
            &mut attached.client,
            &format!("the soft reset after {printed:?} to tell the terminal to begin again"),
        )
        .await;
        let marker = resync_of(&events);
        assert_eq!(
            marker.reason,
            kr_protocol::recovery::ResyncReason::ProjectionReset
        );
        // The terminal asks for the screen, as a client does when it is told to begin again.
        resubscribe(&host, &mut attached, marker.cursor.get()).await;
        let mut reader = LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
            .await
            .expect("connects");
        reported_as(
            &host,
            &mut reader,
            attached.attachment_id,
            expected,
            &format!("the screen drawn after {printed:?} and a reset, to decide how it is served"),
        )
        .await;
    }
}

/// KR-REQ-08.78 and KR-REQ-08.82: a cursor saved with a wrap pending is a state the terminals
/// measured do not give back, and the restoration sets none, so a terminal drawn such a screen is
/// shown a projection. A screen whose cursor was saved before the last column was written leaves
/// it on the stream. The cursor itself has no wrap pending in either case: the save is followed by
/// a move, so only the saved one differs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console draws the screen itself, so the output the session retains is its rendering and not the sequences the application wrote"
)]
async fn a_saved_cursor_with_a_wrap_pending_leaves_a_direct_terminal_shown_a_projection() {
    let narrow = Dimensions::new(4, 5);
    for (printed, expected) in [
        (
            "abcd",
            (
                Some(TerminalPresentationMode::Viewport),
                Some(PresentationReason::RestorationIncomplete),
            ),
        ),
        ("abc", (Some(TerminalPresentationMode::Direct), None)),
    ] {
        // `ESC 7` saves the cursor and `CSI 3;1 H` moves it on, so the screen is settled when the
        // move has been written.
        let host = host_with(
            &format!("stty -echo -echonl || exit 1; printf '{printed}\\0337\\033[3;1H'; read -r _"),
            narrow,
            None,
            1024 * 1024,
        )
        .await;
        produced(&host.runtime, b"\x1b[3;1H").await;
        let attached = attach(&host, narrow, Some("xterm-256color")).await;
        let mut reader = LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
            .await
            .expect("connects");
        assert_eq!(
            reported(&host, &mut reader, attached.attachment_id).await,
            expected,
            "the screen drawn after {printed:?} and a save decides how the terminal is served"
        );
    }
}

/// KR-REQ-08.78 and KR-REQ-08.82: a terminal kept on a projection because the screen it was drawn
/// could not be carried is handed the stream again once the session's screen can be. One wrapped
/// line is enough to keep it off, since a terminal has no way to be told a row wraps, and the
/// application clearing the screen is what lets it back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_terminal_kept_off_the_stream_by_its_screen_is_handed_it_when_the_screen_can_be_carried()
{
    let narrow = Dimensions::new(4, 5);
    let host = host_with(
        "stty -echo -echonl || exit 1; printf 'abcdef'; read -r _; \
         printf '\\033[H\\033[2J'; read -r _; printf 'after'; read -r _",
        narrow,
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"abcdef").await;
    let mut typist = typist(&host).await;
    let mut attached = attach(&host, narrow, Some("xterm-256color")).await;
    let mut reader = LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    assert_eq!(
        reported(&host, &mut reader, attached.attachment_id).await,
        (
            Some(TerminalPresentationMode::Viewport),
            Some(PresentationReason::RestorationIncomplete)
        ),
        "the line the application wrapped cannot be drawn as one"
    );

    // The application clears the screen. What the session holds can now be drawn exactly, so the
    // terminal is told to begin again, and what it is then drawn leaves it on the stream.
    typist.release(&host).await;
    let events = collect_until_resync(
        &mut attached.client,
        "the cleared screen to tell the terminal to begin again",
    )
    .await;
    let marker = resync_of(&events);
    resubscribe(&host, &mut attached, marker.cursor.get()).await;
    assert_eq!(
        reported(&host, &mut reader, attached.attachment_id).await,
        (Some(TerminalPresentationMode::Direct), None),
        "the screen it is drawn after the clear carries everything the application addresses"
    );

    // And what the application writes next reaches it as the stream.
    typist.release(&host).await;
    collect_output_until(
        &mut attached.client,
        "the application's next output",
        |seen| carries(&joined(seen), b"after"),
    )
    .await;
}

/// KR-REQ-08.78 and KR-REQ-08.82: what a terminal was last given says nothing once its window
/// changes, because the next screen is drawn for the window it has then. A terminal kept on a
/// projection by a line the application wrapped, whose window shrinks and then returns to the
/// session's size, is still kept off the stream while the line is there, and is handed the stream
/// when it returns after the application has cleared the screen, with no output from the
/// application to prompt it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_terminal_back_at_the_session_size_is_handed_the_stream_when_its_screen_can_be_carried() {
    let narrow = Dimensions::new(4, 5);
    let smaller = Dimensions::new(3, 5);
    let host = host_with(
        "stty -echo -echonl || exit 1; printf 'abcdef'; read -r _; \
         printf '\\033[H\\033[2J'; read -r _",
        narrow,
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"abcdef").await;
    let mut typist = typist(&host).await;
    let mut attached = attach(&host, narrow, Some("xterm-256color")).await;
    let mut reader = LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let wrapped = (
        Some(TerminalPresentationMode::Viewport),
        Some(PresentationReason::RestorationIncomplete),
    );
    assert_eq!(
        reported(&host, &mut reader, attached.attachment_id).await,
        wrapped,
        "the line the application wrapped cannot be drawn as one"
    );

    // The window shrinks, so its size is the reason, and then returns while the line is still
    // there: the screen the session holds still cannot be carried.
    let report = report_viewport(&host, &mut attached, smaller, None).await;
    assert_eq!(
        report.presentation_reason.0,
        Some(PresentationReason::SizeMismatch)
    );
    let report = report_viewport(&host, &mut attached, narrow, None).await;
    assert_eq!(
        (report.presentation, report.presentation_reason.0),
        (wrapped.0.expect("a mode"), wrapped.1),
        "the wrapped line is still what keeps it off the stream"
    );

    // The window shrinks again and the application clears the screen while that is so, so nothing
    // keeps the terminal off the stream but its own size.
    report_viewport(&host, &mut attached, smaller, None).await;
    let already = retained(&host.runtime).len();
    typist.release(&host).await;
    produced_after(&host.runtime, b"\x1b[2J", already).await;

    // The window is the session's size again, and the screen the session holds can be carried.
    let report = report_viewport(&host, &mut attached, narrow, None).await;
    assert_eq!(
        (report.presentation, report.presentation_reason.0),
        (TerminalPresentationMode::Direct, None)
    );
}

/// KR-REQ-08.78 and KR-REQ-08.82: a window report says how the terminal is served from the
/// screen the session holds when it is made, whatever the terminal was last given. A terminal on
/// the stream is drawn a line the application wraps without its being drawn anything again, so
/// when it looks above the live page and comes back, the report says the wrapped line keeps it
/// off the stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console draws the screen itself, so the output the session retains is its rendering and not the sequences the application wrote"
)]
async fn a_terminal_back_from_history_is_told_what_the_screen_it_will_be_drawn_holds() {
    let narrow = Dimensions::new(4, 5);
    let host = host_with(
        "stty -echo -echonl || exit 1; i=0; while [ $i -lt 12 ]; do printf 'l%s\\r\\n' $i; \
         i=$((i+1)); done; read -r _; printf 'abcdef'; read -r _",
        narrow,
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"l11\r\r\n").await;
    let mut typist = typist(&host).await;
    let mut attached = attach(&host, narrow, Some("xterm-256color")).await;
    let mut reader = LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    assert_eq!(
        reported(&host, &mut reader, attached.attachment_id).await,
        (Some(TerminalPresentationMode::Direct), None),
        "a terminal of the session's own size on a settled stream is handed the stream"
    );

    // The application wraps a line. The terminal is on the stream, so it is drawn it as bytes and
    // nothing asks what the screen could carry.
    typist.release(&host).await;
    produced(&host.runtime, b"abcdef").await;
    let above = report_viewport(
        &host,
        &mut attached,
        narrow,
        Some(kr_protocol::attachment::ViewportPosition::Above(
            kr_protocol::scalars::U64::new(2),
        )),
    )
    .await;
    assert_eq!(
        above.presentation_reason.0,
        Some(PresentationReason::HistoryWindow)
    );

    // Back on the live screen, the screen it will be drawn has the wrapped line on it.
    let back = report_viewport(&host, &mut attached, narrow, None).await;
    assert_eq!(
        (back.presentation, back.presentation_reason.0),
        (
            TerminalPresentationMode::Viewport,
            Some(PresentationReason::RestorationIncomplete)
        )
    );
}

/// A terminal that panned a taller session by two lines, after the session took the size of its
/// window and told it to begin again.
///
/// Everything stays alive for the length of the test: the owner holds the size, and a dropped
/// connection detaches its attachment.
struct Panned {
    typist: Typist,
    terminal: Attached,
    reader: LocalClient,
    marker: kr_protocol::recovery::ResyncRequired,
    short: Dimensions,
    _owner: Attached,
    // Declared last: the directory is removed after every field above has let go of its files.
    host: Host,
}

/// Builds the screen the next two tests start from: the application has written `x`, and then
/// waits for a line before it wraps one, and for another before it writes `next`.
///
/// The application reads until it gets a line (`until read -r _; do :; done`), because a case that
/// resizes the session while the application waits would otherwise find it written ahead: resizing
/// a Windows console makes a plain `read` return with no line.
async fn panned_terminal() -> Panned {
    let tall = Dimensions::new(4, 5);
    let short = Dimensions::new(4, 3);
    let host = host_with(
        "stty -echo -echonl || exit 1; printf 'x'; until read -r _; do :; done; printf 'abcdef'; \
         read -r _; printf 'next'; read -r _",
        tall,
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"x").await;
    let typist = typist(&host).await;
    let owner = attach_claiming(&host, tall, None).await;
    let mut terminal = attach(&host, short, Some("xterm-256color")).await;
    let reader = LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    // A window shorter than the session can start at a line below the first, and the host keeps
    // it. That stored window is what a later report from the terminal differs from.
    let panned = report_viewport(
        &host,
        &mut terminal,
        short,
        Some(kr_protocol::attachment::ViewportPosition::Line(
            kr_protocol::scalars::U64::new(2),
        )),
    )
    .await;
    assert_eq!(
        panned.position.0,
        Some(kr_protocol::attachment::ViewportPosition::Line(
            kr_protocol::scalars::U64::new(2)
        )),
        "the host keeps the window two lines down the taller session"
    );

    // The session takes the terminal's size, and the terminal is told to begin again.
    let mut owner = owner;
    let resized: kr_protocol::attachment::GeometryResult = owner
        .client
        .mutate(
            Method::TerminalResize,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &kr_protocol::attachment::TerminalResizeParams {
                attachment_id: owner.attachment_id,
                dimensions: short,
                expected_geometry_epoch: kr_protocol::ids::GeometryEpoch::new(1),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the resize succeeds")
        .to_typed()
        .expect("decodes");
    assert_eq!(resized.geometry.dimensions, short);
    let events = collect_until_resync(
        &mut terminal.client,
        "the resize to tell the terminal to begin again",
    )
    .await;
    let marker = resync_of(&events);
    Panned {
        host,
        typist,
        terminal,
        reader,
        marker,
        short,
        _owner: owner,
    }
}

/// KR-REQ-08.78 and KR-REQ-08.82: a window report from a terminal that is on the stream never
/// takes it off the stream for what the screen holds. The terminal here panned a taller session
/// by two lines before the session took its size, so a window it stored differs from the one it
/// reports now, and the line the application wrapped after that reached it as bytes: the report
/// says it is still on the stream, and the stream goes on reaching it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_report_from_a_terminal_on_the_stream_leaves_it_there_whatever_it_was_drawn() {
    let Panned {
        host,
        mut typist,
        mut terminal,
        mut reader,
        marker,
        short,
        ..
    } = panned_terminal().await;
    resubscribe(&host, &mut terminal, marker.cursor.get()).await;
    assert_eq!(
        reported(&host, &mut reader, terminal.attachment_id).await,
        (Some(TerminalPresentationMode::Direct), None),
        "the screen is carried, so the terminal is on the stream"
    );

    // The application wraps a line, which reaches the terminal as bytes.
    typist.release(&host).await;
    produced(&host.runtime, b"abcdef").await;
    let report = report_viewport(&host, &mut terminal, short, None).await;
    assert_eq!(
        (report.presentation, report.presentation_reason.0),
        (TerminalPresentationMode::Direct, None),
        "a terminal on the stream is not taken off it by a report"
    );

    // And the stream goes on reaching it: nothing told it to begin again.
    typist.release(&host).await;
    collect_output_unless_told(
        &mut terminal.client,
        "the application's next output",
        |seen| carries(&joined(seen), b"next"),
    )
    .await;
}

/// KR-REQ-08.78 and KR-REQ-08.82: a terminal the session has told to begin again is sent nothing
/// until it subscribes, so a line the application wraps in between does not reach it, and its
/// window report is answered from the screen the session holds, which is the one it will be
/// drawn. What it is drawn then says the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_terminal_told_to_begin_again_is_answered_from_the_screen_it_will_be_drawn() {
    let Panned {
        host,
        mut typist,
        mut terminal,
        mut reader,
        marker,
        short,
        ..
    } = panned_terminal().await;
    typist.release(&host).await;
    produced(&host.runtime, b"abcdef").await;
    let kept_off = (
        TerminalPresentationMode::Viewport,
        Some(PresentationReason::RestorationIncomplete),
    );
    let report = report_viewport(&host, &mut terminal, short, None).await;
    assert_eq!(
        (report.presentation, report.presentation_reason.0),
        kept_off,
        "the wrapped line did not reach the terminal, and keeps it off the stream"
    );
    resubscribe(&host, &mut terminal, marker.cursor.get()).await;
    assert_eq!(
        reported(&host, &mut reader, terminal.attachment_id).await,
        (Some(kept_off.0), kept_off.1),
        "and the screen it is drawn on subscribing says the same"
    );
}

/// KR-REQ-08.78 and KR-REQ-08.82: a report that repeats the window a terminal already holds is
/// answered from the screen the terminal will be drawn when the session has told it to begin
/// again, as any other report is. The application enters the alternate buffer through mode 1049,
/// which saves the primary buffer's cursor, and a screen drawn as bytes cannot save a cursor for
/// the buffer that is not showing, so the screen the terminal will be drawn keeps it off the
/// stream. A terminal that reports its size on a timer has to be told so by its next report and
/// not that it is still on the stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_report_repeating_the_window_of_a_terminal_told_to_begin_again_is_answered_from_its_screen()
 {
    let narrow = Dimensions::new(4, 5);
    let host = host_with(
        "stty -echo -echonl || exit 1; printf 'abc'; read -r _; \
         printf '\\033[?1049h\\033[Halt'; read -r _",
        narrow,
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"abc").await;
    let mut typist = typist(&host).await;
    let mut attached = attach(&host, narrow, Some("xterm-256color")).await;
    let mut reader = LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    assert_eq!(
        reported(&host, &mut reader, attached.attachment_id).await,
        (Some(TerminalPresentationMode::Direct), None),
        "a terminal of the session's own size on a settled stream is handed the stream"
    );

    typist.release(&host).await;
    let events = collect_until_resync(
        &mut attached.client,
        "the switch to the alternate buffer to tell the terminal to begin again",
    )
    .await;
    let kept_off = (
        TerminalPresentationMode::Viewport,
        Some(PresentationReason::RestorationIncomplete),
    );
    let report = report_viewport(&host, &mut attached, narrow, None).await;
    assert_eq!(
        (report.presentation, report.presentation_reason.0),
        kept_off,
        "the window it repeats is the one it holds, and the screen it will be drawn keeps it off"
    );
    resubscribe(&host, &mut attached, resync_of(&events).cursor.get()).await;
    assert_eq!(
        reported(&host, &mut reader, attached.attachment_id).await,
        (Some(kept_off.0), kept_off.1),
        "and it stays off the stream through its next subscription"
    );
}

/// KR-REQ-08.78 and KR-REQ-08.82: a terminal held on a projection by the screen it was drawn is
/// handed the stream again when the session's size changes to one that screen can be carried at,
/// without waiting for the application to write. One row wraps at eight columns and not at twelve,
/// and the terminal that takes the session to twelve is the one that was kept off the stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_terminal_is_handed_the_stream_when_a_resize_leaves_a_screen_that_can_be_carried() {
    let narrow = Dimensions::new(8, 5);
    let wide = Dimensions::new(12, 5);
    let host = host_with(
        "stty -echo -echonl || exit 1; printf 'abcdefghij'; until read -r _; do :; done; \
         printf 'after'; read -r _",
        narrow,
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"abcdefghij").await;
    let mut typist = typist(&host).await;
    let mut owner = attach_claiming(&host, narrow, Some("xterm-256color")).await;
    let mut reader = LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    assert_eq!(
        reported(&host, &mut reader, owner.attachment_id).await,
        (
            Some(TerminalPresentationMode::Viewport),
            Some(PresentationReason::RestorationIncomplete)
        ),
        "the line the application wrapped cannot be drawn as one"
    );

    // The terminal takes the session to twelve columns, where the same text is one row. It is the
    // session's size and nothing else keeps it off the stream, so the answer is the screen's.
    let resized: kr_protocol::attachment::GeometryResult = owner
        .client
        .mutate(
            Method::TerminalResize,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &kr_protocol::attachment::TerminalResizeParams {
                attachment_id: owner.attachment_id,
                dimensions: wide,
                expected_geometry_epoch: kr_protocol::ids::GeometryEpoch::new(1),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the resize succeeds")
        .to_typed()
        .expect("decodes");
    assert_eq!(resized.geometry.dimensions, wide);
    assert_eq!(
        reported(&host, &mut reader, owner.attachment_id).await,
        (Some(TerminalPresentationMode::Direct), None),
        "the screen is carried at the new size, and nothing wrote to prompt the answer"
    );

    // It is told to begin again, is drawn the screen, and what the application writes next
    // reaches it as the stream.
    let events = collect_until_resync(
        &mut owner.client,
        "the resize to tell the terminal to begin again",
    )
    .await;
    resubscribe(&host, &mut owner, resync_of(&events).cursor.get()).await;
    typist.release(&host).await;
    collect_output_unless_told(&mut owner.client, "the application's next output", |seen| {
        carries(&joined(seen), b"after")
    })
    .await;
}

/// KR-REQ-08.78 and KR-REQ-08.81: a terminal held on a projection by a wrapped line, taken to a
/// screen that can be carried by a resize while the parser stands inside a sequence, is not handed
/// the stream yet: forwarding begins at a boundary, so what it is kept off the stream by is the
/// boundary, and the stream is handed to it once the sequence ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console draws the screen itself, so the output the session retains is its rendering and not the sequences the application wrote"
)]
async fn a_resize_that_frees_a_held_terminal_mid_sequence_leaves_it_waiting_for_the_boundary() {
    let narrow = Dimensions::new(8, 5);
    let wide = Dimensions::new(12, 5);
    let host = host_with(
        "stty -echo -echonl || exit 1; printf 'abcdefghij'; read -r _; \
         printf '\\033[1'; read -r _; printf 'm'; read -r _",
        narrow,
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"abcdefghij").await;
    let mut typist = typist(&host).await;
    let mut owner = attach_claiming(&host, narrow, Some("xterm-256color")).await;
    let mut reader = LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    assert_eq!(
        reported(&host, &mut reader, owner.attachment_id).await,
        (
            Some(TerminalPresentationMode::Viewport),
            Some(PresentationReason::RestorationIncomplete)
        ),
        "the line the application wrapped cannot be drawn as one"
    );

    // The application begins a sequence and leaves it unfinished, and the session then takes a
    // size at which the same text is one row.
    typist.release(&host).await;
    produced(&host.runtime, b"\x1b[1").await;
    let resized: kr_protocol::attachment::GeometryResult = owner
        .client
        .mutate(
            Method::TerminalResize,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &kr_protocol::attachment::TerminalResizeParams {
                attachment_id: owner.attachment_id,
                dimensions: wide,
                expected_geometry_epoch: kr_protocol::ids::GeometryEpoch::new(1),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the resize succeeds")
        .to_typed()
        .expect("decodes");
    assert_eq!(resized.geometry.dimensions, wide);
    assert_eq!(
        reported(&host, &mut reader, owner.attachment_id).await,
        (
            Some(TerminalPresentationMode::Viewport),
            Some(PresentationReason::AwaitingParserBoundary)
        ),
        "the screen can be carried now, and the parser stands inside a sequence"
    );

    // The sequence ends, and the terminal is handed the stream.
    typist.release(&host).await;
    presented_as(
        &host,
        &mut reader,
        owner.attachment_id,
        TerminalPresentationMode::Direct,
        "once the parser is on ground it takes the stream back",
    )
    .await;
}

/// KR-REQ-08.78 and KR-REQ-08.80: a terminal that a resize leaves on a projection is installed
/// once. It is sent the new screen in band, and the output that follows continues it: nothing
/// tells it to begin again over the screen it was just sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_terminal_a_resize_leaves_projected_is_installed_once() {
    let tall = Dimensions::new(4, 5);
    let short = Dimensions::new(4, 3);
    let host = host_with(
        "stty -echo -echonl || exit 1; printf 'x'; until read -r _; do :; done; printf 'ab'; \
         read -r _",
        tall,
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"x").await;
    let mut typist = typist(&host).await;
    let mut owner = attach_claiming(&host, tall, None).await;
    let mut terminal = attach(&host, tall, Some("xterm-256color")).await;
    assert_eq!(
        terminal.presentation,
        Some(TerminalPresentationMode::Direct)
    );

    // The session takes a shorter size, so the terminal is no longer the session's size and is
    // sent the new screen as a projection on the stream it is reading.
    let resized: kr_protocol::attachment::GeometryResult = owner
        .client
        .mutate(
            Method::TerminalResize,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &kr_protocol::attachment::TerminalResizeParams {
                attachment_id: owner.attachment_id,
                dimensions: short,
                expected_geometry_epoch: kr_protocol::ids::GeometryEpoch::new(1),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the resize succeeds")
        .to_typed()
        .expect("decodes");
    assert_eq!(resized.geometry.dimensions, short);
    let installed = collect_until_installed(&mut terminal.client).await;
    assert!(
        installed
            .iter()
            .all(|event| !matches!(event, Event::Resync(_))),
        "the screen arrives in band: {installed:?}"
    );

    // What the application writes next continues that screen.
    typist.release(&host).await;
    let next = collect_until_drawn_or_told(
        &mut terminal.client,
        "the application's next output as an update",
        |seen| updated_text(seen).iter().any(|row| row.contains("xab")),
    )
    .await;
    assert!(
        next.iter().all(|event| !matches!(event, Event::Resync(_))),
        "nothing tells the terminal to begin again over the screen it was just sent: {next:?}"
    );
    assert!(updated_text(&next).iter().any(|row| row.contains("xab")));
}

/// A paired device's connection, as the control daemon opens one for it. The whole exchange stands
/// under [`LIVENESS_DEADLINE`].
async fn device_connection(host: &Host) -> BoundLink {
    let exchange = async {
        let mut client = BoundLink::connect(&host.endpoint, build())
            .await
            .expect("connects as the daemon");
        client
            .send(&ControlFrame::ControllerRole(
                kr_protocol::local::ControllerConnectionRole::Proxy,
            ))
            .await
            .expect("declares the role");
        match client.recv().await.expect("the worker answers") {
            ControlFrame::ControllerRole(kr_protocol::local::ControllerConnectionRole::Proxy) => {}
            other => panic!("the worker answered {other:?}"),
        }
        let identity = Arc::clone(&host.controller);
        let boot = host.boot.clone();
        client
            .present_generation(move |nonce| {
                identity
                    .generation_token(ControllerGeneration::new(1), &boot, nonce)
                    .map_err(kr_ipc::IpcError::from)
            })
            .await
            .expect("the worker accepts the generation");
        client
    };
    tokio::time::timeout(LIVENESS_DEADLINE, exchange)
        .await
        .unwrap_or_else(|_| {
            panic!("the worker did not take the device's connection within {LIVENESS_DEADLINE:?}")
        })
}

/// One mutation forwarded for a paired device, as the control daemon forwards it, and its answer.
async fn forwarded_for_device<T: serde::Serialize>(
    host: &Host,
    client: &mut Client<impl Codec>,
    method: Method,
    params: &T,
) -> kr_protocol::envelope::ParamsValue {
    forwarded_for_device_under(
        host,
        client,
        method,
        params,
        Some(kr_protocol::local::ScreenBasis::Pairing),
    )
    .await
}

/// As [`forwarded_for_device`], for a mutation the daemon says was decided under `basis`, or says
/// nothing of when it is `None`, as a daemon of an earlier build does.
async fn forwarded_for_device_under<T: serde::Serialize>(
    host: &Host,
    client: &mut Client<impl Codec>,
    method: Method,
    params: &T,
    basis: Option<kr_protocol::local::ScreenBasis>,
) -> kr_protocol::envelope::ParamsValue {
    match forwarded_outcome_for_device(host, client, method, params, basis).await {
        Ok(value) => value,
        Err(error) => panic!("{} is admitted: {error:?}", method.as_str()),
    }
}

/// As [`forwarded_for_device_under`], and the refusal a worker gave where it gave one.
async fn forwarded_outcome_for_device<T: serde::Serialize>(
    host: &Host,
    client: &mut Client<impl Codec>,
    method: Method,
    params: &T,
    basis: Option<kr_protocol::local::ScreenBasis>,
) -> std::result::Result<kr_protocol::envelope::ParamsValue, kr_protocol::error::ProtocolError> {
    forwarded_outcome_under_history(
        host,
        client,
        method,
        params,
        basis,
        common::a_scope_with_the_live_screen(),
    )
    .await
}

/// The paired device that every forwarded mutation of these cases is for, unless a case names
/// another: the name of its actor and the byte its device, grant and connection are made from.
const THE_PHONE: (&str, u8) = ("device:a-test-phone", 9);

/// A second paired device, which the daemon holds apart from [`THE_PHONE`] under its own actor,
/// device, grant and connection.
const ANOTHER_PHONE: (&str, u8) = ("device:another-test-phone", 19);

/// As [`forwarded_outcome_for_device`], for a grant whose history scope is `history`.
async fn forwarded_outcome_under_history<T: serde::Serialize>(
    host: &Host,
    client: &mut Client<impl Codec>,
    method: Method,
    params: &T,
    basis: Option<kr_protocol::local::ScreenBasis>,
    history: kr_protocol::grant::HistoryScope,
) -> std::result::Result<kr_protocol::envelope::ParamsValue, kr_protocol::error::ProtocolError> {
    forwarded_outcome_by(host, client, method, params, basis, history, THE_PHONE).await
}

/// As [`forwarded_outcome_under_history`], for the mutation of `phone`. The whole exchange stands
/// under [`LIVENESS_DEADLINE`].
async fn forwarded_outcome_by<T: serde::Serialize>(
    host: &Host,
    client: &mut Client<impl Codec>,
    method: Method,
    params: &T,
    basis: Option<kr_protocol::local::ScreenBasis>,
    history: kr_protocol::grant::HistoryScope,
    phone: (&str, u8),
) -> std::result::Result<kr_protocol::envelope::ParamsValue, kr_protocol::error::ProtocolError> {
    use kr_protocol::envelope::{MutationRequest, Outcome};
    let (actor_name, seed) = phone;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(2_000_000);
    let request_id =
        kr_protocol::ids::RequestId::new(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let actor = kr_protocol::actor::ActorEnvelope {
        actor_id: kr_protocol::ids::ActorId::new(actor_name).expect("an actor"),
        ingress: kr_protocol::actor::ActorIngress::PairedDevice,
        device_id: Nullable::some(kr_protocol::ids::DeviceId::new(
            kr_protocol::scalars::Uuid::from_bytes([seed; 16]),
        )),
        grant_id: Nullable::some(kr_protocol::ids::GrantId::new(
            kr_protocol::scalars::Uuid::from_bytes([seed - 1; 16]),
        )),
        grant_revision: Nullable::some(kr_protocol::ids::AuthorityRevision::new(1)),
        controller_generation: ControllerGeneration::new(1),
        connection_id: kr_protocol::ids::ConnectionId::new(kr_protocol::scalars::Uuid::from_bytes(
            [seed - 2; 16],
        )),
    };
    // The whole exchange, the announcement and the worker's answer, stands under one bound: a
    // worker that never answers fails the case at the deadline and does not hold it.
    let exchange = async {
        // What the daemon does before it forwards a device's mutation: the worker acknowledges the
        // revision the grant was validated at, over the authority connection.
        common::announced_over_a_link_of_its_own(
            &host.endpoint,
            &host.controller,
            &host.boot,
            host.environment_id,
            1,
            1,
        )
        .await;
        let lease = common::a_lease(1, 1);
        let frame = ControlFrame::Forwarded(Box::new(kr_protocol::local::ForwardedMutation {
            mutation: MutationRequest {
                request_id,
                method: method.into(),
                method_version: kr_protocol::method::MethodVersion::V1,
                action_id: ActionId::new(kr_ipc::new_uuid()),
                target: target(host),
                params: kr_protocol::envelope::ParamsValue::from_typed(params).expect("encodes"),
                grant_id: Nullable::null(),
                expected: kr_protocol::envelope::ParamsValue::empty(),
                action_window_id: kr_protocol::ids::ActionWindowId::new("forwarded")
                    .expect("a window identifier"),
                requested_ttl_ms: kr_protocol::limits::DEFAULT_MUTATION_TTL,
            },
            actor,
            grant_rights: [kr_protocol::rights::ActionRight::SessionView]
                .into_iter()
                .collect(),
            accepted_deadline_boot_ms: kr_protocol::scalars::U64::new(
                kr_ipc::clock::boot_elapsed_ms() + 30_000,
            ),
            history: (method == Method::SessionAttach).then_some(history),
            screen_basis: basis,
            workflow_run_id: None,
            lease: Some(lease),
            items_readable: false,
            file_items_readable: false,
        }));
        client.send(&frame).await.expect("writes the request");
        loop {
            match client.recv().await.expect("the worker answers") {
                ControlFrame::Response(response) if response.request_id == request_id => {
                    break match response.outcome {
                        Outcome::Ok(value) => Ok(value),
                        Outcome::Error(error) => Err(error),
                    };
                }
                _ => {}
            }
        }
    };
    tokio::time::timeout(LIVENESS_DEADLINE, exchange)
        .await
        .unwrap_or_else(|_| {
            panic!(
                "the worker did not answer {} within {LIVENESS_DEADLINE:?}",
                method.as_str()
            )
        })
}

/// KR-REQ-08.78 and KR-REQ-08.82: a paired device is shown the live screen alone, so a screen
/// drawn for it never carries everything, and it is told so from the moment it attaches: the
/// attach says what keeps it off the stream, and so does its first window report, rather than
/// saying it is handed the stream until its subscription says it is not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_shown_the_live_screen_alone_is_kept_off_the_stream_from_its_attach() {
    let session = Dimensions::new(CANONICAL.0, CANONICAL.1);
    let host = host_with(
        "stty -echo -echonl || exit 1; printf 'shell'; read -r _",
        session,
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"shell").await;
    let kept_off = (
        TerminalPresentationMode::Viewport,
        Some(PresentationReason::RestorationIncomplete),
    );

    let mut device = device_connection(&host).await;
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    let attached: kr_protocol::attachment::SessionAttachResult = forwarded_for_device(
        &host,
        &mut device,
        Method::SessionAttach,
        &SessionAttachParams {
            session_id: host.session_id,
            mode: AttachMode::Terminal,
            claim_geometry: false,
            dimensions: Nullable::some(session),
            terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
            requested,
        },
    )
    .await
    .to_typed()
    .expect("an attachment");
    assert_eq!(
        (
            attached.attachment.presentation.as_ref().copied(),
            attached.attachment.presentation_reason
        ),
        (Some(kept_off.0), kept_off.1),
        "the attach says the live screen alone keeps the device off the stream"
    );

    let report: kr_protocol::attachment::AttachmentViewportResult = forwarded_for_device(
        &host,
        &mut device,
        Method::AttachmentViewport,
        &kr_protocol::attachment::AttachmentViewportParams {
            attachment_id: attached.attachment.attachment_id,
            dimensions: session,
            position: Nullable(None),
            column: kr_protocol::scalars::U64::ZERO,
        },
    )
    .await
    .to_typed()
    .expect("a report");
    assert_eq!(
        (report.presentation, report.presentation_reason.0),
        kept_off,
        "and so does its first window report"
    );
}

/// KR-REQ-10.50: an attachment decided under a share is drawn the screen its issuer was shown,
/// which is the text, and one decided under the device's pairing grant is drawn the live screen
/// with the titles and the link targets the application set. An attach whose daemon says nothing
/// of the grant is drawn as a share's is. The screen is the same; what differs is the grant the
/// daemon says the attach was decided under. Whichever it is, the attachment is shown the visible
/// screen alone and is kept off the raw stream, and cannot put its window in the retained rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_attachment_is_drawn_the_screen_its_grant_allows() {
    use kr_protocol::local::ScreenBasis;

    let session = Dimensions::new(CANONICAL.0, CANONICAL.1);
    let host = host_with(
        "stty -echo -echonl || exit 1; \
         printf '\\033]2;a-window-title\\033\\134\\033]8;;https://example.invalid/a-target\\033\\134a linked word\\033]8;;\\033\\134 and plain text\\n'; \
         read -r _",
        session,
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"and plain text").await;

    let mut drawn = Vec::new();
    for basis in [Some(ScreenBasis::Pairing), Some(ScreenBasis::Share), None] {
        let mut device = device_connection(&host).await;
        let mut requested = CanonicalSet::new();
        requested.insert(AttachmentCapability::ObserveTerminal);
        let attached: kr_protocol::attachment::SessionAttachResult = forwarded_for_device_under(
            &host,
            &mut device,
            Method::SessionAttach,
            &SessionAttachParams {
                session_id: host.session_id,
                mode: AttachMode::Terminal,
                claim_geometry: false,
                dimensions: Nullable::some(session),
                terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                requested,
            },
            basis,
        )
        .await
        .to_typed()
        .expect("an attachment");
        assert_eq!(
            (
                attached.attachment.presentation.as_ref().copied(),
                attached.attachment.presentation_reason
            ),
            (
                Some(TerminalPresentationMode::Viewport),
                Some(PresentationReason::RestorationIncomplete)
            ),
            "{basis:?}: the attachment is kept off the stream, as the live screen alone is"
        );
        let attachment_id = attached.attachment.attachment_id;
        let (_, bytes) = host
            .runtime
            .session()
            .restoration(attachment_id)
            .expect("the screen it is drawn");
        drawn.push((basis, String::from_utf8_lossy(&bytes).into_owned()));

        // And its window cannot be placed in the retained rows, whichever it is.
        let refused = forwarded_outcome_for_device(
            &host,
            &mut device,
            Method::AttachmentViewport,
            &kr_protocol::attachment::AttachmentViewportParams {
                attachment_id,
                dimensions: session,
                position: Nullable(Some(kr_protocol::attachment::ViewportPosition::Above(
                    kr_protocol::scalars::U64::new(3),
                ))),
                column: kr_protocol::scalars::U64::ZERO,
            },
            basis,
        )
        .await
        .expect_err("a window above the live screen is refused");
        assert_eq!(
            refused.code,
            kr_protocol::error::ErrorCode::UnsupportedCapability,
            "{basis:?}: {refused:?}"
        );
    }
    for (basis, bytes) in &drawn {
        let told = *basis == Some(ScreenBasis::Pairing);
        for named in ["a-window-title", "https://example.invalid/a-target"] {
            assert_eq!(
                bytes.contains(named),
                told,
                "{basis:?}: is it drawn {named}? {bytes:?}"
            );
        }
        assert!(
            bytes.contains("a linked word") && bytes.contains("and plain text"),
            "{basis:?}: and it is drawn the text: {bytes:?}"
        );
    }
}

/// A history scope with the live screen and this bound, as a grant's scope reaches the worker.
fn history_from(
    bound_ms: Option<u64>,
    include_live_screen: bool,
) -> kr_protocol::grant::HistoryScope {
    kr_protocol::grant::HistoryScope {
        lower_bound_ms: Nullable(bound_ms.map(kr_protocol::scalars::TimestampMs::new)),
        include_live_screen,
        named_questions: CanonicalSet::new(),
        named_approvals: CanonicalSet::new(),
    }
}

/// A device's attach, forwarded as the daemon forwards it for a grant with `history`, decided under
/// `basis`, and its answer.
async fn device_attach_under(
    host: &Host,
    device: &mut BoundLink,
    history: kr_protocol::grant::HistoryScope,
    basis: Option<kr_protocol::local::ScreenBasis>,
) -> std::result::Result<
    kr_protocol::attachment::SessionAttachResult,
    kr_protocol::error::ProtocolError,
> {
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    let attached = forwarded_outcome_under_history(
        host,
        device,
        Method::SessionAttach,
        &SessionAttachParams {
            session_id: host.session_id,
            mode: AttachMode::Terminal,
            claim_geometry: false,
            dimensions: Nullable::some(Dimensions::new(CANONICAL.0, CANONICAL.1)),
            terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
            requested,
        },
        basis,
        history,
    )
    .await?;
    Ok(attached.to_typed().expect("an attachment"))
}

/// A device's window report, forwarded as the daemon forwards it, and what the worker answered.
async fn device_window_at(
    host: &Host,
    device: &mut BoundLink,
    attachment_id: AttachmentId,
    basis: Option<kr_protocol::local::ScreenBasis>,
    position: Option<kr_protocol::attachment::ViewportPosition>,
) -> std::result::Result<
    kr_protocol::attachment::AttachmentViewportResult,
    kr_protocol::error::ProtocolError,
> {
    forwarded_outcome_for_device(
        host,
        device,
        Method::AttachmentViewport,
        &kr_protocol::attachment::AttachmentViewportParams {
            attachment_id,
            dimensions: Dimensions::new(CANONICAL.0, CANONICAL.1),
            position: Nullable(position),
            column: kr_protocol::scalars::U64::ZERO,
        },
        basis,
    )
    .await
    .map(|value| value.to_typed().expect("decodes"))
}

async fn numbered_host() -> Host {
    host_with(
        &numbered(300),
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await
}

/// A session of numbered lines that has scrolled, so that there are rows above its live screen.
async fn host_with_rows_above() -> Host {
    let host = numbered_host().await;
    produced(&host.runtime, b"line 299\r\r\n").await;
    host
}

/// A paired device is drawn the rows above the live screen only when the attach was decided under
/// a pairing and the grant has the live screen, `session.view` and a history that begins at
/// exactly the first moment. The table holds five callers: the pairing that reaches every moment,
/// which is drawn the rows above, and four that are not: a later bound, no bound, a share, and an
/// attach that names no basis (as a daemon of an earlier build makes). Each of the four is drawn a
/// screen with no rows above it (the live screen alone, or a share's preview) and refused a window
/// above it, for `Above` and for `Row` alike.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_is_drawn_the_rows_above_only_by_a_pairing_that_reaches_every_moment() {
    use kr_protocol::attachment::ViewportPosition;
    use kr_protocol::local::ScreenBasis;
    use kr_protocol::scalars::U64;

    let host = host_with_rows_above().await;
    for (what, bound, basis, allowed) in [
        (
            "a pairing that reaches every moment",
            Some(0),
            Some(ScreenBasis::Pairing),
            true,
        ),
        (
            "a pairing from a later moment",
            Some(1),
            Some(ScreenBasis::Pairing),
            false,
        ),
        (
            "a pairing with no bound, as an earlier daemon sends it",
            None,
            Some(ScreenBasis::Pairing),
            false,
        ),
        (
            "a share whose scope reaches every moment",
            Some(0),
            Some(ScreenBasis::Share),
            false,
        ),
        ("an attach that names no basis", Some(0), None, false),
    ] {
        let mut device = device_connection(&host).await;
        let attached = device_attach_under(&host, &mut device, history_from(bound, true), basis)
            .await
            .unwrap_or_else(|refusal| panic!("{what} attaches: {refusal:?}"));
        // Whatever it is drawn, a device is kept off the stream from its attach: the other buffer
        // is never carried, so no screen it is drawn continues the stream.
        assert_eq!(
            (
                attached.attachment.presentation.as_ref().copied(),
                attached.attachment.presentation_reason
            ),
            (
                Some(TerminalPresentationMode::Viewport),
                Some(PresentationReason::RestorationIncomplete)
            ),
            "{what}: the attachment is kept off the stream"
        );
        let attachment_id = attached.attachment.attachment_id;
        for position in [
            ViewportPosition::Above(U64::new(40)),
            ViewportPosition::Row(U64::new(10)),
        ] {
            let answered =
                device_window_at(&host, &mut device, attachment_id, basis, Some(position)).await;
            if allowed {
                assert!(
                    answered.is_ok(),
                    "{what}: {position:?} is refused: {answered:?}"
                );
                let landed = answered.expect("the window landed");
                assert!(
                    matches!(landed.position.0, Some(ViewportPosition::Row(_))),
                    "{what}: the window is in the rows above the screen: {landed:?}"
                );
            } else {
                assert!(
                    answered.is_err(),
                    "{what}: {position:?} is refused: {answered:?}"
                );
                let refusal = answered.expect_err("the window was refused");
                assert_eq!(
                    refusal.code,
                    kr_protocol::error::ErrorCode::UnsupportedCapability,
                    "{what}: {refusal:?}"
                );
            }
        }
        // And the way back to the live screen is open to every one of them.
        device_window_at(&host, &mut device, attachment_id, basis, None)
            .await
            .unwrap_or_else(|refusal| panic!("{what}: the live screen is refused: {refusal:?}"));
    }
}

/// A grant that reaches every moment but not the live screen is refused at the attach, so the scope
/// with the rows above is never chosen for it, whatever the basis.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_grant_without_the_live_screen_is_refused_at_the_attach_whatever_its_bound() {
    let host = host_with_rows_above().await;
    let mut device = device_connection(&host).await;
    let refusal = device_attach_under(
        &host,
        &mut device,
        history_from(Some(0), false),
        Some(kr_protocol::local::ScreenBasis::Pairing),
    )
    .await
    .expect_err("an attach without the live screen is refused");
    assert_eq!(
        refusal.code,
        kr_protocol::error::ErrorCode::PermissionDenied,
        "{refusal:?}"
    );
}

/// A report that names an attachment this session does not hold, as one of another session's would,
/// is refused before any window moves, and the window of the device that is drawn the rows above
/// stays where it was put.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_report_for_an_attachment_of_another_session_moves_no_window() {
    use kr_protocol::attachment::ViewportPosition;
    use kr_protocol::local::ScreenBasis;
    use kr_protocol::scalars::U64;

    let host = host_with_rows_above().await;
    let second = numbered_host().await;
    #[cfg(unix)]
    let (host, second) = {
        let (mut host, mut second) = (host, second);
        // Both clients drop before the second host, which stops both workers together.
        second.shutdown.also_stop(&mut host.shutdown);
        (host, second)
    };
    produced(&second.runtime, b"line 299\r\r\n").await;
    let basis = Some(ScreenBasis::Pairing);
    let mut device = device_connection(&host).await;
    let attachment_id = device_attach_under(&host, &mut device, history_from(Some(0), true), basis)
        .await
        .expect("the pairing attaches")
        .attachment
        .attachment_id;
    let placed = device_window_at(
        &host,
        &mut device,
        attachment_id,
        basis,
        Some(ViewportPosition::Above(U64::new(40))),
    )
    .await
    .expect("the pairing places its window above the screen");
    let before = host.runtime.session().history_window(attachment_id);
    assert!(
        before.is_some(),
        "the window is above the screen: {placed:?}"
    );

    // An attachment of a second session, which the first does not hold.
    let mut second_device = device_connection(&second).await;
    let elsewhere = device_attach_under(
        &second,
        &mut second_device,
        history_from(Some(0), true),
        basis,
    )
    .await
    .expect("the second session's pairing attaches")
    .attachment
    .attachment_id;
    assert_ne!(
        elsewhere, attachment_id,
        "the two sessions made two attachments"
    );
    let refusal = device_window_at(
        &host,
        &mut device,
        elsewhere,
        basis,
        Some(ViewportPosition::Above(U64::new(10))),
    )
    .await
    .expect_err("an attachment this session does not hold is refused");
    assert_eq!(
        refusal.code,
        kr_protocol::error::ErrorCode::AmbiguousAttachment,
        "the refusal is the one an attachment that is not held is given: {refusal:?}"
    );
    let after = host.runtime.session().history_window(attachment_id);
    assert_eq!(after, before, "and the window that is held did not move");
}

/// A report from another paired device that names an attachment of the first one's is refused as
/// one that does not exist, before any position changes: an attachment identifier is not
/// permission, and the window of the device that holds the attachment stays where it was put.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_report_from_another_actor_for_an_attachment_it_does_not_hold_moves_no_window() {
    use kr_protocol::attachment::{AttachmentViewportParams, ViewportPosition};
    use kr_protocol::local::ScreenBasis;
    use kr_protocol::scalars::U64;

    let host = host_with_rows_above().await;
    let basis = Some(ScreenBasis::Pairing);
    let mut device = device_connection(&host).await;
    let attachment_id = device_attach_under(&host, &mut device, history_from(Some(0), true), basis)
        .await
        .expect("the pairing attaches")
        .attachment
        .attachment_id;
    device_window_at(
        &host,
        &mut device,
        attachment_id,
        basis,
        Some(ViewportPosition::Above(U64::new(40))),
    )
    .await
    .expect("the pairing places its window above the screen");
    let before = host.runtime.session().history_window(attachment_id);
    assert!(before.is_some(), "the window is above the screen");

    // Another paired device, on a connection of its own and under its own grant, that has the
    // identifier of an attachment which is not its own.
    let mut other = device_connection(&host).await;
    let report = |attachment_id| AttachmentViewportParams {
        attachment_id,
        dimensions: Dimensions::new(CANONICAL.0, CANONICAL.1),
        position: Nullable(Some(ViewportPosition::Above(U64::new(10)))),
        column: U64::ZERO,
    };
    let refusal = forwarded_outcome_by(
        &host,
        &mut other,
        Method::AttachmentViewport,
        &report(attachment_id),
        basis,
        common::a_scope_with_the_live_screen(),
        ANOTHER_PHONE,
    )
    .await
    .expect_err("an attachment of another actor is refused");
    assert_eq!(
        host.runtime.session().history_window(attachment_id),
        before,
        "and the window that the first device holds did not move"
    );

    // The refusal is the one an identifier that names nothing is given.
    let nothing = forwarded_outcome_by(
        &host,
        &mut other,
        Method::AttachmentViewport,
        &report(AttachmentId::new(kr_ipc::new_uuid())),
        basis,
        common::a_scope_with_the_live_screen(),
        ANOTHER_PHONE,
    )
    .await
    .expect_err("an attachment that does not exist is refused");
    assert_eq!(refusal.code, nothing.code, "{refusal:?} {nothing:?}");
    assert_eq!(
        refusal.code,
        kr_protocol::error::ErrorCode::AmbiguousAttachment,
        "the refusal is the one an attachment that is not held is given: {refusal:?}"
    );
}

/// A session that prints `lines` numbered lines, waits to be typed to, and then prints `more`
/// further lines and waits again.
fn numbered_then_more(lines: u32, more: u32) -> String {
    format!(
        "stty -echo -echonl || exit 1; \
         i=0; while [ $i -lt {lines} ]; do printf 'line %d\\r\\n' $i; i=$((i+1)); done; \
         read -r _; \
         i=0; while [ $i -lt {more} ]; do printf 'more %d\\r\\n' $i; i=$((i+1)); done; read -r _"
    )
}

/// A caller drawn the rows above the live screen whose window is above it when the application
/// takes the alternate buffer is brought back to the live screen, is sent none of the shell's rows
/// while the application shows, and is answered a request for rows above as the live screen.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_caller_drawn_the_rows_above_is_sent_none_of_them_while_the_application_shows() {
    use kr_protocol::attachment::ViewportPosition;
    use kr_protocol::scalars::U64;

    let host = host_with(
        &alternate_after(300),
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"line 299\r\r\n").await;
    let mut typist = typist(&host).await;

    let window = Dimensions::new(SMALLER.0, SMALLER.1);
    let mut watcher = attach(&host, window, Some("xterm-256color")).await;
    let _ = collect_until_installed(&mut watcher.client).await;
    host.runtime.session().narrow_content(
        watcher.attachment_id,
        kr_worker::render::Scope::LiveScreenAndRowsAbove,
    );
    let answer = report_viewport(
        &host,
        &mut watcher,
        window,
        Some(ViewportPosition::Above(U64::new(80))),
    )
    .await;
    assert!(
        matches!(answer.position.0, Some(ViewportPosition::Row(_))),
        "the window is in the rows above the live page: {:?}",
        answer.position.0
    );
    let above = collect_until_installed(&mut watcher.client).await;
    assert!(
        installed_rows(&above, ProjectedBuffer::Primary)
            .iter()
            .any(|(_, text)| text.contains("line ")),
        "the rows above are sent while the shell shows"
    );

    typist.release(&host).await;
    let _ = collect_until(
        &mut watcher.client,
        "the reset carrying the buffer switch",
        |seen| {
            seen.iter().any(|event| {
                matches!(event, Event::Reset(reset)
                    if reset.reason == ProjectionResetReason::BufferSwitch)
            })
        },
    )
    .await;
    assert!(
        host.runtime
            .session()
            .history_window(watcher.attachment_id)
            .is_none(),
        "the window came back to the live screen with the screen that the application took"
    );

    // Asking for the rows above while the application shows is answered with the live screen, and
    // nothing of the shell's buffer is sent with it.
    let _ = report_viewport(
        &host,
        &mut watcher,
        window,
        Some(ViewportPosition::Above(U64::new(80))),
    )
    .await;
    let drawn = collect_until_installed(&mut watcher.client).await;
    assert!(
        host.runtime
            .session()
            .history_window(watcher.attachment_id)
            .is_none(),
        "the window is on the live screen"
    );
    assert!(
        installed_rows(&drawn, ProjectedBuffer::Primary).is_empty(),
        "no row of the shell's buffer is sent while the application shows: {drawn:?}"
    );
}

/// A caller drawn the rows above the live screen whose window is at the oldest row is installed
/// again when the session gives its oldest rows up: the screen it is sent starts at or after the
/// oldest row that is left, and no row of it is one that was given up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_window_at_the_oldest_row_is_installed_again_when_the_oldest_rows_are_given_up() {
    use kr_protocol::attachment::ViewportPosition;
    use kr_protocol::scalars::U64;

    let host = host_with(
        &numbered_then_more(4_000, 700),
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"line 3999\r\r\n").await;
    let mut typist = typist(&host).await;

    let window = Dimensions::new(SMALLER.0, SMALLER.1);
    let mut watcher = attach(&host, window, Some("xterm-256color")).await;
    let _ = collect_until_installed(&mut watcher.client).await;
    host.runtime.session().narrow_content(
        watcher.attachment_id,
        kr_worker::render::Scope::LiveScreenAndRowsAbove,
    );
    let answer = report_viewport(
        &host,
        &mut watcher,
        window,
        Some(ViewportPosition::Row(U64::new(0))),
    )
    .await;
    let landed = landed_row(&answer);
    assert!(landed > 0, "the first rows are already given up: {landed}");
    let _ = collect_until_installed(&mut watcher.client).await;

    typist.release(&host).await;
    let events = collect_until(
        &mut watcher.client,
        "the screen that follows the oldest rows being given up",
        |seen| {
            seen.iter().any(|event| {
                matches!(event, Event::Reset(reset)
                    if reset.reason == ProjectionResetReason::HistoryEvicted)
            })
        },
    )
    .await;
    let installed = if events
        .iter()
        .any(|event| matches!(event, Event::Snapshot(_)))
    {
        events
    } else {
        collect_until_installed(&mut watcher.client).await
    };
    let (oldest, top) = installed
        .iter()
        .rev()
        .find_map(|event| match event {
            Event::Snapshot(header) => Some((
                header.oldest_retained_row.get(),
                header.viewport.top_row.get(),
            )),
            _ => None,
        })
        .expect("a snapshot");
    assert!(
        oldest > landed,
        "more rows were given up: {oldest} {landed}"
    );
    assert!(
        top >= oldest,
        "the window starts at a row that is held: {top} {oldest}"
    );
    assert!(
        installed_rows(&installed, ProjectedBuffer::Primary)
            .iter()
            .all(|(id, _)| *id >= oldest),
        "no row that was given up is sent again"
    );
}

/// The width of the filler of a line of [`wide_lines`]: with the words before it, the line is wider
/// than a grid of 60 columns and narrower than one of 80.
const WIDE_FILLER: usize = 60;

/// A session that prints `lines` numbered lines, each of which wraps in a grid of 60 columns and
/// fits in one of 80, and then waits to be typed to.
fn wide_lines(lines: u32) -> String {
    let filler = "x".repeat(WIDE_FILLER);
    format!(
        "i=0; while [ $i -lt {lines} ]; do printf 'line %d {filler}\\r\\n' $i || exit 1; \
         i=$((i+1)); done; printf 'wide-lines-complete-%d\\r\\n' $i; read -r _"
    )
}

/// A caller drawn the rows above the live screen whose window is above it when a resize lays the
/// rows out again is installed the screen of the new layout: the window it held is held to the rows
/// that there are now, no row it is sent is below the oldest of them, and a report that names the
/// row it held lands where that row is now.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_window_above_the_live_screen_is_installed_again_when_a_resize_lays_the_rows_out_again() {
    use kr_protocol::attachment::ViewportPosition;
    use kr_protocol::scalars::U64;

    let narrow = Dimensions::new(60, CANONICAL.1);
    let host = host_with(&wide_lines(300), narrow, None, 1024 * 1024).await;
    // ConPTY can insert cursor moves where a wide line wraps. The count fits on one
    // row, and its line feed must reach the grid before the owner takes the size.
    produced(&host.runtime, b"wide-lines-complete-300\r\r\n").await;
    // The owner takes the size, so that it can change it.
    let mut owner = attach_claiming(&host, narrow, None).await;
    let _ = collect_until_installed(&mut owner.client).await;

    let window = Dimensions::new(SMALLER.0, SMALLER.1);
    let mut watcher = attach(&host, window, Some("xterm-256color")).await;
    let _ = collect_until_installed(&mut watcher.client).await;
    host.runtime.session().narrow_content(
        watcher.attachment_id,
        kr_worker::render::Scope::LiveScreenAndRowsAbove,
    );
    let answer = report_viewport(
        &host,
        &mut watcher,
        window,
        Some(ViewportPosition::Above(U64::new(80))),
    )
    .await;
    let held = landed_row(&answer);
    let _ = collect_until_installed(&mut watcher.client).await;

    // Wider, the rows that wrapped are joined, so the row the window held is not where it was.
    let wide = Dimensions::new(CANONICAL.0, CANONICAL.1);
    let epoch = host.runtime.session().geometry().epoch;
    let _: kr_protocol::attachment::GeometryResult = owner
        .client
        .mutate(
            Method::TerminalResize,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &kr_protocol::attachment::TerminalResizeParams {
                attachment_id: owner.attachment_id,
                dimensions: wide,
                expected_geometry_epoch: epoch,
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the owner resizes")
        .to_typed()
        .expect("decodes");
    let after = collect_until(
        &mut watcher.client,
        "the watcher's screen for the new layout",
        |seen| {
            complete_screens(seen)
                .iter()
                .any(|(reset, _)| reset.reason == ProjectionResetReason::Geometry)
        },
    )
    .await;
    let (_, header) = complete_screens(&after)
        .into_iter()
        .find(|(reset, _)| reset.reason == ProjectionResetReason::Geometry)
        .expect("the reinstall for the new layout");
    assert_eq!(header.dimensions, wide);
    let oldest = header.oldest_retained_row.get();
    let top = header.viewport.top_row.get();
    let live = header.viewport.screen_top_row.get();
    // First, that the wider layout joined the wrapped rows so far that the row the window held lies
    // past the new live top, so that the case has bite on the high side: a row that was still
    // among the rows above the live screen would be clamped to nothing.
    assert!(
        held > live,
        "the row the window held is past the new live top: held {held}, live {live}"
    );
    assert!(
        oldest <= top && top <= live,
        "the window is among the rows that there are now: {oldest} {top} {live}"
    );
    assert_eq!(
        top,
        held.clamp(oldest, live),
        "the row it held is held to them, and is never used as it was: {held}"
    );
    assert!(
        installed_rows(&after, ProjectedBuffer::Primary)
            .iter()
            .all(|(id, _)| *id >= oldest),
        "no row below the oldest one is sent"
    );

    // The row it held, asked for again, is placed as the new layout places it.
    let again = report_viewport(
        &host,
        &mut watcher,
        window,
        Some(ViewportPosition::Row(U64::new(held))),
    )
    .await;
    match again.position.0 {
        Some(ViewportPosition::Row(row)) => assert_eq!(row.get(), top, "{again:?}"),
        None => assert_eq!(top, live, "{again:?}"),
        other => panic!("a window of the rows is placed by a row or by the live screen: {other:?}"),
    }
}

/// A session that prints `lines` numbered lines, waits to be typed to, resets the terminal and
/// waits again.
fn numbered_then_reset(lines: u32) -> String {
    format!(
        "stty -echo -echonl || exit 1; \
         i=0; while [ $i -lt {lines} ]; do printf 'line %d\\r\\n' $i; i=$((i+1)); done; \
         read -r _; printf '\\033c'; read -r _"
    )
}

/// A caller drawn the rows above the live screen whose window is above it when the application
/// resets the terminal, which takes every row above the screen away, is installed the screen that
/// follows: none of the rows the reset took away is sent again, and a report that names the row it
/// held lands on the live screen.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_window_above_the_live_screen_is_installed_again_when_the_application_resets_the_terminal()
 {
    use kr_protocol::attachment::ViewportPosition;
    use kr_protocol::scalars::U64;

    let host = host_with(
        &numbered_then_reset(300),
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"line 299\r\r\n").await;
    let mut typist = typist(&host).await;

    let window = Dimensions::new(SMALLER.0, SMALLER.1);
    let mut watcher = attach(&host, window, Some("xterm-256color")).await;
    let _ = collect_until_installed(&mut watcher.client).await;
    host.runtime.session().narrow_content(
        watcher.attachment_id,
        kr_worker::render::Scope::LiveScreenAndRowsAbove,
    );
    let answer = report_viewport(
        &host,
        &mut watcher,
        window,
        Some(ViewportPosition::Above(U64::new(80))),
    )
    .await;
    let held = landed_row(&answer);
    let _ = collect_until_installed(&mut watcher.client).await;
    assert!(
        host.runtime
            .session()
            .history_window(watcher.attachment_id)
            .is_some(),
        "the window is above the screen"
    );

    typist.release(&host).await;
    let after = collect_until(
        &mut watcher.client,
        "the screen that follows the reset",
        |seen| !complete_screens(seen).is_empty(),
    )
    .await;
    let (_, header) = installed_screen(&after);
    let oldest = header.oldest_retained_row.get();
    let top = header.viewport.top_row.get();
    let live = header.viewport.screen_top_row.get();
    assert!(
        oldest <= top && top <= live,
        "the window is among the rows that are left: {oldest} {top} {live}"
    );
    assert_eq!(
        top,
        held.clamp(oldest, live),
        "the row it held is held to them, and is never used as it was: {held}"
    );
    let rows = installed_rows(&after, ProjectedBuffer::Primary);
    assert!(
        rows.iter().all(|(id, _)| *id >= oldest),
        "no row below the oldest one is sent: {rows:?}"
    );
    assert!(
        rows.iter().all(|(_, text)| !text.contains("line ")),
        "none of the rows that the reset took away is sent again: {rows:?}"
    );

    // The row it held is gone, so a report that names it lands on the live screen.
    let again = report_viewport(
        &host,
        &mut watcher,
        window,
        Some(ViewportPosition::Row(U64::new(held))),
    )
    .await;
    assert!(again.position.0.is_none(), "{again:?}");
    assert!(
        host.runtime
            .session()
            .history_window(watcher.attachment_id)
            .is_none(),
        "and no window is held above it"
    );
}

/// A hyperlink of exactly the length the grid admits is carried: a terminal that attaches after it
/// is handed the stream. A Windows pseudo-console passes a hyperlink on under an identifier it
/// writes itself, which makes the link longer than the grid admits, so the grid refuses it and a
/// terminal that attaches afterwards is drawn the screen and told the stream cannot be carried. The
/// host's guide states the limit; this case shows it, and shows when a pseudo-console stops
/// lengthening the link.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_of_the_longest_length_is_carried_unless_a_pseudo_console_lengthens_it() {
    // `id=`, the identifier, `;` and the target are 2,048 bytes together, as long as a link may be.
    let identifier = "i".repeat(2_026);
    let session = Dimensions::new(CANONICAL.0, CANONICAL.1);
    let host = host_with(
        &format!(
            "stty -echo -echonl || exit 1; \
             printf '\\033]8;id={identifier};https://e.invalid/\\033\\134a linked word\\033]8;;\\033\\134 and plain text\\n'; \
             read -r _"
        ),
        session,
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"and plain text\r\n").await;

    let attached = attach(&host, session, Some("xterm-256color")).await;
    let mut reader = LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let expected = if cfg!(windows) {
        (
            Some(TerminalPresentationMode::Viewport),
            Some(PresentationReason::StreamNotCarryable),
        )
    } else {
        (Some(TerminalPresentationMode::Direct), None)
    };
    assert_eq!(
        reported(&host, &mut reader, attached.attachment_id).await,
        expected,
        "a terminal of the session's own size, shown a link of the longest length"
    );
}

/// KR-REQ-08.18 and KR-REQ-08.82: a soft reset from the alternate buffer is a redraw like any
/// other. The canonical screen returns to the primary buffer, the terminal that was being handed
/// the stream never reads the reset, and the screen it is drawn instead puts it on that buffer and
/// leaves it on the stream. Mode 1047 enters the alternate buffer without saving a cursor, and the
/// application homes the cursor there, so no wrapped line or saved cursor is in question: nothing
/// but the reset is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_soft_reset_from_the_alternate_buffer_leaves_a_direct_terminal_on_the_stream() {
    let narrow = Dimensions::new(4, 5);
    let host = host_with(
        "stty -echo -echonl || exit 1; printf 'abc'; read -r _; printf '\\033[?1047h\\033[Halt'; \
         read -r _; printf '\\033[!p'; read -r _; printf 'after'; read -r _",
        narrow,
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"abc").await;
    let mut typist = typist(&host).await;
    let mut attached = attach(&host, narrow, Some("xterm-256color")).await;
    let mut reader = LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    assert_eq!(
        reported(&host, &mut reader, attached.attachment_id).await,
        (Some(TerminalPresentationMode::Direct), None),
        "a terminal of the session's own size on a settled stream is handed the stream"
    );

    // The application enters the alternate buffer, and the terminal is drawn it.
    typist.release(&host).await;
    let events = collect_until_resync(
        &mut attached.client,
        "the switch to the alternate buffer to tell the terminal to begin again",
    )
    .await;
    resubscribe(&host, &mut attached, resync_of(&events).cursor.get()).await;
    assert_eq!(
        reported(&host, &mut reader, attached.attachment_id).await,
        (Some(TerminalPresentationMode::Direct), None),
        "the alternate buffer, drawn with nothing saved in the other one, leaves it on the stream"
    );

    // The soft reset returns the canonical screen to the primary buffer. The terminal is told to
    // begin again, and the screen it is drawn leaves it on the stream.
    typist.release(&host).await;
    let events = collect_until_resync(
        &mut attached.client,
        "the soft reset to tell the terminal to begin again",
    )
    .await;
    assert_eq!(
        resync_of(&events).reason,
        kr_protocol::recovery::ResyncReason::ProjectionReset
    );
    resubscribe(&host, &mut attached, resync_of(&events).cursor.get()).await;
    assert_eq!(
        reported(&host, &mut reader, attached.attachment_id).await,
        (Some(TerminalPresentationMode::Direct), None),
        "the screen drawn after the reset carries everything the application addresses"
    );

    // And what the application writes next reaches it as the stream.
    typist.release(&host).await;
    collect_output_until(
        &mut attached.client,
        "the application's next output",
        |seen| carries(&joined(seen), b"after"),
    )
    .await;
}

/// KR-REQ-08.81: forwarding begins at a parser-ground boundary and nowhere else.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console draws the screen itself, so the output the session retains is its rendering and not the sequences the application wrote"
)]
async fn an_attachment_stays_projected_until_a_parser_ground_boundary_arrives() {
    // The application leaves the parser inside an incomplete control sequence and waits for a line
    // before it completes it. A terminal of the session's own size therefore cannot be handed the
    // stream: the next byte it would be given is the middle of that sequence, and it stays that way
    // until this test says otherwise rather than for a second and a bit.
    let host = host(
        "stty -echo -echonl || exit 1; printf 'ready\\033[1'; read -r _; \
         printf 'm-done\\r\\n'; read -r _; printf 'after-the-handoff\\r\\n'; read -r _; \
         printf 'kr-fence\\r\\n'; read -r _",
    )
    .await;
    produced(&host.runtime, b"ready\x1b[1").await;
    let mut attached = attach(
        &host,
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        Some("xterm-256color"),
    )
    .await;
    assert_eq!(
        attached.presentation,
        Some(TerminalPresentationMode::Viewport),
        "a terminal that would otherwise take the stream is held in a projection"
    );

    // Section 8's 250 ms. This is the required case: the window passes and the attachment is still
    // projected, because waiting longer would not make the stream safer and forwarding the middle
    // of a sequence is the one thing that is forbidden. The parser cannot reach ground while the
    // window passes - the application is waiting for a line nobody has typed - so a slow machine
    // lengthens the wait rather than ending it somewhere else.
    tokio::time::sleep(HANDOFF_WINDOW).await;
    // An attachment joining settles the handoff of every attachment again, so what is read below is
    // the answer past the window rather than the one recorded when this client arrived.
    let mut typist = typist(&host).await;
    let mut reader = LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    assert_eq!(
        reported(&host, &mut reader, attached.attachment_id).await,
        (
            Some(TerminalPresentationMode::Viewport),
            Some(PresentationReason::AwaitingParserBoundary)
        ),
        "past the deadline it is still projected, and the session says so and why"
    );

    // The sequence completes. The parser reaches ground, and the attachment may forward from
    // there: the presentation changes and the subscriber is told to resynchronise, because the
    // screen it holds and the bytes it is about to be handed have to meet at that boundary. What
    // arrives before that marker is everything this attachment was sent while it was held.
    typist.release(&host).await;
    let held = collect_until_resync(
        &mut attached.client,
        "the transition to tell this subscriber to resynchronise",
    )
    .await;
    assert!(
        held.iter()
            .any(|event| matches!(event, Event::Snapshot(_) | Event::Rows(_) | Event::Delta(_))),
        "it is being sent something, and what it is being sent is the canonical grid: {held:?}"
    );
    // A launch event is no output and ends no projection, so it may come while the attachment stays
    // projected.
    assert!(
        held.iter()
            .take_while(|event| !matches!(event, Event::Resync(_)))
            .all(|event| match event {
                Event::Reset(_) | Event::Snapshot(_) | Event::Rows(_) | Event::Delta(_) => true,
                Event::Other(kind) => kind == LAUNCH_SURFACE_CHANGED_EVENT,
                Event::Resync(_) => false,
            }),
        "and never bytes, which would assume its terminal is already in the session's state: \
         {held:?}"
    );
    presented_as(
        &host,
        &mut reader,
        attached.attachment_id,
        TerminalPresentationMode::Direct,
        "once the parser is on ground the terminal takes the stream",
    )
    .await;
    assert_eq!(
        reported(&host, &mut reader, attached.attachment_id).await,
        (Some(TerminalPresentationMode::Direct), None),
        "and gives no reason, because it needs none"
    );
    // The boundary can be reached part of the way through the line that completes the sequence, so
    // the whole of that line is waited for before a screen is asked for: a restoration taken
    // between two halves of it would be the state at a cursor this test never named.
    produced(&host.runtime, b"m-done\r\r\n").await;
    let boundary = resync_of(&held).cursor.get();

    // The client answers it the way the command does: it subscribes again. What it is handed is a
    // screen and a byte cursor that name the same boundary, and the test proves they do by holding
    // the two apart: the screen carries what the completed sequence left on it, and what the
    // application writes afterwards arrives as bytes from that cursor on, once.
    let again = resubscribe(&host, &mut attached, boundary).await;
    let at = again.from_cursor.get();
    assert!(
        at >= boundary,
        "the subscription starts at the boundary or at the screen the session has reached since: \
         {at} against {boundary}"
    );
    assert!(
        again.gap.as_ref().is_none(),
        "with nothing missing: {:?}",
        again.gap
    );
    // The next line is asked for with the subscription answered and the screen not yet read, so
    // the screen carrying nothing from after its cursor is this host's answer rather than an
    // application that had not been asked yet.
    typist.release(&host).await;
    let mut batches = collect_output_until(
        &mut attached.client,
        "the screen as bytes and the live stream the application wrote after the handoff",
        |seen| carries(&joined(seen), b"after-the-handoff"),
    )
    .await;
    // One more line, released only once the whole of the last one is in the engine, so everything
    // that line produced is queued in front of the fence and inside this run: a byte of the screen
    // sent a second time as though it were live would otherwise be behind the assertion rather
    // than inside it, and a line ending still on its way would be read with the fence itself.
    produced(&host.runtime, b"after-the-handoff\r\r\n").await;
    typist.release(&host).await;
    batches.extend(
        collect_output_until(
            &mut attached.client,
            "the line after it, which is this run's fence",
            |seen| carries(&joined(seen), b"kr-fence"),
        )
        .await,
    );
    let (first_cursor, screen) = batches.first().cloned().expect("the screen as bytes");
    assert_eq!(
        first_cursor, at,
        "and that screen is the state at the cursor the subscription named"
    );
    let rendered = String::from_utf8_lossy(&screen).into_owned();
    assert!(
        rendered.contains("m-done"),
        "the screen carries what the completed sequence left on it: {}",
        rendered.escape_debug()
    );
    assert!(
        !rendered.contains("after-the-handoff"),
        "and nothing from after the cursor it was taken at: {}",
        rendered.escape_debug()
    );
    let live: Vec<u8> = batches
        .iter()
        .skip(1)
        .flat_map(|(_, bytes)| bytes.clone())
        .collect();
    let live = String::from_utf8_lossy(&live).into_owned();
    assert!(
        live.contains("after-the-handoff"),
        "the bytes after it are the live stream from that cursor on: {}",
        live.escape_debug()
    );
    assert!(
        !live.contains("m-done"),
        "with nothing the screen already carried sent again: {}",
        live.escape_debug()
    );
    for (cursor, _) in batches.iter().skip(1) {
        assert!(
            *cursor >= at,
            "and every batch after it begins at or after that cursor"
        );
    }
}

/// KR-REQ-08.79 and KR-ACC-007: a queue too small for any screen is refused, once and for good.
///
/// A projected client is installed from one screen: the reset, the header and every page of rows.
/// It can hold part of that and draw nothing, so a queue below the smallest screen this session can
/// be cut down to is a queue no screen can ever cross. Telling such a client its queue is full would
/// have it ask for the same screen again, and again. It is told when it asks instead, with the
/// figure it would need, and the refusal is one no retry of the same request can turn into a
/// success.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queue_too_small_for_any_screen_is_refused_when_it_is_asked_for() {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let config = SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id: temp.environment_id(),
        display_number: DisplayNumber::new(1),
        shell: kr_worker::testing::posix_script("exec cat"),
        shell_mode: ShellMode::NativeCompat,
        worker_profile: WorkerProfile::HeadlessUser,
        desktop: DesktopBinding::none(),
        dimensions: Dimensions::new(CANONICAL.0, CANONICAL.1),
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

    // A terminal of another size, which is why it is projected and served a screen as state.
    let projected = AttachmentId::new(kr_ipc::new_uuid());
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    session
        .attach(
            &SessionAttachParams {
                session_id,
                mode: AttachMode::Terminal,
                claim_geometry: false,
                dimensions: Nullable::some(Dimensions::new(SMALLER.0, SMALLER.1)),
                terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                requested: requested.clone(),
            },
            requested,
            projected,
        )
        .expect("attaches");

    let minimum = session
        .minimum_projection_install(projected)
        .expect("the smallest screen this session can be installed with");
    assert!(
        minimum > 0,
        "an installation is never nothing: it is a reset, a header and a page at the very least"
    );

    let refusal = session
        .subscribe_within(projected, minimum - 1)
        .expect_err("a queue below the smallest screen is refused");
    assert_eq!(
        refusal.code(),
        kr_protocol::error::ErrorCode::InvalidArgument,
        "the refusal is definite: {refusal}"
    );
    assert_eq!(
        refusal.code().retry_category(),
        kr_protocol::error::RetryCategory::ConfigurationChange,
        "and not something a client may simply ask for again: {refusal}"
    );
    assert!(
        refusal.to_string().contains(&minimum.to_string()),
        "it names what the client would need: {refusal}"
    );
    assert!(
        !refusal
            .to_string()
            .to_ascii_lowercase()
            .contains("queue is full"),
        "and it is not the answer a client is given for falling behind: {refusal}"
    );

    // The figure is the bound itself, not a margin above it: a queue of exactly the minimum is a
    // queue a screen fits, so it is accepted.
    session
        .subscribe_within(projected, minimum)
        .expect("a queue of exactly the smallest screen is enough");
}

/// Reports where one attachment's window is looking, and returns where the host put it.
///
/// The same method a terminal reports its size through: a window's position is part of what a
/// viewport report is.
async fn report_viewport(
    host: &Host,
    attached: &mut Attached,
    dimensions: Dimensions,
    position: Option<kr_protocol::attachment::ViewportPosition>,
) -> kr_protocol::attachment::AttachmentViewportResult {
    attached
        .client
        .mutate(
            Method::AttachmentViewport,
            ActionId::new(kr_ipc::new_uuid()),
            target(host),
            &kr_protocol::attachment::AttachmentViewportParams {
                attachment_id: attached.attachment_id,
                dimensions,
                position: Nullable(position),
                column: kr_protocol::scalars::U64::ZERO,
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("a viewport report is not refused")
        .to_typed()
        .expect("decodes")
}

/// The stable row a completed installation says its window starts at.
fn installed_top_row(events: &[Event]) -> u64 {
    events
        .iter()
        .rev()
        .find_map(|event| match event {
            Event::Snapshot(header) => Some(header.viewport.top_row.get()),
            _ => None,
        })
        .expect("a snapshot")
}

/// Every row of the active buffer a completed installation carried, by stable identifier.
fn installed_rows(events: &[Event], buffer: ProjectedBuffer) -> Vec<(u64, String)> {
    let mut rows: Vec<(u64, String)> = events
        .iter()
        .filter_map(|event| match event {
            Event::Rows(page) if page.buffer == buffer => Some(page),
            _ => None,
        })
        .flat_map(|page| {
            page.rows.iter().map(|row| {
                let text: String = row.runs.iter().map(|run| run.text.as_str()).collect();
                (row.row.get(), text)
            })
        })
        .collect();
    rows.sort_by_key(|(id, _)| *id);
    rows.dedup_by_key(|(id, _)| *id);
    rows
}

/// A session that prints `lines` numbered lines and takes the alternate screen when it is typed to.
///
/// Waiting for a line rather than for a while is what lets a test put a window where it wants one
/// before the screen is taken away, however long the window takes to arrange.
fn alternate_after(lines: u32) -> String {
    format!(
        "stty -echo -echonl || exit 1; \
         i=0; while [ $i -lt {lines} ]; do printf 'line %d\r\n' $i; i=$((i+1)); done; \
         read -r _; printf '\x1b[?1049h'; read -r _"
    )
}

/// A session that has printed `lines` numbered lines and is then idle.
fn numbered(lines: u32) -> String {
    format!(
        "i=0; while [ $i -lt {lines} ]; do printf 'line %d\\r\\n' $i; i=$((i+1)); done; read -r _"
    )
}

/// KR-REQ-08.02: a terminal of the session's own size, on a qualified profile, that looks above the
/// live page is shown a viewport and says the window is why; back on the live screen it takes the
/// stream again and gives no reason.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_window_above_the_live_page_is_the_reason_a_terminal_is_projected() {
    let canonical = Dimensions::new(CANONICAL.0, CANONICAL.1);
    let host = host_with(&numbered(400), canonical, None, 1024 * 1024).await;
    produced(&host.runtime, b"line 399\r\r\n").await;
    let mut watcher = attach(&host, canonical, Some("xterm-256color")).await;
    let mut reader = LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    reported_as(
        &host,
        &mut reader,
        watcher.attachment_id,
        (Some(TerminalPresentationMode::Direct), None),
        "a terminal of the session's size on a settled stream takes it, with no reason to give",
    )
    .await;

    let answer = report_viewport(
        &host,
        &mut watcher,
        canonical,
        Some(kr_protocol::attachment::ViewportPosition::Above(
            kr_protocol::scalars::U64::new(100),
        )),
    )
    .await;
    assert_eq!(answer.presentation, TerminalPresentationMode::Viewport);
    assert_eq!(
        reported(&host, &mut reader, watcher.attachment_id).await,
        (
            Some(TerminalPresentationMode::Viewport),
            Some(PresentationReason::HistoryWindow)
        ),
        "looking above the live page is the reason, whatever its size and profile"
    );

    report_viewport(&host, &mut watcher, canonical, None).await;
    reported_as(
        &host,
        &mut reader,
        watcher.attachment_id,
        (Some(TerminalPresentationMode::Direct), None),
        "back on the live screen it takes the stream again",
    )
    .await;
}

/// KR-REQ-08.02: a terminal given a screen a restoration could not carry is shown a viewport, and
/// the session says that is why.
///
/// Four columns, and the application has printed exactly four characters, so the canonical grid
/// holds a pending wrap. No sequence sets one, so no restoration can put a terminal into that state,
/// and the terminal is painted the screen rather than handed the stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_screen_a_restoration_could_not_carry_is_the_reason_a_terminal_is_projected() {
    let narrow = Dimensions::new(4, 5);
    let host = host_with(
        "stty -echo -echonl || exit 1; printf 'abcd'; read -r _",
        narrow,
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"abcd").await;
    let attached = attach(&host, narrow, Some("xterm-256color")).await;
    let mut reader = LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    reported_as(
        &host,
        &mut reader,
        attached.attachment_id,
        (
            Some(TerminalPresentationMode::Viewport),
            Some(PresentationReason::RestorationIncomplete),
        ),
        "the screen it was given could not carry the pending wrap",
    )
    .await;
}

/// KR-REQ-08.79, KR-REQ-08.83: a window above the live page is installed with the pages that
/// cover it, inside the same bounds and the same subscriber's queue as any other screen.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_viewport_above_the_live_page_installs_the_pages_that_cover_it() {
    let host = host_with(
        &numbered(400),
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"line 399\r\r\n").await;

    let window = Dimensions::new(SMALLER.0, SMALLER.1);
    let mut watcher = attach(&host, window, Some("xterm-256color")).await;
    assert_eq!(
        watcher.presentation,
        Some(TerminalPresentationMode::Viewport),
        "a terminal of another size is projected"
    );
    let live = collect_until_installed(&mut watcher.client).await;
    let live_top = installed_top_row(&live);
    assert!(
        live_top > 200,
        "the session has scrolled well past its first screen: {live_top}"
    );

    // Back one hundred rows, named as a distance because this client has not been given a row
    // identifier above the page it is looking at.
    let answer = report_viewport(
        &host,
        &mut watcher,
        window,
        Some(kr_protocol::attachment::ViewportPosition::Above(
            kr_protocol::scalars::U64::new(100),
        )),
    )
    .await;
    let landed = match answer.position.0 {
        Some(kr_protocol::attachment::ViewportPosition::Row(row)) => row.get(),
        other => panic!("a window above the live page lands on a row: {other:?}"),
    };
    assert_eq!(
        landed,
        live_top - 100,
        "and it lands where it asked, a hundred rows above the live page"
    );

    // The pages that cover it arrive through the subscription this attachment already holds,
    // charged to its own queue, and the installation completes: a client holding part of a screen
    // holds none of it, so a last page proves the whole window crossed the queue.
    let history = collect_until_installed(&mut watcher.client).await;
    assert_eq!(
        installed_top_row(&history),
        landed,
        "the screen it is given is drawn for the window it asked for"
    );
    assert!(
        history.iter().any(|event| matches!(event, Event::Rows(page)
            if !page.more && page.buffer == ProjectedBuffer::Primary)),
        "the installation completes rather than leaving the client holding part of a screen"
    );
    for event in &history {
        if let Event::Rows(page) = event {
            assert!(
                page.rows.len() as u64 <= MAX_PROJECTION_PAGE_ROWS,
                "every page stays inside section 8's row bound: {}",
                page.rows.len()
            );
        }
    }

    let rows = installed_rows(&history, ProjectedBuffer::Primary);
    let shown: Vec<&(u64, String)> = rows
        .iter()
        .filter(|(id, _)| *id >= landed && *id < landed + SMALLER.1)
        .collect();
    assert_eq!(
        shown.len() as u64,
        SMALLER.1,
        "the window's own rows are all there: {rows:?}"
    );
    assert!(
        shown[0].1.starts_with("line "),
        "and they are the session's retained rows rather than blanks: {:?}",
        shown[0]
    );
    // Historical rows are what the window is: the first row it holds is a hundred rows older than
    // the live page's first row, and the numbering says so.
    let first_of_window: u32 = shown[0].1["line ".len()..]
        .trim()
        .parse()
        .expect("the line carries its own number");
    let first_of_live: Vec<&(u64, String)> =
        rows.iter().filter(|(id, _)| *id == landed + 100).collect();
    if let Some((_, text)) = first_of_live.first() {
        let live_number: u32 = text["line ".len()..]
            .trim()
            .parse()
            .expect("the line carries its own number");
        assert_eq!(
            live_number - first_of_window,
            100,
            "a hundred rows above is a hundred lines earlier"
        );
    }

    // And back to the live screen, which is what no position at all means.
    let back = report_viewport(&host, &mut watcher, window, None).await;
    assert!(
        back.position.0.is_none(),
        "a report with no position is the live screen: {:?}",
        back.position.0
    );
    let again = collect_until_installed(&mut watcher.client).await;
    assert!(
        installed_top_row(&again) >= live_top,
        "and the window follows the session again"
    );
}

/// KR-REQ-08.79, KR-REQ-08.83: a window naming a row the session gave up is shown the oldest page
/// there is, with the marker, rather than being refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_viewport_that_names_an_evicted_row_is_given_the_oldest_page_and_the_marker() {
    // Past the grid's own retention, so the oldest rows this session held are gone.
    let host = host_with(
        &numbered(4_500),
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"line 4499\r\r\n").await;

    let window = Dimensions::new(SMALLER.0, SMALLER.1);
    let mut watcher = attach(&host, window, Some("xterm-256color")).await;
    let live = collect_until_installed(&mut watcher.client).await;
    let oldest = live
        .iter()
        .rev()
        .find_map(|event| match event {
            Event::Snapshot(header) => Some((header.oldest_retained_row.get(), header.evicted)),
            _ => None,
        })
        .expect("a snapshot");
    assert!(
        oldest.0 > 0 && oldest.1,
        "this session has given up its oldest rows: {oldest:?}"
    );

    // Row zero is gone. The window is put where the rows begin instead.
    let answer = report_viewport(
        &host,
        &mut watcher,
        window,
        Some(kr_protocol::attachment::ViewportPosition::Row(
            kr_protocol::scalars::U64::new(0),
        )),
    )
    .await;
    let landed = match answer.position.0 {
        Some(kr_protocol::attachment::ViewportPosition::Row(row)) => row.get(),
        other => panic!("an evicted row is answered with the oldest one there is: {other:?}"),
    };
    assert_eq!(
        landed, oldest.0,
        "which is the oldest row the session still retains"
    );

    let history = collect_until_installed(&mut watcher.client).await;
    assert_eq!(
        installed_top_row(&history),
        landed,
        "and the screen it is given starts there"
    );
    for event in &history {
        match event {
            Event::Snapshot(header) => {
                assert_eq!(header.oldest_retained_row.get(), oldest.0);
                assert!(header.evicted, "the header states the eviction");
            }
            Event::Rows(page) if page.buffer == ProjectedBuffer::Primary => {
                assert_eq!(
                    page.oldest_retained_row.get(),
                    oldest.0,
                    "every page states the oldest row it could have carried"
                );
                assert!(page.evicted, "and that rows below it are gone");
                assert!(
                    page.rows.iter().all(|row| row.row.get() >= oldest.0),
                    "no page carries a row the session no longer holds"
                );
            }
            _ => {}
        }
    }
}

/// KR-ACC-002 and section 8 line 495: the link ranges and the exact cells of a history page are
/// the same after a reconnection, which is what activation and a copy selection each need.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console draws the screen itself, so the output the session retains is its rendering and not the sequences the application wrote"
)]
async fn a_hyperlink_and_a_selection_in_history_survive_a_reconnection() {
    let host = host_with(
        "printf '\\033]8;;https://example.invalid/deep\\033\\134the deep link\\033]8;;\\033\\134\\r\\n'; \
         i=0; while [ $i -lt 200 ]; do printf 'line %d\\r\\n' $i; i=$((i+1)); done; read -r _",
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"line 199\r\r\n").await;

    // Everything one page carries about its cells: the row, each run's column, its width and its
    // text, and the link over it. A copy selection reads exactly this.
    let cells_of = |events: &[Event]| -> Vec<(u64, u64, u64, String, Option<ProjectedHyperlink>)> {
        events
            .iter()
            .filter_map(|event| match event {
                Event::Rows(page) if page.buffer == ProjectedBuffer::Primary => Some(page),
                _ => None,
            })
            .flat_map(|page| {
                page.rows.iter().flat_map(|row| {
                    let id = row.row.get();
                    row.runs.iter().map(move |run| {
                        (
                            id,
                            run.column.get(),
                            run.cells.get(),
                            run.text.clone(),
                            run.hyperlink.0.clone(),
                        )
                    })
                })
            })
            .filter(|(_, _, _, text, _)| text.contains("deep link"))
            .collect()
    };

    let window = Dimensions::new(SMALLER.0, SMALLER.1);
    let mut first = attach(&host, window, Some("xterm-256color")).await;
    let live = collect_until_installed(&mut first.client).await;
    let live_top = installed_top_row(&live);
    assert!(
        live_top > 0,
        "the link has scrolled above the live page: {live_top}"
    );

    // The link is on the session's first row, so the window goes to the oldest rows there are.
    let answer = report_viewport(
        &host,
        &mut first,
        window,
        Some(kr_protocol::attachment::ViewportPosition::Row(
            kr_protocol::scalars::U64::new(0),
        )),
    )
    .await;
    let landed = match answer.position.0 {
        Some(kr_protocol::attachment::ViewportPosition::Row(row)) => row.get(),
        other => panic!("a window at the first row is above the live page: {other:?}"),
    };
    let before = collect_until_installed(&mut first.client).await;
    let cells = cells_of(&before);
    assert_eq!(
        cells.len(),
        1,
        "the link's own run is in the page that covers it: {cells:?}"
    );
    assert_eq!(
        cells[0].4,
        Some(link("https://example.invalid/deep", "")),
        "with its target, as inert metadata"
    );
    drop(first);

    // A new connection, a new attachment, and the same window: the reconnection.
    let mut second = attach(&host, window, Some("xterm-256color")).await;
    let _ = collect_until_installed(&mut second.client).await;
    let answer = report_viewport(
        &host,
        &mut second,
        window,
        Some(kr_protocol::attachment::ViewportPosition::Row(
            kr_protocol::scalars::U64::new(landed),
        )),
    )
    .await;
    assert!(
        matches!(
            answer.position.0,
            Some(kr_protocol::attachment::ViewportPosition::Row(row)) if row.get() == landed
        ),
        "the same window: {:?}",
        answer.position.0
    );
    let after = collect_until_installed(&mut second.client).await;
    assert_eq!(
        cells_of(&after),
        cells,
        "the same cells, in the same columns of the same row, under the same target"
    );
}

/// Section 8 line 459: passive scrollback does not seize the input lease.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scrolling_back_does_not_seize_the_input_lease() {
    let host = host_with(
        &numbered(300),
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"line 299\r\r\n").await;

    // One attachment that types, and one that watches. The watcher scrolls.
    let mut typist = attach_with_input(&host, Dimensions::new(CANONICAL.0, CANONICAL.1)).await;
    let lease: kr_protocol::input::InputAcquireResult = typist
        .client
        .mutate(
            Method::InputAcquire,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &kr_protocol::input::InputAcquireParams {
                session_id: host.session_id,
                attachment_id: typist.attachment_id,
                expected_epoch: Nullable::null(),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the lease is granted")
        .to_typed()
        .expect("decodes");
    let held = lease.lease;
    assert_eq!(
        held.holder.0,
        Some(typist.attachment_id),
        "the typist holds the lease"
    );

    let window = Dimensions::new(SMALLER.0, SMALLER.1);
    let mut watcher = attach(&host, window, Some("xterm-256color")).await;
    let _ = collect_until_installed(&mut watcher.client).await;
    for step in [40_u64, 80] {
        let _ = report_viewport(
            &host,
            &mut watcher,
            window,
            Some(kr_protocol::attachment::ViewportPosition::Above(
                kr_protocol::scalars::U64::new(step),
            )),
        )
        .await;
    }
    let _ = report_viewport(&host, &mut watcher, window, None).await;

    let after = host.runtime.session().lease();
    assert_eq!(
        after.holder.0,
        Some(typist.attachment_id),
        "scrolling took nothing: the lease is where it was"
    );
    assert_eq!(
        after.epoch, held.epoch,
        "and its epoch did not move, so nothing was taken over"
    );
}

/// Reports a window position and returns the answer, refusal and all.
async fn try_viewport(
    host: &Host,
    attached: &mut Attached,
    dimensions: Dimensions,
    position: Option<kr_protocol::attachment::ViewportPosition>,
) -> std::result::Result<
    kr_protocol::attachment::AttachmentViewportResult,
    kr_protocol::error::ProtocolError,
> {
    attached
        .client
        .mutate(
            Method::AttachmentViewport,
            ActionId::new(kr_ipc::new_uuid()),
            target(host),
            &kr_protocol::attachment::AttachmentViewportParams {
                attachment_id: attached.attachment_id,
                dimensions,
                position: Nullable(position),
                column: kr_protocol::scalars::U64::ZERO,
            },
        )
        .await
        .expect("the call reaches the worker")
        .map(|value| value.to_typed().expect("decodes"))
}

/// Section 10's live-screen exception: a narrowed attachment is not shown retained rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_attachment_shown_only_the_live_screen_cannot_look_above_it() {
    let host = host_with(
        &numbered(300),
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"line 299\r\r\n").await;

    let window = Dimensions::new(SMALLER.0, SMALLER.1);
    let mut watcher = attach(&host, window, Some("xterm-256color")).await;
    let _ = collect_until_installed(&mut watcher.client).await;
    // The same narrowing a forwarded caller is given: the screen that is showing, and no retained
    // content beyond it.
    host.runtime
        .session()
        .narrow_content(watcher.attachment_id, kr_worker::render::Scope::LiveScreen);

    let refusal = try_viewport(
        &host,
        &mut watcher,
        window,
        Some(kr_protocol::attachment::ViewportPosition::Above(
            kr_protocol::scalars::U64::new(40),
        )),
    )
    .await
    .expect_err("a narrowed attachment cannot place its window in the history");
    assert_eq!(
        refusal.code,
        kr_protocol::error::ErrorCode::UnsupportedCapability,
        "the refusal is about what this attachment may be shown: {refusal}"
    );
    assert!(
        refusal.message.contains("retained rows"),
        "and it says so: {refusal}"
    );

    // The live screen is still its own: a report with no position changes nothing and is answered.
    let answer = try_viewport(&host, &mut watcher, window, None)
        .await
        .expect("the live screen is what this attachment is shown");
    assert!(answer.position.0.is_none());
}

/// A window above the live page is not the live byte stream, whatever this terminal's size is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_terminal_reading_its_history_is_served_the_grid_rather_than_the_stream() {
    let host = host_with(
        &numbered(300),
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"line 299\r\r\n").await;

    // The session's own size and a qualified profile: this terminal takes the stream directly.
    let canonical = Dimensions::new(CANONICAL.0, CANONICAL.1);
    let mut direct = attach(&host, canonical, Some("xterm-256color")).await;
    assert_eq!(
        direct.presentation,
        Some(TerminalPresentationMode::Direct),
        "a terminal of the session's size takes the stream"
    );

    let answer = report_viewport(
        &host,
        &mut direct,
        canonical,
        Some(kr_protocol::attachment::ViewportPosition::Above(
            kr_protocol::scalars::U64::new(50),
        )),
    )
    .await;
    assert!(
        matches!(
            answer.position.0,
            Some(kr_protocol::attachment::ViewportPosition::Row(_))
        ),
        "the window is above the live page: {:?}",
        answer.position.0
    );
    assert_eq!(
        answer.presentation,
        TerminalPresentationMode::Viewport,
        "and a terminal reading its history is drawn the canonical grid, because the session's own \
         bytes cannot produce rows that have scrolled off it"
    );

    // And back: the live screen is the stream again.
    let back = report_viewport(&host, &mut direct, canonical, None).await;
    assert!(back.position.0.is_none());
    assert_eq!(
        back.presentation,
        TerminalPresentationMode::Direct,
        "a window on the live screen takes the stream once more"
    );
}

/// The cursor's row is a line of the live screen, and a window above it says where that begins.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_window_above_the_live_page_says_where_the_live_screen_begins() {
    let host = host_with(
        &numbered(300),
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"line 299\r\r\n").await;

    let window = Dimensions::new(SMALLER.0, SMALLER.1);
    let mut watcher = attach(&host, window, Some("xterm-256color")).await;
    let live = collect_until_installed(&mut watcher.client).await;
    let installed = live
        .iter()
        .rev()
        .find_map(|event| match event {
            Event::Snapshot(header) => Some(header.viewport),
            _ => None,
        })
        .expect("a snapshot");
    assert_eq!(
        installed.screen_top_row, installed.top_row,
        "a window on the live screen has one origin"
    );

    let answer = report_viewport(
        &host,
        &mut watcher,
        window,
        Some(kr_protocol::attachment::ViewportPosition::Above(
            kr_protocol::scalars::U64::new(60),
        )),
    )
    .await;
    let landed = match answer.position.0 {
        Some(kr_protocol::attachment::ViewportPosition::Row(row)) => row.get(),
        other => panic!("a window above the live page lands on a row: {other:?}"),
    };
    let history = collect_until_installed(&mut watcher.client).await;
    let parked = history
        .iter()
        .rev()
        .find_map(|event| match event {
            Event::Snapshot(header) => Some(header.viewport),
            _ => None,
        })
        .expect("a snapshot");
    assert_eq!(parked.top_row.get(), landed, "the window is where it asked");
    assert_eq!(
        parked.screen_top_row.get(),
        landed + 60,
        "and the live screen still begins where it did, sixty rows below"
    );
}

/// A window that needs a larger screen than the queue this attachment holds is refused, once.
///
/// A window above the live page carries the rows it shows and the live screen behind them, so it
/// can be a larger screen than the one a subscriber was admitted for. Being told the window moved
/// and then that the queue is full is two answers where there should be one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_window_too_large_for_this_queue_is_refused_rather_than_resynchronised() {
    let host = host_with(
        &numbered(400),
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"line 399\r\r\n").await;

    let window = Dimensions::new(SMALLER.0, SMALLER.1);
    let mut watcher = attach(&host, window, Some("xterm-256color")).await;
    let _ = collect_until_installed(&mut watcher.client).await;

    let mut session = host.runtime.session();
    // A queue of exactly the live screen, which is what this attachment is being shown.
    let live_minimum = session
        .minimum_projection_install(watcher.attachment_id)
        .expect("the smallest live screen");
    let _stream = session
        .subscribe_within(watcher.attachment_id, live_minimum)
        .expect("a queue of exactly the live screen is enough for the live screen");

    let above = Some(kr_protocol::attachment::ViewportPosition::Above(
        kr_protocol::scalars::U64::new(100),
    ));
    // The answer the dispatch asks for before it marks the effect. It is the same answer, asked
    // where a refusal is still a refusal: raised after the marker it would be an outcome nobody
    // can read, and the requests behind it would wait on a receipt that never resolves.
    let early = session
        .viewportable(watcher.attachment_id, window, above)
        .expect_err("a window this queue cannot carry is refused before anything is marked");
    assert_eq!(
        early.code(),
        kr_protocol::error::ErrorCode::InvalidArgument,
        "and it is the queue that refuses it: {early}"
    );
    assert!(early.to_string().contains("cannot carry this window"));
    // The narrowed case takes the same path, and is refused there too.
    session.narrow_content(watcher.attachment_id, kr_worker::render::Scope::LiveScreen);
    let narrowed = session
        .viewportable(watcher.attachment_id, window, above)
        .expect_err("a caller shown the live screen cannot look above it either");
    assert_eq!(
        narrowed.code(),
        kr_protocol::error::ErrorCode::UnsupportedCapability,
        "and that refusal is about what it may be shown: {narrowed}"
    );
    session.narrow_content(watcher.attachment_id, kr_worker::render::Scope::WholeScreen);

    let refusal = session
        .viewport(watcher.attachment_id, window, above, 0)
        .expect_err("a window this queue cannot carry is refused");
    assert_eq!(
        refusal.code(),
        kr_protocol::error::ErrorCode::InvalidArgument,
        "the refusal is definite: {refusal}"
    );
    assert!(
        refusal.to_string().contains("cannot carry this window"),
        "and it says what it is about: {refusal}"
    );
    // Nothing was recorded, so the attachment is still looking at the live screen.
    let landed = session
        .viewport(watcher.attachment_id, window, None, 0)
        .expect("the live screen is still where this window is");
    assert!(landed.position.is_none());
}

/// A full-screen application takes the screen, and every window comes back to the live screen.
///
/// The buffer it takes keeps no history and numbers its rows from its own beginning, so a window
/// above the shell's live page has nothing to be above any more. It is cleared where the session
/// sees the reset rather than where a client is published to, because a client that has fallen
/// behind is published nothing at all and would otherwise be restored to rows that are no longer
/// above anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_buffer_switch_brings_every_window_back_to_the_live_screen() {
    let host = host_with(
        &alternate_after(300),
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"line 299\r\r\n").await;
    let mut typist = typist(&host).await;

    let window = Dimensions::new(SMALLER.0, SMALLER.1);
    let mut watcher = attach(&host, window, Some("xterm-256color")).await;
    let _ = collect_until_installed(&mut watcher.client).await;
    let answer = report_viewport(
        &host,
        &mut watcher,
        window,
        Some(kr_protocol::attachment::ViewportPosition::Above(
            kr_protocol::scalars::U64::new(80),
        )),
    )
    .await;
    assert!(
        matches!(
            answer.position.0,
            Some(kr_protocol::attachment::ViewportPosition::Row(_))
        ),
        "the window is above the live page: {:?}",
        answer.position.0
    );

    // The application takes the screen while this client is reading its history. The projection
    // reset that carries the switch is what this test is waiting for.
    typist.release(&host).await;
    let switched = collect_until(
        &mut watcher.client,
        "the reset carrying the buffer switch",
        |seen| {
            seen.iter().any(|event| {
                matches!(event, Event::Reset(reset)
                    if reset.reason == ProjectionResetReason::BufferSwitch)
            })
        },
    )
    .await;
    assert!(
        switched.iter().any(|event| {
            matches!(event, Event::Reset(reset)
                if reset.reason == ProjectionResetReason::BufferSwitch)
        }),
        "the application took the screen: {switched:?}"
    );

    // The window came back with it, and nothing here asked for that: a report naming no position
    // would clear the window itself, so the session is asked where the window is instead.
    assert!(
        host.runtime
            .session()
            .history_window(watcher.attachment_id)
            .is_none(),
        "the window came back to the live screen with the screen that program took"
    );
}

/// And it comes back even for a client the session is publishing nothing to.
///
/// A subscriber that has fallen behind is told to resynchronise and is published nothing until it
/// asks again. A window cleared only where a client is published to would survive the switch for
/// exactly that client, and its next screen would put it back above rows that are no longer above
/// anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_buffer_switch_reaches_a_window_whose_client_is_behind() {
    let host = host_with(
        &alternate_after(300),
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"line 299\r\r\n").await;
    let mut typist = typist(&host).await;

    let window = Dimensions::new(SMALLER.0, SMALLER.1);
    let mut watcher = attach(&host, window, Some("xterm-256color")).await;
    let _ = collect_until_installed(&mut watcher.client).await;
    let answer = report_viewport(
        &host,
        &mut watcher,
        window,
        Some(kr_protocol::attachment::ViewportPosition::Above(
            kr_protocol::scalars::U64::new(80),
        )),
    )
    .await;
    assert!(
        matches!(
            answer.position.0,
            Some(kr_protocol::attachment::ViewportPosition::Row(_))
        ),
        "the window is above the live page: {:?}",
        answer.position.0
    );

    // Behind, which is what stops it being published to at all.
    {
        let mut session = host.runtime.session();
        session.require_resync(
            watcher.attachment_id,
            kr_protocol::recovery::ResyncReason::SendQueueFull,
        );
        assert!(session.is_resynchronising(watcher.attachment_id));
    }

    // And only then does the application take the screen, so the switch cannot have happened
    // before this client fell behind.
    typist.release(&host).await;
    let deadline = tokio::time::Instant::now() + LIVENESS_DEADLINE;
    while tokio::time::Instant::now() < deadline {
        if host
            .runtime
            .session()
            .history_window(watcher.attachment_id)
            .is_none()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(
        host.runtime
            .session()
            .history_window(watcher.attachment_id)
            .is_none(),
        "the window came back even though nothing was published to this client"
    );
}

/// A session that prints `lines` numbered lines and then one more line each time it is typed to.
///
/// The typed line is not echoed, so each keystroke scrolls the live screen by exactly the line the
/// application writes and nothing else.
fn more_on_each_line(lines: u32) -> String {
    format!(
        "stty -echo -echonl || exit 1; \
         i=0; while [ $i -lt {lines} ]; do printf 'line %d\\r\\n' $i; i=$((i+1)); done; \
         while read -r _; do printf 'more\\r\\n'; done"
    )
}

/// Reports a window's size, place and column, and returns where the host put it.
async fn report_window(
    host: &Host,
    attached: &mut Attached,
    dimensions: Dimensions,
    position: Option<kr_protocol::attachment::ViewportPosition>,
    column: u64,
) -> kr_protocol::attachment::AttachmentViewportResult {
    attached
        .client
        .mutate(
            Method::AttachmentViewport,
            ActionId::new(kr_ipc::new_uuid()),
            target(host),
            &kr_protocol::attachment::AttachmentViewportParams {
                attachment_id: attached.attachment_id,
                dimensions,
                position: Nullable(position),
                column: kr_protocol::scalars::U64::new(column),
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("a viewport report is not refused")
        .to_typed()
        .expect("decodes")
}

/// The row an answer says a window above the live screen landed on.
fn landed_row(answer: &kr_protocol::attachment::AttachmentViewportResult) -> u64 {
    match answer.position.0 {
        Some(kr_protocol::attachment::ViewportPosition::Row(row)) => row.get(),
        other => panic!("a window above the live screen lands on a row: {other:?}"),
    }
}

/// Every complete screen in a run of events: the reset and the header of each installation whose
/// last page arrived, in the order they completed.
fn complete_screens(events: &[Event]) -> Vec<(ProjectionReset, ProjectionSnapshot)> {
    let mut screens = Vec::new();
    let mut reset: Option<ProjectionReset> = None;
    let mut header: Option<ProjectionSnapshot> = None;
    for event in events {
        match event {
            Event::Reset(next) => {
                reset = Some(*next);
                header = None;
            }
            Event::Snapshot(next) => header = Some(next.as_ref().clone()),
            Event::Rows(page) if !page.more => {
                if let (Some(reset), Some(header)) = (reset, header.take()) {
                    screens.push((reset, header));
                }
            }
            _ => {}
        }
    }
    screens
}

/// The last complete screen in a run of events.
fn installed_screen(events: &[Event]) -> (ProjectionReset, ProjectionSnapshot) {
    complete_screens(events)
        .pop()
        .unwrap_or_else(|| panic!("a complete screen: {events:?}"))
}

/// Collects until a complete screen naming `revision` or a later one has arrived.
async fn collect_until_screen_of(client: &mut LocalClient, revision: u64) -> Vec<Event> {
    collect_until(
        client,
        &format!("a complete screen naming window revision {revision} or later"),
        |seen| {
            complete_screens(seen)
                .iter()
                .any(|(_, header)| header.window_revision.get() >= revision)
        },
    )
    .await
}

/// Everything already queued on a subscription, taken without waiting.
fn drain(stream: &mut kr_worker::output::OutputStream) -> Vec<kr_worker::output::OutputDelivery> {
    let mut taken = Vec::new();
    while let Some(delivery) = stream.try_recv() {
        stream.written(delivery.len());
        taken.push(delivery);
    }
    taken
}

/// The projection events and markers among what a subscription was queued, as a client decodes them.
fn events_of(deliveries: &[kr_worker::output::OutputDelivery]) -> Vec<Event> {
    deliveries
        .iter()
        .filter_map(|delivery| match delivery {
            kr_worker::output::OutputDelivery::Projection { event, .. } => {
                Some(match event.as_ref() {
                    kr_protocol::projection::ProjectionEvent::Reset(reset) => Event::Reset(*reset),
                    kr_protocol::projection::ProjectionEvent::Snapshot(header) => {
                        Event::Snapshot(header.clone())
                    }
                    kr_protocol::projection::ProjectionEvent::Rows(page) => {
                        Event::Rows(page.clone())
                    }
                    kr_protocol::projection::ProjectionEvent::Delta(delta) => {
                        Event::Delta(delta.clone())
                    }
                })
            }
            kr_worker::output::OutputDelivery::Resync(marker) => Some(Event::Resync(*marker)),
            _ => None,
        })
        .collect()
}

/// Two moves to the same place with a move elsewhere between them, on a session that is not
/// writing: each answer names its own screen, and each screen names the report it answers.
///
/// Nothing was written between the first and the third, so the session draws them as the same
/// screen: the same generation, cursor, reason and window. Only the window's revision tells a
/// client which of its reports each one answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_move_is_answered_with_the_revision_its_own_screen_names() {
    let host = host_with(
        &numbered(400),
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"line 399\r\r\n").await;
    let window = Dimensions::new(SMALLER.0, SMALLER.1);
    let mut watcher = attach(&host, window, Some("xterm-256color")).await;
    let (_, joined) = installed_screen(&collect_until_installed(&mut watcher.client).await);

    let first = report_viewport(
        &host,
        &mut watcher,
        window,
        Some(kr_protocol::attachment::ViewportPosition::Above(
            kr_protocol::scalars::U64::new(100),
        )),
    )
    .await;
    let place = landed_row(&first);
    let mut answers = vec![first];
    let mut screens = vec![installed_screen(
        &collect_until_installed(&mut watcher.client).await,
    )];
    for row in [place - 50, place] {
        answers.push(
            report_viewport(
                &host,
                &mut watcher,
                window,
                Some(kr_protocol::attachment::ViewportPosition::Row(
                    kr_protocol::scalars::U64::new(row),
                )),
            )
            .await,
        );
        screens.push(installed_screen(
            &collect_until_installed(&mut watcher.client).await,
        ));
    }

    let revisions: Vec<u64> = answers
        .iter()
        .map(|answer| answer.window_revision.get())
        .collect();
    assert!(
        revisions[0] > joined.window_revision.get(),
        "a move is a new window, past the one the attachment joined with ({}): {revisions:?}",
        joined.window_revision.get()
    );
    assert!(
        revisions.windows(2).all(|pair| pair[1] > pair[0]),
        "each move is answered with a revision of its own: {revisions:?}"
    );
    for (answer, (reset, header)) in answers.iter().zip(&screens) {
        assert_eq!(
            (reset.window_revision, header.window_revision),
            (answer.window_revision, answer.window_revision),
            "the screen drawn for a report names the revision its answer names"
        );
        assert_eq!(
            header.viewport.top_row.get(),
            landed_row(answer),
            "and it is drawn where the answer says the window landed"
        );
    }
    let (first_reset, first_header) = &screens[0];
    let (third_reset, third_header) = &screens[2];
    assert_eq!(
        (
            first_header.projection_generation,
            first_header.output_cursor,
            first_reset.reason,
            first_header.viewport,
        ),
        (
            third_header.projection_generation,
            third_header.output_cursor,
            third_reset.reason,
            third_header.viewport,
        ),
        "the first and third screens are the same screen of the same place"
    );
    assert_ne!(
        first_header.window_revision, third_header.window_revision,
        "and only the window's revision tells them apart"
    );
}

/// A repaint queued for a client before it moves its window is told apart from the move's screen.
///
/// The window reaches into the live page, so a line the application writes scrolls rows out from
/// under it and the session draws it again. That repaint is queued, unread, when the client moves
/// the window elsewhere; both are complete screens, and the answer to the move names only one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_repaint_queued_before_a_move_is_told_apart_from_the_moves_screen() {
    let host = host_with(
        &more_on_each_line(300),
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"line 299\r\r\n").await;
    let mut typist = typist(&host).await;
    let window = Dimensions::new(SMALLER.0, SMALLER.1);
    let mut watcher = attach(&host, window, Some("xterm-256color")).await;
    let _ = collect_until_installed(&mut watcher.client).await;

    let parked = report_viewport(
        &host,
        &mut watcher,
        window,
        Some(kr_protocol::attachment::ViewportPosition::Above(
            kr_protocol::scalars::U64::new(5),
        )),
    )
    .await;
    let (_, held) = installed_screen(&collect_until_installed(&mut watcher.client).await);
    assert_eq!(held.window_revision, parked.window_revision);

    // The application writes a line while this client is not reading. The repaint it causes is
    // queued for this client before the move below is even asked for.
    typist.release(&host).await;
    produced(&host.runtime, b"more\r\r\n").await;
    let moved = report_viewport(
        &host,
        &mut watcher,
        window,
        Some(kr_protocol::attachment::ViewportPosition::Above(
            kr_protocol::scalars::U64::new(60),
        )),
    )
    .await;
    assert!(
        moved.window_revision > parked.window_revision,
        "the move is a new window: {:?} after {:?}",
        moved.window_revision,
        parked.window_revision
    );

    let arrived = collect_until_screen_of(&mut watcher.client, moved.window_revision.get()).await;
    let screens = complete_screens(&arrived);
    let (repaint_reset, repaint) = screens
        .first()
        .unwrap_or_else(|| panic!("the repaint arrives first: {arrived:?}"));
    assert_eq!(
        repaint_reset.reason,
        ProjectionResetReason::Repaint,
        "the first screen is the repaint the application's line caused: {screens:?}"
    );
    assert_eq!(
        repaint.window_revision, parked.window_revision,
        "and it names the window it was drawn for, which is the one before the move"
    );
    let (_, moved_screen) = screens.last().expect("the move's screen");
    assert_eq!(moved_screen.window_revision, moved.window_revision);
    assert_eq!(moved_screen.viewport.top_row.get(), landed_row(&moved));
}

/// A new size is drawn on the next subscription, and that subscription's first screen names the
/// revision the report was answered with.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_size_change_is_answered_with_the_revision_the_next_subscriptions_screen_names() {
    let host = host_with(
        &numbered(100),
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"line 99\r\r\n").await;
    let window = Dimensions::new(SMALLER.0, SMALLER.1);
    let mut watcher = attach(&host, window, Some("xterm-256color")).await;
    let (_, joined) = installed_screen(&collect_until_installed(&mut watcher.client).await);

    let taller = Dimensions::new(SMALLER.0, SMALLER.1 + 2);
    let answer = report_viewport(&host, &mut watcher, taller, None).await;
    assert!(
        answer.window_revision > joined.window_revision,
        "a new size is a new window: {:?} after {:?}",
        answer.window_revision,
        joined.window_revision
    );

    let told = collect_until_resync(&mut watcher.client, "the marker for the new size").await;
    assert!(
        complete_screens(&told)
            .iter()
            .all(|(_, header)| header.window_revision < answer.window_revision),
        "nothing on the subscription that was told to resynchronise is drawn for the new size"
    );
    let marker = resync_of(&told);
    let _ = resubscribe(&host, &mut watcher, marker.cursor.get()).await;
    let (reset, header) = installed_screen(&collect_until_installed(&mut watcher.client).await);
    assert_eq!(
        (reset.window_revision, header.window_revision),
        (answer.window_revision, answer.window_revision),
        "the next subscription's first screen names the revision the report was answered with"
    );
    assert_eq!(
        header.viewport.rows.get(),
        SMALLER.1 + 2,
        "drawn at the new size"
    );
}

/// A buffer switch while a view resynchronises is named by the view's next screen.
///
/// The session brings the view's history window back to the live screen while it is publishing
/// nothing to that view. The next subscription's first screen opens with the reason every first
/// screen has, so the reason cannot say it; the revision says the host changed the window after the
/// last report this client made.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_buffer_switch_while_a_view_resynchronises_is_named_by_its_next_screen() {
    let host = host_with(
        &alternate_after(300),
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"line 299\r\r\n").await;
    let mut typist = typist(&host).await;
    let window = Dimensions::new(SMALLER.0, SMALLER.1);
    let mut watcher = attach(&host, window, Some("xterm-256color")).await;
    let _ = collect_until_installed(&mut watcher.client).await;
    let parked = report_viewport(
        &host,
        &mut watcher,
        window,
        Some(kr_protocol::attachment::ViewportPosition::Above(
            kr_protocol::scalars::U64::new(80),
        )),
    )
    .await;
    let _ = collect_until_installed(&mut watcher.client).await;

    {
        let mut session = host.runtime.session();
        session.require_resync(
            watcher.attachment_id,
            kr_protocol::recovery::ResyncReason::SendQueueFull,
        );
        assert!(session.is_resynchronising(watcher.attachment_id));
    }
    typist.release(&host).await;
    let deadline = tokio::time::Instant::now() + LIVENESS_DEADLINE;
    while host
        .runtime
        .session()
        .history_window(watcher.attachment_id)
        .is_some()
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the buffer switch brings the window back"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let told = collect_until_resync(&mut watcher.client, "the marker this view was sent").await;
    let marker = resync_of(&told);
    let _ = resubscribe(&host, &mut watcher, marker.cursor.get()).await;
    let (reset, header) = installed_screen(&collect_until_installed(&mut watcher.client).await);
    assert_eq!(
        reset.reason,
        ProjectionResetReason::Attached,
        "a first screen opens with the reason every first screen has"
    );
    assert!(
        header.window_revision > parked.window_revision,
        "and names a change of the window this client's last report did not make: {:?} after {:?}",
        header.window_revision,
        parked.window_revision
    );
    assert_eq!(reset.window_revision, header.window_revision);
    assert_eq!(
        header.viewport.top_row, header.viewport.screen_top_row,
        "the window is back on the live screen"
    );
    assert_eq!(header.active_buffer, ProjectedBuffer::Alternate);
}

/// A window narrower than the grid is drawn from the column it names, held to the grid at the right
/// edge and answered where it landed; a canonical resize holds it to the new grid again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_narrow_window_is_drawn_from_its_column_and_held_to_the_grid() {
    let host =
        host("printf 'a line wider than the window, to be drawn from a column\\r\\n'; read -r _")
            .await;
    produced(&host.runtime, b"to be drawn from a column\r\r\n").await;
    // The owner declares no profile, so it is projected and a resize draws it too; it is there to
    // move the session's size.
    let mut owner = attach_claiming(&host, Dimensions::new(CANONICAL.0, CANONICAL.1), None).await;
    let _ = collect_until_installed(&mut owner.client).await;
    let window = Dimensions::new(40, 10);
    let mut watcher = attach(&host, window, Some("xterm-256color")).await;
    let _ = collect_until_installed(&mut watcher.client).await;

    let at_thirty = report_window(&host, &mut watcher, window, None, 30).await;
    assert_eq!(
        at_thirty.column.get(),
        30,
        "the whole window fits from column 30"
    );
    let (_, header) = installed_screen(&collect_until_installed(&mut watcher.client).await);
    assert_eq!(
        header.viewport.left_column.get(),
        30,
        "and it is drawn from there"
    );
    assert_eq!(header.window_revision, at_thirty.window_revision);

    let past = report_window(&host, &mut watcher, window, None, 60).await;
    assert_eq!(
        past.column.get(),
        CANONICAL.0 - 40,
        "a column past the last the window fits from is answered with that last one"
    );
    let (_, header) = installed_screen(&collect_until_installed(&mut watcher.client).await);
    assert_eq!(header.viewport.left_column.get(), CANONICAL.0 - 40);
    assert_eq!(header.viewport.columns.get(), 40);

    let epoch = host.runtime.session().geometry().epoch;
    let narrower = Dimensions::new(60, CANONICAL.1);
    let _: kr_protocol::attachment::GeometryResult = owner
        .client
        .mutate(
            Method::TerminalResize,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &kr_protocol::attachment::TerminalResizeParams {
                attachment_id: owner.attachment_id,
                dimensions: narrower,
                expected_geometry_epoch: epoch,
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the owner resizes")
        .to_typed()
        .expect("decodes");
    let after = collect_until(
        &mut watcher.client,
        "the watcher's screen for the new geometry",
        |seen| {
            complete_screens(seen)
                .iter()
                .any(|(reset, _)| reset.reason == ProjectionResetReason::Geometry)
        },
    )
    .await;
    let (reset, header) = complete_screens(&after)
        .into_iter()
        .find(|(reset, _)| reset.reason == ProjectionResetReason::Geometry)
        .expect("the reinstall for the new geometry");
    assert_eq!(header.dimensions, narrower);
    assert_eq!(
        header.viewport.left_column.get(),
        60 - 40,
        "the window is drawn from the last column it fits from in the narrower grid"
    );
    assert_eq!(
        (reset.window_revision, header.window_revision),
        (past.window_revision, past.window_revision),
        "the window it keeps did not change, only where it can be drawn"
    );
}

/// The screen for a moved window is queued before the answer to the report exists.
///
/// This is why a client can hold the screen before it reads the answer: the host queues the one
/// and then produces the other, under the same lock, and they reach the client from two writers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_moved_windows_screen_is_queued_before_its_answer_is_produced() {
    let host = host_with(
        &numbered(300),
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"line 299\r\r\n").await;
    let window = Dimensions::new(SMALLER.0, SMALLER.1);
    let watcher = attach(&host, window, Some("xterm-256color")).await;

    let mut session = host.runtime.session();
    let mut stream = session
        .subscribe(watcher.attachment_id)
        .expect("a subscription");
    session
        .install_projection(watcher.attachment_id)
        .expect("the live screen is queued");
    let (_, joined) = installed_screen(&events_of(&drain(&mut stream)));

    let landed = session
        .viewport(
            watcher.attachment_id,
            window,
            Some(kr_protocol::attachment::ViewportPosition::Above(
                kr_protocol::scalars::U64::new(40),
            )),
            0,
        )
        .expect("the move is accepted");
    assert!(
        landed.window_revision > joined.window_revision.get(),
        "the move is a new window: {} after {}",
        landed.window_revision,
        joined.window_revision.get()
    );
    let (reset, header) = installed_screen(&events_of(&drain(&mut stream)));
    assert_eq!(
        (reset.window_revision.get(), header.window_revision.get()),
        (landed.window_revision, landed.window_revision),
        "the whole screen for the move is already queued when the answer is produced"
    );
}

/// A move whose screen fills a client's queue part way is drawn on the next subscription, whose
/// first screen names the move's revision or a later one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_moves_screen_that_fills_the_queue_part_way_is_drawn_on_the_next_subscription() {
    let host = host_with(
        &numbered(300),
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"line 299\r\r\n").await;
    let window = Dimensions::new(SMALLER.0, SMALLER.1);
    let watcher = attach(&host, window, Some("xterm-256color")).await;

    let mut session = host.runtime.session();
    // What the live screen costs this client's queue, measured.
    let mut probe = session
        .subscribe(watcher.attachment_id)
        .expect("a subscription");
    session
        .install_projection(watcher.attachment_id)
        .expect("the live screen is queued");
    let live_bytes = probe.queued_bytes();
    let (_, joined) = installed_screen(&events_of(&drain(&mut probe)));

    // A queue that holds the live screen and half as much again, which this client does not read.
    let mut stream = session
        .subscribe_within(watcher.attachment_id, live_bytes + live_bytes / 2)
        .expect("a smaller queue");
    session
        .install_projection(watcher.attachment_id)
        .expect("the live screen is queued");
    let landed = session
        .viewport(
            watcher.attachment_id,
            window,
            Some(kr_protocol::attachment::ViewportPosition::Above(
                kr_protocol::scalars::U64::new(40),
            )),
            0,
        )
        .expect("the move is accepted: its smallest screen fits this queue");
    let queued = events_of(&drain(&mut stream));
    assert!(
        queued.iter().any(|event| matches!(event, Event::Resync(_))),
        "the move's screen filled the queue part way and the client is told: {queued:?}"
    );
    assert!(
        complete_screens(&queued)
            .iter()
            .all(|(_, header)| header.window_revision.get() < landed.window_revision),
        "and no complete screen for the move reached it"
    );

    let mut again = session
        .subscribe(watcher.attachment_id)
        .expect("the next subscription");
    session
        .install_projection(watcher.attachment_id)
        .expect("its screen is queued");
    let (_, header) = installed_screen(&events_of(&drain(&mut again)));
    assert!(landed.window_revision > joined.window_revision.get());
    assert!(
        header.window_revision.get() >= landed.window_revision,
        "the next subscription's first screen names the move's revision or a later one"
    );
}

/// A move made while a client is resynchronising sends it nothing, and its next subscription's
/// first screen names the move.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_move_while_resynchronising_is_named_by_the_next_subscriptions_screen() {
    let host = host_with(
        &numbered(300),
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"line 299\r\r\n").await;
    let window = Dimensions::new(SMALLER.0, SMALLER.1);
    let watcher = attach(&host, window, Some("xterm-256color")).await;

    let mut session = host.runtime.session();
    let mut stream = session
        .subscribe(watcher.attachment_id)
        .expect("a subscription");
    session
        .install_projection(watcher.attachment_id)
        .expect("the live screen is queued");
    let (_, joined) = installed_screen(&events_of(&drain(&mut stream)));
    session.require_resync(
        watcher.attachment_id,
        kr_protocol::recovery::ResyncReason::SendQueueFull,
    );
    let landed = session
        .viewport(
            watcher.attachment_id,
            window,
            Some(kr_protocol::attachment::ViewportPosition::Above(
                kr_protocol::scalars::U64::new(40),
            )),
            0,
        )
        .expect("the move is accepted");
    let after = events_of(&drain(&mut stream));
    assert!(
        matches!(after.as_slice(), [Event::Resync(_)]),
        "the marker, and nothing after it: {after:?}"
    );

    let mut again = session
        .subscribe(watcher.attachment_id)
        .expect("the next subscription");
    session
        .install_projection(watcher.attachment_id)
        .expect("its screen is queued");
    let (_, header) = installed_screen(&events_of(&drain(&mut again)));
    assert!(
        landed.window_revision > joined.window_revision.get(),
        "the move is a new window"
    );
    assert_eq!(header.window_revision.get(), landed.window_revision);
    assert_eq!(
        header.viewport.top_row.get(),
        match landed.position {
            Some(kr_protocol::attachment::ViewportPosition::Row(row)) => row.get(),
            other => panic!("a window above the live screen lands on a row: {other:?}"),
        }
    );
}

/// A view of the session's own size moved into its history while it resynchronises, and brought
/// back by a buffer switch, is served the stream on its next subscription, and the host's change
/// is named.
///
/// Its report was answered while it was projected, and no projected screen will ever come for it:
/// the next subscription begins with the stream's own restoration, at the live screen's origin,
/// which is the only place the host serves the stream to.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_view_brought_back_while_resynchronising_is_served_the_stream_next() {
    let host = host_with(
        &alternate_after(300),
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"line 299\r\r\n").await;
    let mut typist = typist(&host).await;
    let canonical = Dimensions::new(CANONICAL.0, CANONICAL.1);
    let mut watcher = attach(&host, canonical, Some("xterm-256color")).await;
    assert_eq!(watcher.presentation, Some(TerminalPresentationMode::Direct));

    let parked = report_viewport(
        &host,
        &mut watcher,
        canonical,
        Some(kr_protocol::attachment::ViewportPosition::Above(
            kr_protocol::scalars::U64::new(80),
        )),
    )
    .await;
    assert_eq!(
        parked.presentation,
        TerminalPresentationMode::Viewport,
        "a window above the live page is projected"
    );
    assert!(
        host.runtime
            .session()
            .is_resynchronising(watcher.attachment_id)
    );

    typist.release(&host).await;
    let deadline = tokio::time::Instant::now() + LIVENESS_DEADLINE;
    while host
        .runtime
        .session()
        .history_window(watcher.attachment_id)
        .is_some()
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the buffer switch brings the window back"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let told = collect_until_resync(&mut watcher.client, "the marker for the presentation").await;
    let marker = resync_of(&told);
    let _ = resubscribe(&host, &mut watcher, marker.cursor.get()).await;
    let started = tokio::time::Instant::now();
    let first = loop {
        let remaining =
            (started + LIVENESS_DEADLINE).saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, watcher.client.recv()).await {
            Ok(Ok(ControlFrame::Notification(notification)))
                if notification.event_type.as_str() != "session.gap" =>
            {
                break notification;
            }
            Ok(Ok(_)) => {}
            Ok(Err(error)) => panic!("the connection ended: {error}"),
            Err(_) => panic!("waited {LIVENESS_DEADLINE:?} for the next subscription"),
        }
    };
    assert_eq!(
        first.event_type.as_str(),
        "session.output",
        "the next subscription begins with the stream's restoration, not a projected screen"
    );

    // The restoration of a screen a full-screen application took cannot carry the other buffer's
    // saved cursor, so the host may project this view again straight away; either way the window
    // it keeps is the live screen, and the host's own change of it is named.
    let again = report_viewport(&host, &mut watcher, canonical, None).await;
    assert!(again.position.0.is_none(), "{:?}", again.position.0);
    assert!(
        again.window_revision > parked.window_revision,
        "the host's own change of the window is named: {:?} after {:?}",
        again.window_revision,
        parked.window_revision
    );
}

/// An owner's resize changes the size of the window it is served, and the screen that draws the
/// new size names a new revision.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owners_resize_is_named_by_the_screen_that_draws_it() {
    let host = host("printf 'before the resize\\r\\n'; read -r _").await;
    produced(&host.runtime, b"before the resize\r\r\n").await;
    let mut owner = attach_claiming(&host, Dimensions::new(CANONICAL.0, CANONICAL.1), None).await;
    let (_, joined) = installed_screen(&collect_until_installed(&mut owner.client).await);
    let epoch = host.runtime.session().geometry().epoch;
    let _: kr_protocol::attachment::GeometryResult = owner
        .client
        .mutate(
            Method::TerminalResize,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &kr_protocol::attachment::TerminalResizeParams {
                attachment_id: owner.attachment_id,
                dimensions: Dimensions::new(CANONICAL.0 + 10, CANONICAL.1 + 4),
                expected_geometry_epoch: epoch,
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the resize succeeds")
        .to_typed()
        .expect("decodes");
    let (_, header) = installed_screen(&collect_until_installed(&mut owner.client).await);
    assert_eq!(
        header.dimensions,
        Dimensions::new(CANONICAL.0 + 10, CANONICAL.1 + 4)
    );
    assert!(
        header.window_revision > joined.window_revision,
        "the owner's window has a new size, and its screen says so: {:?} after {:?}",
        header.window_revision,
        joined.window_revision
    );
}

/// A window below the live screen's first line is held to the last line it fits from, and it goes
/// on showing the same lines of the live screen as the session writes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_window_below_the_first_line_follows_the_live_screen() {
    let host = host_with(
        &more_on_each_line(100),
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"line 99\r\r\n").await;
    let mut typist = typist(&host).await;
    let window = Dimensions::new(SMALLER.0, SMALLER.1);
    let mut watcher = attach(&host, window, Some("xterm-256color")).await;
    let _ = collect_until_installed(&mut watcher.client).await;

    let last = CANONICAL.1 - SMALLER.1;
    let past = report_viewport(
        &host,
        &mut watcher,
        window,
        Some(kr_protocol::attachment::ViewportPosition::Line(
            kr_protocol::scalars::U64::new(last + 6),
        )),
    )
    .await;
    assert_eq!(
        past.position.0,
        Some(kr_protocol::attachment::ViewportPosition::Line(
            kr_protocol::scalars::U64::new(last)
        )),
        "a line past the last the window fits from is answered with that last one"
    );
    let (_, header) = installed_screen(&collect_until_installed(&mut watcher.client).await);
    assert_eq!(header.window_revision, past.window_revision);
    assert_eq!(
        header.viewport.top_row.get(),
        header.viewport.screen_top_row.get() + last,
        "the window is drawn from that line of the live screen"
    );

    // The application writes a line, which scrolls the live screen. The window is still on the
    // same line of it.
    typist.release(&host).await;
    produced(&host.runtime, b"more\r\r\n").await;
    let moved = collect_until(&mut watcher.client, "the update for the line", |seen| {
        seen.iter().any(|event| match event {
            Event::Delta(delta) => {
                delta.viewport.screen_top_row.get() > header.viewport.screen_top_row.get()
            }
            _ => false,
        })
    })
    .await;
    let viewport = moved
        .iter()
        .rev()
        .find_map(|event| match event {
            Event::Delta(delta) => Some(delta.viewport),
            _ => None,
        })
        .expect("an update");
    assert_eq!(
        viewport.top_row.get(),
        viewport.screen_top_row.get() + last,
        "the window follows the live screen, still from the same line of it"
    );

    // A line that is the first line is the live screen, which no position at all says.
    let first = report_viewport(
        &host,
        &mut watcher,
        window,
        Some(kr_protocol::attachment::ViewportPosition::Line(
            kr_protocol::scalars::U64::ZERO,
        )),
    )
    .await;
    assert!(first.position.0.is_none(), "{:?}", first.position.0);
}

/// A window below the first line keeps its line across a buffer switch, is drawn from the last
/// line it fits from after the grid shrinks, and may be named by a caller shown the live screen
/// alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_window_below_the_first_line_keeps_its_line_and_is_the_live_screens_own() {
    let host = host_with(
        &alternate_after(100),
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"line 99\r\r\n").await;
    let mut typist = typist(&host).await;
    let mut owner = attach_claiming(&host, Dimensions::new(CANONICAL.0, CANONICAL.1), None).await;
    let _ = collect_until_installed(&mut owner.client).await;
    let window = Dimensions::new(SMALLER.0, SMALLER.1);
    let mut watcher = attach(&host, window, Some("xterm-256color")).await;
    let _ = collect_until_installed(&mut watcher.client).await;
    host.runtime
        .session()
        .narrow_content(watcher.attachment_id, kr_worker::render::Scope::LiveScreen);

    // A line of the live screen is the live screen's own, so a caller shown it alone may name one.
    let placed = report_viewport(
        &host,
        &mut watcher,
        window,
        Some(kr_protocol::attachment::ViewportPosition::Line(
            kr_protocol::scalars::U64::new(12),
        )),
    )
    .await;
    assert_eq!(
        placed.position.0,
        Some(kr_protocol::attachment::ViewportPosition::Line(
            kr_protocol::scalars::U64::new(12)
        ))
    );
    let _ = collect_until_installed(&mut watcher.client).await;
    let refusal = try_viewport(
        &host,
        &mut watcher,
        window,
        Some(kr_protocol::attachment::ViewportPosition::Above(
            kr_protocol::scalars::U64::new(3),
        )),
    )
    .await
    .expect_err("but not a place above it");
    assert_eq!(
        refusal.code,
        kr_protocol::error::ErrorCode::UnsupportedCapability
    );

    // The application takes the alternate screen. The window keeps its line and its revision.
    typist.release(&host).await;
    let switched = collect_until(&mut watcher.client, "the screen after the switch", |seen| {
        complete_screens(seen)
            .iter()
            .any(|(reset, _)| reset.reason == ProjectionResetReason::BufferSwitch)
    })
    .await;
    let (_, header) = complete_screens(&switched)
        .into_iter()
        .find(|(reset, _)| reset.reason == ProjectionResetReason::BufferSwitch)
        .expect("the screen after the switch");
    assert_eq!(header.active_buffer, ProjectedBuffer::Alternate);
    assert_eq!(
        header.viewport.top_row.get(),
        header.viewport.screen_top_row.get() + 12,
        "the window is on the same line of the screen that program took"
    );
    assert_eq!(header.window_revision, placed.window_revision);

    // The grid shrinks under it: the window keeps the line, and is drawn from the last one it fits
    // from in the shorter grid.
    let epoch = host.runtime.session().geometry().epoch;
    let shorter = Dimensions::new(CANONICAL.0, 18);
    let _: kr_protocol::attachment::GeometryResult = owner
        .client
        .mutate(
            Method::TerminalResize,
            ActionId::new(kr_ipc::new_uuid()),
            target(&host),
            &kr_protocol::attachment::TerminalResizeParams {
                attachment_id: owner.attachment_id,
                dimensions: shorter,
                expected_geometry_epoch: epoch,
            },
        )
        .await
        .expect("the call reaches the worker")
        .expect("the owner resizes")
        .to_typed()
        .expect("decodes");
    let resized = collect_until(
        &mut watcher.client,
        "the screen for the new geometry",
        |seen| {
            complete_screens(seen)
                .iter()
                .any(|(reset, _)| reset.reason == ProjectionResetReason::Geometry)
        },
    )
    .await;
    let (_, header) = complete_screens(&resized)
        .into_iter()
        .find(|(reset, _)| reset.reason == ProjectionResetReason::Geometry)
        .expect("the screen for the new geometry");
    assert_eq!(
        header.viewport.top_row.get(),
        header.viewport.screen_top_row.get() + (18 - SMALLER.1),
        "drawn from the last line a ten-row window fits from in eighteen rows"
    );
    assert_eq!(header.window_revision, placed.window_revision);
}

/// A report that changes nothing sends no screen, and its answer names the revision of the screen
/// the client already holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_report_that_changes_nothing_names_the_revision_already_held() {
    let host = host_with(
        &more_on_each_line(200),
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"line 199\r\r\n").await;
    let mut typist = typist(&host).await;
    let window = Dimensions::new(SMALLER.0, SMALLER.1);
    let mut watcher = attach(&host, window, Some("xterm-256color")).await;
    let _ = collect_until_installed(&mut watcher.client).await;
    let parked = report_viewport(
        &host,
        &mut watcher,
        window,
        Some(kr_protocol::attachment::ViewportPosition::Above(
            kr_protocol::scalars::U64::new(40),
        )),
    )
    .await;
    let (_, held) = installed_screen(&collect_until_installed(&mut watcher.client).await);

    let again = report_viewport(
        &host,
        &mut watcher,
        window,
        Some(kr_protocol::attachment::ViewportPosition::Row(
            kr_protocol::scalars::U64::new(landed_row(&parked)),
        )),
    )
    .await;
    assert_eq!(again.window_revision, held.window_revision);
    assert_eq!(again.position.0, parked.position.0);

    // Nothing was queued for it: the next thing this client is sent is the update for a line.
    typist.release(&host).await;
    produced(&host.runtime, b"more\r\r\n").await;
    let next = collect_until(&mut watcher.client, "the update for the line", |seen| {
        !seen.is_empty()
    })
    .await;
    assert!(
        matches!(next.first(), Some(Event::Delta(_))),
        "no screen was sent for a report that changed nothing: {next:?}"
    );
}

/// A refused report changes neither the window nor its revision.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_report_changes_neither_the_window_nor_its_revision() {
    let host = host_with(
        &numbered(200),
        Dimensions::new(CANONICAL.0, CANONICAL.1),
        None,
        1024 * 1024,
    )
    .await;
    produced(&host.runtime, b"line 199\r\r\n").await;
    let window = Dimensions::new(SMALLER.0, SMALLER.1);
    let mut watcher = attach(&host, window, Some("xterm-256color")).await;
    let _ = collect_until_installed(&mut watcher.client).await;
    let parked = report_viewport(
        &host,
        &mut watcher,
        window,
        Some(kr_protocol::attachment::ViewportPosition::Above(
            kr_protocol::scalars::U64::new(40),
        )),
    )
    .await;
    let _ = collect_until_installed(&mut watcher.client).await;

    let refused = try_viewport(
        &host,
        &mut watcher,
        Dimensions::new(0, 0),
        Some(kr_protocol::attachment::ViewportPosition::Above(
            kr_protocol::scalars::U64::new(80),
        )),
    )
    .await;
    assert!(
        refused.is_err(),
        "a window of no size is refused: {refused:?}"
    );

    let again = report_viewport(
        &host,
        &mut watcher,
        window,
        Some(kr_protocol::attachment::ViewportPosition::Row(
            kr_protocol::scalars::U64::new(landed_row(&parked)),
        )),
    )
    .await;
    assert_eq!(
        (again.window_revision, again.position.0),
        (parked.window_revision, parked.position.0),
        "the window and its revision are where the last accepted report left them"
    );
}
