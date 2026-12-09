//! The single input lease, its epoch, and the paste framing that hangs off it.
//!
//! Every test here names the requirement row it closes. What they have in common is that none of
//! them can be answered by a unit test: whether a keystroke reached an application, whether a
//! paste was closed before somebody else typed, and whether an approval prompt executed once are
//! questions about a real pseudo-terminal with a real program reading it.
//!
//! The root programs put the terminal into raw mode with the echo off first. That is what makes
//! the session's output the bytes the *application* received rather than the bytes the line
//! discipline repeated back as they arrived, which is the only way to tell the two apart.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kr_ipc::client::{BoundLink, Client, Codec, LocalClient};
use kr_ipc::endpoint::Listener;
use kr_ipc::verify::{ControllerIdentity, WorkerIdentity};
use kr_protocol::actor::ActorIngress;
use kr_protocol::attachment::{AttachMode, AttachmentCapability, SessionAttachParams};
use kr_protocol::envelope::{ActionTarget, ControlFrame};
use kr_protocol::error::ErrorCode;
use kr_protocol::hello::PROTOCOL_VERSION;
use kr_protocol::identity::{DesktopBinding, WorkerProfile};
use kr_protocol::ids::{
    ActionId, AttachmentId, BuildId, ConnectionId, ControllerGeneration, SessionEpoch, SessionId,
};
use kr_protocol::input::{InputAcquireParams, InputContent, InputWriteParams, InputWriteResult};
use kr_protocol::local::{LocalClientKind, ScreenBasis};
use kr_protocol::method::{Method, MethodVersion};
use kr_protocol::recovery::{EventStream, EventsSubscribeParams};
use kr_protocol::scalars::{Bytes, CanonicalSet, Nullable};
use kr_protocol::session::{ClosureReason, Dimensions, DisplayNumber, ShellMode};
use kr_worker::daemon_link::scripted_paste::{Script, Seen, scripted_with};
use kr_worker::runtime::SessionRuntime;
use kr_worker::service::{ServiceBinding, WorkerService};
use kr_worker::session::{Session, SessionConfig};

mod common;

/// The bracketed-paste start delimiter.
const PASTE_START: &[u8] = b"\x1b[200~";

/// The bracketed-paste end delimiter.
const PASTE_END: &[u8] = b"\x1b[201~";

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

fn configuration(host: &kr_ipc::testing::TempHost, script: &str) -> SessionConfig {
    let session_id = SessionId::new(kr_ipc::new_uuid());
    SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id: host.environment_id(),
        display_number: DisplayNumber::new(1),
        shell: kr_worker::testing::posix_script(script),
        shell_mode: ShellMode::NativeCompat,
        worker_profile: WorkerProfile::HeadlessUser,
        desktop: DesktopBinding::none(),
        dimensions: Dimensions::new(80, 24),
        journal_path: Some(host.environment().journal_database(session_id)),
        spool_directory: Some(host.environment().session_spool(session_id)),
        worker_endpoint: None,
        send_queue_bytes: 8 * 1024 * 1024,
        resident_bytes: 1024 * 1024,
        time: kr_worker::action::time::TimeSources::system(),
        launch_profile: kr_protocol::session::LaunchProfile::default(),
    }
}

/// A terminal attachment that declares `profile` and asks to observe and to type.
fn terminal(session_id: SessionId, profile: Option<&str>) -> SessionAttachParams {
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    requested.insert(AttachmentCapability::Input);
    SessionAttachParams {
        session_id,
        mode: AttachMode::Terminal,
        claim_geometry: false,
        dimensions: Nullable::some(Dimensions::new(80, 24)),
        terminal_profile_id: Nullable(profile.map(str::to_owned)),
        requested,
    }
}

/// A semantic attachment, which builds its keys through the shared typed encoder.
fn semantic(session_id: SessionId) -> SessionAttachParams {
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveSemantic);
    requested.insert(AttachmentCapability::Input);
    SessionAttachParams {
        session_id,
        mode: AttachMode::Semantic,
        claim_geometry: false,
        dimensions: Nullable::null(),
        terminal_profile_id: Nullable::null(),
        requested,
    }
}

/// Attaches `params` to `session` and returns the identifier it was given.
fn attach(session: &mut Session, params: &SessionAttachParams) -> AttachmentId {
    let id = AttachmentId::new(kr_ipc::new_uuid());
    session
        .attach(params, params.requested.clone(), id)
        .expect("attaches");
    id
}

fn connection() -> ConnectionId {
    ConnectionId::new(kr_ipc::new_uuid())
}

/// Reads everything the session has retained.
fn retained(session: &Session) -> Vec<u8> {
    let mut seen = Vec::new();
    let mut cursor = 0_u64;
    loop {
        let page = session
            .history_page(cursor, 1024 * 1024)
            .expect("reads the retained output");
        if page.bytes.as_slice().is_empty() {
            break;
        }
        seen.extend_from_slice(page.bytes.as_slice());
        cursor = page.next_cursor.get();
    }
    seen
}

/// How long a wait for something to appear is given.
///
/// A liveness wait is not a measurement: it is there to fail when something never happens. The five
/// and ten second windows these waits had were inside the range the slowest reference hosts reach
/// when several suites share them, which turned each of them into a coin toss; two minutes is
/// outside it. The poll intervals are unchanged, so a wait that succeeds costs what it always did.
/// What is deliberately *not* raised is a window that asserts something never arrives, or one that
/// samples what arrives inside it: those are not waiting for anything.
const LIVENESS_DEADLINE: Duration = Duration::from_secs(120);

/// Keep Tokio and the host directory alive through the Unix session's drain.
/// On Windows the job ends the shell when the session drops.
async fn close_session(runtime: &Arc<SessionRuntime>) {
    if cfg!(unix) {
        let (_, gate) = runtime.close(ClosureReason::CloseRequested);
        gate.release();
        wait_for_unix_closure(runtime).await;
    }
}

async fn wait_for_unix_closure(runtime: &SessionRuntime) {
    if cfg!(unix) {
        tokio::time::timeout(LIVENESS_DEADLINE, runtime.wait_closed())
            .await
            .expect("the session closes before its runtime stops");
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn session_cleanup_waits_for_the_drain_and_the_closure_record() {
    let (_host, runtime, ..) = echoing_session().await;
    let mut drained = runtime.watch_drain_end();
    close_session(&runtime).await;

    // On this executor a newly spawned close cannot run until the caller yields.
    drained.try_recv().expect("cleanup waited for the drain");
    let session = runtime.session();
    let record = session.closure().expect("cleanup waited for the record");
    assert_eq!(record.reason, ClosureReason::CloseRequested);
}

/// Waits for `marker` to appear in the session's retained output.
///
/// A marker that never appears is a failure here rather than partial output a caller has to make
/// sense of, and the failure says how long it waited and what for. A shell that ends before it
/// writes the marker fails the wait at once, with what it wrote.
async fn retained_within(runtime: &SessionRuntime, marker: &[u8], within: Duration) -> Vec<u8> {
    common::retained_carrying(runtime, marker, 1, within).await
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn count(haystack: &[u8], needle: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .filter(|window| *window == needle)
        .count()
}

/// Feeds the canonical grid the sequence an application writes to negotiate `encoding`.
///
/// Going through `ingest_output` rather than setting a flag is the point: the canonical parser is
/// the only thing that knows what an application negotiated, and the re-evaluation has to run off
/// what it decided.
fn negotiates(session: &mut Session, bytes: &[u8]) {
    session
        .ingest_output(bytes)
        .expect("the session accepts output");
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-08.60: `input.acquire` checks the encoder or returns INPUT_INCOMPATIBLE.
// ---------------------------------------------------------------------------------------------

/// KR-REQ-08.60, KR-REQ-23.36.
#[tokio::test(flavor = "multi_thread")]
async fn the_keys_go_only_to_a_controller_that_produces_the_negotiated_protocol() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "sleep 120");
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");

    let xterm = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    let kitty = attach(&mut session, &terminal(session_id, Some("xterm-kitty")));
    let unasked = attach(&mut session, &terminal(session_id, None));
    let typed = attach(&mut session, &semantic(session_id));

    // Nothing negotiated: the ordinary encoding, which every declared terminal sends.
    session
        .acquire_input(xterm, connection(), None)
        .expect("a declared terminal types the ordinary encoding");
    let refused = session
        .acquire_input(unasked, connection(), None)
        .expect_err("a terminal nobody asked about establishes nothing in either direction");
    assert_eq!(
        refused.to_protocol_error().code,
        ErrorCode::InputIncompatible
    );

    // The application asks for all keys as escape codes, which is the Kitty protocol.
    negotiates(&mut session, b"\x1b[=8;1u");
    let refused = session
        .acquire_input(xterm, connection(), None)
        .expect_err("xterm implements modifyOtherKeys and not this");
    let error = refused.to_protocol_error();
    assert_eq!(error.code, ErrorCode::InputIncompatible);
    assert!(
        error.message.contains("Kitty"),
        "the refusal names what the application reads: {}",
        error.message
    );
    assert!(
        session.subscribe(xterm).is_ok(),
        "and it keeps everything else it had"
    );
    session
        .acquire_input(kitty, connection(), None)
        .expect("a terminal that implements the protocol takes the keys");
    session
        .acquire_input(typed, connection(), None)
        .expect("and so does a controller that builds its keys from the logical key");

    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    close_session(&runtime).await;
}

/// KR-REQ-08.60: `modifyOtherKeys` is a level, so the comparison is against the level in force.
#[tokio::test(flavor = "multi_thread")]
async fn a_modifier_encoding_is_compared_at_the_level_the_application_asked_for() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "sleep 120");
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");

    // GNU screen implements neither enhanced protocol; xterm implements modifyOtherKeys.
    let screen = attach(&mut session, &terminal(session_id, Some("screen-256color")));
    let xterm = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    session
        .acquire_input(screen, connection(), None)
        .expect("the ordinary encoding is within reach of every declared terminal");

    negotiates(&mut session, b"\x1b[>4;2m");
    let refused = session
        .acquire_input(screen, connection(), None)
        .expect_err("screen does not implement modifyOtherKeys");
    assert_eq!(
        refused.to_protocol_error().code,
        ErrorCode::InputIncompatible
    );
    session
        .acquire_input(xterm, connection(), None)
        .expect("xterm does, at this level");

    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    close_session(&runtime).await;
}

/// KR-REQ-08.60: a Windows console, which declares a profile of its own, takes the keys while the
/// application reads the ordinary encoding and is refused them under either enhanced protocol,
/// because the host spells the console's key records in the ordinary encoding and in no other.
#[tokio::test(flavor = "multi_thread")]
async fn a_windows_console_takes_the_keys_under_the_ordinary_encoding_and_under_no_other() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "sleep 120");
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");

    let console = attach(
        &mut session,
        &terminal(session_id, Some(kr_term::win32::CONSOLE_PROFILE)),
    );
    session
        .acquire_input(console, connection(), None)
        .expect("the ordinary encoding is within reach of a console's key records");

    for (name, negotiation, ordinary) in [
        ("modifyOtherKeys", &b"\x1b[>4;1m"[..], &b"\x1b[>4;0m"[..]),
        ("the Kitty protocol", b"\x1b[=1;1u", b"\x1b[=0;1u"),
    ] {
        negotiates(&mut session, negotiation);
        let refused = session
            .acquire_input(console, connection(), None)
            .expect_err(name);
        assert_eq!(
            refused.to_protocol_error().code,
            ErrorCode::InputIncompatible,
            "{name} cannot be spelled from key records"
        );
        // The application leaves it, and the console takes the keys again.
        negotiates(&mut session, ordinary);
        session
            .acquire_input(console, connection(), None)
            .unwrap_or_else(|error| panic!("{name}, once the application has left it: {error:?}"));
    }

    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    close_session(&runtime).await;
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-08.61: a mid-session mode change re-evaluates every controller, both directions.
// ---------------------------------------------------------------------------------------------

/// KR-REQ-08.61: legacy to enhanced takes the keys from a holder that cannot send the new protocol.
#[tokio::test(flavor = "multi_thread")]
async fn turning_an_enhanced_protocol_on_takes_the_keys_from_a_terminal_that_cannot_send_it() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "sleep 120");
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");

    let xterm = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    let acquired = session
        .acquire_input(xterm, connection(), None)
        .expect("takes the keys under the ordinary encoding");
    let epoch = acquired.lease.epoch.get();
    assert_eq!(acquired.lease.holder.as_ref(), Some(&xterm));

    // The application turns the Kitty protocol on mid-session. Nothing asked the host to
    // re-evaluate; parsing the output is what tells it.
    negotiates(&mut session, b"\x1b[=8;1u");

    let lease = session.lease();
    assert!(
        !lease.holder.is_present(),
        "the keys were taken from a holder that can no longer produce what the application reads"
    );
    assert!(
        lease.epoch.get() > epoch,
        "and the release advanced the epoch: {} then {}",
        epoch,
        lease.epoch.get()
    );
    // The previous holder learns on its next write, which is the whole of what it is told.
    let refused = session
        .write_input(xterm, epoch, 0, b"x", None, std::time::Instant::now())
        .expect_err("its epoch went with the lease");
    assert_eq!(refused.to_protocol_error().code, ErrorCode::LeaseLost);

    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    close_session(&runtime).await;
}

/// KR-REQ-08.61: enhanced back to legacy leaves an encoding that terminal does produce.
#[tokio::test(flavor = "multi_thread")]
async fn turning_it_off_again_lets_that_terminal_take_the_keys_back() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "sleep 120");
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");

    let xterm = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    session
        .acquire_input(xterm, connection(), None)
        .expect("takes the keys");
    negotiates(&mut session, b"\x1b[=8;1u");
    assert!(!session.lease().holder.is_present(), "taken as above");
    assert!(
        session.acquire_input(xterm, connection(), None).is_err(),
        "and not regained while the protocol is in force"
    );

    // The application empties the Kitty flags, which is what leaving a full-screen mode does.
    negotiates(&mut session, b"\x1b[=0;1u");
    let regained = session
        .acquire_input(xterm, connection(), None)
        .expect("the ordinary encoding is one it produces");
    assert_eq!(regained.lease.holder.as_ref(), Some(&xterm));

    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    close_session(&runtime).await;
}

/// KR-REQ-08.61: a holder that can produce both keeps the keys across every change.
#[tokio::test(flavor = "multi_thread")]
async fn a_controller_that_produces_both_keeps_the_keys_across_the_change() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "sleep 120");
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");

    let typed = attach(&mut session, &semantic(session_id));
    let acquired = session
        .acquire_input(typed, connection(), None)
        .expect("takes the keys");
    let epoch = acquired.lease.epoch.get();
    for negotiation in [
        &b"\x1b[=8;1u"[..],
        &b"\x1b[>4;2m"[..],
        &b"\x1b[=0;1u"[..],
        &b"\x1b[>4;0m"[..],
    ] {
        negotiates(&mut session, negotiation);
        let lease = session.lease();
        assert_eq!(
            lease.holder.as_ref(),
            Some(&typed),
            "the re-evaluation fires only on an incompatibility"
        );
        assert_eq!(
            lease.epoch.get(),
            epoch,
            "and an epoch that did not move is what says nothing happened"
        );
    }

    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    close_session(&runtime).await;
}

/// The negotiations the companion's raw terminal view is to take the keys under: each with the
/// sequence an application writes for it, and the one that puts the ordinary encoding back.
const COMPANION_NEGOTIATIONS: &[(&str, &[u8], &[u8])] = &[
    ("the ordinary encoding", b"", b""),
    ("modifyOtherKeys level 1", b"\x1b[>4;1m", b"\x1b[>4;0m"),
    ("modifyOtherKeys level 2", b"\x1b[>4;2m", b"\x1b[>4;0m"),
    ("Kitty flags 1", b"\x1b[=1;1u", b"\x1b[=0;1u"),
    ("Kitty flags 2", b"\x1b[=2;1u", b"\x1b[=0;1u"),
    ("Kitty flags 3", b"\x1b[=3;1u", b"\x1b[=0;1u"),
];

/// The companion's raw terminal view: a terminal attachment that declares its own profile, whose
/// keys are built through the shared encoder.
fn companion_view(session_id: SessionId) -> SessionAttachParams {
    terminal(session_id, Some("kalareach-companion"))
}

/// KR-REQ-08.60: the companion's view takes the keys over every encoding it supplies: the
/// ordinary one, modifyOtherKeys at either level, and the Kitty protocol with disambiguation,
/// event types or both.
#[tokio::test(flavor = "multi_thread")]
async fn the_companions_view_takes_the_keys_over_each_encoding_it_supplies() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "sleep 120");
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");

    let view = attach(&mut session, &companion_view(session_id));
    let xterm = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    for (name, negotiation, ordinary) in COMPANION_NEGOTIATIONS {
        negotiates(&mut session, negotiation);
        let acquired = session
            .acquire_input(view, connection(), None)
            .unwrap_or_else(|error| panic!("{name}: {error:?}"));
        assert_eq!(acquired.lease.holder.as_ref(), Some(&view), "{name}");
        // Another controller takes the keys back, so the next negotiation starts from a lease
        // the view does not hold.
        negotiates(&mut session, ordinary);
        session
            .acquire_input(xterm, connection(), None)
            .unwrap_or_else(|error| panic!("{name}, back to the ordinary encoding: {error:?}"));
    }

    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    close_session(&runtime).await;
}

/// KR-REQ-08.60: the companion's view is refused what it does not produce, with the code a view
/// reads as a refusal of the take: alternate keys, and every key as an escape code.
#[tokio::test(flavor = "multi_thread")]
async fn the_companions_view_is_refused_an_encoding_it_does_not_produce() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "sleep 120");
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");

    let view = attach(&mut session, &companion_view(session_id));
    for (name, negotiation) in [
        ("alternate keys", &b"\x1b[=5;1u"[..]),
        ("every key as an escape code", &b"\x1b[=9;1u"[..]),
    ] {
        negotiates(&mut session, negotiation);
        let refused = session
            .acquire_input(view, connection(), None)
            .expect_err(name);
        assert_eq!(
            refused.to_protocol_error().code,
            ErrorCode::InputIncompatible,
            "{name}"
        );
        assert!(
            session.subscribe(view).is_ok(),
            "{name}: and it keeps everything else it had"
        );
    }

    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    close_session(&runtime).await;
}

/// KR-REQ-08.61: the companion's view keeps the keys across a change between encodings it
/// supplies, and loses them, explicitly, the moment the application asks for one it does not; back
/// on one it supplies, it takes them again.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_the_companions_view_cannot_follow_ends_its_lease() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "sleep 120");
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");

    let view = attach(&mut session, &companion_view(session_id));
    let acquired = session
        .acquire_input(view, connection(), None)
        .expect("takes the keys under the ordinary encoding");
    let epoch = acquired.lease.epoch.get();
    for negotiation in [
        &b"\x1b[=1;1u"[..],
        &b"\x1b[=3;1u"[..],
        &b"\x1b[=0;1u"[..],
        &b"\x1b[>4;2m"[..],
    ] {
        negotiates(&mut session, negotiation);
        let lease = session.lease();
        assert_eq!(
            lease.holder.as_ref(),
            Some(&view),
            "kept across a change it supplies"
        );
        assert_eq!(
            lease.epoch.get(),
            epoch,
            "and nothing happened to the lease"
        );
    }

    // The application asks for alternate keys as well, which the view does not produce.
    negotiates(&mut session, b"\x1b[=5;1u");
    let lease = session.lease();
    assert!(
        !lease.holder.is_present(),
        "the keys were taken from the view rather than left to send an encoding it only advertised"
    );
    assert!(
        lease.epoch.get() > epoch,
        "and the release advanced the epoch"
    );
    let refused = session
        .write_input(view, epoch, 0, b"x", None, std::time::Instant::now())
        .expect_err("its epoch went with the lease");
    assert_eq!(refused.to_protocol_error().code, ErrorCode::LeaseLost);

    negotiates(&mut session, b"\x1b[=1;1u");
    let regained = session
        .acquire_input(view, connection(), None)
        .expect("back on an encoding it supplies, it takes the keys again");
    assert_eq!(regained.lease.holder.as_ref(), Some(&view));

    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    close_session(&runtime).await;
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-08.62, KR-ACC-008: one lease with an epoch, and an immediate linearised takeover.
// ---------------------------------------------------------------------------------------------

/// KR-REQ-08.62: the takeover does not wait, and the previous epoch is invalid the moment it ends.
#[tokio::test(flavor = "multi_thread")]
async fn a_takeover_is_immediate_and_the_previous_epoch_is_invalid_at_once() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "sleep 120");
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");

    let first = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    let second = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    let held = session
        .acquire_input(first, connection(), None)
        .expect("the first holder");
    let before = held.lease.epoch.get();
    let taken = session
        .acquire_input(second, connection(), None)
        .expect("nothing waits for the first holder's consent");
    assert_eq!(taken.lease.holder.as_ref(), Some(&second));
    assert_eq!(
        taken.lease.epoch.get(),
        before + 1,
        "one lease, one monotonic epoch"
    );
    let refused = session
        .write_input(first, before, 0, b"x", None, std::time::Instant::now())
        .expect_err("the previous epoch is already gone");
    assert_eq!(refused.to_protocol_error().code, ErrorCode::LeaseLost);
    // A conditional acquire at a stale epoch is refused rather than taking the lease anyway.
    let stale = session
        .acquire_input(first, connection(), Some(before))
        .expect_err("the epoch it expected is not the one in force");
    assert_eq!(stale.to_protocol_error().code, ErrorCode::LeaseLost);
    assert_eq!(
        session.lease().holder.as_ref(),
        Some(&second),
        "and a refused acquire leaves the lease where it was"
    );

    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    close_session(&runtime).await;
}

/// A prompt that can be answered twice, so a test can tell "answered once" from "cannot answer".
///
/// It reads one byte, reports what it did with it under a number, and then waits for another. A
/// fixture that printed once and became `cat` could not report a second execution, so it could not
/// tell a host that prevented one from a host that allowed it.
const APPROVAL_PROMPT: &str = "stty raw -echo; printf 'kr-approve?'; i=1; \
     while [ $i -le 4 ]; do answer=$(dd bs=1 count=1 2>/dev/null); \
     printf 'kr-granted:%s:%s.' \"$i\" \"$answer\"; i=$((i+1)); done; exec cat";

/// KR-ACC-008: a takeover ends the other lease, and the approval executes once.
///
/// The prompt is the shape a plugin-style approval takes in a terminal: the application writes the
/// question and reads one answer. Two controllers, on two connections, both try to answer it. The
/// fixture can report as many executions as reach it, so one report is evidence rather than a
/// property of the fixture.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_takeover_ends_the_other_lease_and_the_approval_executes_once() {
    let wired = wired(APPROVAL_PROMPT).await;
    let mut first = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let mut second = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let held_by_first = attach_over(&mut first, &wired, Some("xterm-256color")).await;
    let held_by_second = attach_over(&mut second, &wired, Some("xterm-256color")).await;
    let first_lease = acquire_over(&mut first, &wired, held_by_first)
        .await
        .expect("the first holder");
    retained_within(&wired.runtime, b"kr-approve?", LIVENESS_DEADLINE).await;

    // The second controller takes the keys while the prompt is waiting for an answer.
    let second_lease = acquire_over(&mut second, &wired, held_by_second)
        .await
        .expect("the takeover");
    assert_eq!(
        second_lease.lease.holder.as_ref(),
        Some(&held_by_second),
        "the lease moved"
    );

    // Both answer. The first one's lease has ended, so its answer is refused on the wire.
    let refused = write_over(
        &mut first,
        &wired,
        held_by_first,
        first_lease.lease.epoch,
        0,
        b"y",
    )
    .await
    .expect_err("the lease it held has ended");
    assert_eq!(refused.code, ErrorCode::LeaseLost);
    write_over(
        &mut second,
        &wired,
        held_by_second,
        second_lease.lease.epoch,
        0,
        b"n",
    )
    .await
    .expect("the holder's answer reaches the application");

    // The whole report, answer and terminator, rather than the label in front of it: the
    // application writes the line in one go but the session retains what has arrived, so a wait for
    // the label alone can return before the answer is in it.
    retained_within(&wired.runtime, b"kr-granted:1:n.", LIVENESS_DEADLINE).await;
    // Given a moment in which a second execution could have been reported, it was not.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let seen = retained(&wired.runtime.session());
    assert_eq!(
        count(&seen, b"kr-granted:"),
        1,
        "the approval executed exactly once: {}",
        String::from_utf8_lossy(&seen).escape_debug()
    );
    assert!(
        contains(&seen, b"kr-granted:1:n."),
        "and with the answer of the actor that held the keys: {}",
        String::from_utf8_lossy(&seen).escape_debug()
    );
    assert!(
        !contains(&seen, b"kr-granted:2:"),
        "the prompt is still waiting rather than having consumed both answers"
    );
    assert_eq!(
        second_lease.discarded_bytes.get(),
        0,
        "the takeover discarded nothing here, because the first holder had not written yet"
    );

    // And the fixture can report a second execution, which is what makes one report above
    // evidence rather than a property of the fixture: the holder answers the next prompt and a
    // second line appears.
    write_over(
        &mut second,
        &wired,
        held_by_second,
        second_lease.lease.epoch,
        1,
        b"y",
    )
    .await
    .expect("the next prompt's answer");
    let seen = retained_within(&wired.runtime, b"kr-granted:2:y.", LIVENESS_DEADLINE).await;
    assert!(
        contains(&seen, b"kr-granted:2:y."),
        "a second approval is reportable, and reports the answer it was given: {}",
        String::from_utf8_lossy(&seen).escape_debug()
    );
    assert_eq!(
        count(&seen, b"kr-granted:"),
        2,
        "two prompts, two answers, one each"
    );

    drop(first);
    drop(second);
    wired.close().await;
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-08.63: a write without the lease is LEASE_LOST, and implicit acquisition is local-only.
// ---------------------------------------------------------------------------------------------

/// KR-REQ-08.63: a write never acquires, whoever sends it.
#[tokio::test(flavor = "multi_thread")]
async fn a_write_without_the_lease_is_refused_and_never_acquires_it() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "sleep 120");
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");

    let holder = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    let other = attach(&mut session, &terminal(session_id, Some("xterm-256color")));

    // Nobody holds it yet. A write does not take it.
    let refused = session
        .write_input(other, 0, 0, b"x", None, std::time::Instant::now())
        .expect_err("no lease, no write");
    assert_eq!(refused.to_protocol_error().code, ErrorCode::LeaseLost);
    assert!(
        !session.lease().holder.is_present(),
        "and the lease is still unheld: a write is not an acquisition"
    );

    let held = session
        .acquire_input(holder, connection(), None)
        .expect("the holder acquires explicitly");
    let epoch = held.lease.epoch.get();
    // Somebody else's write, at the epoch actually in force, is still refused.
    let refused = session
        .write_input(other, epoch, 0, b"x", None, std::time::Instant::now())
        .expect_err("the epoch is right and the actor is not");
    assert_eq!(refused.to_protocol_error().code, ErrorCode::LeaseLost);
    assert_eq!(session.lease().holder.as_ref(), Some(&holder));

    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    close_session(&runtime).await;
}

/// KR-REQ-08.63: a network client cannot assert that it is local.
///
/// The ingress of a caller is constructed by the host from how the caller arrived, never read from
/// anything the caller sent, and the local endpoint constructs exactly one value.
#[test]
fn a_caller_cannot_label_its_own_ingress() {
    let envelope = kr_worker::service::local_actor(
        kr_protocol::ids::ActorId::new("owner:test").expect("an actor"),
        connection(),
        ControllerGeneration::new(1),
    );
    assert_eq!(envelope.ingress, ActorIngress::LocalIpc);
    // And the registry lets a paired device acquire the lease only by asking for it: there is no
    // entry it can reach that acquires as a side effect of writing.
    let kr_protocol::authority::AuthorityDecision::Listed(write) = kr_protocol::method::decide(
        Method::InputWrite.as_str(),
        MethodVersion::V1,
        ActorIngress::PairedDevice,
    ) else {
        panic!("input.write is listed");
    };
    assert!(
        write.summary.contains("current lease epoch"),
        "the entry says the write belongs to a lease it does not create: {}",
        write.summary
    );
    let kr_protocol::authority::AuthorityDecision::Listed(acquire) = kr_protocol::method::decide(
        Method::InputAcquire.as_str(),
        MethodVersion::V1,
        ActorIngress::PairedDevice,
    ) else {
        panic!("input.acquire is listed");
    };
    assert!(
        acquire.summary.contains("no implicit remote acquisition"),
        "and the acquire entry says so outright: {}",
        acquire.summary
    );
}

/// KR-REQ-08.63: a caller that claims a paired-device ingress is refused, not believed.
///
/// The worker's own endpoint is the local operating-system path and constructs the ingress itself.
/// A mutation the control daemon forwards carries an ingress the daemon verified, and the worker
/// checks it: an actor labelled as a paired device is refused at this endpoint, so a network client
/// cannot reach the lease by asserting that it is local.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forwarded_caller_claiming_a_network_ingress_is_refused_the_lease() {
    let wired = wired("sleep 120").await;
    let mut local = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let attachment_id = attach_over(&mut local, &wired, Some("xterm-256color")).await;

    // A control daemon's own connection, proved for the generation this worker accepts.
    let mut daemon = BoundLink::connect(&wired.endpoint, build())
        .await
        .expect("connects");
    let identity = Arc::clone(&wired.controller);
    let boot = wired.boot.clone();
    daemon
        .present_generation(move |nonce| {
            identity
                .generation_token(ControllerGeneration::new(1), &boot, nonce)
                .map_err(kr_ipc::IpcError::from)
        })
        .await
        .expect("the worker accepts the generation");

    let params = kr_protocol::envelope::ParamsValue::from_typed(&InputAcquireParams {
        session_id: wired.session_id,
        attachment_id,
        expected_epoch: Nullable::null(),
    })
    .expect("encodes");
    let mutation = kr_protocol::envelope::MutationRequest {
        request_id: kr_protocol::ids::RequestId::new(1),
        method: Method::InputAcquire.into(),
        method_version: MethodVersion::V1,
        action_id: ActionId::new(kr_ipc::new_uuid()),
        target: wired.target(),
        params,
        grant_id: Nullable::null(),
        expected: kr_protocol::envelope::ParamsValue::from_typed(&std::collections::BTreeMap::<
            String,
            u64,
        >::new())
        .expect("encodes"),
        action_window_id: kr_protocol::ids::ActionWindowId::new("window-that-does-not-exist")
            .expect("a window identifier"),
        requested_ttl_ms: kr_protocol::limits::DEFAULT_MUTATION_TTL,
    };
    let claiming_a_device = kr_protocol::actor::ActorEnvelope {
        actor_id: kr_protocol::ids::ActorId::new("device:elsewhere").expect("an actor"),
        ingress: ActorIngress::PairedDevice,
        device_id: Nullable::null(),
        grant_id: Nullable::null(),
        grant_revision: Nullable::null(),
        controller_generation: ControllerGeneration::new(1),
        connection_id: connection(),
    };
    let refused = daemon
        .forward(
            &mutation,
            &claiming_a_device,
            &[kr_protocol::rights::ActionRight::TerminalInput]
                .into_iter()
                .collect(),
            kr_protocol::scalars::U64::new(kr_ipc::clock::boot_elapsed_ms() + 5_000),
            None,
        )
        .await
        .expect("reaches the worker")
        .expect_err("this endpoint serves the local ingress");
    assert_eq!(refused.code, ErrorCode::PermissionDenied);
    assert!(
        !wired.runtime.session().lease().holder.is_present(),
        "and nothing was handed over on the strength of a label"
    );

    drop(local);
    drop(daemon);
    wired.close().await;
}

/// KR-REQ-08.60, KR-REQ-23.36: the encoder check refuses over the wire, with its own code.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_incompatible_controller_is_refused_the_lease_over_the_wire() {
    // The application asks for all keys as escape codes before anybody attaches.
    let wired = wired("stty raw -echo; printf '\\033[=8;1ukr-ready.'; exec cat").await;
    retained_within(&wired.runtime, b"kr-ready.", LIVENESS_DEADLINE).await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");

    // GNU screen implements neither enhanced protocol.
    let screen = attach_over(&mut client, &wired, Some("screen-256color")).await;
    let refused = acquire_over(&mut client, &wired, screen)
        .await
        .expect_err("it cannot produce what the application reads");
    assert_eq!(refused.code, ErrorCode::InputIncompatible);
    assert!(
        refused.message.contains("Kitty"),
        "and the refusal names the encoding: {}",
        refused.message
    );
    // It still observes, which is what the row leaves it.
    let mut streams = CanonicalSet::new();
    streams.insert(EventStream::Output);
    client
        .request(
            Method::EventsSubscribe,
            &EventsSubscribeParams {
                session_id: wired.session_id,
                attachment_id: screen,
                streams,
                from_cursor: Nullable::null(),
            },
        )
        .await
        .expect("reaches the worker")
        .expect("and goes on watching the session it cannot type into");

    // A terminal that does implement it takes the keys.
    let kitty = attach_over(&mut client, &wired, Some("xterm-kitty")).await;
    acquire_over(&mut client, &wired, kitty)
        .await
        .expect("a terminal that implements the protocol");

    drop(client);
    wired.close().await;
}

/// KR-REQ-08.61, KR-REQ-08.64: a lease the host ends by itself reports what it interrupted.
#[tokio::test(flavor = "multi_thread")]
async fn a_lease_the_host_ends_reports_its_interrupted_input_to_the_next_holder() {
    let host = kr_ipc::testing::TempHost::create();
    // The application enables bracketed paste and reads nothing, so what is written stops at the
    // line discipline and the accounting has something to count.
    let config = configuration(
        &host,
        "stty raw -echo; printf '\\033[?2004hkr-ready.'; sleep 120",
    );
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let xterm = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    let typed = attach(&mut session, &semantic(session_id));
    let held = session
        .acquire_input(xterm, connection(), None)
        .expect("the keys");
    let epoch = held.lease.epoch.get();
    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    retained_within(&runtime, b"kr-ready.", LIVENESS_DEADLINE).await;

    {
        let mut session = runtime.session();
        // A paste is opened and a delimiter prefix is left half-arrived.
        session
            .write_input(
                xterm,
                epoch,
                0,
                b"\x1b[200~half",
                None,
                std::time::Instant::now(),
            )
            .expect("the start and part of the body");
        session
            .write_input(xterm, epoch, 1, b"\x1b[20", None, std::time::Instant::now())
            .expect("four bytes of a delimiter");
        assert!(session.paste_open());
        // Now the application turns on a protocol this terminal cannot produce. Nobody asked for
        // the release, so there is no answer for it to be reported in.
        session
            .ingest_output(b"\x1b[=8;1u")
            .expect("the session accepts output");
        assert!(
            !session.lease().holder.is_present(),
            "the keys were taken from it"
        );
        let interrupted = session.interrupted_input();
        assert!(
            interrupted.bytes >= 4,
            "the undelivered prefix is counted rather than dropped: {}",
            interrupted.bytes
        );
        assert!(
            interrupted.closed_open_paste,
            "and the paste it had open is reported as closed"
        );
    }

    // The next holder is told, once, and then it is nobody's any more.
    let next = {
        let mut session = runtime.session();
        session
            .acquire_input(typed, connection(), None)
            .expect("a controller that can produce it")
    };
    assert!(
        next.discarded_bytes.get() >= 4,
        "the interruption reaches the next holder: {}",
        next.discarded_bytes.get()
    );
    assert!(next.closed_open_paste);
    assert_eq!(
        runtime.session().interrupted_input(),
        kr_worker::session::Interrupted::default(),
        "reported once, not once per acquire"
    );
    close_session(&runtime).await;
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-08.64, KR-PERF-002: bracketed-paste framing per lease.
// ---------------------------------------------------------------------------------------------

/// A session whose application has turned no bracketed paste on, with the input lease held, and the
/// epoch it is held at.
async fn with_no_paste_mode_on() -> (
    kr_ipc::testing::TempHost,
    Arc<SessionRuntime>,
    kr_protocol::ids::AttachmentId,
    u64,
) {
    let host = kr_ipc::testing::TempHost::create();
    // No bracketed paste, so an Escape is an Escape.
    let config = configuration(&host, "stty raw -echo; printf 'kr-ready.'; exec cat");
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let id = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    let held = session
        .acquire_input(id, connection(), None)
        .expect("the keys");
    let epoch = held.lease.epoch.get();
    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    retained_within(&runtime, b"kr-ready.", LIVENESS_DEADLINE).await;
    (host, runtime, id, epoch)
}

/// KR-REQ-08.64: a plain Escape is not held when the mode is off and no paste is open.
#[tokio::test(flavor = "multi_thread")]
async fn a_plain_escape_is_not_held_when_the_mode_is_off_and_no_paste_is_open() {
    let (_host, runtime, id, epoch) = with_no_paste_mode_on().await;

    let accepted = {
        let mut session = runtime.session();
        session
            .write_input(id, epoch, 0, b"\x1b", None, std::time::Instant::now())
            .expect("accepted")
    };
    assert_eq!(
        accepted.held_prefix_bytes, 0,
        "nothing is held: the mode is off and no paste is open"
    );
    assert_eq!(accepted.forwarded_bytes, 1);
    close_session(&runtime).await;
}

/// KR-REQ-08.64: and the Escape reaches the application at once.
#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console holds back a lone Escape, which it cannot tell from the start of a sequence, so the Escape this case waits for does not come back"
)]
async fn a_plain_escape_reaches_the_application_with_no_paste_prefix_hold() {
    let (_host, runtime, id, epoch) = with_no_paste_mode_on().await;

    runtime
        .session()
        .write_input(id, epoch, 0, b"\x1b", None, std::time::Instant::now())
        .expect("accepted");
    runtime.flush_input();
    let seen = retained_within(&runtime, b"kr-ready.\x1b", LIVENESS_DEADLINE).await;
    assert!(
        contains(&seen, b"kr-ready.\x1b"),
        "and it arrived at once: {seen:?}"
    );
    close_session(&runtime).await;
}

/// KR-REQ-08.64, KR-PERF-002: a delimiter split across frames is recognised once, payload kept.
#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console begins its output with mode sequences of its own and holds back an unfinished sequence, which this case reads as the application's bytes"
)]
async fn a_delimiter_split_across_frames_reaches_the_application_once_with_its_payload() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(
        &host,
        "stty raw -echo; printf '\\033[?2004hkr-ready.'; exec cat",
    );
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let id = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    let held = session
        .acquire_input(id, connection(), None)
        .expect("the keys");
    let epoch = held.lease.epoch.get();
    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    retained_within(&runtime, b"kr-ready.", LIVENESS_DEADLINE).await;

    // Four bytes of the start delimiter, then the rest with its payload behind it.
    {
        let mut session = runtime.session();
        let first = session
            .write_input(id, epoch, 0, b"\x1b[20", None, std::time::Instant::now())
            .expect("accepted");
        assert_eq!(first.forwarded_bytes, 0, "an incomplete delimiter is held");
        assert_eq!(first.held_prefix_bytes, 4);
        let second = session
            .write_input(
                id,
                epoch,
                1,
                b"0~pasted\x1b[201~",
                None,
                std::time::Instant::now(),
            )
            .expect("accepted");
        assert_eq!(second.held_prefix_bytes, 0);
    }
    runtime.flush_input();
    let seen = retained_within(&runtime, PASTE_END, LIVENESS_DEADLINE).await;
    assert_eq!(
        count(&seen, PASTE_START),
        1,
        "one start delimiter, emitted once: {seen:?}"
    );
    assert!(
        contains(&seen, b"\x1b[200~pasted\x1b[201~"),
        "with the payload it arrived with, in order: {seen:?}"
    );
    close_session(&runtime).await;
}

/// KR-REQ-08.64: a paste open at a takeover is closed before the new lease's first byte.
///
/// The mode is switched off while the paste is open, which is the case the row calls out: framing
/// is tracked while canonical paste mode is enabled *and* until an already-open paste is safely
/// terminated, so turning the mode off mid-paste does not abandon the framing.
///
/// KR-REQ-08.49, the part about a new actor after a source loss: the lease the paste was open under
/// is taken over by another, and the application receives the paste's end once, ahead of the new
/// lease's first byte. Not shown here: a held terminal reply written after a source loss, or a
/// source lost by anything but a takeover.
#[tokio::test(flavor = "multi_thread")]
async fn a_paste_open_when_the_mode_was_turned_off_is_still_closed_before_the_new_lease_writes() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(
        &host,
        "stty raw -echo; printf '\\033[?2004hkr-ready.'; exec cat",
    );
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let first = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    let second = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    let held = session
        .acquire_input(first, connection(), None)
        .expect("the keys");
    let epoch = held.lease.epoch.get();
    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    retained_within(&runtime, b"kr-ready.", LIVENESS_DEADLINE).await;

    {
        let mut session = runtime.session();
        session
            .write_input(
                first,
                epoch,
                0,
                b"\x1b[200~half",
                None,
                std::time::Instant::now(),
            )
            .expect("the start and part of the body");
        assert!(session.paste_open(), "the paste is open");
        // The application turns canonical paste mode off with a paste still open.
        session
            .ingest_output(b"\x1b[?2004l")
            .expect("the session accepts output");
        assert!(
            session.paste_open(),
            "and the framing is still tracked, because the paste has not been terminated"
        );
    }
    runtime.flush_input();
    retained_within(&runtime, b"half", LIVENESS_DEADLINE).await;

    let taken = {
        let mut session = runtime.session();
        let taken = session
            .acquire_input(second, connection(), None)
            .expect("the takeover");
        assert!(
            taken.closed_open_paste,
            "the takeover reports that it closed a paste the application was inside"
        );
        taken
    };
    {
        let mut session = runtime.session();
        session
            .write_input(
                second,
                taken.lease.epoch.get(),
                0,
                b"kr-after.",
                None,
                std::time::Instant::now(),
            )
            .expect("the new lease's first bytes");
    }
    runtime.flush_input();

    let seen = retained_within(&runtime, b"kr-after.", LIVENESS_DEADLINE).await;
    let terminator = seen
        .windows(PASTE_END.len())
        .position(|window| window == PASTE_END)
        .expect("the paste was closed");
    let after = seen
        .windows(b"kr-after.".len())
        .position(|window| window == b"kr-after.")
        .expect("the new lease's bytes arrived");
    assert!(
        terminator < after,
        "and the close came first: {terminator} then {after}"
    );
    assert_eq!(
        count(&seen, PASTE_END),
        1,
        "closed once, not once per attempt"
    );
    close_session(&runtime).await;
}

/// KR-REQ-08.64: an incomplete delimiter is discarded on source loss and the loss is reported.
///
/// Source loss here is the source going: the attachment that sent those bytes detaches. The
/// application echoes what it receives, so the prefix's absence from the echo is evidence that it
/// never arrived rather than evidence of an application that writes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn an_incomplete_delimiter_is_discarded_on_source_loss_and_counted() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(
        &host,
        "stty raw -echo; printf '\\033[?2004hkr-ready.'; exec cat",
    );
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let leaving = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    let next = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    let held = session
        .acquire_input(leaving, connection(), None)
        .expect("the keys");
    let epoch = held.lease.epoch.get();
    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    retained_within(&runtime, b"kr-ready.", LIVENESS_DEADLINE).await;

    {
        let mut session = runtime.session();
        // An ordinary byte, which the application echoes.
        session
            .write_input(
                leaving,
                epoch,
                0,
                b"kr-typed.",
                None,
                std::time::Instant::now(),
            )
            .expect("ordinary bytes");
    }
    runtime.flush_input();
    retained_within(&runtime, b"kr-typed.", LIVENESS_DEADLINE).await;

    // Then four bytes of a delimiter, which the application does not see, and the source going,
    // both while this hold on the session lasts. A held prefix has a deadline of its own, and the
    // host forwards it when that passes; waiting for anything in between would be waiting to see
    // which of the two happened first on this machine. What is under test is what the detach finds
    // and reports, so the detach follows the prefix without letting go.
    {
        let mut session = runtime.session();
        let accepted = session
            .write_input(
                leaving,
                epoch,
                1,
                b"\x1b[20",
                None,
                std::time::Instant::now(),
            )
            .expect("the first four bytes of a delimiter");
        assert_eq!(accepted.held_prefix_bytes, 4);
        session.detach(leaving, None).expect("detaches");
        let interrupted = session.interrupted_input();
        assert_eq!(
            interrupted.bytes, 4,
            "exactly the prefix that was never delivered, counted once"
        );
        assert!(
            !interrupted.closed_open_paste,
            "no paste was open, so none was closed"
        );
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    {
        let session = runtime.session();
        let seen = retained(&session);
        assert!(
            contains(&seen, b"kr-typed."),
            "the application echoes what it receives, which is how this test can tell: {seen:?}"
        );
        assert!(
            !contains(&seen, b"\x1b[20"),
            "and the prefix never reached it: {seen:?}"
        );
    }

    // And the next holder is told what was lost.
    let acquired = {
        let mut session = runtime.session();
        session
            .acquire_input(next, connection(), None)
            .expect("the next holder")
    };
    assert_eq!(
        acquired.discarded_bytes.get(),
        4,
        "reported to whoever takes the keys next"
    );
    close_session(&runtime).await;
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-08.65: focus, scrollback, replies and an idle window never seize the lease.
// ---------------------------------------------------------------------------------------------

/// KR-REQ-08.65.
#[tokio::test(flavor = "multi_thread")]
async fn focus_scrollback_replies_and_an_idle_window_never_seize_the_lease() {
    let host = kr_ipc::testing::TempHost::create();
    // The application turns focus reporting on and asks the host a question, so both the focus
    // events and the host's own reply exist on the input path.
    let config = configuration(
        &host,
        "stty raw -echo; printf '\\033[?1004h\\033[c'; printf 'kr-ready.'; exec cat",
    );
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let holder = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    let held = session
        .acquire_input(holder, connection(), None)
        .expect("the keys");
    let epoch = held.lease.epoch.get();
    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    retained_within(&runtime, b"kr-ready.", LIVENESS_DEADLINE).await;

    // An idle window opens. It observes and it takes nothing.
    let idle = {
        let mut session = runtime.session();
        let idle = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
        session.subscribe(idle).expect("it watches");
        assert_eq!(
            session.lease().holder.as_ref(),
            Some(&holder),
            "opening a view is not taking control"
        );
        assert_eq!(session.lease().epoch.get(), epoch);
        idle
    };

    {
        let mut session = runtime.session();
        // A focus event from the holder, which is an ordinary input byte sequence.
        session
            .write_input(holder, epoch, 0, b"\x1b[I", None, std::time::Instant::now())
            .expect("the holder's focus event is forwarded");
        assert_eq!(session.lease().epoch.get(), epoch, "and moves nothing");
        // The idle window's focus event is refused: only the holder changes the application's
        // focus state.
        let refused = session
            .write_input(idle, epoch, 0, b"\x1b[I", None, std::time::Instant::now())
            .expect_err("another view cannot change the application's focus state");
        assert_eq!(refused.to_protocol_error().code, ErrorCode::LeaseLost);
        // Passive scrollback: reading the retained history takes nothing either.
        let _ = session.history_page(0, 4096).expect("reads scrollback");
        assert_eq!(session.lease().epoch.get(), epoch);
        assert_eq!(session.lease().holder.as_ref(), Some(&holder));
        // The host's own reply to the application's question travelled on the input path and is
        // not a lease event.
        session.pump_replies();
        assert_eq!(session.lease().epoch.get(), epoch);
        assert_eq!(session.lease().holder.as_ref(), Some(&holder));
    }
    close_session(&runtime).await;
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-08.66: no keystroke journal, and delivery is not proof of effect.
// ---------------------------------------------------------------------------------------------

/// KR-REQ-08.66: the host retains output, never input, and an accepted write is not an effect.
///
/// It runs over the wire because that is where the comparison is: the attach and the acquire are
/// recorded actions with receipts of their own, and the keystrokes between them are not. A journal
/// with the first and not the second is the whole of what the row asks for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_journals_a_keystroke_and_reaching_the_terminal_is_not_an_effect() {
    // A shell that reads nothing. Every byte written reaches the terminal and no application acts
    // on any of it, which is exactly the gap between delivery and effect.
    let wired = wired("stty raw -echo; printf 'kr-ready.'; sleep 120").await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let attached: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &terminal(wired.session_id, Some("xterm-256color")),
        )
        .await
        .expect("reaches the worker")
        .expect("attaches")
        .to_typed()
        .expect("decodes");
    let attachment_id = attached.attachment.attachment_id;
    let lease: kr_protocol::input::InputAcquireResult = client
        .mutate(
            Method::InputAcquire,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &InputAcquireParams {
                session_id: wired.session_id,
                attachment_id,
                expected_epoch: Nullable::null(),
            },
        )
        .await
        .expect("reaches the worker")
        .expect("acquires")
        .to_typed()
        .expect("decodes");
    retained_within(&wired.runtime, b"kr-ready.", LIVENESS_DEADLINE).await;

    let secret = b"kr-secret-keystrokes";
    let accepted: InputWriteResult = client
        .request(
            Method::InputWrite,
            &InputWriteParams {
                session_id: wired.session_id,
                attachment_id,
                epoch: lease.lease.epoch,
                sequence: kr_protocol::ids::InputSequence::new(0),
                input: InputContent::Bytes {
                    bytes: Bytes::new(secret.to_vec()),
                },
            },
        )
        .await
        .expect("reaches the worker")
        .expect("accepted")
        .to_typed()
        .expect("decodes");
    assert_eq!(
        accepted.forwarded_bytes.get(),
        secret.len() as u64,
        "the host accepted every byte and held none of them back as a delimiter prefix"
    );
    tokio::time::sleep(Duration::from_millis(200)).await;

    {
        let mut session = wired.runtime.session();
        let seen = retained(&session);
        assert!(
            !contains(&seen, secret),
            "the retained stream is what the application wrote, and it wrote none of this"
        );
        assert!(
            !contains(&seen, b"kr-secret"),
            "not even a fragment of it: an output snapshot is not an input journal"
        );
        // Nor is there a receipt carrying them. `input.write` is an ordered stream, not a recorded
        // action: a retry of a keystroke is a keystroke typed twice, which nothing may do for a person.
        let journal = session
            .journal_mut()
            .expect("this session retains receipts");
        let events = journal
            .events_after(0, 1_000)
            .expect("reads the receipt events");
        assert!(
            !events.is_empty(),
            "the attach and the acquire are recorded"
        );
        let mut methods = Vec::new();
        for event in events {
            let receipt = journal
                .read(event.actor_id.clone(), event.action_id)
                .expect("reads the receipt")
                .expect("the event names a receipt");
            methods.push(receipt.method.as_str().to_owned());
        }
        assert!(
            methods
                .iter()
                .any(|method| method == Method::SessionAttach.as_str()),
            "the attach is one of them: {methods:?}"
        );
        assert!(
            !methods
                .iter()
                .any(|method| method == Method::InputWrite.as_str()),
            "and no receipt names a keystroke: {methods:?}"
        );
    }

    drop(client);
    wired.close().await;
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-23.36: the input method group, over the wire.
// ---------------------------------------------------------------------------------------------

struct Wired {
    service: Arc<WorkerService>,
    runtime: Arc<SessionRuntime>,
    session_id: SessionId,
    environment_id: kr_protocol::ids::EnvironmentId,
    endpoint: kr_ipc::paths::Endpoint,
    /// The control daemon's identity, for the one test that connects as a daemon.
    controller: Arc<ControllerIdentity>,
    /// The boot identity a generation token is signed over.
    boot: kr_protocol::identity::BootIdentity,
    /// The scripted control daemon the worker's drafts are joined to, when a case asked for one.
    /// Only the cases of a Unix host read it: a Windows host pastes no path.
    #[cfg_attr(windows, allow(dead_code))]
    daemon: Option<Daemon>,
    serving: kr_ipc::testing::Serving,
    // Declared last: the directory is removed after every field above has let go of its files.
    _temp: kr_ipc::testing::TempHost,
}

impl Wired {
    async fn close(self) {
        drop(self.serving);
        close_session(&self.runtime).await;
    }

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

/// Starts a worker service over its own local endpoint, with a real session behind it.
async fn wired(script: &str) -> Wired {
    wired_for(script, None).await
}

/// As [`wired`], for a session whose terminal engine follows the policy of `backend` when one is
/// named: the other platform's input branch, on this one.
async fn wired_for(script: &str, backend: Option<kr_term::policy::Backend>) -> Wired {
    wired_in(script, backend, None).await
}

/// A scripted control daemon a case joined the worker's drafts to.
#[cfg_attr(windows, allow(dead_code))]
struct Daemon {
    /// What the daemon was asked.
    seen: tokio::sync::mpsc::UnboundedReceiver<Seen>,
    /// The one action that runs when the daemon has read a claim and not yet answered it.
    at_claim: AtClaim,
    _serving: tokio::task::JoinHandle<()>,
}

type AtClaim = Arc<std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>>;

struct ScriptedHost {
    script: Script,
    with_floor: bool,
}

/// As [`wired_for`], with an optional scripted daemon and its host clock floor.
async fn wired_in(
    script: &str,
    backend: Option<kr_term::policy::Backend>,
    daemon: Option<ScriptedHost>,
) -> Wired {
    let temp = kr_ipc::testing::TempHost::create();
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    let mut config = configuration(&temp, script);
    let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
    if daemon.as_ref().is_some_and(|host| host.with_floor) {
        let floor = kr_ipc::floor::SharedFloor::create(
            &environment.utc_floor_file(),
            environment_id,
            kr_ipc::identity::boot_epoch(&boot).expect("a boot epoch"),
            kr_ipc::now_ms().get(),
        )
        .expect("the host creates and maps the floor for this boot");
        config.time = config.time.with_floor(Arc::new(floor));
    }
    let rendezvous = daemon.map(|host| {
        let path = environment
            .rendezvous_endpoint()
            .expect("an endpoint")
            .as_path()
            .to_path_buf();
        let at_claim = AtClaim::default();
        let hook = Arc::clone(&at_claim);
        let (serving, seen) = scripted_with(
            &path,
            host.script,
            Some(Arc::new(move || {
                let action = hook.lock().expect("the slot").take();
                if let Some(action) = action {
                    action();
                }
            })),
        );
        (
            path,
            Daemon {
                seen,
                at_claim,
                _serving: serving,
            },
        )
    });
    let session_id = config.session_id;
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
    let boot_identity = boot.clone();

    let mut session = match backend {
        None => Session::open(config),
        Some(backend) => Session::open_for_backend(config, backend),
    }
    .expect("opens the session");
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
    let service = WorkerService::new(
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
    .expect("a worker service");
    let (service, daemon) = match rendezvous {
        Some((rendezvous, daemon)) => (
            service.with_plugin_runtime(kr_worker::plugin_runtime::RuntimeRequest {
                session_id,
                rendezvous,
                environment: environment.clone(),
            }),
            Some(daemon),
        ),
        None => (service, None),
    };
    let service = Arc::new(service);
    let serving = kr_ipc::testing::Serving::spawn(Arc::clone(&service).serve(listener));
    Wired {
        serving,
        _temp: temp,
        service,
        runtime,
        session_id,
        environment_id,
        endpoint,
        controller: Arc::new(controller),
        boot: boot_identity,
        daemon,
    }
}

/// An interrupt naming an action the protocol does not have.
///
/// The method accepts exactly one action, so the refusal has to happen whether the caller sends a
/// different one or an invented one, and only a hand-built request can send an invented one.
#[derive(serde::Serialize)]
struct InventedInterrupt<'a> {
    session_id: SessionId,
    attachment_id: AttachmentId,
    epoch: kr_protocol::ids::InputLeaseEpoch,
    action: &'a str,
}

/// Attaches a terminal declaring `profile` over `client`, and returns its identifier.
async fn attach_over(
    client: &mut Client<impl Codec>,
    wired: &Wired,
    profile: Option<&str>,
) -> AttachmentId {
    let attached: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &terminal(wired.session_id, profile),
        )
        .await
        .expect("reaches the worker")
        .expect("attaches")
        .to_typed()
        .expect("decodes");
    attached.attachment.attachment_id
}

/// Takes the input lease over `client`.
async fn acquire_over(
    client: &mut Client<impl Codec>,
    wired: &Wired,
    attachment_id: AttachmentId,
) -> Result<kr_protocol::input::InputAcquireResult, kr_protocol::error::ProtocolError> {
    client
        .mutate(
            Method::InputAcquire,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &InputAcquireParams {
                session_id: wired.session_id,
                attachment_id,
                expected_epoch: Nullable::null(),
            },
        )
        .await
        .expect("reaches the worker")
        .map(|value| value.to_typed().expect("decodes"))
}

/// Writes input over `client`.
async fn write_over(
    client: &mut Client<impl Codec>,
    wired: &Wired,
    attachment_id: AttachmentId,
    epoch: kr_protocol::ids::InputLeaseEpoch,
    sequence: u64,
    bytes: &[u8],
) -> Result<InputWriteResult, kr_protocol::error::ProtocolError> {
    write_content_over(
        client,
        wired,
        attachment_id,
        epoch,
        sequence,
        InputContent::Bytes {
            bytes: Bytes::new(bytes.to_vec()),
        },
    )
    .await
}

/// Writes bytes or key records over `client`.
async fn write_content_over(
    client: &mut Client<impl Codec>,
    wired: &Wired,
    attachment_id: AttachmentId,
    epoch: kr_protocol::ids::InputLeaseEpoch,
    sequence: u64,
    input: InputContent,
) -> Result<InputWriteResult, kr_protocol::error::ProtocolError> {
    client
        .request(
            Method::InputWrite,
            &InputWriteParams {
                session_id: wired.session_id,
                attachment_id,
                epoch,
                sequence: kr_protocol::ids::InputSequence::new(sequence),
                input,
            },
        )
        .await
        .expect("reaches the worker")
        .map(|value| value.to_typed().expect("decodes"))
}

/// KR-REQ-23.36: the input methods check the encoder, the lease epoch and the sequence.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_input_methods_check_the_encoder_the_lease_epoch_and_the_sequence() {
    let wired = wired("stty raw -echo; printf 'kr-ready.'; exec cat").await;
    // Waited for, because until the root program has put the terminal into raw mode with the echo
    // off the line discipline echoes input as well, and a byte that came back twice would be read
    // as the host having written it twice.
    retained_within(&wired.runtime, b"kr-ready.", LIVENESS_DEADLINE).await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");

    let attached: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &terminal(wired.session_id, Some("xterm-256color")),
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
                session_id: wired.session_id,
                attachment_id,
                streams,
                from_cursor: Nullable::null(),
            },
        )
        .await
        .expect("reaches the worker")
        .expect("subscribes");

    // A write before the lease exists is refused over the wire, with the code the row names.
    let refused = client
        .request(
            Method::InputWrite,
            &InputWriteParams {
                session_id: wired.session_id,
                attachment_id,
                epoch: kr_protocol::ids::InputLeaseEpoch::new(0),
                sequence: kr_protocol::ids::InputSequence::new(0),
                input: InputContent::Bytes {
                    bytes: Bytes::new(b"x".to_vec()),
                },
            },
        )
        .await
        .expect("reaches the worker")
        .expect_err("no lease");
    assert_eq!(refused.code, ErrorCode::LeaseLost);

    let lease: kr_protocol::input::InputAcquireResult = client
        .mutate(
            Method::InputAcquire,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &InputAcquireParams {
                session_id: wired.session_id,
                attachment_id,
                expected_epoch: Nullable::null(),
            },
        )
        .await
        .expect("reaches the worker")
        .expect("acquires")
        .to_typed()
        .expect("decodes");
    let epoch = lease.lease.epoch;

    // In order.
    let accepted: InputWriteResult = client
        .request(
            Method::InputWrite,
            &InputWriteParams {
                session_id: wired.session_id,
                attachment_id,
                epoch,
                sequence: kr_protocol::ids::InputSequence::new(0),
                input: InputContent::Bytes {
                    bytes: Bytes::new(b"kr-one.".to_vec()),
                },
            },
        )
        .await
        .expect("reaches the worker")
        .expect("accepted")
        .to_typed()
        .expect("decodes");
    assert_eq!(accepted.sequence.get(), 0);
    assert_eq!(accepted.forwarded_bytes.get(), 7);

    // The same sequence again is refused: positions are acknowledged per connection and never
    // replayed.
    let repeated = client
        .request(
            Method::InputWrite,
            &InputWriteParams {
                session_id: wired.session_id,
                attachment_id,
                epoch,
                sequence: kr_protocol::ids::InputSequence::new(0),
                input: InputContent::Bytes {
                    bytes: Bytes::new(b"kr-again.".to_vec()),
                },
            },
        )
        .await
        .expect("reaches the worker")
        .expect_err("out of order");
    assert_eq!(repeated.code, ErrorCode::InvalidArgument);

    // A stale epoch is `LEASE_LOST` rather than an argument failure, because the lease is what
    // moved.
    let stale = client
        .request(
            Method::InputWrite,
            &InputWriteParams {
                session_id: wired.session_id,
                attachment_id,
                epoch: kr_protocol::ids::InputLeaseEpoch::new(epoch.get() + 7),
                sequence: kr_protocol::ids::InputSequence::new(1),
                input: InputContent::Bytes {
                    bytes: Bytes::new(b"x".to_vec()),
                },
            },
        )
        .await
        .expect("reaches the worker")
        .expect_err("stale epoch");
    assert_eq!(stale.code, ErrorCode::LeaseLost);

    // The interrupt takes only the configured native action.
    let invented = client
        .mutate(
            Method::InputInterrupt,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &InventedInterrupt {
                session_id: wired.session_id,
                attachment_id,
                epoch,
                action: "run_this_instead",
            },
        )
        .await
        .expect("reaches the worker")
        .expect_err("an invented action is not an interrupt");
    assert_eq!(invented.code, ErrorCode::InvalidArgument);

    // And the release ends it, at the epoch the caller holds and no other.
    let wrong = client
        .mutate(
            Method::InputRelease,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &kr_protocol::input::InputReleaseParams {
                session_id: wired.session_id,
                attachment_id,
                epoch: kr_protocol::ids::InputLeaseEpoch::new(epoch.get() + 1),
                after_input: None,
                fenced_report: false,
            },
        )
        .await
        .expect("reaches the worker")
        .expect_err("not the epoch it holds");
    assert_eq!(wrong.code, ErrorCode::LeaseLost);
    let released: kr_protocol::input::InputLeaseResult = client
        .mutate(
            Method::InputRelease,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &kr_protocol::input::InputReleaseParams {
                session_id: wired.session_id,
                attachment_id,
                epoch,
                after_input: None,
                fenced_report: false,
            },
        )
        .await
        .expect("reaches the worker")
        .expect("releases")
        .to_typed()
        .expect("decodes");
    assert!(!released.lease.holder.is_present());
    assert!(released.lease.epoch.get() > epoch.get());

    // What was accepted did reach the application, which is what the ordered stream is for.
    let seen = retained_within(&wired.runtime, b"kr-one.", LIVENESS_DEADLINE).await;
    assert_eq!(count(&seen, b"kr-one."), 1);
    assert!(
        !contains(&seen, b"kr-again."),
        "and what was refused did not"
    );

    drop(client);
    wired.close().await;
}

/// The word the answer names as `provenance` on the wire, when it names one.
fn provenance_on_the_wire(answer: &kr_protocol::envelope::ParamsValue) -> Option<String> {
    answer
        .as_value()
        .as_map()
        .expect("an answer is a map")
        .get("provenance")
        .map(|member| member.as_text().expect("a word").to_owned())
}

/// KR-REQ-12.09: the answer to a write and to an interrupt records that the action reached the
/// application as terminal input, the route the action took and never a typed answer. A release
/// acts on the lease alone and records no provenance.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_answers_to_a_write_and_an_interrupt_say_terminal_input_and_a_release_says_nothing() {
    // The root program ignores the interrupt, which `exec` keeps for `cat`: an interrupt that ended
    // the program would end the session, and the release below would race that end.
    let wired = wired("stty raw -echo; trap '' INT; printf 'kr-ready.'; exec cat").await;
    retained_within(&wired.runtime, b"kr-ready.", LIVENESS_DEADLINE).await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let attachment_id = attach_over(&mut client, &wired, Some("xterm-256color")).await;
    let epoch = acquire_over(&mut client, &wired, attachment_id)
        .await
        .expect("acquires")
        .lease
        .epoch;

    let written = client
        .request(
            Method::InputWrite,
            &InputWriteParams {
                session_id: wired.session_id,
                attachment_id,
                epoch,
                sequence: kr_protocol::ids::InputSequence::new(0),
                input: InputContent::Bytes {
                    bytes: Bytes::new(b"kr-one.".to_vec()),
                },
            },
        )
        .await
        .expect("reaches the worker")
        .expect("accepted");
    assert_eq!(
        provenance_on_the_wire(&written).as_deref(),
        Some("terminal_input"),
        "the write's answer names terminal input on the wire"
    );
    let written: InputWriteResult = written.to_typed().expect("decodes");
    assert_eq!(
        written.provenance,
        Some(kr_protocol::broker::ActionProvenance::TerminalInput)
    );

    let interrupted = client
        .mutate(
            Method::InputInterrupt,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &kr_protocol::input::InputInterruptParams {
                session_id: wired.session_id,
                attachment_id,
                epoch,
                action: kr_protocol::input::InterruptAction::NativeInterrupt,
            },
        )
        .await
        .expect("reaches the worker")
        .expect("interrupts");
    assert_eq!(
        provenance_on_the_wire(&interrupted).as_deref(),
        Some("terminal_input"),
        "the interrupt's answer names terminal input on the wire"
    );
    let interrupted: kr_protocol::input::InputLeaseResult =
        interrupted.to_typed().expect("decodes");
    assert_eq!(
        interrupted.provenance,
        Some(kr_protocol::broker::ActionProvenance::TerminalInput)
    );
    assert_eq!(
        interrupted.lease.epoch, epoch,
        "the interrupt keeps the lease"
    );

    let released = client
        .mutate(
            Method::InputRelease,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &kr_protocol::input::InputReleaseParams {
                session_id: wired.session_id,
                attachment_id,
                epoch,
                after_input: None,
                fenced_report: false,
            },
        )
        .await
        .expect("reaches the worker")
        .expect("releases");
    assert_eq!(
        provenance_on_the_wire(&released),
        None,
        "the release's answer has no provenance member at all"
    );
    let released: kr_protocol::input::InputLeaseResult = released.to_typed().expect("decodes");
    assert_eq!(released.provenance, None);
    assert!(!released.lease.holder.is_present());

    drop(client);
    wired.close().await;
}

/// KR-REQ-23.36: an attachment without the input capability cannot type, whatever it holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_attachment_without_the_input_capability_cannot_write() {
    let wired = wired("stty raw -echo; printf 'kr-ready.'; exec cat").await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");

    let mut observer = terminal(wired.session_id, Some("xterm-256color"));
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    observer.requested = requested;
    let attached: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &observer,
        )
        .await
        .expect("reaches the worker")
        .expect("attaches")
        .to_typed()
        .expect("decodes");
    let attachment_id = attached.attachment.attachment_id;
    assert!(
        !attached
            .attachment
            .granted
            .contains(&AttachmentCapability::Input),
        "it asked to observe and nothing more"
    );

    let refused = client
        .mutate(
            Method::InputAcquire,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &InputAcquireParams {
                session_id: wired.session_id,
                attachment_id,
                expected_epoch: Nullable::null(),
            },
        )
        .await
        .expect("reaches the worker")
        .expect_err("an attachment identifier is not permission");
    // The refusal names the capability the attachment was not granted. What matters to the row is
    // that holding the identifier bought nothing: the lease is not handed to an attachment the
    // host never granted input to.
    assert_eq!(refused.code, ErrorCode::InvalidArgument);
    assert!(
        refused.message.contains("input"),
        "and it says which capability is missing: {}",
        refused.message
    );
    assert!(
        !wired.runtime.session().lease().holder.is_present(),
        "and the lease was not handed over"
    );

    drop(client);
    wired.close().await;
}

/// KR-REQ-08.65: a frame that is not this connection's business is refused rather than ignored.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_idle_connection_that_never_acquires_leaves_the_lease_where_it_was() {
    let wired = wired("stty raw -echo; printf 'kr-ready.'; exec cat").await;
    let mut holder = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let attached: kr_protocol::attachment::SessionAttachResult = holder
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &terminal(wired.session_id, Some("xterm-256color")),
        )
        .await
        .expect("reaches the worker")
        .expect("attaches")
        .to_typed()
        .expect("decodes");
    let lease: kr_protocol::input::InputAcquireResult = holder
        .mutate(
            Method::InputAcquire,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &InputAcquireParams {
                session_id: wired.session_id,
                attachment_id: attached.attachment.attachment_id,
                expected_epoch: Nullable::null(),
            },
        )
        .await
        .expect("reaches the worker")
        .expect("acquires")
        .to_typed()
        .expect("decodes");

    // A second connection attaches, subscribes and then does nothing at all.
    let mut idle = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let watching: kr_protocol::attachment::SessionAttachResult = idle
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &terminal(wired.session_id, Some("xterm-256color")),
        )
        .await
        .expect("reaches the worker")
        .expect("attaches")
        .to_typed()
        .expect("decodes");
    let mut streams = CanonicalSet::new();
    streams.insert(EventStream::Output);
    idle.request(
        Method::EventsSubscribe,
        &EventsSubscribeParams {
            session_id: wired.session_id,
            attachment_id: watching.attachment.attachment_id,
            streams,
            from_cursor: Nullable::null(),
        },
    )
    .await
    .expect("reaches the worker")
    .expect("subscribes");
    // It receives output, which is what watching is.
    let mut received = false;
    let started = tokio::time::Instant::now();
    let deadline = started + LIVENESS_DEADLINE;
    while tokio::time::Instant::now() < deadline {
        // A quiet moment is a busy machine rather than an answer, so only a connection that has
        // gone ends this before the deadline does.
        match tokio::time::timeout(Duration::from_secs(2), idle.recv()).await {
            Ok(Ok(ControlFrame::Notification(notification)))
                if notification.event_type.as_str() == "session.output" =>
            {
                received = true;
                break;
            }
            Ok(Ok(_)) | Err(_) => {}
            Ok(Err(_)) => break,
        }
    }
    assert!(
        received,
        "waited {:?} for the idle window to be shown the session",
        started.elapsed()
    );
    assert_eq!(
        wired.runtime.session().lease().epoch.get(),
        lease.lease.epoch.get(),
        "and it took nothing: an attached idle window does not seize the lease"
    );
    assert_eq!(
        wired.runtime.session().lease().holder.as_ref(),
        Some(&attached.attachment.attachment_id)
    );

    drop(holder);
    drop(idle);
    wired.close().await;
}

// ---------------------------------------------------------------------------------------------
// The writer's own expiry fence: authority that ends while a batch waits for the terminal.
// ---------------------------------------------------------------------------------------------

/// KR-REQ-08.62 and KR-REQ-08.64, in part.
///
/// The host checks a forwarded batch's authority deadline when it accepts it. That answer goes
/// stale: an accepted batch waits for the writer, and the writer waits for an application that
/// may not be reading. The deadline therefore travels with the bytes and is asked again at the
/// boundary that actually hands them over.
///
/// What this covers is that last boundary and nothing else. It says nothing about what a remote
/// write without the lease is answered with, about what a reconnection discards, or about the
/// dispatch lease a remote mutation needs.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_whose_authority_ran_out_while_it_waited_is_never_written() {
    let host = kr_ipc::testing::TempHost::create();
    // Raw mode with the echo off: what comes back is what the application received, not what the
    // line discipline repeated.
    let config = configuration(&host, "stty raw -echo; printf 'kr-ready.'; exec cat");
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let id = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    let held = session
        .acquire_input(id, connection(), None)
        .expect("the keys");
    let epoch = held.lease.epoch.get();

    // The machine's own continuous clock, driven by hand: a grant that runs out between the
    // moment a batch is accepted and the moment the terminal takes it is not something the real
    // clock can be asked to arrange.
    let clock = kr_ipc::clock::ManualSharedClock::new();
    let runtime = Arc::new(
        SessionRuntime::start(session, std::sync::Arc::new(clock.clone())).expect("starts"),
    );
    retained_within(&runtime, b"kr-ready.", Duration::from_secs(10)).await;
    let deadline = kr_ipc::clock::SharedClock::boot_elapsed_ms(&clock) + 1_000;

    // Inside the deadline, and delivered.
    {
        let mut session = runtime.session();
        session
            .write_input(id, epoch, 0, b"kr-inside", Some(deadline), Instant::now())
            .expect("accepted");
        runtime.flush_input();
    }
    let seen = retained_within(&runtime, b"kr-inside", Duration::from_secs(10)).await;
    assert!(
        contains(&seen, b"kr-inside"),
        "a batch written under authority that still stands reaches the application: {seen:?}"
    );

    // Accepted while the grant still stood, handed to the writer after it had run out. Two more
    // batches of the same epoch follow it, each under authority that has not run out.
    let first_dropped = u64::try_from(b"kr-expired".len()).expect("a count");
    let following = u64::try_from(b"kr-after-one".len() + b"kr-after-two".len()).expect("a count");
    {
        let mut session = runtime.session();
        session
            .write_input(id, epoch, 1, b"kr-expired", Some(deadline), Instant::now())
            .expect("accepted");
        clock.advance(Duration::from_secs(5));
        let later = kr_ipc::clock::SharedClock::boot_elapsed_ms(&clock) + 60_000;
        session
            .write_input(id, epoch, 2, b"kr-after-one", Some(later), Instant::now())
            .expect("accepted");
        session
            .write_input(id, epoch, 3, b"kr-after-two", Some(later), Instant::now())
            .expect("accepted");
        runtime.flush_input();
    }

    // The writer gives each entry back as it is done with it, whether it wrote the batch or not,
    // so the room's return says that it has met all three.
    let room = runtime.input().lock().input_room();
    until_the_room_holds(&room, kr_worker::input_room::Cost::default()).await;
    // The session's guard is held in this block only, so that none is held across the wait below.
    {
        let mut session = runtime.session();
        assert_eq!(
            session.input().lock().input_room().held(),
            kr_worker::input_room::Cost::default(),
            "the room the dropped batches held is given back, their entries as well as their bytes"
        );
        // The first of them was dropped at its deadline. What follows it in the epoch is not
        // written, whatever its own deadline: the application would get the end of what the
        // person typed without its beginning. All three stay counted against the lease until it
        // ends.
        assert_eq!(
            u64::try_from(session.input().lock().queued_lease_bytes().load()).expect("a count"),
            first_dropped + following,
            "the lease's share of the three stays until the lease ends"
        );
        let (_, fenced) = session
            .release_input(id, epoch, None)
            .expect("the holder releases");
        assert_eq!(
            fenced,
            first_dropped + following,
            "the end of the lease counts the dropped batch and what followed it"
        );

        // The next epoch is written. Its batch is echoed behind anything of the first that a
        // faulty writer had put in front of it, so the echo of this one settles what the first
        // did.
        let epoch = session
            .acquire_input(id, connection(), None)
            .expect("the holder takes the keys again")
            .lease
            .epoch
            .get();
        let later = kr_ipc::clock::SharedClock::boot_elapsed_ms(&clock) + 60_000;
        session
            .write_input(id, epoch, 0, b"kr-next", Some(later), Instant::now())
            .expect("accepted");
        runtime.flush_input();
    }
    let seen = retained_within(&runtime, b"kr-next", Duration::from_secs(10)).await;
    for dropped in [&b"kr-expired"[..], b"kr-after-one", b"kr-after-two"] {
        assert!(
            !contains(&seen, dropped),
            "nothing of the epoch after its first drop reaches the pseudo-terminal: {seen:?}"
        );
    }
    assert!(
        contains(&seen, b"kr-inside"),
        "what the epoch wrote before the drop stands: {seen:?}"
    );
    close_session(&runtime).await;
}

/// KR-REQ-08.62 and KR-REQ-08.64, in part.
///
/// The fence a drop puts up is the epoch's, not the session's. The first batch of the next epoch
/// is written under its own authority, and what the first epoch dropped stays with its count.
#[tokio::test(flavor = "multi_thread")]
async fn the_first_batch_of_the_next_epoch_is_written_after_an_epoch_dropped_one() {
    let (_host, runtime, clock, _session_id, holder, epoch) = echoing_session().await;
    let deadline = kr_ipc::clock::SharedClock::boot_elapsed_ms(&clock) + 1_000;
    {
        let mut session = runtime.session();
        session
            .write_input(
                holder,
                epoch,
                0,
                b"kr-expired",
                Some(deadline),
                Instant::now(),
            )
            .expect("accepted");
        clock.advance(Duration::from_secs(5));
        runtime.flush_input();
    }
    let room = runtime.input().lock().input_room();
    until_the_room_holds(&room, kr_worker::input_room::Cost::default()).await;
    let next = {
        let mut session = runtime.session();
        let (_, fenced) = session
            .release_input(holder, epoch, None)
            .expect("the holder releases");
        assert_eq!(
            fenced,
            u64::try_from(b"kr-expired".len()).expect("a count"),
            "the end of the epoch counts the dropped batch"
        );
        let next = session
            .acquire_input(holder, connection(), None)
            .expect("the holder takes the keys again")
            .lease
            .epoch
            .get();
        let later = kr_ipc::clock::SharedClock::boot_elapsed_ms(&clock) + 60_000;
        session
            .write_input(holder, next, 0, b"kr-next", Some(later), Instant::now())
            .expect("accepted");
        runtime.flush_input();
        next
    };
    assert!(next > epoch, "the keys came back as a new epoch");
    let seen = retained_within(&runtime, b"kr-next", Duration::from_secs(10)).await;
    assert!(
        !contains(&seen, b"kr-expired"),
        "the dropped batch was never written: {seen:?}"
    );
    close_session(&runtime).await;
}

/// KR-REQ-08.62 and KR-REQ-08.64, in part.
///
/// The fence a drop puts up is the same when the drop is the rest of a batch that the writer was
/// part way through. The application does not read, so the terminal takes only a little of the
/// frame; the frame's authority ends; the application then reads, and the writer abandons the
/// rest. The batch behind it, under authority that has not run out, is not written either, and the
/// end of the epoch counts the rest of the frame and the whole of that batch.
///
/// The application waits on a named pipe, which a Windows host cannot make this way.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn what_follows_a_batch_the_writer_abandons_part_way_is_not_written() {
    const FRAME: usize = 60_000;
    let host = kr_ipc::testing::TempHost::create();
    let kept = tempfile::tempdir().expect("a directory for the pipe");
    let go = kept.path().join("go");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&go)
            .status()
            .expect("mkfifo runs")
            .success(),
        "the pipe for the application was made"
    );
    let config = configuration(
        &host,
        &format!(
            "stty raw -echo; printf 'kr-ready.'; read go < {}; exec cat",
            kr_worker::testing::shell_quoted(&go)
        ),
    );
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let id = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    let epoch = session
        .acquire_input(id, connection(), None)
        .expect("the keys")
        .lease
        .epoch
        .get();
    let clock = kr_ipc::clock::ManualSharedClock::new();
    let runtime = Arc::new(
        SessionRuntime::start(session, std::sync::Arc::new(clock.clone())).expect("starts"),
    );
    retained_within(&runtime, b"kr-ready.", Duration::from_secs(10)).await;
    let deadline = kr_ipc::clock::SharedClock::boot_elapsed_ms(&clock) + 1_000;
    let frame = [b'q'; FRAME];
    {
        let mut session = runtime.session();
        session
            .write_input(id, epoch, 0, &frame, Some(deadline), Instant::now())
            .expect("accepted");
        session
            .write_input(
                id,
                epoch,
                1,
                b"kr-after",
                Some(deadline + 60_000),
                Instant::now(),
            )
            .expect("accepted");
        runtime.flush_input();
    }

    // The writer is part way through the frame once the lease's count has fallen below the whole.
    let queued = runtime.input().lock().queued_lease_bytes();
    let whole = FRAME + b"kr-after".len();
    tokio::time::timeout(LIVENESS_DEADLINE, async {
        while queued.load() >= whole {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the terminal took a first piece of the frame");
    clock.advance(Duration::from_secs(5));
    let pipe = go.clone();
    tokio::task::spawn_blocking(move || std::fs::write(pipe, b"go\n"))
        .await
        .expect("the write ran")
        .expect("the application was let go");
    let room = runtime.input().lock().input_room();
    until_the_room_holds(&room, kr_worker::input_room::Cost::default()).await;

    let left = u64::try_from(queued.load()).expect("a count");
    assert!(
        left > u64::try_from(b"kr-after".len()).expect("a count")
            && left < u64::try_from(whole).expect("a count"),
        "the rest of the frame and the batch behind it stay counted: {left}"
    );
    let (_, fenced) = runtime
        .session()
        .release_input(id, epoch, None)
        .expect("the holder releases");
    assert_eq!(fenced, left, "the end of the epoch counts all of it");

    // The next epoch's batch is echoed behind anything of the first that a faulty writer wrote.
    {
        let mut session = runtime.session();
        let next = session
            .acquire_input(id, connection(), None)
            .expect("the holder takes the keys again")
            .lease
            .epoch
            .get();
        let later = kr_ipc::clock::SharedClock::boot_elapsed_ms(&clock) + 60_000;
        session
            .write_input(id, next, 0, b"kr-next", Some(later), Instant::now())
            .expect("accepted");
        runtime.flush_input();
    }
    let seen = retained_within(&runtime, b"kr-next", LIVENESS_DEADLINE).await;
    assert!(
        !contains(&seen, b"kr-after"),
        "nothing of the epoch after the abandoned batch reaches the pseudo-terminal"
    );
    close_session(&runtime).await;
}

/// The device-status question an application asks, and the answer the host owes it.
const STATUS_QUESTION: &[u8] = b"\x1b[5n";
const STATUS_ANSWER: &[u8] = b"\x1b[0n";

/// Returns how many answers the terminal's writer has written.
///
/// A pseudo-terminal whose input queue is nearly full takes part of an answer, and the writer
/// finishes it in a second write, so each of the two records holds half of it. The answers are
/// therefore counted over what the writer wrote as one stream, never within each record.
fn answers_written(writes: &[kr_worker::testing::TerminalWrite]) -> usize {
    count(&written_stream(writes), STATUS_ANSWER)
}

/// Returns what the terminal's writer wrote, in the order it wrote it, as one stream.
fn written_stream(writes: &[kr_worker::testing::TerminalWrite]) -> Vec<u8> {
    writes
        .iter()
        .flat_map(|write| write.bytes.iter().copied())
        .collect()
}

/// An answer that the terminal took in two parts is one answer written: the count reads all of
/// them, where a count within each record reads one fewer.
#[test]
fn an_answer_the_terminal_took_in_two_parts_is_counted_once() {
    let record = |bytes: &[u8]| kr_worker::testing::TerminalWrite {
        at: Instant::now(),
        bytes: bytes.to_vec(),
        of_a_lease: false,
    };
    let writes = [record(b"\x1b[0n\x1b[0"), record(b"n"), record(b"\x1b[0n")];
    assert_eq!(
        answers_written(&writes),
        3,
        "the second answer was taken in two parts and is written"
    );
}

/// Says what the terminal's writer has written, for the message of a case that waits for answers
/// to reach the application and does not see them.
///
/// Each record is what one write call took. A terminal that takes only part of an answer, as a
/// pseudo-terminal whose input queue is nearly full does, leaves the answer in two records, so the
/// report counts answers in each record and over the records joined in order, and names every
/// record that ends inside an answer.
fn writes_report(writes: &[kr_worker::testing::TerminalWrite]) -> String {
    let stream = written_stream(writes);
    let in_each_write: usize = writes
        .iter()
        .map(|write| count(&write.bytes, STATUS_ANSWER))
        .sum();
    let over_the_stream = answers_written(writes);
    let mut ends_inside_an_answer = Vec::new();
    let mut other_lengths = Vec::new();
    let mut end = 0_usize;
    for (index, write) in writes.iter().enumerate() {
        end += write.bytes.len();
        if write.bytes.len() != STATUS_ANSWER.len() {
            other_lengths.push((index, write.bytes.len()));
        }
        // An answer that begins `back` bytes before this record's end and ends after it.
        let straddled = (1..STATUS_ANSWER.len()).any(|back| {
            end.checked_sub(back).is_some_and(|start| {
                stream.get(start..start + STATUS_ANSWER.len()) == Some(STATUS_ANSWER)
            })
        });
        if straddled {
            ends_inside_an_answer.push(index);
        }
    }
    format!(
        "{} writes took {} bytes; answers counted in each write {in_each_write}, over the joined \
         stream {over_the_stream}; writes that end inside an answer {ends_inside_an_answer:?}; \
         writes of another length than an answer {:?}",
        writes.len(),
        stream.len(),
        &other_lengths[..other_lengths.len().min(8)],
    )
}

/// The report counts an answer that the terminal took in two parts once over the joined records,
/// and names the record that ends inside it.
#[test]
fn the_writes_report_finds_an_answer_that_two_records_split() {
    let record = |bytes: &[u8]| kr_worker::testing::TerminalWrite {
        at: Instant::now(),
        bytes: bytes.to_vec(),
        of_a_lease: false,
    };
    let report = writes_report(&[record(b"\x1b[0n\x1b["), record(b"0n\x1b[0n")]);
    assert!(
        report.contains("answers counted in each write 2, over the joined stream 3"),
        "{report}"
    );
    assert!(
        report.contains("end inside an answer [0]"),
        "the first record ends inside an answer: {report}"
    );
}

/// Says where the response lane, the room and the pump's flag stand, for the message of a case
/// that waits for an answer to come out of the lane.
///
/// The deadline is the lane's own reading of when its first answer lapses, which is what the pump
/// is told; the pump's own record of it is not readable from here. The room's counts are atomic,
/// so a pass of the pump that holds the input domain does not keep them from being read, and what
/// takes the domain or the session is read after, one lock at a time.
fn lane_and_room_report(
    runtime: &Arc<SessionRuntime>,
    room: &kr_worker::input_room::InputRoom,
    clock: &kr_ipc::clock::ManualSharedClock,
) -> String {
    let flag = runtime.input().lock().replies_waiting();
    let gate = runtime.input().lock().lane_gate();
    let writer_dropped = runtime.input().lock().replies_dropped();
    let unwritten = runtime
        .input()
        .lock()
        .unwritten_replies()
        .load(std::sync::atomic::Ordering::Acquire);
    let pump_stop_armed = runtime.input().pump_hold().is_armed();
    let writer_stop_armed = runtime.input().writer_hold().is_armed();
    let (pending, deadline, lane_dropped) = {
        let session = runtime.session();
        let engine = session.engine();
        (
            engine.replies_pending(),
            engine.next_reply_expiry_ms(),
            engine.replies_expired(),
        )
    };
    format!(
        "the flag says answers wait: {flag}; the gate {gate:?} allows a write: {}; the lane \
         holds an answer: {pending}, its first deadline {deadline:?} at the lane clock {}; the \
         room holds {:?}, of it {} answers, promises {:?}; answers unwritten {unwritten}; \
         dropped by the writer {writer_dropped}, by the lane {lane_dropped}; the pump's stop is \
         armed: {pump_stop_armed}, the writer's stop: {writer_stop_armed}",
        gate.allows_write(),
        kr_ipc::clock::SharedClock::boot_elapsed_ms(clock),
        room.held(),
        room.held_replies(),
        room.promised(),
    )
}

/// A running session whose application echoes its input, with its continuous clock in the test's
/// hands, and the attachment that holds its input lease.
async fn echoing_session() -> (
    kr_ipc::testing::TempHost,
    Arc<SessionRuntime>,
    kr_ipc::clock::ManualSharedClock,
    SessionId,
    AttachmentId,
    u64,
) {
    running_session("stty raw -echo; printf 'kr-ready.'; exec cat").await
}

/// As [`echoing_session`], for an application that reads its input and writes nothing, so that
/// nothing the application does reaches the session while a case waits.
async fn silent_session() -> (
    kr_ipc::testing::TempHost,
    Arc<SessionRuntime>,
    kr_ipc::clock::ManualSharedClock,
    SessionId,
    AttachmentId,
    u64,
) {
    running_session("stty raw -echo; printf 'kr-ready.'; exec cat > /dev/null").await
}

/// A running session of the program `script`, with its continuous clock in the test's hands, and
/// the attachment that holds its input lease. The program prints `kr-ready.` when it is there.
async fn running_session(
    script: &str,
) -> (
    kr_ipc::testing::TempHost,
    Arc<SessionRuntime>,
    kr_ipc::clock::ManualSharedClock,
    SessionId,
    AttachmentId,
    u64,
) {
    let host = kr_ipc::testing::TempHost::create();
    // Raw mode with the echo off: what comes back is what the application received.
    let mut config = configuration(&host, script);
    // The one continuous clock of the session, in the test's hands: the response lane sets an
    // answer's own deadline from it and the writer reads it, so a test that moves it moves both.
    let clock = kr_ipc::clock::ManualSharedClock::new();
    config.time.continuous = Arc::new(clock.clone());
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let holder = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    let epoch = session
        .acquire_input(holder, connection(), None)
        .expect("the keys")
        .lease
        .epoch
        .get();
    let runtime = Arc::new(
        SessionRuntime::start(session, std::sync::Arc::new(clock.clone())).expect("starts"),
    );
    retained_within(&runtime, b"kr-ready.", LIVENESS_DEADLINE).await;
    (host, runtime, clock, session_id, holder, epoch)
}

/// As [`silent_session`], for a managed session whose root editor is PowerShell's, qualified and
/// with its hooks active, that has not begun a read. A case sends the editor the events it needs
/// through [`the_editor_enters`] and [`the_editor_leaves`].
#[cfg(not(windows))]
async fn powershell_root_session() -> (
    kr_ipc::testing::TempHost,
    Arc<SessionRuntime>,
    kr_ipc::clock::ManualSharedClock,
    SessionId,
    AttachmentId,
    u64,
) {
    use kr_protocol::ids::{InputLeaseEpoch, RequestId};
    use kr_protocol::root::PromptGeneration;
    use kr_shell_integration::contract::events::{BridgeEvent, HooksActivated};
    use kr_shell_integration::contract::fence::LeaseView;
    use kr_shell_integration::contract::qualification::ShellKind;

    let host = kr_ipc::testing::TempHost::create();
    let mut config = configuration(
        &host,
        "stty raw -echo; printf 'kr-ready.'; exec cat > /dev/null",
    );
    config.shell_mode = ShellMode::Managed;
    let clock = kr_ipc::clock::ManualSharedClock::new();
    config.time.continuous = Arc::new(clock.clone());
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    session.install_fence(kr_worker::fence::FenceDriver::new(
        session_id,
        LeaseView::unheld(InputLeaseEpoch::new(0)),
        Arc::new(kr_transport::clock::ManualClock::new()),
    ));
    {
        let mut driver = session.fence_mut().expect("a driver");
        assert!(driver.registered(ShellKind::PowerShell, "psreadline-2.3"));
        let _ = driver.bridge_event(
            RequestId::new(1),
            &BridgeEvent::HooksActivated(HooksActivated {
                session_id,
                prompt_generation: PromptGeneration::new(1),
                modules: Vec::new(),
            }),
        );
        assert!(driver.phase().reports_ready());
    }
    let holder = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    let epoch = session
        .acquire_input(holder, connection(), None)
        .expect("the keys")
        .lease
        .epoch
        .get();
    let runtime = Arc::new(
        SessionRuntime::start(session, std::sync::Arc::new(clock.clone())).expect("starts"),
    );
    retained_within(&runtime, b"kr-ready.", LIVENESS_DEADLINE).await;
    (host, runtime, clock, session_id, holder, epoch)
}

/// The root editor of [`powershell_root_session`] starts a read, and is owed the reply to its
/// cursor question: the lane keeps every other answer behind that reply.
#[cfg(not(windows))]
fn the_editor_enters(runtime: &Arc<SessionRuntime>, session_id: SessionId) {
    use kr_protocol::ids::RequestId;
    use kr_protocol::root::{
        CwdRevision, EditorBufferRevision, EditorKeymap, EditorState, PendingReaderInput,
        PromptGeneration, ReaderContext, ReaderRevision, RootEditorEnterParams,
    };
    use kr_shell_integration::contract::events::BridgeEvent;

    let event = BridgeEvent::EditorEnter(RootEditorEnterParams {
        session_id,
        root_process: kr_ipc::identity::current_process_start_identity().expect("this process"),
        prompt_generation: PromptGeneration::new(1),
        reader_revision: ReaderRevision::new(1),
        reader_context: ReaderContext::Primary,
        editor: EditorState {
            buffer_empty: true,
            buffer_revision: EditorBufferRevision::new(1),
            keymap: EditorKeymap::Emacs,
            pending: PendingReaderInput::NONE,
        },
        cwd_revision: CwdRevision::new(1),
    });
    let _ = runtime.drive_fence(|driver| driver.bridge_event(RequestId::new(2), &event));
}

/// The root editor of [`powershell_root_session`] returns a line. It is owed no cursor report any
/// more, and none came.
///
/// Returns the deadline that the pass which ended the hold left for the pump, as
/// [`the_hold_ends_by`] reads it.
#[cfg(not(windows))]
fn the_editor_leaves(runtime: &Arc<SessionRuntime>, session_id: SessionId) -> Option<u64> {
    use kr_protocol::root::{
        EditorLeaveReason, PromptGeneration, ReaderRevision, RootEditorLeaveParams,
    };
    use kr_shell_integration::contract::events::BridgeEvent;

    the_hold_ends_by(
        runtime,
        &BridgeEvent::EditorLeave(RootEditorLeaveParams {
            session_id,
            prompt_generation: PromptGeneration::new(1),
            reader_revision: ReaderRevision::new(1),
            reason: EditorLeaveReason::CommandAccepted,
        }),
    )
}

/// The root editor of [`powershell_root_session`] reports itself idle, which it does once it is
/// reading keys. It is owed no cursor report any more, and none came.
///
/// Returns the deadline that the pass which ended the hold left for the pump, as
/// [`the_hold_ends_by`] reads it.
#[cfg(not(windows))]
fn the_editor_idles(runtime: &Arc<SessionRuntime>, session_id: SessionId) -> Option<u64> {
    use kr_protocol::root::{
        CwdRevision, EditorBufferRevision, EditorKeymap, EditorState, KeyQueueSnapshot,
        PendingReaderInput, PromptGeneration, ReaderContext, ReaderRevision,
    };
    use kr_shell_integration::contract::events::{BridgeEvent, ReaderIdle};

    the_hold_ends_by(
        runtime,
        &BridgeEvent::ReaderIdle(ReaderIdle {
            session_id,
            prompt_generation: PromptGeneration::new(1),
            reader_revision: ReaderRevision::new(1),
            reader_context: ReaderContext::Primary,
            snapshot: KeyQueueSnapshot::drained(),
            editor: EditorState {
                buffer_empty: true,
                buffer_revision: EditorBufferRevision::new(1),
                keymap: EditorKeymap::Emacs,
                pending: PendingReaderInput::NONE,
            },
            cwd_revision: CwdRevision::new(1),
        }),
    )
}

/// Gives the root editor's machine one event that ends the cursor hold, and returns the deadline
/// that the pass over the lane left for the pump to wake at.
///
/// The event and the read are in one hold of the session. The pump takes the session for every
/// pass it makes, so none of its passes can come between the pass that the event makes and the
/// read: the value is the one that this pass wrote, whatever the pump does before or after.
#[cfg(not(windows))]
fn the_hold_ends_by(
    runtime: &Arc<SessionRuntime>,
    event: &kr_shell_integration::contract::events::BridgeEvent,
) -> Option<u64> {
    use kr_protocol::ids::RequestId;

    let mut session = runtime.session();
    let _ = session
        .stimulate_fence(|driver| driver.bridge_event(RequestId::new(2), event))
        .expect("a driver");
    let published = session.published_reply_expiry();
    runtime.flush_input();
    published
}

/// KR-REQ-08.48: a takeover ends the keystrokes of the lease that was taken, and not the host's
/// answer to the application.
///
/// The writer is the last boundary before the application, and a batch can wait in front of it.
/// Here a keystroke of the first holder and the host's answer to a question the application asked
/// reach the writer after another attachment has taken the lease. The keystroke belongs to an
/// epoch that has ended and is not written. The answer belongs to no lease: it needs none, never
/// acquires one, and nothing else can give the application what it asked for.
#[tokio::test(flavor = "multi_thread")]
async fn a_takeover_stops_the_keystrokes_waiting_for_the_terminal_and_not_the_hosts_answer() {
    let (_host, runtime, _clock, session_id, holder, epoch) = echoing_session().await;

    let (taker, taken_epoch) = {
        let mut session = runtime.session();
        session
            .write_input(holder, epoch, 0, b"kr-stale", None, Instant::now())
            .expect("accepted under the lease then in force");
        session
            .ingest_output(STATUS_QUESTION)
            .expect("the session accepts output");
        let taker = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
        let taken = session
            .acquire_input(taker, connection(), None)
            .expect("the takeover is granted");
        runtime.flush_input();
        (taker, taken.lease.epoch.get())
    };

    // A keystroke of the new holder behind them. The writer is serial and the application echoes in
    // order, so once this has come back, what was in front of it has come back or was never written.
    {
        let mut session = runtime.session();
        session
            .write_input(taker, taken_epoch, 0, b"kr-after", None, Instant::now())
            .expect("the new holder types");
        runtime.flush_input();
    }
    let seen = retained_within(&runtime, b"kr-after", LIVENESS_DEADLINE).await;
    assert!(
        contains(&seen, STATUS_ANSWER),
        "the host's answer was dropped when the lease moved: {:?}",
        String::from_utf8_lossy(&seen)
    );
    assert!(
        !contains(&seen, b"kr-stale"),
        "the keystrokes of the lease that was taken reached the application: {:?}",
        String::from_utf8_lossy(&seen)
    );
    // The answer took one of the places that the host's own answers share, and the writer gives it
    // back with the entry once it has written it.
    let room = runtime.input().lock().input_room();
    tokio::time::timeout(LIVENESS_DEADLINE, async {
        while room.held_replies() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the writer gave back the answer's place in the room");
    close_session(&runtime).await;
}

/// KR-REQ-08.49: the host answers 256 questions a second, and the places those answers took in the
/// room are free again once the terminal's writer has written them.
///
/// A full second's questions are asked at once and every answer is written. A question asked once
/// the clock has moved a second is then answered too. A place that the writer did not give back
/// would hold the answer out for good, whatever the rate allowed.
#[tokio::test(flavor = "multi_thread")]
async fn the_answers_a_writer_has_written_leave_their_share_free_for_the_next_second() {
    let (_host, runtime, clock, _session_id, holder, epoch) = echoing_session().await;
    let room = runtime.input().lock().input_room();

    {
        let mut session = runtime.session();
        session
            .ingest_output(&STATUS_QUESTION.repeat(256))
            .expect("the session accepts output");
        runtime.flush_input();
    }
    until_the_room_holds(&room, kr_worker::input_room::Cost::default()).await;
    // The writer gives back the entries, the bytes and the answers' places in separate steps.
    tokio::time::timeout(LIVENESS_DEADLINE, async {
        while room.held_replies() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the places of the answers the writer wrote are given back");

    {
        clock.advance(Duration::from_secs(1));
        let mut session = runtime.session();
        session
            .ingest_output(STATUS_QUESTION)
            .expect("the session accepts output");
        // The writer is serial and the application echoes in order, so once this key has come
        // back, every answer in front of it has come back or was never written.
        session
            .write_input(holder, epoch, 0, b"kr-end", None, Instant::now())
            .expect("the holder types");
        runtime.flush_input();
    }
    let seen = retained_within(&runtime, b"kr-end", LIVENESS_DEADLINE).await;
    assert_eq!(
        count(&seen, STATUS_ANSWER),
        257,
        "the question of the next second is answered beside the 256 of the first"
    );
    close_session(&runtime).await;
}

/// KR-REQ-08.48 and KR-REQ-08.49: answers held behind an open paste are all written when it ends,
/// though more of them wait than the places the host's answers share in the room.
///
/// 256 questions are asked inside the paste, one more a second later, and the paste ends before
/// two seconds have passed since the first. All 257 answers are inside the rate, the deadline and
/// the byte bounds, so all 257 reach the application. The share is 256 places: the answer past it
/// waits in the response lane for a place and is written when the writer has given one back, and
/// nothing asks for it again.
#[tokio::test(flavor = "multi_thread")]
async fn answers_held_behind_a_paste_are_all_written_when_it_ends_though_more_than_the_share_waits()
{
    // The application writes nothing, so what brings the last answer out of the lane is the room
    // that the writer gives back and not output from the application.
    let (_host, runtime, clock, _session_id, holder, epoch) = silent_session().await;

    {
        let mut session = runtime.session();
        session
            .ingest_output(b"\x1b[?2004h")
            .expect("the session accepts output");
        session
            .write_input(holder, epoch, 0, b"\x1b[200~pasted", None, Instant::now())
            .expect("the paste opens");
        runtime.flush_input();
        session
            .ingest_output(&STATUS_QUESTION.repeat(256))
            .expect("the session accepts output");
        clock.advance(Duration::from_secs(1));
        session
            .ingest_output(STATUS_QUESTION)
            .expect("the session accepts output");
        session
            .write_input(holder, epoch, 1, b"\x1b[201~", None, Instant::now())
            .expect("the paste ends");
        session.pump_replies();
        runtime.flush_input();
    }
    // The last answer is written once the writer has given back a place for it, a moment after
    // the first 256 are written, so the wait is for all of them.
    let written = || answers_written(&runtime.input().terminal_writes());
    tokio::time::timeout(Duration::from_secs(20), async {
        while written() < 257 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "the writer wrote {} of the 257 answers the rate allowed",
            written()
        )
    });
    close_session(&runtime).await;
}

/// KR-REQ-08.48 and KR-REQ-08.49: the room that the writer gives back between the pump's reading
/// of it and its saying that answers wait still brings the answer out of the lane.
///
/// The share of the host's answers is full and the writer holds all of them; one more answer
/// waits in the lane behind the first bytes of a key sequence that a person has begun. The pass of
/// the pump that its arrival asks for finds the gate shut, and is held and let go before anything
/// else begins. The recogniser's timer forwards the held bytes at their deadline, which opens the
/// gate and asks the pump to look: the first pass after the gate opens.
/// That pass reads no room. Before it goes on, the writer writes every batch it holds, the
/// forwarded bytes among them, and each give-back finds nothing to wake. Nothing else happens
/// afterwards: the application writes nothing and nobody types. The answer must reach the
/// application all the same.
#[tokio::test(flavor = "multi_thread")]
async fn room_given_back_between_the_pumps_reading_and_its_waiting_still_brings_the_answer_out() {
    let (_host, runtime, clock, _session_id, holder, epoch) = silent_session().await;
    let room = runtime.input().lock().input_room();
    let (writer_stopped, release_writer) = runtime.input().writer_hold().arm();
    let (timer_arrived, release_timer) = runtime.pause_the_timer_at_its_deadline();

    let (early_stopped, release_early) = {
        let mut session = runtime.session();
        session
            .ingest_output(b"\x1b[?2004h")
            .expect("the session accepts output");
        session
            .ingest_output(&STATUS_QUESTION.repeat(256))
            .expect("the session accepts output");
        runtime.flush_input();
        // The first bytes of the sequence that opens a paste, and no more: the recogniser holds
        // them, and an answer written now would land inside what the application reads as one key.
        session
            .write_input(holder, epoch, 0, b"\x1b[20", None, Instant::now())
            .expect("the first bytes of a key sequence are held");
        runtime.flush_input();
        clock.advance(Duration::from_secs(1));
        session
            .ingest_output(STATUS_QUESTION)
            .expect("the session accepts output");
        // The 257th answer's deadline is new, so the pump is asked for one pass of its own, with
        // the gate shut by the held bytes. That pass takes the session when this block ends and is
        // the first to reach the stop: nothing else has asked the pump for anything.
        runtime.input().pump_hold().arm_blocking()
    };
    // The early pass is held and let go before anything else begins, so that no pass of the pump
    // is on its way when the stop is armed again for the pass after the gate opens.
    tokio::time::timeout(Duration::from_secs(20), early_stopped)
        .await
        .expect("the pump's pass for the new deadline reads the room")
        .expect("the early stop fires");
    drop(release_early);
    // The input domain is free again only once that pass has made its last change to it, so the
    // flag read here is the one it left: the gate is shut, so no answer is waiting to be let out.
    assert!(
        !runtime.input().lock().replies_waiting(),
        "the early pass finds the gate shut and leaves the flag down"
    );
    tokio::time::timeout(Duration::from_secs(20), writer_stopped)
        .await
        .expect("the writer takes the first batch")
        .expect("the writer's stop fires");
    tokio::time::timeout(Duration::from_secs(20), timer_arrived)
        .await
        .expect("the held bytes reach their deadline")
        .expect("the timer's stop fires");
    assert_eq!(
        room.held_replies(),
        256,
        "the host's answers fill their share"
    );
    assert!(
        runtime.session().engine().replies_pending(),
        "the 257th waits in the lane, behind the held bytes"
    );
    assert!(
        !runtime.input().lock().replies_waiting(),
        "and the flag is down: the last pass found the gate shut"
    );

    // The timer forwards the held bytes and asks the pump to look. The pump's pass is stopped
    // after it has read the room, which is full, and before it says that answers wait.
    let (pump_stopped, release_pump) = runtime.input().pump_hold().arm_blocking();
    release_timer.send(()).expect("the timer goes on");
    tokio::time::timeout(Duration::from_secs(20), pump_stopped)
        .await
        .expect("the pump reads the room")
        .expect("the pump's stop fires");
    // What the room counted when the pass stood. The pass owns the input domain and the session
    // until it is let go, so nothing here may take either: the counts are atomic. Frames beyond the
    // 256 answers say that the timer had forwarded the held bytes, so that the pass that stands
    // is the one after the gate opened.
    let at_the_stop = format!(
        "held {:?}, of it {} answers, promises {:?}",
        room.held(),
        room.held_replies(),
        room.promised()
    );
    drop(release_writer);
    // The writer writes every answer and the forwarded bytes, and gives back what each held.
    tokio::time::timeout(Duration::from_secs(20), async {
        while room.held() != kr_worker::input_room::Cost::default() || room.held_replies() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the writer writes every batch it holds");
    drop(release_pump);

    // The last answer is written once something has brought it out of the lane: the pump's own
    // pass cannot, because it read the room before the writer gave it back.
    let written = || answers_written(&runtime.input().terminal_writes());
    tokio::time::timeout(Duration::from_secs(20), async {
        while written() < 257 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "the writer wrote {} of the 257 answers, and the room is free. Now: {}. {}. When the \
             pump's pass stood: {at_the_stop}",
            written(),
            writes_report(&runtime.input().terminal_writes()),
            lane_and_room_report(&runtime, &room, &clock),
        )
    });
    close_session(&runtime).await;
}

/// KR-REQ-08.48 and KR-REQ-08.49: an answer that waits in the lane for room is dropped at its own
/// deadline, and the drop is recorded, though room never comes back and nothing else happens.
///
/// The share of the host's answers is full and the writer holds all of them, so room does not
/// return. One more answer waits in the lane. Its deadline passes with no output from the
/// application, no key from a person, and no write from the writer: nothing but the clock moves.
/// The answer must not wait on past its deadline with no record of it.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_that_waits_for_room_is_dropped_at_its_deadline_with_nothing_else_happening() {
    let (_host, runtime, clock, _session_id, _holder, _epoch) = silent_session().await;
    let (writer_stopped, release_writer) = runtime.input().writer_hold().arm();
    let (timer_ended, release_pump) = runtime.input().pause_the_pump_at_its_timer();

    {
        let mut session = runtime.session();
        session
            .ingest_output(&STATUS_QUESTION.repeat(256))
            .expect("the session accepts output");
        runtime.flush_input();
        clock.advance(Duration::from_secs(1));
        session
            .ingest_output(STATUS_QUESTION)
            .expect("the session accepts output");
    }
    tokio::time::timeout(Duration::from_secs(20), writer_stopped)
        .await
        .expect("the writer takes the first batch")
        .expect("the writer's stop fires");
    {
        let session = runtime.session();
        assert!(
            session.engine().replies_pending(),
            "the 257th answer waits in the lane for room"
        );
        assert_eq!(session.engine().replies_expired(), 0);
    }

    // The pass that left the answer waiting told the pump its deadline, and the pump has since
    // had its pass and is waiting for that deadline: its timer ends only then. The lane's clock
    // has not moved, so a pass that the notice woke would have found the answer in time, and the
    // drop that follows is the pump's own wake at the deadline.
    tokio::time::timeout(Duration::from_secs(20), timer_ended)
        .await
        .expect("the pump waits for the answer's deadline, and its timer ends")
        .expect("the pump's stop fires");
    assert_eq!(runtime.session().engine().replies_expired(), 0);
    // Two seconds and a little more after the answer was offered.
    clock.advance(Duration::from_millis(2_100));
    drop(release_pump);
    tokio::time::timeout(Duration::from_secs(10), async {
        while runtime.session().engine().replies_expired() == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the answer is dropped at its deadline, and the drop is recorded");
    {
        let session = runtime.session();
        assert_eq!(session.engine().replies_expired(), 1);
        assert!(
            !session.engine().replies_pending(),
            "an answer past its deadline is not kept"
        );
    }
    drop(release_writer);
    close_session(&runtime).await;
}

/// KR-REQ-08.49: the pump looks at the lane's own clock before it gives up on an answer's deadline,
/// so a timer that ends while that clock still reads the deadline does not leave the answer
/// standing past it.
///
/// The lane drops an answer at a reading later than its deadline, and the pump's timer runs on
/// another clock, which on some platforms is ahead of the lane's by a step of up to about sixteen
/// milliseconds. Here the lane's clock stands at the deadline itself when the pump's timer ends,
/// and again when it ends a second time. The clock then moves on, and that is all that happens:
/// nothing notifies the pump.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_is_dropped_when_the_lanes_clock_passes_its_deadline_after_the_timer_found_it_there()
 {
    let (_host, runtime, clock, _session_id, _holder, _epoch) = silent_session().await;
    let (writer_stopped, release_writer) = runtime.input().writer_hold().arm();
    let (timer_ended, release_pump) = runtime.input().pause_the_pump_at_its_timer();

    {
        let mut session = runtime.session();
        session
            .ingest_output(&STATUS_QUESTION.repeat(256))
            .expect("the session accepts output");
        runtime.flush_input();
        clock.advance(Duration::from_secs(1));
        // Offered at one second, so its deadline is at three.
        session
            .ingest_output(STATUS_QUESTION)
            .expect("the session accepts output");
    }
    tokio::time::timeout(Duration::from_secs(20), writer_stopped)
        .await
        .expect("the writer takes the first batch")
        .expect("the writer's stop fires");
    // The lane's clock stands at the deadline, not past it, whenever the pump's timer ends.
    clock.advance(Duration::from_secs(2));
    tokio::time::timeout(Duration::from_secs(20), timer_ended)
        .await
        .expect("the pump's timer ends")
        .expect("the pump's stop fires");
    {
        let session = runtime.session();
        assert!(session.engine().replies_pending());
        assert_eq!(
            session.engine().replies_expired(),
            0,
            "at the deadline itself an answer has not lapsed"
        );
    }
    // The pump has not given the deadline up: it waits for it again, and its timer ends a second
    // time with the lane's clock still at the deadline.
    let (timer_ended_again, release_again) = runtime.input().pause_the_pump_at_its_timer();
    drop(release_pump);
    tokio::time::timeout(Duration::from_secs(20), timer_ended_again)
        .await
        .expect("the pump waits for the deadline again, and its timer ends a second time")
        .expect("the pump's stop fires");
    assert_eq!(
        runtime.session().engine().replies_expired(),
        0,
        "at the deadline itself an answer has still not lapsed"
    );

    // Nothing notifies the pump from here on: the lane's clock moves, and that is all.
    clock.advance(Duration::from_millis(1));
    drop(release_again);
    tokio::time::timeout(Duration::from_secs(10), async {
        while runtime.session().engine().replies_expired() == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect(
        "the answer is dropped once the lane's clock passes its deadline, and the drop is recorded",
    );
    assert!(!runtime.session().engine().replies_pending());
    drop(release_writer);
    close_session(&runtime).await;
}

/// KR-REQ-08.49: room that the writer gives back wakes the pump for the answers that wait for it,
/// when the pump's pass after the answer began to wait found none and nothing else happens.
///
/// The share of the host's answers is full and the writer is held, so one more answer waits in
/// the lane. The pump looks at the lane once, reads no room, and its pass ends. The writer is
/// then let go, writes everything and gives its places back. The lane's clock stands still, so
/// the answer's deadline brings no second look: only the writer's wake can bring the answer out.
#[tokio::test(flavor = "multi_thread")]
async fn room_given_back_after_the_pumps_pass_has_ended_brings_the_waiting_answer_out() {
    let (_host, runtime, clock, _session_id, _holder, _epoch) = silent_session().await;
    let (writer_stopped, release_writer) = runtime.input().writer_hold().arm();

    let (pump_stopped, release_pump) = {
        let mut session = runtime.session();
        session
            .ingest_output(&STATUS_QUESTION.repeat(256))
            .expect("the session accepts output");
        runtime.flush_input();
        clock.advance(Duration::from_secs(1));
        session
            .ingest_output(STATUS_QUESTION)
            .expect("the session accepts output");
        // The pump's pass that follows the answer's first wait takes the session when this block
        // ends: it is the first pass to reach the stop.
        runtime.input().pump_hold().arm_blocking()
    };
    tokio::time::timeout(Duration::from_secs(20), writer_stopped)
        .await
        .expect("the writer takes the first batch")
        .expect("the writer's stop fires");
    // The pump holds the session while it stands here, so nothing takes it until it is let go.
    tokio::time::timeout(Duration::from_secs(20), pump_stopped)
        .await
        .expect("the pump's pass reads the room")
        .expect("the pump's stop fires");
    drop(release_pump);
    drop(release_writer);

    let written = || answers_written(&runtime.input().terminal_writes());
    tokio::time::timeout(Duration::from_secs(20), async {
        while written() < 257 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "the writer wrote {} of the 257 answers, and the room is free",
            written()
        )
    });
    close_session(&runtime).await;
}

/// KR-REQ-08.48 and KR-REQ-08.49: the room that a lane's window gives back when the lane ends
/// brings the waiting answer out of the response lane, though the writer gives nothing back and
/// nothing else happens.
///
/// A person's writes fill half of the room and the writer holds them, so none of it returns. A lane
/// binds, and its window keeps back what is left, so the room that the host's own answers may take
/// is nothing and one answer waits in the lane. The pump has looked once and said that it waits.
/// The lane's link then ends by itself. The writer stays held and the lane's clock stands still:
/// only the end of the lane can bring the answer out.
#[tokio::test(flavor = "multi_thread")]
async fn the_room_a_lane_gives_back_when_it_ends_brings_the_waiting_answer_out() {
    let (_host, runtime, _clock, _session_id, holder, epoch) = silent_session().await;
    let room = runtime.input().lock().input_room();
    let (writer_stopped, release_writer) = runtime.input().writer_hold().arm();
    {
        let mut session = runtime.session();
        for sequence in 0..16 {
            session
                .write_input(
                    holder,
                    epoch,
                    sequence,
                    &[b'x'; 32 * 1024],
                    None,
                    Instant::now(),
                )
                .expect("the room has space");
            runtime.flush_input();
        }
    }
    tokio::time::timeout(Duration::from_secs(20), writer_stopped)
        .await
        .expect("the writer takes the first batch")
        .expect("the writer's stop fires");
    let lane = runtime
        .input()
        .lock()
        .bind_lane(
            holder,
            kr_protocol::ids::ConnectionId::new(kr_ipc::new_uuid()),
            || Ok(()),
        )
        .expect("the lane binds");
    let ledger = runtime.input().lock().ledger();
    assert_eq!(
        ledger.free.bytes, 0,
        "the window keeps back what the writes left: {ledger:?}"
    );

    // The answer's first wait, and the pump's pass that follows it, which is stopped after it has
    // read the room and before it says that the answer waits.
    let (pump_stopped, release_pump) = {
        let mut session = runtime.session();
        session
            .ingest_output(STATUS_QUESTION)
            .expect("the session accepts output");
        runtime.input().pump_hold().arm_blocking()
    };
    tokio::time::timeout(Duration::from_secs(20), pump_stopped)
        .await
        .expect("the pump's pass reads the room")
        .expect("the pump's stop fires");
    drop(release_pump);
    // Taking the domain waits for that pass to end, so what follows is after the pass has read the
    // room, and it has said that the answer waits.
    assert!(
        runtime.input().lock().replies_waiting(),
        "the pump's pass says that the answer waits"
    );
    assert_eq!(room.held_replies(), 0, "no room was left for the answer");

    runtime.input().lock().end_lane(lane.id);
    tokio::time::timeout(Duration::from_secs(20), async {
        while room.held_replies() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "the answer waits in the lane after the lane ended: the room is {:?}",
            runtime.input().lock().ledger()
        )
    });

    // The writer goes on and writes the answer.
    drop(release_writer);
    let written = || answers_written(&runtime.input().terminal_writes());
    tokio::time::timeout(Duration::from_secs(20), async {
        while written() < 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the writer writes the answer");
    close_session(&runtime).await;
}

/// KR-REQ-08.48 and KR-REQ-08.49: an answer that waits behind an open paste is dropped at its own
/// deadline, with its record, though the paste stays open and nothing else happens, and it is
/// never written.
///
/// A closed gate decides what is written and not what ages, and an open paste has no end of its own
/// in time. The pump wakes for the deadline of what a closed gate keeps, as it does for what waits
/// for room. When the paste ends nothing is written for the dropped answer and the drop is not
/// counted again.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_behind_an_open_paste_is_dropped_at_its_deadline_by_the_pump_and_never_written() {
    let (_host, runtime, clock, _session_id, holder, epoch) = silent_session().await;
    let (timer_ended, release_pump) = runtime.input().pause_the_pump_at_its_timer();

    {
        let mut session = runtime.session();
        session
            .ingest_output(b"\x1b[?2004h")
            .expect("the session accepts output");
        session
            .write_input(holder, epoch, 0, b"\x1b[200~pasted", None, Instant::now())
            .expect("the paste opens");
        runtime.flush_input();
        session
            .ingest_output(STATUS_QUESTION)
            .expect("the session accepts output");
        assert!(
            session.engine().replies_pending(),
            "the answer waits behind the open paste"
        );
    }
    // The pass that offered the answer told the pump its deadline, and the pump has since had its
    // pass and is waiting for that deadline: its timer ends only then. The lane's clock stays
    // before the deadline until it does, or the pass that the notice woke would drop the answer
    // by itself, and the pump's own wake at the deadline would never be shown.
    tokio::time::timeout(Duration::from_secs(20), timer_ended)
        .await
        .expect("the pump waits for the answer's deadline, and its timer ends")
        .expect("the pump's stop fires");
    assert!(runtime.session().engine().replies_pending());
    assert_eq!(runtime.session().engine().replies_expired(), 0);
    clock.advance(Duration::from_millis(2_100));
    drop(release_pump);
    tokio::time::timeout(Duration::from_secs(10), async {
        while runtime.session().engine().replies_expired() == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the answer is dropped at its deadline with the paste open, and the drop is recorded");
    assert!(!runtime.session().engine().replies_pending());

    the_paste_ends_and_the_dropped_answer_was_never_written(&runtime, holder, epoch, 1).await;
    close_session(&runtime).await;
}

/// Ends the paste that `holder` has open, as its write number `sequence`, and says that the answer
/// the lane dropped behind it was never written and was counted once.
async fn the_paste_ends_and_the_dropped_answer_was_never_written(
    runtime: &Arc<SessionRuntime>,
    holder: AttachmentId,
    epoch: u64,
    sequence: u64,
) {
    {
        let mut session = runtime.session();
        session
            .write_input(holder, epoch, sequence, b"\x1b[201~", None, Instant::now())
            .expect("the paste ends");
        runtime.flush_input();
    }
    tokio::time::timeout(Duration::from_secs(20), async {
        while !contains(
            &written_stream(&runtime.input().terminal_writes()),
            b"\x1b[201~",
        ) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the end of the paste is written");
    runtime.session().pump_replies();
    assert_eq!(
        answers_written(&runtime.input().terminal_writes()),
        0,
        "the dropped answer is not written"
    );
    assert_eq!(runtime.session().engine().replies_expired(), 1);
}

/// KR-REQ-08.49: an answer that a cursor hold kept, and that the end of the hold frees while a
/// paste is open, is dropped at its deadline by the pump, with its record, and never written.
///
/// The root editor is owed the reply to its cursor question, so the lane keeps the host's answer
/// to the application's question behind that reply, and the answer does not age. A paste opens.
/// The editor then leaves with no cursor report: the answer is free, with the deadline it had,
/// and nothing can be written while the paste is open.
///
/// The pass that ends the hold publishes that deadline. The case reads it in the same hold of the
/// session that the pass is made in, so no pass of the pump can come between. After that nothing
/// happens: no key, no output, no room and no other timer. The lane's clock moves only while the
/// pump stands at its timer, so the drop is the pump's own wake at the deadline, and the answer
/// is never written.
#[cfg(not(windows))]
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_that_the_end_of_a_cursor_hold_frees_behind_an_open_paste_is_dropped_at_its_deadline()
 {
    let (_host, runtime, clock, session_id, holder, epoch) = powershell_root_session().await;
    let (timer_ended, release_pump) = runtime.input().pause_the_pump_at_its_timer();

    the_editor_enters(&runtime, session_id);
    let offered_at = kr_ipc::clock::SharedClock::boot_elapsed_ms(&clock);
    {
        let mut session = runtime.session();
        session
            .ingest_output(b"\x1b[?2004h")
            .expect("the session accepts output");
        // Offered at zero, so its deadline is at two seconds, once it ages.
        session
            .ingest_output(STATUS_QUESTION)
            .expect("the session accepts output");
        assert!(
            session.engine().replies_pending(),
            "the answer waits for the cursor report"
        );
    }
    clock.advance(Duration::from_millis(100));
    {
        let mut session = runtime.session();
        session
            .write_input(holder, epoch, 0, b"\x1b[200~pasted", None, Instant::now())
            .expect("the paste opens");
        runtime.flush_input();
    }
    // Before the deadline, with the paste open.
    clock.advance(Duration::from_millis(1_800));
    assert_eq!(
        the_editor_leaves(&runtime, session_id),
        Some(offered_at + 2_000),
        "the pass that ends the hold publishes the deadline the answer had"
    );

    tokio::time::timeout(Duration::from_secs(20), timer_ended)
        .await
        .expect("the pump waits for the deadline that the end of the hold gave the answer")
        .expect("the pump's stop fires");
    {
        let session = runtime.session();
        assert!(session.engine().replies_pending());
        assert_eq!(session.engine().replies_expired(), 0);
    }
    clock.advance(Duration::from_millis(200));
    drop(release_pump);
    tokio::time::timeout(Duration::from_secs(10), async {
        while runtime.session().engine().replies_expired() == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the answer is dropped at its deadline with the paste open, and the drop is recorded");
    assert!(!runtime.session().engine().replies_pending());

    the_paste_ends_and_the_dropped_answer_was_never_written(&runtime, holder, epoch, 1).await;
    close_session(&runtime).await;
}

/// KR-REQ-08.49: an answer that a cursor hold kept, and that the end of the hold frees while the
/// writer's queue has no room, is dropped at its deadline by the pump, with its record.
///
/// The share of the host's answers is full, and the writer holds all of them, before the root
/// editor begins its read. The lane then keeps one more answer behind the editor's cursor report,
/// and the answer does not age. The editor reads keys with no cursor report sent: the answer is
/// free, with the deadline it had, and there is no room for it.
///
/// The pass that ends the hold publishes that deadline. The case reads it in the same hold of the
/// session that the pass is made in, so no pass of the pump can come between. After that nothing
/// happens: no key, no output, no room and no other timer. The lane's clock moves only while the
/// pump stands at its timer, so the drop is the pump's own wake at the deadline.
#[cfg(not(windows))]
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_that_the_end_of_a_cursor_hold_frees_with_no_room_is_dropped_at_its_deadline() {
    let (_host, runtime, clock, session_id, _holder, _epoch) = powershell_root_session().await;
    let (writer_stopped, release_writer) = runtime.input().writer_hold().arm();
    let (timer_ended, release_pump) = runtime.input().pause_the_pump_at_its_timer();

    {
        let mut session = runtime.session();
        session
            .ingest_output(&STATUS_QUESTION.repeat(256))
            .expect("the session accepts output");
        runtime.flush_input();
    }
    tokio::time::timeout(Duration::from_secs(20), writer_stopped)
        .await
        .expect("the writer takes the first batch")
        .expect("the writer's stop fires");
    // The lane's rate limit is per second: the answer after those is a second later.
    clock.advance(Duration::from_secs(1));
    the_editor_enters(&runtime, session_id);
    let offered_at = kr_ipc::clock::SharedClock::boot_elapsed_ms(&clock);
    {
        let mut session = runtime.session();
        // Offered at one second, so its deadline is at three, once it ages.
        session
            .ingest_output(STATUS_QUESTION)
            .expect("the session accepts output");
        assert!(
            session.engine().replies_pending(),
            "the answer waits for the cursor report"
        );
    }
    // Before the deadline.
    clock.advance(Duration::from_millis(1_900));
    assert_eq!(
        the_editor_idles(&runtime, session_id),
        Some(offered_at + 2_000),
        "the pass that ends the hold publishes the deadline the answer had"
    );

    tokio::time::timeout(Duration::from_secs(20), timer_ended)
        .await
        .expect("the pump waits for the deadline that the end of the hold gave the answer")
        .expect("the pump's stop fires");
    {
        let session = runtime.session();
        assert!(
            session.engine().replies_pending(),
            "the answer waits in the lane for room"
        );
        assert_eq!(session.engine().replies_expired(), 0);
    }
    clock.advance(Duration::from_millis(200));
    drop(release_pump);
    tokio::time::timeout(Duration::from_secs(10), async {
        while runtime.session().engine().replies_expired() == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the answer is dropped at its deadline with no room, and the drop is recorded");
    {
        let mut session = runtime.session();
        assert!(!session.engine().replies_pending());
        session.pump_replies();
        assert_eq!(
            session.engine().replies_expired(),
            1,
            "the drop is counted once"
        );
    }
    drop(release_writer);
    close_session(&runtime).await;
}

/// KR-REQ-08.49: a terminal that refuses a write ends the writer, and what the writer leaves
/// behind is settled: the room of every batch it held, the answer waiting in the lane for that
/// room, and the count of answers that did not reach the application.
///
/// The share of the host's answers is full when the first write fails: one answer is in the
/// writer's hands, the rest are queued behind it, and one more waits in the lane. The room all of
/// them held comes back, so the answer in the lane is taken, and every answer the writer did not
/// write is counted as dropped. This goes through the writer thread's own exit, as a real
/// terminal's failure does.
#[tokio::test(flavor = "multi_thread")]
async fn a_writer_that_ends_on_a_failed_write_gives_back_the_room_it_held_and_the_answer_waits_no_more()
 {
    let (_host, runtime, clock, _session_id, _holder, _epoch) = silent_session().await;
    let room = runtime.input().lock().input_room();
    let (writer_stopped, release_writer) = runtime.input().writer_hold().arm();

    {
        let mut session = runtime.session();
        session
            .ingest_output(&STATUS_QUESTION.repeat(256))
            .expect("the session accepts output");
        runtime.flush_input();
        clock.advance(Duration::from_secs(1));
        session
            .ingest_output(STATUS_QUESTION)
            .expect("the session accepts output");
    }
    tokio::time::timeout(Duration::from_secs(20), writer_stopped)
        .await
        .expect("the writer takes the first batch")
        .expect("the writer's stop fires");
    assert_eq!(room.held_replies(), 256, "the share is full");
    assert!(
        runtime.session().engine().replies_pending(),
        "the 257th answer waits in the lane for room"
    );

    runtime.input().fail_terminal_writes();
    drop(release_writer);
    tokio::time::timeout(Duration::from_secs(20), async {
        while room.held() != kr_worker::input_room::Cost::default()
            || room.held_replies() != 0
            || runtime.session().engine().replies_pending()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "the room is {:?} with {} answers, and the lane still waits: {}",
            room.held(),
            room.held_replies(),
            runtime.session().engine().replies_pending()
        )
    });
    assert!(
        runtime.session().replies_dropped() >= 256,
        "the answers that were queued behind the first, and the one that was taken after, are \
         counted as dropped: {}",
        runtime.session().replies_dropped()
    );
    close_session(&runtime).await;
}

/// A harness that plays the terminal's writer settles what it takes as the writer settles what it
/// writes: the room, the answers' places, the unwritten answer bytes and the lease's queued bytes
/// are all given back, so a long exchange is held to the bounds of the product and not to those of
/// a queue that nothing empties.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_harness_takes_and_settles_is_given_back_as_a_written_batch_is() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, "exec cat");
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let holder = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    let epoch = session
        .acquire_input(holder, connection(), None)
        .expect("the keys")
        .lease
        .epoch
        .get();
    session
        .write_input(holder, epoch, 0, b"keys", None, Instant::now())
        .expect("accepted");
    session
        .ingest_output(STATUS_QUESTION)
        .expect("the session accepts output");
    let room = session.input().lock().input_room();
    let unwritten = session.input().lock().unwritten_replies();

    let taken = kr_worker::testing::take_pending_input(&mut session);
    assert!(
        taken
            .iter()
            .any(|batch| matches!(batch, kr_worker::session::InputBatch::Lease { .. })),
        "the keys were queued"
    );
    assert!(
        taken
            .iter()
            .any(|batch| matches!(batch, kr_worker::session::InputBatch::Reply { .. })),
        "the answer was queued"
    );
    assert_ne!(
        room.held(),
        kr_worker::input_room::Cost::default(),
        "taking a batch does not write it"
    );

    kr_worker::testing::settle_written_input(&session, &taken);
    assert_eq!(room.held(), kr_worker::input_room::Cost::default());
    assert_eq!(room.held_replies(), 0);
    assert_eq!(unwritten.load(std::sync::atomic::Ordering::Acquire), 0);
    assert_eq!(session.input().lock().queued_lease_bytes().load(), 0);
    drop(session);
}

/// KR-REQ-08.48: authority that ends while a batch waits for the terminal ends the keystrokes
/// and not the host's answer to the application.
///
/// The keystroke was accepted under a grant that runs out a second later, and the answer was queued
/// beside it. The continuous clock moves past the grant's end before the writer takes either, and
/// short of the answer's own two seconds. The keystroke is not written. The answer is, because no
/// caller's grant stands behind it and the only clock that bounds it is the response lane's.
#[tokio::test(flavor = "multi_thread")]
async fn authority_that_ends_while_a_batch_waits_stops_the_keystrokes_and_not_the_hosts_answer() {
    let (_host, runtime, clock, _session_id, holder, epoch) = echoing_session().await;

    {
        let mut session = runtime.session();
        let deadline = kr_ipc::clock::SharedClock::boot_elapsed_ms(&clock) + 1_000;
        session
            .write_input(
                holder,
                epoch,
                0,
                b"kr-expired",
                Some(deadline),
                Instant::now(),
            )
            .expect("accepted while the grant stood");
        session
            .ingest_output(STATUS_QUESTION)
            .expect("the session accepts output");
        clock.advance(Duration::from_millis(1_500));
        runtime.flush_input();
    }

    // The answer is behind the keystroke, the writer is serial and the application echoes in
    // order, so once the answer is back the keystroke has come back or was never written.
    let seen = retained_within(&runtime, STATUS_ANSWER, LIVENESS_DEADLINE).await;
    assert!(
        contains(&seen, STATUS_ANSWER),
        "the host's answer was dropped for a grant that was never its own: {:?}",
        String::from_utf8_lossy(&seen)
    );
    assert!(
        !contains(&seen, b"kr-expired"),
        "keystrokes written after the grant's end reached the application: {:?}",
        String::from_utf8_lossy(&seen)
    );
    close_session(&runtime).await;
}

/// KR-REQ-08.62 and KR-REQ-08.64, in part.
///
/// A held delimiter prefix carries the authority that admitted it. It is also the one thing a
/// takeover discards outright, and what is discarded takes its deadline with it: leaving the
/// deadline behind would put an ended actor's authority on the next actor's first keystrokes.
#[tokio::test(flavor = "multi_thread")]
async fn a_discarded_prefix_takes_its_authority_deadline_with_it() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(
        &host,
        "stty raw -echo; printf '\\033[?2004hkr-ready.'; exec cat",
    );
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let first = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    let second = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    let held = session
        .acquire_input(first, connection(), None)
        .expect("the keys");
    let epoch = held.lease.epoch.get();

    let clock = kr_ipc::clock::ManualSharedClock::new();
    let runtime = Arc::new(
        SessionRuntime::start(session, std::sync::Arc::new(clock.clone())).expect("starts"),
    );
    retained_within(&runtime, b"kr-ready.", Duration::from_secs(10)).await;
    let deadline = kr_ipc::clock::SharedClock::boot_elapsed_ms(&clock) + 1_000;

    // One boundary for all of it. The recogniser's own timer would otherwise release the prefix
    // before the takeover, and this test is about what the takeover discards.
    {
        let mut session = runtime.session();
        // Four bytes of a paste delimiter, which the recogniser holds rather than forwards.
        let accepted = session
            .write_input(first, epoch, 0, b"\x1b[20", Some(deadline), Instant::now())
            .expect("accepted");
        assert_eq!(
            accepted.held_prefix_bytes, 4,
            "the recogniser is holding a partial delimiter"
        );
        // The next actor takes the lease, which discards that prefix.
        let taken = session
            .acquire_input(second, connection(), None)
            .expect("the keys move");
        let next_epoch = taken.lease.epoch.get();
        // The grant behind the discarded prefix runs out. It has nothing left to fence.
        clock.advance(Duration::from_secs(5));
        session
            .write_input(second, next_epoch, 0, b"kr-next", None, Instant::now())
            .expect("accepted");
        runtime.flush_input();
    }
    let seen = retained_within(&runtime, b"kr-next", Duration::from_secs(10)).await;
    assert!(
        contains(&seen, b"kr-next"),
        "the next holder's input is not fenced by a deadline the previous holder's prefix \
         carried: {seen:?}"
    );
    close_session(&runtime).await;
}

/// KR-REQ-08.64, in part.
///
/// A push can complete the prefix it was holding and start a new one out of its own bytes. The new
/// prefix is that write's, so it carries that write's authority: the deadline of the write whose
/// bytes have all been forwarded no longer applies to anything.
#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console begins its output with mode sequences of its own and holds back an unfinished sequence, which this case reads as the application's bytes"
)]
async fn a_prefix_made_only_of_the_newer_bytes_keeps_the_newer_deadline() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(
        &host,
        "stty raw -echo; printf '\\033[?2004hkr-ready.'; exec cat",
    );
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let id = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    let held = session
        .acquire_input(id, connection(), None)
        .expect("the keys");
    let epoch = held.lease.epoch.get();

    let clock = kr_ipc::clock::ManualSharedClock::new();
    let runtime = Arc::new(
        SessionRuntime::start(session, std::sync::Arc::new(clock.clone())).expect("starts"),
    );
    retained_within(&runtime, b"kr-ready.", Duration::from_secs(10)).await;
    let now = kr_ipc::clock::SharedClock::boot_elapsed_ms(&clock);
    let early = now + 1_000;
    let late = now + 600_000;

    // The recogniser's timer waits at its deadline until this test lets it go, so that it cannot
    // release the held byte before the clock has moved.
    let (reached, go) = runtime.pause_the_timer_at_its_deadline();
    {
        let mut session = runtime.session();
        let accepted = session
            .write_input(id, epoch, 0, b"\x1b[20", Some(early), Instant::now())
            .expect("accepted");
        assert_eq!(accepted.held_prefix_bytes, 4);
        // This write finishes that delimiter and starts a prefix of its own out of its last byte.
        let accepted = session
            .write_input(id, epoch, 1, b"0~\x1b", Some(late), Instant::now())
            .expect("accepted");
        assert_eq!(
            (accepted.forwarded_bytes, accepted.held_prefix_bytes),
            (6, 1),
            "the delimiter goes and one byte of the next one is held"
        );
        runtime.flush_input();
    }
    // The first write's authority stands while the delimiter it completed is written, so the
    // writer has it before the clock moves. An epoch that dropped a batch writes nothing more, so
    // the held byte is only shown to be the second write's if nothing was dropped before it.
    retained_within(&runtime, b"kr-ready.\x1b[200~", Duration::from_secs(10)).await;
    tokio::time::timeout(LIVENESS_DEADLINE, reached)
        .await
        .expect("the timer reached the deadline")
        .expect("the timer is waiting");
    // The first write's authority runs out. The byte still held is not its byte.
    clock.advance(Duration::from_secs(5));
    go.send(()).expect("lets the timer go on");
    let seen = retained_within(&runtime, b"kr-ready.\x1b[200~\x1b", Duration::from_secs(10)).await;
    assert!(
        contains(&seen, b"kr-ready.\x1b[200~\x1b"),
        "a prefix made of the second write's bytes is admitted by the second write's \
         authority, though the first write's has run out: {seen:?}"
    );
    // The escape of the writer's own paste terminator is the same byte, so that text alone does not
    // tell a held byte that was written from one that was dropped. The next write of the epoch does:
    // an epoch that dropped a batch writes nothing more.
    {
        let mut session = runtime.session();
        session
            .write_input(id, epoch, 2, b"z", Some(late), Instant::now())
            .expect("accepted");
        runtime.flush_input();
    }
    retained_within(
        &runtime,
        b"kr-ready.\x1b[200~\x1bz",
        Duration::from_secs(10),
    )
    .await;
    close_session(&runtime).await;
}

/// KR-REQ-08.64, in part.
///
/// A forwarded batch made of two writes carries the tighter of their deadlines: the delimiter that
/// the first write began and the second completed is the first write's, and when that deadline
/// has passed before the writer meets it, the delimiter is not written. The epoch's first drop
/// then fences what follows, the byte the second write left held among it, and the epoch's end
/// counts all seven bytes. The next epoch's batch is the sentinel: whatever of the first epoch
/// reached the application would be in front of it.
#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console begins its output with mode sequences of its own and holds back an unfinished sequence, which this case reads as the application's bytes"
)]
async fn a_forwarded_batch_made_of_two_writes_is_dropped_by_the_tighter_deadline() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(
        &host,
        "stty raw -echo; printf '\\033[?2004hkr-ready.'; exec cat",
    );
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let id = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    let held = session
        .acquire_input(id, connection(), None)
        .expect("the keys");
    let epoch = held.lease.epoch.get();

    let clock = kr_ipc::clock::ManualSharedClock::new();
    let runtime = Arc::new(
        SessionRuntime::start(session, std::sync::Arc::new(clock.clone())).expect("starts"),
    );
    retained_within(&runtime, b"kr-ready.", Duration::from_secs(10)).await;
    let now = kr_ipc::clock::SharedClock::boot_elapsed_ms(&clock);
    let early = now + 1_000;
    let late = now + 600_000;

    // The recogniser's timer waits at its deadline if it comes due, so that it does not forward
    // the held byte before the case has said what the clock reads.
    let (_reached, go) = runtime.pause_the_timer_at_its_deadline();
    {
        let mut session = runtime.session();
        let accepted = session
            .write_input(id, epoch, 0, b"\x1b[20", Some(early), Instant::now())
            .expect("accepted");
        assert_eq!(accepted.held_prefix_bytes, 4);
        // This write finishes the delimiter and starts a prefix of its own out of its last byte.
        let accepted = session
            .write_input(id, epoch, 1, b"0~\x1b", Some(late), Instant::now())
            .expect("accepted");
        assert_eq!(
            (accepted.forwarded_bytes, accepted.held_prefix_bytes),
            (6, 1),
            "the delimiter goes and one byte of the next one is held"
        );
        // The first write's authority runs out before the writer meets its delimiter.
        clock.advance(Duration::from_secs(5));
        let released =
            session.expire_paste_prefix(Instant::now() + std::time::Duration::from_secs(1));
        assert_eq!(released, 1, "the held byte is released by its own deadline");
        runtime.flush_input();
    }
    let room = runtime.input().lock().input_room();
    until_the_room_holds(&room, kr_worker::input_room::Cost::default()).await;
    let _ = go.send(());
    let (_, fenced) = runtime
        .session()
        .release_input(id, epoch, None)
        .expect("the holder releases");
    assert_eq!(
        fenced, 7,
        "the end counts the delimiter, which the first write's deadline dropped, and the byte that followed it"
    );

    {
        let mut session = runtime.session();
        let epoch = session
            .acquire_input(id, connection(), None)
            .expect("the holder takes the keys again")
            .lease
            .epoch
            .get();
        let later = kr_ipc::clock::SharedClock::boot_elapsed_ms(&clock) + 60_000;
        session
            .write_input(id, epoch, 0, b"kr-next", Some(later), Instant::now())
            .expect("accepted");
        runtime.flush_input();
    }
    let seen = retained_within(&runtime, b"kr-next", Duration::from_secs(10)).await;
    assert!(
        contains(&seen, b"kr-ready.kr-next"),
        "nothing of the first epoch reached the application: {seen:?}"
    );
    assert!(
        !contains(&seen, PASTE_START),
        "the delimiter the first write's deadline dropped was not written: {seen:?}"
    );
    close_session(&runtime).await;
}

/// A session whose application is inside a bracketed paste that a batch of the lease opened, and
/// whose lease holder is about to hand over the batch that closes it under an authority that runs
/// out.
struct PasteLeftOpen {
    runtime: Arc<SessionRuntime>,
    clock: kr_ipc::clock::ManualSharedClock,
    id: AttachmentId,
    epoch: u64,
    /// The runtime directory, declared last so that it is removed after the files in it are closed.
    _host: kr_ipc::testing::TempHost,
}

impl PasteLeftOpen {
    /// The batch that opens the paste is written under an authority that stands.
    async fn start() -> Self {
        let host = kr_ipc::testing::TempHost::create();
        let mut config = configuration(
            &host,
            "stty raw -echo; printf '\\033[?2004hkr-ready.'; exec cat",
        );
        let clock = kr_ipc::clock::ManualSharedClock::new();
        config.time.continuous = Arc::new(clock.clone());
        let session_id = config.session_id;
        let mut session = Session::open(config).expect("opens");
        session.launch().expect("launches");
        let id = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
        let epoch = session
            .acquire_input(id, connection(), None)
            .expect("the keys")
            .lease
            .epoch
            .get();
        let runtime = Arc::new(
            SessionRuntime::start(session, std::sync::Arc::new(clock.clone())).expect("starts"),
        );
        retained_within(&runtime, b"kr-ready.", LIVENESS_DEADLINE).await;
        let now = kr_ipc::clock::SharedClock::boot_elapsed_ms(&clock);
        {
            let mut session = runtime.session();
            session
                .write_input(
                    id,
                    epoch,
                    0,
                    b"\x1b[200~kr-pasted",
                    Some(now + 600_000),
                    Instant::now(),
                )
                .expect("accepted");
            runtime.flush_input();
        }
        retained_within(&runtime, b"kr-pasted", LIVENESS_DEADLINE).await;
        Self {
            _host: host,
            runtime,
            clock,
            id,
            epoch,
        }
    }

    /// The batch that closes the paste is accepted, its authority runs out before the writer
    /// meets it, and the application asks a question. The answer is behind it.
    fn close_it_under_an_authority_that_runs_out(&self) {
        let now = kr_ipc::clock::SharedClock::boot_elapsed_ms(&self.clock);
        let mut session = self.runtime.session();
        session
            .write_input(
                self.id,
                self.epoch,
                1,
                PASTE_END,
                Some(now + 1_000),
                Instant::now(),
            )
            .expect("accepted");
        session
            .ingest_output(STATUS_QUESTION)
            .expect("the session accepts output");
        self.clock.advance(Duration::from_millis(1_500));
        self.runtime.flush_input();
    }

    /// Waits for the answer and says what the application has by then. What the session retains is
    /// the question itself, which the case fed in, and then what the application echoed: the end
    /// of the paste, and the answer behind it.
    async fn the_answer_after_the_end_of_the_paste(&self) {
        let seen = retained_within(&self.runtime, STATUS_ANSWER, LIVENESS_DEADLINE).await;
        assert!(
            contains(&seen, b"\x1b[200~kr-pasted\x1b[5n\x1b[201~\x1b[0n"),
            "the answer came inside a paste that was left open: {:?}",
            String::from_utf8_lossy(&seen)
        );
    }

    /// The holder takes the keys again, which reports what the end of its lease left behind, and
    /// then writes in its new epoch. The write shows how many times the paste was ended.
    async fn takes_the_keys_again_and_writes(&self) -> kr_protocol::input::InputAcquireResult {
        let answer = {
            let mut session = self.runtime.session();
            let answer = session
                .acquire_input(self.id, connection(), None)
                .expect("the holder takes the keys again");
            let later = kr_ipc::clock::SharedClock::boot_elapsed_ms(&self.clock) + 60_000;
            session
                .write_input(
                    self.id,
                    answer.lease.epoch.get(),
                    0,
                    b"kr-next",
                    Some(later),
                    Instant::now(),
                )
                .expect("accepted");
            self.runtime.flush_input();
            answer
        };
        let seen = retained_within(&self.runtime, b"kr-next", LIVENESS_DEADLINE).await;
        assert_eq!(
            count(&seen, PASTE_END),
            1,
            "the paste was ended once: {:?}",
            String::from_utf8_lossy(&seen)
        );
        answer
    }

    /// What the report of the next acquire says about the end of this epoch: the closing batch
    /// that was never written is counted, the writer's own terminator is not a keystroke of the
    /// lease, and a paste was closed before input was handed over.
    fn assert_the_report(fenced: u64, answer: &kr_protocol::input::InputAcquireResult) {
        assert_eq!(fenced, 6, "the end counts the closing batch");
        assert_eq!(
            answer.discarded_bytes.get(),
            6,
            "the next acquire reports the closing batch"
        );
        assert!(
            answer.closed_open_paste,
            "the next acquire says that no paste was closed, though the worker closed the one \
             the application was inside before it handed input over"
        );
    }
}

/// KR-REQ-08.64, in part.
///
/// A host's answer never goes into a paste that a dropped batch was to close. A batch opens a
/// paste and is written; the batch that closes it is accepted, and its authority runs out before
/// the writer meets it. The response lane reads the accepted stream, which says the paste is
/// closed, so the application's next question is answered at once. The writer ends the
/// application's open paste at the epoch's first drop, so the answer comes after the end of the
/// paste and not inside it, and the epoch's end writes no second terminator. The end of the lease
/// comes after the writer's, and the next acquire still reports that a paste was closed.
#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console begins its output with mode sequences of its own and holds back an unfinished sequence, which this case reads as the application's bytes"
)]
async fn a_reply_comes_after_the_end_of_a_paste_whose_closing_batch_the_writer_dropped() {
    let case = PasteLeftOpen::start().await;
    case.close_it_under_an_authority_that_runs_out();
    case.the_answer_after_the_end_of_the_paste().await;

    // The epoch's end counts the closing batch, which was never written, and the writer's own
    // terminator is not a keystroke of the lease: it is not counted. The next epoch's batch
    // shows that the end wrote no second one.
    let (_, fenced) = case
        .runtime
        .session()
        .release_input(case.id, case.epoch, None)
        .expect("the holder releases");
    let answer = case.takes_the_keys_again_and_writes().await;
    PasteLeftOpen::assert_the_report(fenced, &answer);

    case.runtime
        .close(ClosureReason::CloseRequested)
        .1
        .release();
    wait_for_unix_closure(&case.runtime).await;
}

/// KR-REQ-08.64, in part.
///
/// The same, with the end of the lease before the writer ends the paste: the writer has dropped
/// the batch and told the session, and stands there while the lease ends, as the session's own
/// task can end it before the writer's next step. The paste is still ended once, before the
/// answer, and the next acquire reports that a paste was closed.
#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console begins its output with mode sequences of its own and holds back an unfinished sequence, which this case reads as the application's bytes"
)]
async fn the_end_of_a_lease_before_the_writer_ends_the_paste_it_dropped_reports_the_paste_closed() {
    let case = PasteLeftOpen::start().await;
    let (at_the_drop, go) = case.runtime.input().drop_hold().arm();
    case.close_it_under_an_authority_that_runs_out();
    tokio::time::timeout(LIVENESS_DEADLINE, at_the_drop)
        .await
        .expect("the writer dropped the closing batch")
        .expect("the writer stands at the drop");

    let (_, fenced) = case
        .runtime
        .session()
        .release_input(case.id, case.epoch, None)
        .expect("the holder releases");
    go.send(()).expect("lets the writer go on");
    case.the_answer_after_the_end_of_the_paste().await;
    let answer = case.takes_the_keys_again_and_writes().await;
    PasteLeftOpen::assert_the_report(fenced, &answer);

    case.runtime
        .close(ClosureReason::CloseRequested)
        .1
        .release();
    wait_for_unix_closure(&case.runtime).await;
}

// ---------------------------------------------------------------------------------------------
// KR-PERF-002: what the recogniser's deadline does not wait for.
// ---------------------------------------------------------------------------------------------

/// The root program of the cases below: it echoes what it reads, with bracketed paste enabled, so
/// the host holds a lone Escape for its deadline.
const BRACKETED_ECHO: &str = "stty raw -echo; printf '\\033[?2004hkr-ready.'; exec cat";

/// What the session's worker has written for the application once it is ready, and an attachment
/// that holds the input lease.
async fn typist(wired: &Wired) -> (LocalClient, AttachmentId, kr_protocol::ids::InputLeaseEpoch) {
    retained_within(&wired.runtime, b"kr-ready.", LIVENESS_DEADLINE).await;
    let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let attachment = attach_over(&mut client, wired, Some("xterm-256color")).await;
    let lease = acquire_over(&mut client, wired, attachment)
        .await
        .expect("acquires");
    (client, attachment, lease.lease.epoch)
}

/// KR-PERF-002: a held prefix's deadline runs from the write's arrival at the worker, and not from
/// the moment the session came free for it.
///
/// The session can be busy with something else when a lone Escape arrives. The application's wait
/// for the Escape is bounded by the recogniser's deadline from the write, so a deadline that began
/// when the session was taken would add the wait for the session to it. The write is stopped before
/// it takes the session, which stands in for whatever held the session, and the deadline it set is
/// read back from the instants the session's recorder kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console begins its output with mode sequences of its own, so this case cannot tell the application's enabling of bracketed paste from them"
)]
async fn a_prefix_waits_for_its_deadline_from_the_write_whatever_held_the_session() {
    let wired = wired(BRACKETED_ECHO).await;
    let (mut client, attachment, epoch) = typist(&wired).await;
    wired.runtime.trace().arm();

    let (arrived, release) = wired.service.pause_input_before_the_session();
    let write = write_over(&mut client, &wired, attachment, epoch, 0, b"\x1b");
    let standing_in = tokio::task::spawn_blocking(move || {
        arrived
            .recv_timeout(LIVENESS_DEADLINE)
            .expect("the write reached the pause");
        // From here until the write is let go it is waiting for a session that is not free.
        let session_came_free = Instant::now();
        release.send(()).expect("lets the write go");
        session_came_free
    });
    let (accepted, session_came_free) = tokio::join!(write, standing_in);
    let accepted = accepted.expect("the write is accepted");
    let session_came_free = session_came_free.expect("the pause ends");
    assert_eq!(accepted.held_prefix_bytes.get(), 1, "the Escape is held");

    let trace = wired.runtime.trace();
    let recording = trace.recording();
    let deadline = recording
        .events
        .iter()
        .find(|event| event.site == kr_worker::trace::Site::InputAcceptance && event.value != 0)
        .map(|event| event.value)
        .expect("the acceptance of a held prefix recorded the deadline it set");
    let began = deadline
        - u64::try_from(kr_worker::input::RECOGNISER_DEADLINE.as_nanos()).expect("nanoseconds");
    assert!(
        began <= trace.offset(session_came_free),
        "the deadline ran from {began} ns, after the write had waited until {} ns for the session",
        trace.offset(session_came_free)
    );

    drop(client);
    wired.close().await;
}

/// KR-PERF-002: a lone Escape reaches the application at its deadline while the worker is reading
/// the processes the session owns.
///
/// The observation is stopped while it reads, which is where a reading that kept the session would
/// keep the write, and then the timer, out of it for as long as the kernel took to answer. Both
/// have to get through while it is stopped, and the Escape has to arrive before it is let go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console holds back a lone Escape, which it cannot tell from the start of a sequence, so the Escape this case waits for does not come back"
)]
async fn a_lone_escape_is_forwarded_at_its_deadline_while_the_session_s_processes_are_being_read() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let wired = wired(BRACKETED_ECHO).await;
    let (mut client, attachment, epoch) = typist(&wired).await;

    let (reading, resume) = wired.runtime.pause_in_next_observation();
    wired.runtime.observe_now();
    tokio::time::timeout(LIVENESS_DEADLINE, reading)
        .await
        .expect("the observation reached its reading")
        .expect("the observation is reading");

    // A regression leaves the paused observation holding the session, and then the write waits for
    // it for as long as the pause lasts. A thread of its own lets the observation go after a while
    // and says so, so that the case fails naming the wait instead of waiting with it.
    let written = Arc::new(AtomicBool::new(false));
    let let_go_by_the_watchdog = Arc::new(AtomicBool::new(false));
    let watchdog = {
        let (written, let_go) = (Arc::clone(&written), Arc::clone(&let_go_by_the_watchdog));
        let resume = resume.clone();
        std::thread::spawn(move || {
            for _ in 0..300 {
                if written.load(Ordering::Acquire) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let_go.store(true, Ordering::Release);
            let _ = resume.send(());
        })
    };
    let accepted = write_over(&mut client, &wired, attachment, epoch, 0, b"\x1b")
        .await
        .expect("the write is accepted");
    written.store(true, Ordering::Release);
    assert!(
        !let_go_by_the_watchdog.load(Ordering::Acquire),
        "the write was kept waiting by the observation until it was let go"
    );
    assert_eq!(accepted.held_prefix_bytes.get(), 1, "the Escape is held");
    let seen = retained_within(&wired.runtime, b"kr-ready.\x1b", LIVENESS_DEADLINE).await;
    assert!(
        contains(&seen, b"kr-ready.\x1b"),
        "the Escape reached the application while the observation was still reading: {seen:?}"
    );

    resume.send(()).expect("lets the observation go");
    watchdog.join().expect("the watchdog ends");
    drop(client);
    wired.close().await;
}

/// A root program that keeps what it reads in `received` as well as echoing it, with bracketed
/// paste enabled. What reached the application can then be read without the session's output,
/// which a case that stops the output ingest cannot use.
fn bracketed_recording(received: &std::path::Path) -> String {
    format!(
        "stty raw -echo; printf '\\033[?2004hkr-ready.'; exec tee {}",
        kr_worker::testing::shell_quoted(received)
    )
}

/// Lets the stopped step go, with `release`, after a while unless `done` says it is not needed, and
/// says whether it had to.
///
/// A regression leaves the stopped step holding what the case waits for, and then the case waits
/// for as long as the stop lasts. A thread of its own lets the step go after a while and says so,
/// so that the case fails naming the wait instead of waiting with it.
fn release_after_a_while(
    release: impl Fn() + Send + 'static,
    done: &Arc<std::sync::atomic::AtomicBool>,
) -> (
    Arc<std::sync::atomic::AtomicBool>,
    std::thread::JoinHandle<()>,
) {
    use std::sync::atomic::{AtomicBool, Ordering};

    let let_go = Arc::new(AtomicBool::new(false));
    let thread = {
        let (done, let_go) = (Arc::clone(done), Arc::clone(&let_go));
        std::thread::spawn(move || {
            for _ in 0..300 {
                if done.load(Ordering::Acquire) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let_go.store(true, Ordering::Release);
            release();
        })
    };
    (let_go, thread)
}

/// Types one ordinary byte, and returns what lets go of the write of its echo once that write is
/// waiting on the disk.
///
/// The application echoes the byte, the ingest records the echo, and the write of it to the spool
/// is the next one made with the session let go: the segment the session's opening output went to
/// holds bytes, and a write after a retention pass opens it again by itself. The write of the
/// opening output is waited for first, so that it is not the one the pause stops.
async fn until_the_output_waits_on_the_disk(
    wired: &Wired,
    client: &mut Client<impl Codec>,
    attachment: AttachmentId,
    epoch: kr_protocol::ids::InputLeaseEpoch,
) -> std::sync::mpsc::Sender<()> {
    let runtime = Arc::clone(&wired.runtime);
    tokio::task::spawn_blocking(move || runtime.wait_for_the_spool_write())
        .await
        .expect("the wait ends");
    let (writing, resume) = wired.runtime.pause_in_next_spool_write();
    write_over(client, wired, attachment, epoch, 0, b"x")
        .await
        .expect("the byte is accepted");
    assert!(
        matches!(
            tokio::time::timeout(LIVENESS_DEADLINE, writing).await,
            Ok(Ok(()))
        ),
        "the session's output waited on the disk"
    );
    resume
}

/// KR-PERF-002: a lone Escape reaches the application at its deadline while the session's output
/// is waiting on the disk.
///
/// The spool takes every batch of output the application writes, and a disk that is busy with
/// other work can keep a write waiting for as long as it likes. The write is stopped at that
/// moment, which is where an ingest that kept the session across it would keep the Escape's write,
/// and then the timer, out of the session for as long as the disk took to answer. The Escape has
/// to arrive before the write is let go. What the application received is read from the file it
/// keeps, because the session's output is what is stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console holds back a lone Escape, which it cannot tell from the start of a sequence, so the Escape this case waits for does not come back"
)]
async fn a_lone_escape_reaches_the_application_while_the_session_s_output_is_waiting_on_the_disk() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let kept = tempfile::tempdir().expect("a directory for what the application keeps");
    let received = kept.path().join("received");
    let wired = wired(&bracketed_recording(&received)).await;
    let (mut client, attachment, epoch) = typist(&wired).await;

    let resume = until_the_output_waits_on_the_disk(&wired, &mut client, attachment, epoch).await;

    let accepted_or_not = Arc::new(AtomicBool::new(false));
    let (let_go, watchdog) = release_after_a_while(
        {
            let resume = resume.clone();
            move || {
                let _ = resume.send(());
            }
        },
        &accepted_or_not,
    );
    let accepted = write_over(&mut client, &wired, attachment, epoch, 1, b"\x1b")
        .await
        .expect("the Escape is accepted");
    accepted_or_not.store(true, Ordering::Release);
    assert!(
        !let_go.load(Ordering::Acquire),
        "the Escape's write was kept waiting by the output's write to the disk until it was let go"
    );
    assert_eq!(accepted.held_prefix_bytes.get(), 1, "the Escape is held");

    let arrived = tokio::time::timeout(LIVENESS_DEADLINE, async {
        loop {
            if std::fs::read(&received).is_ok_and(|seen| contains(&seen, b"x\x1b")) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(
        arrived.is_ok(),
        "the Escape reached the application while the output was still being written"
    );
    assert!(
        !let_go.load(Ordering::Acquire),
        "and the write was not let go for it to"
    );

    resume.send(()).expect("lets the write go");
    watchdog.join().expect("the watchdog ends");
    drop(client);
    wired.close().await;
}

/// KR-PERF-002: a lone Escape reaches the application while a question's caller is being
/// identified.
///
/// A question or an alert names the session it is asked in, and the worker asks the kernel who the
/// caller is before it creates anything. The kernel's answer is a walk up the caller's parents,
/// and it takes as long as the kernel takes. The binding is stopped at that moment, which is where
/// a worker that kept the session across it would keep the Escape's write, and then the timer, out
/// of the session for as long as the kernel took to answer. The Escape has to arrive before the
/// binding is let go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console holds back a lone Escape, which it cannot tell from the start of a sequence, so the Escape this case waits for does not come back"
)]
async fn a_lone_escape_reaches_the_application_while_a_question_s_caller_is_being_identified() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let kept = tempfile::tempdir().expect("a directory for what the application keeps");
    let received = kept.path().join("received");
    let wired = wired(&bracketed_recording(&received)).await;
    let (mut client, attachment, epoch) = typist(&wired).await;

    let (arrived, release) = wired.service.pause_in_binding();
    let mut asker = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let (target, session_id) = (wired.target(), wired.session_id);
    let asking = tokio::spawn(async move {
        asker
            .mutate(
                Method::QuestionCreate,
                ActionId::new(kr_ipc::new_uuid()),
                target,
                &kr_protocol::question::QuestionCreateParams {
                    session_id,
                    request_id: "push-anyway".to_owned(),
                    agent_name: Nullable::some("kr-test-agent".to_owned()),
                    context: "The build finished with two failing tests.".to_owned(),
                    question: "Push the branch anyway?".to_owned(),
                    kind: kr_protocol::question::QuestionKind::Confirm,
                    choices: Vec::new(),
                    requested_expiry_ms: Nullable::null(),
                    wait_ms: Nullable::null(),
                },
            )
            .await
    });
    tokio::task::spawn_blocking(move || arrived.recv_timeout(LIVENESS_DEADLINE))
        .await
        .expect("the wait ends")
        .expect("the question's caller is being identified");

    let accepted_or_not = Arc::new(AtomicBool::new(false));
    let (let_go, watchdog) = release_after_a_while(
        {
            let release = release.clone();
            move || {
                let _ = release.send(());
            }
        },
        &accepted_or_not,
    );
    let accepted = write_over(&mut client, &wired, attachment, epoch, 0, b"\x1b")
        .await
        .expect("the Escape is accepted");
    accepted_or_not.store(true, Ordering::Release);
    assert!(
        !let_go.load(Ordering::Acquire),
        "the Escape's write was kept waiting by the identification of a question's caller until \
         it was let go"
    );
    assert_eq!(accepted.held_prefix_bytes.get(), 1, "the Escape is held");
    let arrived = tokio::time::timeout(LIVENESS_DEADLINE, async {
        loop {
            if std::fs::read(&received).is_ok_and(|seen| contains(&seen, b"\x1b")) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(
        arrived.is_ok(),
        "the Escape reached the application while the caller was still being identified"
    );
    assert!(
        !let_go.load(Ordering::Acquire),
        "and the identification was not let go for it to"
    );

    release.send(()).expect("lets the identification go");
    watchdog.join().expect("the watchdog ends");
    let _ = asking.await;
    drop(client);
    wired.close().await;
}

/// KR-REQ-11.63: an answer to a question is never inserted into the session's terminal.
///
/// A real session runs a program that records every byte it reads from its terminal. A question is
/// asked in the session, a local owner answers it with a text no one types, and then the person
/// types a sentinel, which is how the recording is known to be complete. The recording holds the
/// sentinel and nothing of the answer, and the program that asked still reads its answer through its
/// token.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_to_a_question_is_never_inserted_into_the_terminal() {
    use kr_protocol::question::{
        QuestionAnswer, QuestionAnswerParams, QuestionCreateParams, QuestionKind,
        QuestionReadOwnParams,
    };
    use kr_worker::questions::Now;

    const ANSWER: &str = "an-answer-nobody-typed-4172";
    const SENTINEL: &[u8] = b"typed-by-the-person-9931";

    let kept = tempfile::tempdir().expect("a directory for what the application keeps");
    let received = kept.path().join("received");
    let wired = wired(&bracketed_recording(&received)).await;
    let (mut client, attachment, epoch) = typist(&wired).await;
    let now = || Now {
        utc_ms: kr_ipc::now_ms(),
        boot_ms: kr_ipc::clock::boot_elapsed_ms(),
    };
    let asker = kr_worker::questions::binding::VerifiedSource {
        process: kr_ipc::identity::current_process_start_identity().expect("a process identity"),
        executable: Some("kr-test-agent".to_owned()),
        session_member: true,
        ancestry: true,
        launch_channel: true,
        connection_id: ConnectionId::new(kr_ipc::new_uuid()),
    };

    let (created, _) = wired
        .service
        .questions()
        .create(
            &asker,
            &QuestionCreateParams {
                session_id: wired.session_id,
                request_id: "release-name".to_owned(),
                kind: QuestionKind::Input,
                context: "The build finished.".to_owned(),
                question: "What should the release be called?".to_owned(),
                choices: Vec::new(),
                agent_name: Nullable::some("kr-test-agent".to_owned()),
                requested_expiry_ms: Nullable::some(kr_protocol::scalars::DurationMs::new(600_000)),
                wait_ms: Nullable::null(),
            },
            now(),
            kr_worker::testing::order_stamp(0),
        )
        .expect("the agent asks");

    // A local owner answers it over the wire.
    let mut owner = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    owner
        .mutate(
            Method::QuestionAnswer,
            ActionId::new(kr_ipc::new_uuid()),
            wired.target(),
            &QuestionAnswerParams {
                session_id: wired.session_id,
                question_id: created.question.question_id,
                expected_revision: created.question.revision,
                answer: QuestionAnswer::Input {
                    text: ANSWER.to_owned(),
                },
            },
        )
        .await
        .expect("the answer goes")
        .expect("the worker takes it");

    // The person types, and the recording is read once it holds that.
    write_over(&mut client, &wired, attachment, epoch, 0, SENTINEL)
        .await
        .expect("the sentinel is accepted");
    let arrived = tokio::time::timeout(LIVENESS_DEADLINE, async {
        loop {
            if std::fs::read(&received).is_ok_and(|seen| contains(&seen, SENTINEL)) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(
        arrived.is_ok(),
        "what the person typed reached the application"
    );
    let seen = std::fs::read(&received).expect("the recording");
    assert!(
        !contains(&seen, ANSWER.as_bytes()),
        "the answer was inserted into the terminal"
    );

    // The program that asked reads its answer through its own token.
    let (own, _) = wired
        .service
        .questions()
        .read_own(
            &asker,
            &QuestionReadOwnParams {
                session_id: wired.session_id,
                question_id: created.question.question_id,
                caller_token: created.caller_token,
                wait_ms: Nullable::null(),
            },
            now(),
        )
        .expect("the agent reads its own question");
    assert_eq!(
        own.question.answer.as_ref().map(|record| &record.answer),
        Some(&QuestionAnswer::Input {
            text: ANSWER.to_owned()
        })
    );

    drop(client);
    drop(owner);
    wired.close().await;
}

// ---------------------------------------------------------------------------------------------
// A run of the disclosed checks, whose case below keeps to the row it names.
// ---------------------------------------------------------------------------------------------

/// KR-REQ-03.30, the file read only, through the worker's real path: a run of the disclosed checks
/// writes nothing to the terminal of the session whose worker performs it, and the answer has no
/// record that establishes synthetic input.
///
/// A real session runs a program that records every byte it reads from its terminal. The control
/// daemon's checks connection asks the worker's service to perform the checks twice, once naming
/// a file and once naming none. The request names no check: the worker performs the checks its
/// own context allows, and a headless session's is the file read alone, so each answer holds that
/// one record: none names synthetic input, the one check that sends input and needs a test context
/// of its own. Then the person types a sentinel, which is how the recording
/// is known to be complete, and it holds the sentinel and nothing else.
///
/// Not shown here: that the tree the read check opens is left as it was, which
/// `desktop_checks.rs`'s `the_authorised_file_check_leaves_the_file_and_its_directory_as_they_were`
/// shows; the screen image, the accessible element and the application launch, which only a
/// desktop-bound worker performs and this build performs only on macOS, so that what their
/// operations do to another application is not observed here, a headless session performing none
/// of them; and a keystroke delivered inside an isolated test context, which no check in this
/// build delivers.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_of_the_disclosed_checks_sends_nothing_to_the_sessions_terminal() {
    use kr_protocol::desktop::{
        CapabilityEvidenceSource, CapabilityState, DesktopChecksRequest, capabilities,
    };
    use kr_protocol::ids::RequestId;
    use kr_protocol::local::ControllerConnectionRole;

    const SENTINEL: &[u8] = b"typed-by-the-person-6208";

    let kept = tempfile::tempdir().expect("a directory for what the application keeps");
    let received = kept.path().join("received");
    let wired = wired(&bracketed_recording(&received)).await;
    let (mut client, attachment, epoch) = typist(&wired).await;

    // The file the person nominates.
    let tree = tempfile::tempdir().expect("a directory of this test's own");
    let file = tree.path().join("authorised.txt");
    std::fs::write(&file, b"the person nominated this").expect("the nominated file");
    let file = file.to_str().expect("a path that is text").to_owned();

    // The control daemon's checks connection.
    let mut daemon = BoundLink::connect(&wired.endpoint, build())
        .await
        .expect("connects");
    let role = ControllerConnectionRole::Checks;
    daemon
        .send(&ControlFrame::ControllerRole(role))
        .await
        .expect("declares the role");
    match daemon.recv().await.expect("the worker answers") {
        ControlFrame::ControllerRole(declared) => assert_eq!(declared, role),
        other => panic!("the worker answered {other:?}"),
    }
    let identity = Arc::clone(&wired.controller);
    let boot = wired.boot.clone();
    daemon
        .present_generation(move |nonce| {
            identity
                .generation_token(ControllerGeneration::new(1), &boot, nonce)
                .map_err(kr_ipc::IpcError::from)
        })
        .await
        .expect("the worker accepts the generation");

    for (id, nominated) in [(1, Some(file)), (2, None)] {
        let named = nominated.is_some();
        daemon
            .send(&ControlFrame::DesktopChecks(DesktopChecksRequest {
                request_id: RequestId::new(id),
                environment_id: wired.environment_id,
                authorised_file: Nullable(nominated),
            }))
            .await
            .expect("writes the request");
        let answer = tokio::time::timeout(LIVENESS_DEADLINE, async {
            loop {
                match daemon.recv().await.expect("the worker answers") {
                    ControlFrame::DesktopChecksAnswer(found) => return found,
                    ControlFrame::Notification(_) | ControlFrame::Event(_) => {}
                    other => panic!("the worker answered {other:?}"),
                }
            }
        })
        .await
        .expect("the worker answers in time");
        assert_eq!(answer.request_id, RequestId::new(id));
        let [record] = &answer.records[..] else {
            panic!("the read is the one check performed: {:?}", answer.records);
        };
        assert_eq!(
            record.capability.as_str(),
            capabilities::AUTHORISED_FILE_READ,
            "the one record is the read's, and none names synthetic input"
        );
        assert_eq!(
            record.evidence_source,
            CapabilityEvidenceSource::DisclosedProbe
        );
        // With a file the read is established, and with none it is not run.
        assert_eq!(
            record.state == CapabilityState::QualifiedAvailable,
            named,
            "{record:?}"
        );
    }

    // The person types, and the recording is read once it holds that: what a check wrote to the
    // terminal would have come before it.
    write_over(&mut client, &wired, attachment, epoch, 0, SENTINEL)
        .await
        .expect("the sentinel is accepted");
    let arrived = tokio::time::timeout(LIVENESS_DEADLINE, async {
        loop {
            if std::fs::read(&received).is_ok_and(|seen| contains(&seen, SENTINEL)) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(
        arrived.is_ok(),
        "what the person typed reached the application"
    );
    assert_eq!(
        std::fs::read(&received).expect("the recording"),
        SENTINEL,
        "what reached the application is what the person typed and nothing a check wrote"
    );

    drop(daemon);
    drop(client);
    wired.close().await;
}

// ---------------------------------------------------------------------------------------------
// KR-PERF-002: what the recogniser's deadline does not wait for, continued.
// ---------------------------------------------------------------------------------------------

/// KR-PERF-002: a close that is admitted discards the prefix the recogniser holds and accepts no
/// input after it.
///
/// A closing session reads the processes it owns with the session held, for as long as the kernel
/// takes, while it waits out its grace period. No keystroke can be waiting for that: from the
/// moment the close is admitted what the recogniser held goes with the lease, nothing is forwarded
/// at a deadline, and a write is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console holds back a lone Escape, which it cannot tell from the start of a sequence, so the Escape this case waits for does not come back"
)]
async fn a_close_discards_the_prefix_the_recogniser_holds_and_accepts_no_input() {
    let host = kr_ipc::testing::TempHost::create();
    let config = configuration(&host, BRACKETED_ECHO);
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let attachment = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    let epoch = session
        .acquire_input(attachment, connection(), None)
        .expect("the keys")
        .lease
        .epoch
        .get();
    let runtime = Arc::new(
        SessionRuntime::start(
            session,
            std::sync::Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    retained_within(&runtime, b"kr-ready.", LIVENESS_DEADLINE).await;

    // One boundary for all of it: the recogniser's own timer would otherwise forward the Escape
    // before the close is admitted.
    let gate = {
        let mut session = runtime.session();
        let accepted = session
            .write_input(attachment, epoch, 0, b"\x1b", None, Instant::now())
            .expect("accepted");
        assert_eq!(accepted.held_prefix_bytes, 1, "the Escape is held");
        let (acceptance, gate) = runtime.close_locked(&mut session, ClosureReason::CloseRequested);
        assert!(acceptance.initiated, "the close is admitted");
        assert!(
            session.paste_deadline().is_none(),
            "nothing is held for a deadline to forward"
        );
        assert!(
            session
                .write_input(attachment, epoch, 1, b"x", None, Instant::now())
                .is_err(),
            "and no further input is accepted"
        );
        gate
    };
    gate.release();
    let record = tokio::time::timeout(LIVENESS_DEADLINE, runtime.wait_closed())
        .await
        .expect("the closure completed");
    assert_eq!(record.reason, ClosureReason::CloseRequested);
    let seen = retained(&runtime.session());
    assert!(
        !contains(&seen, b"kr-ready.\x1b"),
        "the application never received the Escape: {seen:?}"
    );
}

/// KR-PERF-002: the output that has been ingested can be read while it is waiting on the disk.
///
/// A reader of the session's retained output takes the session, as the input measurement's poll
/// does. Output the application has written is retained when the ingest has recorded it, and the
/// disk is a further step; a reader behind the disk would see the output as late as the disk is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn output_is_readable_from_the_session_while_it_is_waiting_on_the_disk() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let wired = wired(BRACKETED_ECHO).await;
    let (mut client, attachment, epoch) = typist(&wired).await;

    let resume = until_the_output_waits_on_the_disk(&wired, &mut client, attachment, epoch).await;

    let read = Arc::new(AtomicBool::new(false));
    let (let_go, watchdog) = release_after_a_while(
        {
            let resume = resume.clone();
            move || {
                let _ = resume.send(());
            }
        },
        &read,
    );
    let runtime = Arc::clone(&wired.runtime);
    let seen = tokio::task::spawn_blocking(move || retained(&runtime.session()))
        .await
        .expect("the read ends");
    read.store(true, Ordering::Release);
    assert!(
        !let_go.load(Ordering::Acquire),
        "the read of the retained output was kept waiting by the output's write to the disk until \
         it was let go"
    );
    assert!(
        contains(&seen, b"kr-ready.x"),
        "the echo was retained before the disk had taken it: {seen:?}"
    );

    resume.send(()).expect("lets the write go");
    watchdog.join().expect("the watchdog ends");
    drop(client);
    wired.close().await;
}

/// What a held prefix's path records: each acquisition of the session with the instants it began
/// to wait, held the session and let go of it, the timer's wake against its deadline, and the
/// observation of the session's processes, in order.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console holds back a lone Escape, which it cannot tell from the start of a sequence, so the Escape this case waits for does not come back"
)]
async fn the_recorder_keeps_each_acquisition_on_a_held_prefix_s_path() {
    use kr_worker::trace::Site;

    let wired = wired(BRACKETED_ECHO).await;
    let (mut client, attachment, epoch) = typist(&wired).await;
    let trace = wired.runtime.trace();
    trace.arm();

    write_over(&mut client, &wired, attachment, epoch, 0, b"\x1b")
        .await
        .expect("the write is accepted");
    retained_within(&wired.runtime, b"kr-ready.\x1b", LIVENESS_DEADLINE).await;
    wired.runtime.observe_now();
    // The observation's result is put back by a wake of its own, after the reading. A recording
    // gives each event once, so what it gives is kept here as it comes.
    let mut events = Vec::new();
    let mut overflowed = false;
    let (observation, put_back) = tokio::time::timeout(LIVENESS_DEADLINE, async {
        loop {
            let recording = trace.recording();
            overflowed |= recording.overflowed;
            events.extend(recording.events);
            // An observation that was under way when the recorder was armed leaves a put-back and
            // no reading, so the pair is the first reading and the first put-back after it.
            if let Some(read) = events
                .iter()
                .position(|event| event.site == Site::Observation)
                && let Some(wake) = events[read..].iter().find(|event| {
                    event.site == Site::SupervisionWake
                        && event.value == kr_worker::runtime::SUPERVISION_PUT_BACK
                })
            {
                return (events[read], *wake);
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the observation's result was put back");
    // What had not finished being stored when the pair was found.
    let last = trace.recording();
    overflowed |= last.overflowed;
    events.extend(last.events);
    assert!(!overflowed, "a hold's events fit the recorder");

    let of = |site: Site| {
        events
            .iter()
            .filter(move |event| event.site == site)
            .copied()
            .collect::<Vec<_>>()
    };
    for site in [
        Site::InputAcceptance,
        Site::TimerLook,
        Site::TimerForward,
        Site::Ingest,
        Site::SupervisionWake,
    ] {
        let events = of(site);
        assert!(!events.is_empty(), "{site:?} was recorded");
        for event in events {
            assert!(
                event.begun <= event.held && event.held <= event.released,
                "{site:?} began to wait, held the session and let go of it in that order: {event:?}"
            );
        }
    }
    let accepted = of(Site::InputAcceptance)[0];
    assert!(
        accepted.value != 0,
        "the acceptance kept the deadline it set"
    );
    let woke = of(Site::TimerWake)[0];
    assert_eq!(
        woke.begun, accepted.value,
        "the timer slept for that deadline"
    );
    assert!(woke.held >= woke.begun, "and woke at or after it");
    let forwarded = of(Site::TimerForward)[0];
    assert!(
        forwarded.held >= woke.held,
        "and took the session after waking"
    );
    assert!(
        observation.begun <= observation.held,
        "the observation read for a span"
    );
    assert!(
        put_back.held >= observation.held,
        "and its result was put back after the reading ended"
    );

    drop(client);
    wired.close().await;
}

/// KR-REQ-07.13: a process the session started is recorded by an observation made with the session
/// let go.
///
/// The observation reads the processes on a copy of the record and puts what it found back, so
/// that the session is free while the kernel answers. What it found has to arrive in the record the
/// way it did when the reading kept the session. The supervision observes on its own once the
/// session has done something, and when it does is the machine's to say, so the case asks for one
/// and waits for the process it was told of rather than for a change.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_process_the_session_started_is_recorded_by_an_observation_made_with_the_session_let_go()
{
    let wired = wired("stty raw -echo; sleep 600 & printf 'kr-ready.%s;' \"$!\"; exec cat").await;
    // The shell says which process it started, between `kr-ready.` and a semicolon.
    let job: u64 = tokio::time::timeout(LIVENESS_DEADLINE, async {
        loop {
            let told = String::from_utf8_lossy(&retained(&wired.runtime.session())).into_owned();
            if let Some(pid) = told
                .split_once("kr-ready.")
                .and_then(|(_, rest)| rest.split_once(';'))
                .and_then(|(pid, _)| pid.parse().ok())
            {
                return pid;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the shell says which process it started");
    let recorded = |wired: &Wired| {
        wired
            .runtime
            .session()
            .owned()
            .expect("the session records what it owns")
            .record()
            .processes
            .iter()
            .any(|identity| identity.pid.get() == job)
    };

    wired.runtime.observe_now();
    tokio::time::timeout(LIVENESS_DEADLINE, async {
        while !recorded(&wired) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the process the shell started was recorded");
    let mut drained = wired.runtime.watch_drain_end();
    wired.close().await;
    drained
        .try_recv()
        .expect("the worker drained before its host directory was removed");
}

/// KR-REQ-07.13: a closure goes on once the observation of the session's processes that was under
/// way when it began has been put back.
///
/// Each step of a closure that observes the processes waits for an observation that has copied the
/// record out and not yet put its result back, so that the closure does not stop what the record
/// names before the record names what that reading found. The observation is stopped while it
/// reads, a close is begun and released, and the closure has to complete once the observation is
/// let go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closure_goes_on_once_the_observation_under_way_has_been_put_back() {
    let wired = wired("stty raw -echo; printf 'kr-ready.'; exec cat").await;
    retained_within(&wired.runtime, b"kr-ready.", LIVENESS_DEADLINE).await;

    let (reading, resume) = wired.runtime.pause_in_next_observation();
    wired.runtime.observe_now();
    tokio::time::timeout(LIVENESS_DEADLINE, reading)
        .await
        .expect("the observation reached its reading")
        .expect("the observation is reading");
    let (_, gate) = wired.runtime.close(ClosureReason::CloseRequested);
    gate.release();
    resume.send(()).expect("lets the observation go");

    let record = tokio::time::timeout(LIVENESS_DEADLINE, wired.runtime.wait_closed())
        .await
        .expect("the closure completed");
    assert_eq!(record.reason, ClosureReason::CloseRequested);
}

// ---------------------------------------------------------------------------------------------
// KR-PERF-002: a keystroke waits behind no disk work.
// ---------------------------------------------------------------------------------------------

/// What keeps the session, or something under it, busy while a held prefix waits.
#[derive(Clone, Copy, Debug)]
enum Stalled {
    /// The commit of a mutation's dispatch marker, which the mutation makes with the session held.
    Marker,
    /// The same commit, made by a thread that blocks and hands nothing off, as a commit to a busy
    /// disk does.
    BlockedMarker,
    /// The commit of the maintenance pass that prunes the receipt journal.
    Prune,
    /// The same commit, made by a thread that blocks and hands nothing off.
    BlockedPrune,
    /// The commit of a question to the ledger, made with the session held as a mutation makes it.
    Question,
    /// The commit of a host event the output ingest records with the session held.
    HostEvent,
    /// The same commit, made by a thread that blocks and hands nothing off.
    BlockedHostEvent,
    /// The session itself, held by something that takes as long as it likes.
    Session,
}

/// Where a held prefix's deadline falls in relation to the stall.
#[derive(Clone, Copy, Debug)]
enum Timing {
    /// The write arrives while the stall is in force.
    Arrives,
    /// The write was accepted before the stall began and is held; its deadline passes inside it.
    DeadlineFalls,
}

/// A root program that keeps what it reads in a file as well as echoing it, with bracketed paste
/// enabled, and that writes a sequence of its own into its output when a named pipe is written to.
///
/// What reached the application can then be read without the worker, which a case that stops the
/// worker's session cannot use.
fn triggered_recording(
    received: &std::path::Path,
    trigger: &std::path::Path,
    output: &str,
) -> String {
    format!(
        "stty raw -echo; printf '\\033[?2004hkr-ready.'; \
         ( while cat {} >/dev/null; do printf '{output}'; done ) & exec tee {}",
        kr_worker::testing::shell_quoted(trigger),
        kr_worker::testing::shell_quoted(received)
    )
}

/// A worker with a session whose application keeps what it is typed, and the attachment typing.
struct Rig {
    _kept: tempfile::TempDir,
    /// The file the application keeps what it reads in, which a Windows host does not read.
    #[cfg_attr(windows, allow(dead_code))]
    received: std::path::PathBuf,
    trigger: std::path::PathBuf,
    client: LocalClient,
    attachment: AttachmentId,
    epoch: kr_protocol::ids::InputLeaseEpoch,
    sequence: u64,
    /// What the application has been typed so far, in the order it was handed to the worker.
    typed: Vec<u8>,
    questions: u32,
    // Declared last: the directory is removed after every field above has let go of its files.
    wired: Wired,
}

impl Rig {
    /// Starts the worker. `output` is what the application prints when the trigger is pulled.
    async fn start(output: &str) -> Self {
        Self::from_script(|received, trigger| triggered_recording(received, trigger, output)).await
    }

    /// Starts the worker with an application that reads nothing until the trigger is pulled, and
    /// keeps all it reads ([`common::KEEPS_WHAT_IT_READS`], which says why it is not `tee`).
    async fn start_late() -> Self {
        Self::from_script(|received, trigger| {
            format!(
                "stty raw -echo; printf '\\033[?2004hkr-ready.'; cat {} >/dev/null; \
                 exec {} {}",
                kr_worker::testing::shell_quoted(trigger),
                common::KEEPS_WHAT_IT_READS,
                kr_worker::testing::shell_quoted(received)
            )
        })
        .await
    }

    async fn from_script(
        script: impl FnOnce(&std::path::Path, &std::path::Path) -> String,
    ) -> Self {
        let kept = tempfile::tempdir().expect("a directory for what the application keeps");
        let received = kept.path().join("received");
        let trigger = kept.path().join("trigger");
        // A Windows host has no named pipe to make this way; the cases that pull the trigger are
        // not run there.
        #[cfg(unix)]
        {
            let made = std::process::Command::new("mkfifo")
                .arg(&trigger)
                .status()
                .expect("mkfifo runs");
            assert!(made.success(), "the trigger is made");
        }
        let wired = wired(&script(&received, &trigger)).await;
        let (client, attachment, epoch) = typist(&wired).await;
        Self {
            _kept: kept,
            received,
            trigger,
            wired,
            client,
            attachment,
            epoch,
            sequence: 0,
            typed: Vec::new(),
            questions: 0,
        }
    }

    /// Hands the worker one write, and returns what it answered and when the write began.
    async fn write(&mut self, bytes: &[u8]) -> (InputWriteResult, Instant) {
        let began = Instant::now();
        let accepted = write_over(
            &mut self.client,
            &self.wired,
            self.attachment,
            self.epoch,
            self.sequence,
            bytes,
        )
        .await
        .expect("the write is accepted");
        self.sequence += 1;
        self.typed.extend_from_slice(bytes);
        (accepted, began)
    }

    /// What the application has received, read from the file it keeps.
    #[cfg(not(windows))]
    fn received(&self) -> Vec<u8> {
        std::fs::read(&self.received).unwrap_or_default()
    }

    /// What the application has been handed, read from what the terminal's writer wrote.
    ///
    /// A Windows pseudo-console holds back a lone Escape, which it cannot tell from the start of a
    /// sequence, so the application does not see one for a while whatever the host did, and a file
    /// the application keeps says nothing of the host's wait. What the writer wrote to the
    /// pseudo-console is the host's last step, and it is the same observation on every platform
    /// that touches nothing of the session's.
    #[cfg(windows)]
    fn received(&self) -> Vec<u8> {
        self.wired
            .runtime
            .input()
            .terminal_writes()
            .into_iter()
            .filter(|write| write.of_a_lease)
            .flat_map(|write| write.bytes)
            .collect()
    }

    /// Waits until the application has received everything typed so far, and says when that was.
    async fn until_everything_typed_arrived(&self) -> Option<Instant> {
        tokio::time::timeout(LIVENESS_DEADLINE, async {
            loop {
                if self.received() == self.typed {
                    return Instant::now();
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .ok()
    }

    /// Pulls the trigger: the application prints what it was told to.
    async fn pull_the_trigger(&self) {
        let trigger = self.trigger.clone();
        tokio::task::spawn_blocking(move || std::fs::write(trigger, b"x"))
            .await
            .expect("the trigger task ends")
            .expect("the trigger is pulled");
    }

    async fn close(self) {
        drop(self.client);
        self.wired.close().await;
    }
}

/// A stall that has begun: what lets it go, and the work that is stopped in it.
struct Standing {
    release: std::sync::mpsc::Sender<()>,
    stopped: Option<tokio::task::JoinHandle<()>>,
}

/// Begins `stalled` and returns once the work is stopped in it.
async fn stall(rig: &mut Rig, stalled: Stalled) -> Standing {
    let wired = &rig.wired;
    let (reached, release, stopped) = match stalled {
        Stalled::Marker | Stalled::BlockedMarker => {
            let (reached, release) = {
                let mut session = wired.runtime.session();
                let journal = session.journal_mut().expect("this session keeps a journal");
                if matches!(stalled, Stalled::Marker) {
                    journal.stall_next_marker()
                } else {
                    journal.stall_next_marker_blocking()
                }
            };
            let mut other = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
                .await
                .expect("connects");
            let (target, session_id) = (wired.target(), wired.session_id);
            let attaching = tokio::spawn(async move {
                let _ = other
                    .mutate(
                        Method::SessionAttach,
                        ActionId::new(kr_ipc::new_uuid()),
                        target,
                        &terminal(session_id, Some("xterm-256color")),
                    )
                    .await;
            });
            (reached, release, Some(attaching))
        }
        Stalled::Prune | Stalled::BlockedPrune => {
            let (reached, release) = {
                let mut session = wired.runtime.session();
                let journal = session.journal_mut().expect("this session keeps a journal");
                if matches!(stalled, Stalled::Prune) {
                    journal.stall_next_prune()
                } else {
                    journal.stall_next_prune_blocking()
                }
            };
            // As maintenance runs: a task of the worker's own runtime.
            let service = Arc::clone(&wired.service);
            let pass = tokio::spawn(async move { service.maintain_now() });
            let pass = tokio::spawn(async move {
                let _ = pass.await;
            });
            (reached, release, Some(pass))
        }
        Stalled::Question => {
            let (reached, release) = wired.service.questions().stall_next_commit();
            // As a question's creation is made: with the session held, by a source that is inside
            // it. A caller outside the session is refused before anything is committed.
            rig.questions += 1;
            let request_id = format!("push-anyway-{}", rig.questions);
            let (service, runtime) = (Arc::clone(&wired.service), Arc::clone(&wired.runtime));
            let session_id = wired.session_id;
            let asking = tokio::task::spawn_blocking(move || {
                let _session = runtime.session();
                let source = kr_worker::questions::VerifiedSource {
                    process: kr_ipc::identity::current_process_start_identity()
                        .expect("a process identity"),
                    executable: Some("kr-test-agent".to_owned()),
                    session_member: true,
                    ancestry: true,
                    launch_channel: false,
                    connection_id: ConnectionId::new(kr_ipc::new_uuid()),
                };
                let now = kr_worker::questions::Now {
                    utc_ms: kr_ipc::now_ms(),
                    boot_ms: kr_ipc::clock::boot_elapsed_ms(),
                };
                let _ = service.questions().create(
                    &source,
                    &kr_protocol::question::QuestionCreateParams {
                        session_id,
                        request_id,
                        agent_name: Nullable::some("kr-test-agent".to_owned()),
                        context: "The build finished with two failing tests.".to_owned(),
                        question: "Push the branch anyway?".to_owned(),
                        kind: kr_protocol::question::QuestionKind::Confirm,
                        choices: Vec::new(),
                        requested_expiry_ms: Nullable::null(),
                        wait_ms: Nullable::null(),
                    },
                    now,
                    kr_worker::testing::order_stamp(0),
                );
            });
            let asking = tokio::spawn(async move {
                let _ = asking.await;
            });
            (reached, release, Some(asking))
        }
        Stalled::HostEvent | Stalled::BlockedHostEvent => {
            // The attachment's terminal takes no clipboard writes, so one the application asks for
            // is a host event, and the ingest records it with the session held.
            let (reached, release) = {
                let mut session = wired.runtime.session();
                session.decline_clipboard_writes(rig.attachment);
                let journal = session.journal_mut().expect("this session keeps a journal");
                if matches!(stalled, Stalled::HostEvent) {
                    journal.stall_next_host_events()
                } else {
                    journal.stall_next_host_events_blocking()
                }
            };
            rig.pull_the_trigger().await;
            (reached, release, None)
        }
        Stalled::Session => {
            let (reached, release) = wired.runtime.hold_the_session();
            (reached, release, None)
        }
    };
    tokio::time::timeout(LIVENESS_DEADLINE, reached)
        .await
        .unwrap_or_else(|_| panic!("{stalled:?}: the work did not reach its stall"))
        .unwrap_or_else(|_| panic!("{stalled:?}: the stall was dropped before it was reached"));
    Standing { release, stopped }
}

/// Lets a stall go after a while, and says whether it had to.
///
/// A regression leaves the stall holding what the case waits for, and the case then fails naming
/// the wait: the stall is let go after `after`, and what arrives later arrives too late.
struct LetGo {
    done: Arc<std::sync::atomic::AtomicBool>,
    let_go: Arc<std::sync::atomic::AtomicBool>,
    /// The moment the stall was let go, when it had to be.
    let_go_at: Arc<std::sync::Mutex<Option<Instant>>>,
    thread: std::thread::JoinHandle<()>,
}

impl LetGo {
    fn after(release: std::sync::mpsc::Sender<()>, after: Duration) -> Self {
        use std::sync::atomic::{AtomicBool, Ordering};

        let (done, let_go) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        let let_go_at = Arc::new(std::sync::Mutex::new(None));
        let thread = {
            let (done, let_go, let_go_at) = (
                Arc::clone(&done),
                Arc::clone(&let_go),
                Arc::clone(&let_go_at),
            );
            std::thread::spawn(move || {
                let began = Instant::now();
                while began.elapsed() < after {
                    if done.load(Ordering::Acquire) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                if !done.load(Ordering::Acquire) {
                    *let_go_at
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Instant::now());
                    let_go.store(true, Ordering::Release);
                    let _ = release.send(());
                }
            })
        };
        Self {
            done,
            let_go,
            let_go_at,
            thread,
        }
    }

    /// Says the stall is no longer needed, and returns whether it had to be let go.
    fn finish(self) -> bool {
        self.finish_at().is_some()
    }

    /// Says the stall is no longer needed, and returns the moment it was let go when it had to be.
    fn finish_at(self) -> Option<Instant> {
        use std::sync::atomic::Ordering;

        self.done.store(true, Ordering::Release);
        self.thread.join().expect("the watchdog ends");
        let at = *self
            .let_go_at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        debug_assert_eq!(at.is_some(), self.let_go.load(Ordering::Acquire));
        at
    }
}

/// Something that writes to the disk the test runs on for as long as it lives, the way a process
/// beside the worker does.
struct DiskWriter {
    stop: Arc<std::sync::atomic::AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}

impl DiskWriter {
    fn beside(directory: &std::path::Path) -> Self {
        use std::io::Write as _;
        use std::sync::atomic::{AtomicBool, Ordering};

        let stop = Arc::new(AtomicBool::new(false));
        let path = directory.join("disk-writer");
        let thread = {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let block = vec![0x5a_u8; 4 * 1024 * 1024];
                while !stop.load(Ordering::Acquire) {
                    if let Ok(mut file) = std::fs::File::create(&path) {
                        let _ = file.write_all(&block);
                        let _ = file.sync_all();
                    }
                }
                let _ = std::fs::remove_file(&path);
            })
        };
        Self { stop, thread }
    }

    fn stop(self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        self.thread.join().expect("the disk writer ends");
    }
}

/// One prefix typed under one stall: the bytes the application has received once the prefix has
/// been handed to it, and how long after the write began that was.
///
/// What the application received is read from the file it keeps, which touches nothing of the
/// worker's, so the observation waits for no lock of the session's. The stall is let go only after
/// the prefix has been seen, or after `stalled_for` where a case bounds it. A prefix the
/// application read only after the stall was let go has waited for it unless the worker had written
/// it to the terminal by then: a box too busy to run the application is not the worker holding the
/// prefix back ([`kept_waiting_by_the_stall`]).
async fn a_prefix_meets(
    rig: &mut Rig,
    stalled: Stalled,
    timing: Timing,
    prefix: &[u8],
    stalled_for: Duration,
) -> Duration {
    // A held prefix whose deadline falls inside the stall is accepted first, and the recogniser's
    // timer is stopped at that deadline, so that the stall can begin before the prefix is
    // forwarded.
    let at_deadline = match timing {
        Timing::Arrives => None,
        Timing::DeadlineFalls => {
            let (reached, go) = rig.wired.runtime.pause_the_timer_at_its_deadline();
            let (accepted, _) = rig.write(prefix).await;
            assert_eq!(
                accepted.held_prefix_bytes.get(),
                prefix.len() as u64,
                "{stalled:?}, {timing:?}: the prefix {prefix:?} is held"
            );
            tokio::time::timeout(LIVENESS_DEADLINE, reached)
                .await
                .expect("the timer reached the deadline")
                .expect("the timer is waiting");
            Some(go)
        }
    };

    let standing = stall(rig, stalled).await;
    let letting_go = LetGo::after(standing.release.clone(), stalled_for);
    let began = match at_deadline {
        Some(go) => {
            let began = Instant::now();
            go.send(()).expect("lets the timer go on");
            began
        }
        None => {
            let (accepted, began) = rig.write(prefix).await;
            assert_eq!(
                accepted.held_prefix_bytes.get(),
                prefix.len() as u64,
                "{stalled:?}, {timing:?}: the prefix {prefix:?} is held"
            );
            began
        }
    };
    let arrived = rig.until_everything_typed_arrived().await;
    let let_go_at = letting_go.finish_at();
    let arrived = arrived.unwrap_or_else(|| {
        panic!(
            "{stalled:?}, {timing:?}: the application never received {prefix:?}: {:?}",
            rig.received()
        )
    });
    let hold = arrived.duration_since(began);
    eprintln!("{stalled:?}, {timing:?}, {prefix:?}: received {hold:?} after the write began");
    let written = the_write_that_completed(rig);
    assert!(
        !kept_waiting_by_the_stall(rig, let_go_at),
        "{stalled:?}, {timing:?}: {prefix:?} was kept waiting by the stall until it was let go \
         ({hold:?}, written to the terminal {:?} after the write began)",
        written.map(|written| written.saturating_duration_since(began))
    );
    if let_go_at.is_some() {
        eprintln!(
            "{stalled:?}, {timing:?}, {prefix:?}: written to the terminal before the stall was let \
             go, and read by the application {hold:?} after the write began"
        );
    }

    // A stall that was let go has gone already, and nothing is left to receive a second release.
    let released = standing.release.send(());
    assert!(
        released.is_ok() || let_go_at.is_some(),
        "{stalled:?}, {timing:?}: the stall could not be let go"
    );
    if let Some(stopped) = standing.stopped {
        let _ = stopped.await;
    }
    hold
}

/// When the worker had written everything the rig has typed to the terminal: the moment of the
/// write that brought the lease's bytes written, counted from the start, to the length typed. None
/// while it has not.
///
/// A write is recorded after it returns, so a write of an earlier step can be recorded late; that
/// one counts toward the bytes before this step's and never reaches the length typed by this one.
fn the_write_that_completed(rig: &Rig) -> Option<Instant> {
    let mut written = 0;
    rig.wired
        .runtime
        .input()
        .terminal_writes()
        .into_iter()
        .filter(|write| write.of_a_lease)
        .find_map(|write| {
            written += write.bytes.len();
            (written >= rig.typed.len()).then_some(write.at)
        })
}

/// Whether the worker kept what was typed waiting for the stall, given the moment the stall was let
/// go when it had to be. The application can read late on a busy box; that is not the worker holding
/// the bytes. They were held if the worker had not written them all to the terminal by the time the
/// stall was let go.
fn kept_waiting_by_the_stall(rig: &Rig, let_go_at: Option<Instant>) -> bool {
    let_go_at.is_some_and(|let_go_at| {
        the_write_that_completed(rig).is_none_or(|written| written > let_go_at)
    })
}

/// The case behind the first three forced cases: a lone Escape under one stall, with the stall
/// let go after `stalled_for` at the latest.
async fn a_lone_escape_meets(stalled: Stalled, timing: Timing, stalled_for: Duration) {
    let mut rig = Rig::start(HOST_EVENT_OUTPUT).await;
    a_prefix_meets(&mut rig, stalled, timing, b"\x1b", stalled_for).await;
    rig.close().await;
}

/// What the application prints when its trigger is pulled: a clipboard write.
const HOST_EVENT_OUTPUT: &str = "\\033]52;c;aGk=\\007";

/// Every prefix of the bracketed-paste start delimiter that the recogniser holds, shortest first,
/// and the longest prefix of the end delimiter, which the start's do not include.
fn the_held_prefixes() -> Vec<&'static [u8]> {
    let mut prefixes: Vec<&'static [u8]> = (1..PASTE_START.len())
        .map(|length| &PASTE_START[..length])
        .collect();
    prefixes.push(&PASTE_END[..PASTE_END.len() - 1]);
    prefixes
}

/// How many times the split delimiter is offered before a run is taken for one that cannot keep the
/// recogniser's deadline at all.
const SPLIT_ATTEMPTS: u32 = 20;

/// KR-PERF-002: the delimiter split across two writes, with `stalled` in force. The first part is
/// held; the second arrives within the recogniser's deadline and completes it, so the delimiter is
/// forwarded once whole and the paste it opens is recognised. A watchdog lets the stall go if
/// either write waits for it.
///
/// The claim is about a second part that reaches the recogniser inside its deadline, and the
/// deadline is the recogniser's own, kept exactly. Whether it did is read from the recogniser,
/// which keeps the last prefix it forwarded because it had held it for the deadline:
///
/// - No such prefix since the first write began: the first part was still held when the second
///   arrived, which is inside the deadline however busy the box was, and the delimiter must be
///   whole. This is the claim.
/// - Such a prefix: the first part ran out of time before the second reached the recogniser, as
///   it is meant to, and says nothing of the claim. It must have been held for the whole
///   deadline, and begun to be held after the first write began; anything shorter is a recogniser
///   that forwards too soon, and the case fails. The delimiter is offered again.
async fn a_delimiter_split_across_two_writes_meets(rig: &mut Rig, stalled: Stalled) {
    for attempt in 1..=SPLIT_ATTEMPTS {
        let delimiters_before = count(&rig.received(), PASTE_START);
        let standing = stall(rig, stalled).await;
        let letting_go = LetGo::after(standing.release.clone(), Duration::from_secs(5));
        let (first, first_began) = rig.write(&PASTE_START[..4]).await;
        assert_eq!(
            first.held_prefix_bytes.get(),
            4,
            "{stalled:?}: the first part is held"
        );
        // The rest of the delimiter, and a payload behind it, in one write.
        let rest = [&PASTE_START[4..], &b"kr-payload"[..]].concat();
        let (second, _) = rig.write(&rest).await;
        let (expiry, opened) = {
            let input = rig.wired.runtime.input().lock();
            (
                input
                    .last_expiry()
                    .filter(|expired| expired.since >= first_began),
                input.paste_open(),
            )
        };
        if let Some(expired) = expiry {
            assert!(
                expired.now.saturating_duration_since(expired.since)
                    >= kr_worker::input::RECOGNISER_DEADLINE,
                "{stalled:?}: the recogniser forwarded the first part after holding it for {:?}, \
                 before its deadline",
                expired.now.saturating_duration_since(expired.since)
            );
            assert!(
                !opened,
                "{stalled:?}: a prefix that had run out of time still completed the delimiter and \
                 opened a paste"
            );
        } else {
            assert_eq!(
                second.forwarded_bytes.get(),
                (PASTE_START.len() + b"kr-payload".len()) as u64,
                "{stalled:?}: the second part reached the worker inside the recogniser's deadline \
                 and completes the delimiter, which is forwarded whole with the payload behind it"
            );
            assert!(
                opened,
                "{stalled:?}: the delimiter was recognised, which is what opens a paste: a prefix \
                 that had expired and was forwarded with the bytes behind it opens none"
            );
        }
        let arrived = rig.until_everything_typed_arrived().await;
        let let_go_at = letting_go.finish_at();
        assert!(
            !kept_waiting_by_the_stall(rig, let_go_at),
            "{stalled:?}: the split delimiter was kept waiting by the stall until it was let go"
        );
        assert!(
            arrived.is_some(),
            "{stalled:?}: the delimiter did not reach the application whole while the stall was in force: {:?}",
            rig.received()
        );
        // A stall that was let go has gone already, and nothing is left to receive a second
        // release.
        let released = standing.release.send(());
        assert!(
            released.is_ok() || let_go_at.is_some(),
            "{stalled:?}: the stall could not be let go"
        );
        if let Some(stopped) = standing.stopped {
            let _ = stopped.await;
        }
        if expiry.is_some() {
            // Nothing is held and no paste is open, so the next attempt starts from a clean
            // recogniser.
            eprintln!(
                "{stalled:?}: attempt {attempt} of the split delimiter reached the recogniser after \
                 its deadline, and is offered again"
            );
            continue;
        }
        assert_eq!(
            count(&rig.received(), PASTE_START) - delimiters_before,
            1,
            "{stalled:?}: the delimiter was forwarded once"
        );
        return;
    }
    panic!(
        "{stalled:?}: none of {SPLIT_ATTEMPTS} attempts at the split delimiter reached the \
         recogniser inside its deadline"
    );
}

/// KR-PERF-002: every prefix length of the start delimiter, and the delimiter split across two
/// writes, reaches the application while `stalled` is in force, with a disk writer beside the
/// worker when `beside_a_disk_writer` says so.
async fn every_prefix_meets(stalled: Stalled, beside_a_disk_writer: bool) {
    let mut rig = Rig::start(HOST_EVENT_OUTPUT).await;
    let writer = beside_a_disk_writer.then(|| DiskWriter::beside(rig._kept.path()));
    for timing in [Timing::Arrives, Timing::DeadlineFalls] {
        for prefix in the_held_prefixes() {
            a_prefix_meets(&mut rig, stalled, timing, prefix, Duration::from_secs(5)).await;
        }
    }
    a_delimiter_split_across_two_writes_meets(&mut rig, stalled).await;
    if let Some(writer) = writer {
        writer.stop();
    }
    rig.close().await;
}

macro_rules! forced_cases {
    ($($(#[$meta:meta])* $name:ident: $stalled:expr, $timing:expr, $millis:expr;)*) => {
        $(
            $(#[$meta])*
            #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
            async fn $name() {
                a_lone_escape_meets($stalled, $timing, Duration::from_millis($millis)).await;
            }
        )*
    };
}

forced_cases! {
    /// KR-PERF-002: a lone Escape that arrives while a mutation's marker commit is stalled for
    /// 100 ms reaches the application before the stall ends.
    a_lone_escape_arriving_during_a_marker_commit_stalled_100_ms_reaches_the_application:
        Stalled::Marker, Timing::Arrives, 100;
    /// KR-PERF-002: the same, stalled for 300 ms.
    a_lone_escape_arriving_during_a_marker_commit_stalled_300_ms_reaches_the_application:
        Stalled::Marker, Timing::Arrives, 300;
    /// KR-PERF-002: a held Escape whose deadline passes inside a marker commit stalled for 100 ms.
    a_held_escape_whose_deadline_falls_in_a_marker_commit_stalled_100_ms_reaches_the_application:
        Stalled::Marker, Timing::DeadlineFalls, 100;
    /// KR-PERF-002: the same, stalled for 300 ms.
    a_held_escape_whose_deadline_falls_in_a_marker_commit_stalled_300_ms_reaches_the_application:
        Stalled::Marker, Timing::DeadlineFalls, 300;
    /// KR-PERF-002: a lone Escape that arrives while the maintenance prune's commit is stalled.
    a_lone_escape_arriving_during_a_stalled_maintenance_prune_reaches_the_application:
        Stalled::Prune, Timing::Arrives, 300;
    /// KR-PERF-002: a held Escape whose deadline passes inside a stalled maintenance prune.
    a_held_escape_whose_deadline_falls_in_a_stalled_maintenance_prune_reaches_the_application:
        Stalled::Prune, Timing::DeadlineFalls, 300;
    /// KR-PERF-002: a lone Escape that arrives while a question's commit is stalled.
    a_lone_escape_arriving_during_a_stalled_question_commit_reaches_the_application:
        Stalled::Question, Timing::Arrives, 300;
    /// KR-PERF-002: a held Escape whose deadline passes inside a stalled question commit.
    a_held_escape_whose_deadline_falls_in_a_stalled_question_commit_reaches_the_application:
        Stalled::Question, Timing::DeadlineFalls, 300;
    /// KR-PERF-002: a lone Escape that arrives while the ingest's host-event commit is stalled.
    #[cfg_attr(windows, ignore = "the application's input is read through a named pipe trigger")]
    a_lone_escape_arriving_during_a_stalled_host_event_commit_reaches_the_application:
        Stalled::HostEvent, Timing::Arrives, 300;
    /// KR-PERF-002: a held Escape whose deadline passes inside a stalled host-event commit.
    #[cfg_attr(windows, ignore = "the application's input is read through a named pipe trigger")]
    a_held_escape_whose_deadline_falls_in_a_stalled_host_event_commit_reaches_the_application:
        Stalled::HostEvent, Timing::DeadlineFalls, 300;
    /// KR-PERF-002: a lone Escape that arrives while the session is held for 100 ms.
    a_lone_escape_arriving_while_the_session_is_held_100_ms_reaches_the_application:
        Stalled::Session, Timing::Arrives, 100;
    /// KR-PERF-002: the same, held for 300 ms.
    a_lone_escape_arriving_while_the_session_is_held_300_ms_reaches_the_application:
        Stalled::Session, Timing::Arrives, 300;
    /// KR-PERF-002: a held Escape whose deadline passes while the session is held for 100 ms.
    a_held_escape_whose_deadline_falls_while_the_session_is_held_100_ms_reaches_the_application:
        Stalled::Session, Timing::DeadlineFalls, 100;
    /// KR-PERF-002: the same, held for 300 ms.
    a_held_escape_whose_deadline_falls_while_the_session_is_held_300_ms_reaches_the_application:
        Stalled::Session, Timing::DeadlineFalls, 300;
}

/// KR-PERF-002: a lone Escape reaches the application while a commit blocks the one thread the
/// worker's runtime has.
///
/// A commit to a busy disk blocks the thread it is made on and hands nothing back. On a host with
/// one processor the runtime has one thread for its tasks, so a mutation that made its commits on
/// that thread would stop the connection reading the Escape and the timer forwarding it, whatever
/// the input path takes.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_lone_escape_reaches_the_application_while_a_commit_blocks_the_only_thread_of_the_runtime()
 {
    a_lone_escape_meets(Stalled::BlockedMarker, Timing::Arrives, LIVENESS_DEADLINE).await;
}

/// KR-PERF-002: a lone Escape reaches the application while the maintenance pass's commit blocks
/// the one thread the worker's runtime has.
///
/// Maintenance runs as a task of the worker's runtime, and its prune commits with the session
/// held. On one thread, a pass that kept the thread for that commit would stop the connection and
/// the timer whatever the input path takes.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_lone_escape_reaches_the_application_while_a_prune_blocks_the_only_thread_of_the_runtime()
{
    a_lone_escape_meets(Stalled::BlockedPrune, Timing::Arrives, LIVENESS_DEADLINE).await;
}

/// KR-PERF-002: a lone Escape reaches the application while the ingest's host-event commit blocks
/// the one thread the worker's runtime has.
///
/// The ingest records a host event with the session held, on a task of the worker's runtime. On
/// one thread, an ingest that kept the thread for that commit would stop the connection and the
/// timer whatever the input path takes.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
#[cfg_attr(
    windows,
    ignore = "the application's input is read through a named pipe trigger"
)]
async fn a_lone_escape_reaches_the_application_while_a_host_event_commit_blocks_the_only_thread_of_the_runtime()
 {
    a_lone_escape_meets(
        Stalled::BlockedHostEvent,
        Timing::Arrives,
        LIVENESS_DEADLINE,
    )
    .await;
}

/// KR-PERF-002: every prefix length of the start delimiter, and the delimiter split across two
/// writes, reach the application while the stall is in force.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_held_prefix_reaches_the_application_during_a_stalled_marker_commit() {
    every_prefix_meets(Stalled::Marker, false).await;
}

/// KR-PERF-002: every prefix length of the start delimiter, and the delimiter split across two
/// writes, reach the application while the stall is in force.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_held_prefix_reaches_the_application_during_a_stalled_maintenance_prune() {
    every_prefix_meets(Stalled::Prune, false).await;
}

/// KR-PERF-002: every prefix length of the start delimiter, and the delimiter split across two
/// writes, reach the application while the stall is in force.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_held_prefix_reaches_the_application_during_a_stalled_question_commit() {
    every_prefix_meets(Stalled::Question, false).await;
}

/// KR-PERF-002: every prefix length of the start delimiter, and the delimiter split across two
/// writes, reach the application while the stall is in force.
#[cfg_attr(
    windows,
    ignore = "the application's input is read through a named pipe trigger"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_held_prefix_reaches_the_application_during_a_stalled_host_event_commit() {
    every_prefix_meets(Stalled::HostEvent, false).await;
}

/// KR-PERF-002: every prefix length of the start delimiter, and the delimiter split across two
/// writes, reach the application while the stall is in force.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_held_prefix_reaches_the_application_while_the_session_is_held() {
    every_prefix_meets(Stalled::Session, false).await;
}

/// KR-PERF-002: every prefix length of the start delimiter, and the delimiter split across two
/// writes, reach the application while the stall is in force.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_held_prefix_reaches_the_application_during_a_stalled_marker_commit_beside_a_disk_writer()
 {
    every_prefix_meets(Stalled::Marker, true).await;
}

/// KR-PERF-002: every prefix length of the start delimiter, and the delimiter split across two
/// writes, reach the application while the stall is in force.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_held_prefix_reaches_the_application_during_a_stalled_maintenance_prune_beside_a_disk_writer()
 {
    every_prefix_meets(Stalled::Prune, true).await;
}

/// KR-PERF-002: every prefix length of the start delimiter, and the delimiter split across two
/// writes, reach the application while the stall is in force.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_held_prefix_reaches_the_application_during_a_stalled_question_commit_beside_a_disk_writer()
 {
    every_prefix_meets(Stalled::Question, true).await;
}

/// KR-PERF-002: every prefix length of the start delimiter, and the delimiter split across two
/// writes, reach the application while the stall is in force.
#[cfg_attr(
    windows,
    ignore = "the application's input is read through a named pipe trigger"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_held_prefix_reaches_the_application_during_a_stalled_host_event_commit_beside_a_disk_writer()
 {
    every_prefix_meets(Stalled::HostEvent, true).await;
}

/// KR-PERF-002: every prefix length of the start delimiter, and the delimiter split across two
/// writes, reach the application while the stall is in force.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_held_prefix_reaches_the_application_while_the_session_is_held_beside_a_disk_writer()
{
    every_prefix_meets(Stalled::Session, true).await;
}

// ---------------------------------------------------------------------------------------------
// KR-PERF-002: what the input domain keeps exact while the session is busy.
// ---------------------------------------------------------------------------------------------

/// As [`write_over`], for a connection moved into a task of its own.
async fn write_in(
    client: &mut LocalClient,
    session_id: SessionId,
    attachment_id: AttachmentId,
    epoch: kr_protocol::ids::InputLeaseEpoch,
    sequence: u64,
    bytes: &[u8],
) -> Result<InputWriteResult, kr_protocol::error::ProtocolError> {
    client
        .request(
            Method::InputWrite,
            &InputWriteParams {
                session_id,
                attachment_id,
                epoch,
                sequence: kr_protocol::ids::InputSequence::new(sequence),
                input: InputContent::Bytes {
                    bytes: Bytes::new(bytes.to_vec()),
                },
            },
        )
        .await
        .expect("reaches the worker")
        .map(|value| value.to_typed().expect("decodes"))
}

/// KR-PERF-002, KR-REQ-08.62: a takeover in the middle of a burst of keystrokes counts exactly what
/// it discards, whether or not the session is held while the burst runs.
///
/// One attachment types a burst while the application reads nothing, and another takes the lease
/// part way through. Every byte the first was told was accepted is either in the application's
/// file or in the count the takeover reports, once. With the session held, the takeover waits for
/// it while the keystrokes go on without it, and takes the lease when the session comes free.
async fn a_takeover_in_a_burst_counts_what_it_discards(hold_the_session: bool) {
    const WRITES: usize = 4_000;
    const LENGTH: usize = 200;
    const BEFORE_THE_TAKEOVER: usize = 100;

    let mut rig = Rig::start_late().await;
    let mut other = LocalClient::connect(&rig.wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let second = attach_over(&mut other, &rig.wired, Some("xterm-256color")).await;

    let held = hold_the_session.then(|| rig.wired.runtime.hold_the_session());
    let held = match held {
        Some((reached, release)) => {
            tokio::time::timeout(LIVENESS_DEADLINE, reached)
                .await
                .expect("the session is held")
                .expect("the holder holds it");
            Some(release)
        }
        None => None,
    };

    let progress = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (session_id, attachment, epoch) = (rig.wired.session_id, rig.attachment, rig.epoch);
    // The first attachment's connection goes to the task that types the burst, and the rig keeps
    // one that nothing uses.
    let spare = LocalClient::connect(&rig.wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let mut first = std::mem::replace(&mut rig.client, spare);
    let bursting = {
        let progress = Arc::clone(&progress);
        tokio::spawn(async move {
            let bytes = [b'k'; LENGTH];
            let mut accepted = 0_u64;
            for sequence in 0..WRITES {
                let Ok(written) = write_in(
                    &mut first,
                    session_id,
                    attachment,
                    epoch,
                    sequence as u64,
                    &bytes,
                )
                .await
                else {
                    break;
                };
                accepted += written.forwarded_bytes.get() + written.held_prefix_bytes.get();
                progress.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            }
            (accepted, first)
        })
    };
    let begun = async {
        while progress.load(std::sync::atomic::Ordering::Acquire) < BEFORE_THE_TAKEOVER {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    let taking = acquire_over(&mut other, &rig.wired, second);
    let taken = if let Some(release) = held {
        // The takeover waits for the session. The burst has gone on without it: a watchdog lets
        // the session go after a while, and then the burst has waited for it.
        let letting_go = LetGo::after(release.clone(), Duration::from_secs(10));
        let (taken, began) = tokio::join!(taking, async {
            let began = tokio::time::timeout(Duration::from_secs(20), begun).await;
            let _ = release.send(());
            began
        });
        assert!(
            !letting_go.finish(),
            "the burst was kept waiting by the held session until it was let go"
        );
        began.expect("the burst went on while the session was held");
        taken
    } else {
        tokio::time::timeout(LIVENESS_DEADLINE, begun)
            .await
            .expect("the burst began");
        taking.await
    }
    .expect("the takeover is granted");
    let (accepted, first) = bursting.await.expect("the burst ends");
    let discarded = taken.discarded_bytes.get();

    rig.pull_the_trigger().await;
    tokio::time::timeout(LIVENESS_DEADLINE, async {
        loop {
            let delivered = rig.received().len() as u64;
            assert!(
                delivered + discarded <= accepted,
                "more bytes are accounted for ({delivered} kept and {discarded} discarded) than \
                 were accepted ({accepted})"
            );
            if delivered + discarded == accepted {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "{accepted} bytes were accepted and {} are in the application's file with {discarded} \
             discarded",
            rig.received().len()
        )
    });
    assert!(
        discarded > 0,
        "the case is about bytes the application had not read, and none was left"
    );

    drop((first, other));
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "the application's input is read through a named pipe trigger"
)]
async fn a_takeover_in_a_burst_counts_exactly_what_it_discards() {
    a_takeover_in_a_burst_counts_what_it_discards(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "the application's input is read through a named pipe trigger"
)]
async fn a_takeover_waiting_for_a_held_session_counts_exactly_what_it_discards() {
    a_takeover_in_a_burst_counts_what_it_discards(true).await;
}

/// KR-PERF-002: output that turns bracketed paste off while a prefix is held releases
/// the prefix at once, and the application receives it once.
///
/// The recogniser's timer is stopped at the prefix's deadline, so only the mode change can have let
/// it go, and it is let go on after the application has the prefix: the timer then finds nothing
/// to forward.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "the application's input is read through a named pipe trigger"
)]
async fn output_that_turns_paste_mode_off_releases_a_held_prefix_once() {
    let mut rig = Rig::start("\\033[?2004l").await;
    let (reached, go) = rig.wired.runtime.pause_the_timer_at_its_deadline();
    let (held, _) = rig.write(b"\x1b").await;
    assert_eq!(held.held_prefix_bytes.get(), 1, "the Escape is held");
    tokio::time::timeout(LIVENESS_DEADLINE, reached)
        .await
        .expect("the timer reached the deadline")
        .expect("the timer is waiting");

    rig.pull_the_trigger().await;
    assert!(
        rig.until_everything_typed_arrived().await.is_some(),
        "the mode change did not release the prefix: {:?}",
        rig.received()
    );
    go.send(()).expect("lets the timer go on");
    // Whatever the timer does now, it is ahead of this byte, and the application receives the
    // Escape once.
    rig.write(b"m").await;
    assert!(
        rig.until_everything_typed_arrived().await.is_some(),
        "the application received {:?}",
        rig.received()
    );
    rig.close().await;
}

/// KR-PERF-002: a reply the application is owed waits for an open paste, and the
/// keystroke that closes the paste lets it out, wherever the session is meanwhile.
///
/// The application asks the terminal a question inside a paste. The answer must not land in the
/// middle of what the person is pasting; once the paste ends it is written without anything else
/// happening. With the session held, the keystroke that ends the paste is accepted without it and
/// the answer, which needs it, follows when it comes free.
async fn a_reply_waits_for_an_open_paste(hold_the_session_when_it_closes: bool) {
    let mut rig = Rig::start("\\033[ckr-asked.").await;
    let (opened, _) = rig.write(b"\x1b[200~hello").await;
    assert_eq!(
        opened.forwarded_bytes.get(),
        11,
        "the paste is opened and forwarded"
    );
    assert!(rig.until_everything_typed_arrived().await.is_some());

    rig.pull_the_trigger().await;
    retained_within(&rig.wired.runtime, b"kr-asked.", LIVENESS_DEADLINE).await;
    assert_eq!(
        rig.received(),
        rig.typed,
        "the answer was written into the middle of the paste"
    );

    let held = if hold_the_session_when_it_closes {
        let (reached, release) = rig.wired.runtime.hold_the_session();
        tokio::time::timeout(LIVENESS_DEADLINE, reached)
            .await
            .expect("the session is held")
            .expect("the holder holds it");
        Some(release)
    } else {
        None
    };
    let letting_go = held
        .as_ref()
        .map(|release| LetGo::after(release.clone(), Duration::from_secs(10)));
    rig.write(b"\x1b[201~").await;
    let typed = rig.typed.clone();
    tokio::time::timeout(LIVENESS_DEADLINE, async {
        while !rig.received().starts_with(&typed) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the end of the paste reached the application");
    if let Some(letting_go) = letting_go {
        assert!(
            !letting_go.finish(),
            "the end of the paste was kept waiting by the held session until it was let go"
        );
    }
    if let Some(release) = held {
        assert_eq!(
            rig.received(),
            typed,
            "the answer was written while the session was held, which it cannot be"
        );
        release.send(()).expect("lets the session go");
    }
    tokio::time::timeout(LIVENESS_DEADLINE, async {
        while rig.received().len() <= typed.len() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the answer was written once the paste had ended");
    let received = rig.received();
    assert!(
        received.starts_with(&typed) && received[typed.len()..].starts_with(b"\x1b[?"),
        "the answer follows the end of the paste: {received:?}"
    );
    rig.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "the application's input is read through a named pipe trigger"
)]
async fn a_reply_waits_for_an_open_paste_and_the_end_of_the_paste_lets_it_out() {
    a_reply_waits_for_an_open_paste(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "the application's input is read through a named pipe trigger"
)]
async fn the_end_of_a_paste_lets_a_reply_out_when_the_session_comes_free() {
    a_reply_waits_for_an_open_paste(true).await;
}

/// KR-PERF-002: the replies one drain of the response lane did not take come out behind the
/// keystrokes that follow.
///
/// The application asks the terminal for the colour of two hundred palette entries inside a paste,
/// which is more than one drain of the lane takes. The keystroke that ends the paste lets the first
/// of them out, and the ordinary keystrokes after it, which take the input domain and not the
/// session, ask for the rest. The application prints nothing after it asks, so there is no output
/// for the ingest to drain the lane behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "the application's input is read through a named pipe trigger"
)]
async fn replies_one_drain_of_the_lane_did_not_take_follow_the_keystrokes_that_come_after() {
    const ENTRIES: usize = 200;
    let mut rig = Rig::from_script(|received, trigger| {
        format!(
            "stty raw -echo; printf '\\033[?2004hkr-ready.'; \
             ( while cat {} >/dev/null; do i=0; \
               while [ $i -lt {ENTRIES} ]; do printf '\\033]4;%d;?\\033\\\\' $i; i=$((i+1)); done; \
               printf 'kr-asked.'; done ) & exec cat > {}",
            kr_worker::testing::shell_quoted(trigger),
            kr_worker::testing::shell_quoted(received)
        )
    })
    .await;
    retained_within(&rig.wired.runtime, b"kr-ready.", LIVENESS_DEADLINE).await;
    rig.write(b"\x1b[200~hello").await;
    assert!(rig.until_everything_typed_arrived().await.is_some());

    rig.pull_the_trigger().await;
    retained_within(&rig.wired.runtime, b"kr-asked.", LIVENESS_DEADLINE).await;
    assert_eq!(
        count(&rig.received(), b"\x1b]4;"),
        0,
        "an answer was written into the middle of the paste"
    );

    rig.write(b"\x1b[201~").await;
    let answered = tokio::time::timeout(Duration::from_secs(20), async {
        while count(&rig.received(), b"\x1b]4;") < ENTRIES {
            rig.write(b"k").await;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(
        answered.is_ok(),
        "the keystrokes after the paste did not let out the rest of the lane: {} of {ENTRIES} \
         answers reached the application",
        count(&rig.received(), b"\x1b]4;")
    );
    rig.close().await;
}

/// KR-PERF-002: once a close is admitted a keystroke is refused at once, and it does
/// not wait for the session to be free to hear so.
///
/// The close takes the lease and the held prefix with it and moves the lifecycle, all in the input
/// domain. A write that arrives while the session is busy with the closure's own work is refused
/// from that domain, and what the recogniser held is never forwarded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_keystroke_after_a_close_is_refused_without_waiting_for_the_session() {
    let mut rig = Rig::start(HOST_EVENT_OUTPUT).await;
    let (reached, go) = rig.wired.runtime.pause_the_timer_at_its_deadline();
    let (held, _) = rig.write(b"\x1b").await;
    assert_eq!(held.held_prefix_bytes.get(), 1, "the Escape is held");
    tokio::time::timeout(LIVENESS_DEADLINE, reached)
        .await
        .expect("the timer reached the deadline")
        .expect("the timer is waiting");

    let (_, gate) = rig.wired.runtime.close(ClosureReason::CloseRequested);
    let (held_session, release) = rig.wired.runtime.hold_the_session();
    tokio::time::timeout(LIVENESS_DEADLINE, held_session)
        .await
        .expect("the session is held")
        .expect("the holder holds it");
    let letting_go = LetGo::after(release.clone(), Duration::from_millis(300));
    go.send(()).expect("lets the timer go on");
    let refused = write_over(
        &mut rig.client,
        &rig.wired,
        rig.attachment,
        rig.epoch,
        1,
        b"x",
    )
    .await
    .expect_err("a keystroke after a close is refused");
    assert!(
        !letting_go.finish(),
        "the refusal waited for the session to come free ({refused:?})"
    );
    release.send(()).expect("lets the session go");
    gate.release();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        rig.received().is_empty(),
        "what the recogniser held, or the refused byte, reached the application: {:?}",
        rig.received()
    );
    // The close was asked for above: its own steps, the drain among them, end before the
    // fixture's directory is removed.
    tokio::time::timeout(LIVENESS_DEADLINE, rig.wired.runtime.wait_closed())
        .await
        .expect("the closure completed");
}

// ---------------------------------------------------------------------------------------------
// KR-PERF-002: a keystroke waits for no mutation and no read on its own connection.
// ---------------------------------------------------------------------------------------------

/// Where the raw requests of these cases begin numbering, apart from the identifiers a client
/// gives the calls it makes itself.
const OWN_REQUESTS: u64 = 1_000_000;

/// What a connection has been answered, by request identifier, and in which order.
#[derive(Default)]
struct Answers {
    outcomes:
        std::collections::BTreeMap<kr_protocol::ids::RequestId, kr_protocol::envelope::Outcome>,
    order: Vec<kr_protocol::ids::RequestId>,
}

impl Answers {
    /// Reads `client` until `id` has been answered, or until `within` has passed.
    async fn until(
        &mut self,
        client: &mut LocalClient,
        id: kr_protocol::ids::RequestId,
        within: Duration,
    ) -> Option<kr_protocol::envelope::Outcome> {
        let deadline = tokio::time::Instant::now() + within;
        while !self.outcomes.contains_key(&id) {
            let frame = tokio::time::timeout_at(deadline, client.recv())
                .await
                .ok()?
                .expect("the connection is read");
            if let ControlFrame::Response(response) = frame {
                self.order.push(response.request_id);
                self.outcomes.insert(response.request_id, response.outcome);
            }
        }
        self.outcomes.get(&id).cloned()
    }
}

/// Sends one `input.write` on the rig's own connection without waiting for its answer.
///
/// Returns the request and the instant before the frame was written, which is no later than its
/// arrival on the socket.
async fn send_key(rig: &mut Rig, bytes: &[u8]) -> (kr_protocol::ids::RequestId, Instant) {
    let id = kr_protocol::ids::RequestId::new(OWN_REQUESTS + rig.sequence);
    let frame = key_frame(rig, id, bytes);
    rig.sequence += 1;
    rig.typed.extend_from_slice(bytes);
    let began = Instant::now();
    rig.client
        .writer()
        .write_message(&frame)
        .await
        .expect("the key is written");
    (id, began)
}

/// The `input.write` frame for the rig's next sequence number.
fn key_frame(rig: &Rig, id: kr_protocol::ids::RequestId, bytes: &[u8]) -> ControlFrame {
    ControlFrame::Request(kr_protocol::envelope::Request {
        request_id: id,
        method: Method::InputWrite.into(),
        method_version: MethodVersion::V1,
        params: kr_protocol::envelope::ParamsValue::from_typed(&InputWriteParams {
            session_id: rig.wired.session_id,
            attachment_id: rig.attachment,
            epoch: rig.epoch,
            sequence: kr_protocol::ids::InputSequence::new(rig.sequence),
            input: InputContent::Bytes {
                bytes: Bytes::new(bytes.to_vec()),
            },
        })
        .expect("encodes"),
    })
}

/// Sends one mutation on the rig's own connection without waiting for its answer.
async fn send_mutation<T: serde::Serialize>(
    rig: &mut Rig,
    method: Method,
    params: &T,
) -> kr_protocol::ids::RequestId {
    let mutation = rig
        .client
        .compose(
            method,
            ActionId::new(kr_ipc::new_uuid()),
            rig.wired.target(),
            params,
        )
        .await
        .expect("the mutation is composed");
    let id = mutation.request_id;
    rig.client
        .writer()
        .write_message(&ControlFrame::Mutation(Box::new(mutation)))
        .await
        .expect("the mutation is written");
    id
}

/// A viewport report at the size the typist attached with, which changes nothing and is journalled
/// like any mutation.
fn viewport_report(rig: &Rig) -> kr_protocol::attachment::AttachmentViewportParams {
    kr_protocol::attachment::AttachmentViewportParams {
        attachment_id: rig.attachment,
        dimensions: Dimensions::new(80, 24),
        position: Nullable::null(),
        column: kr_protocol::scalars::U64::new(0),
    }
}

/// Stops the commit of the next dispatch marker, sends the mutation `method` on the rig's own
/// connection, and returns once the mutation is stopped in that commit.
async fn stall_own<T: serde::Serialize>(
    rig: &mut Rig,
    method: Method,
    params: &T,
) -> (Standing, kr_protocol::ids::RequestId) {
    let (reached, release) = {
        let mut session = rig.wired.runtime.session();
        let journal = session.journal_mut().expect("this session keeps a journal");
        journal.stall_next_marker()
    };
    let id = send_mutation(rig, method, params).await;
    tokio::time::timeout(LIVENESS_DEADLINE, reached)
        .await
        .unwrap_or_else(|_| panic!("{method:?}: the mutation did not reach its stall"))
        .unwrap_or_else(|_| panic!("{method:?}: the stall was dropped before it was reached"));
    (
        Standing {
            release,
            stopped: None,
        },
        id,
    )
}

/// What a lone Escape that follows work on its own connection comes to: the hold, once the
/// application has it and its answer has been read, with the work still stopped.
///
/// The watchdog lets the stall go after five seconds at the latest, as the other cases do, so a
/// regression fails naming the wait and not by hanging.
async fn an_escape_meets(
    rig: &mut Rig,
    standing: &Standing,
    answers: &mut Answers,
    what: &str,
) -> (kr_protocol::ids::RequestId, Duration) {
    let letting_go = LetGo::after(standing.release.clone(), Duration::from_secs(5));
    let (escape, began) = send_key(rig, b"\x1b").await;
    let arrived = rig.until_everything_typed_arrived().await;
    let answer = answers
        .until(&mut rig.client, escape, LIVENESS_DEADLINE)
        .await;
    let had_to_be_let_go = letting_go.finish();
    let arrived = arrived.unwrap_or_else(|| {
        panic!(
            "{what}: the application never received the Escape: {:?}",
            rig.received()
        )
    });
    let hold = arrived.duration_since(began);
    eprintln!("{what}: the Escape was received {hold:?} after the write began");
    assert!(
        !had_to_be_let_go,
        "{what}: the Escape was kept waiting until the work on its own connection was let go \
         ({hold:?})"
    );
    assert!(
        matches!(answer, Some(kr_protocol::envelope::Outcome::Ok(_))),
        "{what}: the Escape was answered {answer:?}"
    );
    (escape, hold)
}

/// KR-PERF-002: a lone Escape that follows a journalled mutation on the same connection reaches
/// the application while that mutation is stopped in its commit, with a disk writer beside.
///
/// A client sends its keys and its mutations (a resize, a viewport report) on one connection. The
/// worker used to read no frame from a connection until that connection's mutation had returned,
/// so the Escape waited for the mutation's commits and then for the recogniser's deadline. The
/// clock starts before the Escape is written, which is no later than its arrival on the socket.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lone_escape_sent_after_a_mutation_on_its_own_connection_reaches_the_application_while_the_mutation_is_stalled()
 {
    let mut rig = Rig::start(HOST_EVENT_OUTPUT).await;
    let disk = DiskWriter::beside(rig._kept.path());
    let report = viewport_report(&rig);
    let (standing, viewport) = stall_own(&mut rig, Method::AttachmentViewport, &report).await;
    let mut answers = Answers::default();
    let (escape, _) = an_escape_meets(
        &mut rig,
        &standing,
        &mut answers,
        "a stalled viewport report",
    )
    .await;
    assert!(
        !answers.outcomes.contains_key(&viewport),
        "the stalled mutation was answered before its stall was let go"
    );

    standing.release.send(()).expect("lets the stall go");
    let answer = answers
        .until(&mut rig.client, viewport, LIVENESS_DEADLINE)
        .await;
    assert!(
        matches!(answer, Some(kr_protocol::envelope::Outcome::Ok(_))),
        "the viewport report was answered {answer:?}"
    );
    assert_eq!(
        answers.order,
        vec![escape, viewport],
        "the Escape was not answered ahead of the mutation it followed"
    );
    disk.stop();
    rig.close().await;
}

/// KR-PERF-002: a lone Escape that follows a read on the same connection reaches the application
/// while that read waits for a session another connection's mutation is holding.
///
/// The read is the screen preview, which takes the session and waits for it for as long as it is
/// held (a read of the session itself is answered from the published summary after a short bound,
/// and would not wait). A mutation on another connection holds the session across its commits. The
/// connection used to read nothing more until its read was answered, so the Escape behind it waited
/// as long. The Escape takes the input domain, which the hold leaves free.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lone_escape_sent_after_a_read_waiting_for_the_session_reaches_the_application_while_it_is_held()
 {
    let mut rig = Rig::start(HOST_EVENT_OUTPUT).await;
    let standing = stall(&mut rig, Stalled::Marker).await;
    let read = kr_protocol::ids::RequestId::new(OWN_REQUESTS / 2);
    rig.client
        .writer()
        .write_message(&ControlFrame::Request(kr_protocol::envelope::Request {
            request_id: read,
            method: Method::SessionScreenPreview.into(),
            method_version: MethodVersion::V1,
            params: kr_protocol::envelope::ParamsValue::from_typed(
                &kr_protocol::sharing::SessionScreenPreviewParams {
                    session_id: rig.wired.session_id,
                    history: kr_protocol::grant::HistoryScope {
                        lower_bound_ms: Nullable::null(),
                        include_live_screen: true,
                        named_questions: CanonicalSet::new(),
                        named_approvals: CanonicalSet::new(),
                    },
                },
            )
            .expect("encodes"),
        }))
        .await
        .expect("the read is written");
    let mut answers = Answers::default();
    let (escape, _) = an_escape_meets(
        &mut rig,
        &standing,
        &mut answers,
        "a read waiting for the session",
    )
    .await;
    assert!(
        !answers.outcomes.contains_key(&read),
        "the read was answered while the session was held"
    );

    standing.release.send(()).expect("lets the stall go");
    if let Some(stopped) = standing.stopped {
        let _ = stopped.await;
    }
    let answer = answers
        .until(&mut rig.client, read, LIVENESS_DEADLINE)
        .await;
    assert!(
        matches!(answer, Some(kr_protocol::envelope::Outcome::Ok(_))),
        "the read was answered {answer:?}"
    );
    assert_eq!(
        answers.order,
        vec![escape, read],
        "the Escape was not answered ahead of the read it followed"
    );
    rig.close().await;
}

/// KR-PERF-002: a key that follows a mutation which can change what the key meets still waits for
/// it.
///
/// A client that sends `session.detach` and then a key for the attachment has the key refused,
/// because the detach is applied first. The key is not answered while the detach is stopped in its
/// commit, and nothing reaches the application.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_key_sent_after_a_detach_on_its_own_connection_waits_for_it_and_is_refused() {
    let mut rig = Rig::start(HOST_EVENT_OUTPUT).await;
    let detach = kr_protocol::attachment::SessionDetachParams {
        attachment_id: Nullable::some(rig.attachment),
        line_token: Nullable::null(),
        after_input: None,
        fenced_report: false,
    };
    let (standing, detach_id) = stall_own(&mut rig, Method::SessionDetach, &detach).await;
    let (key, _) = send_key(&mut rig, b"x").await;
    let mut answers = Answers::default();
    assert!(
        answers
            .until(&mut rig.client, key, Duration::from_millis(300))
            .await
            .is_none(),
        "the key was answered while the detach it follows was stopped in its commit"
    );

    standing.release.send(()).expect("lets the stall go");
    let detached = answers
        .until(&mut rig.client, detach_id, LIVENESS_DEADLINE)
        .await;
    assert!(
        matches!(detached, Some(kr_protocol::envelope::Outcome::Ok(_))),
        "the detach was answered {detached:?}"
    );
    let refused = answers.until(&mut rig.client, key, LIVENESS_DEADLINE).await;
    match refused {
        Some(kr_protocol::envelope::Outcome::Error(error)) => {
            assert_eq!(error.code, ErrorCode::AmbiguousAttachment);
        }
        other => panic!("the key after the detach was answered {other:?}"),
    }
    assert_eq!(answers.order, vec![detach_id, key]);
    assert!(
        rig.received().is_empty(),
        "the key reached the application: {:?}",
        rig.received()
    );
    rig.close().await;
}

/// KR-PERF-002: every frame sent around a mutation is answered once and the keys arrive in order.
///
/// Keys and viewport reports are interleaved while a viewport report is stopped in its commit,
/// more of the reports than the worker reads ahead of a key, and more keys follow once the stall is
/// let go. Each request identifier is answered once, every key is accepted, and the application
/// has the keys in the order they were sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_frames_sent_around_a_mutation_on_its_own_connection_are_each_answered_once_and_the_keys_stay_in_order()
 {
    let mut rig = Rig::start(HOST_EVENT_OUTPUT).await;
    let report = viewport_report(&rig);
    let (standing, first) = stall_own(&mut rig, Method::AttachmentViewport, &report).await;
    // A watchdog: while the worker reads nothing, as it did before, the frames below fill the
    // socket and the stall has to be let go for them to be written.
    let letting_go = LetGo::after(standing.release.clone(), Duration::from_secs(5));
    let mut keys = Vec::new();
    let mut reports = vec![first];
    keys.push(send_key(&mut rig, b"a").await.0);
    for _ in 0..10 {
        reports.push(send_mutation(&mut rig, Method::AttachmentViewport, &report).await);
    }
    keys.push(send_key(&mut rig, b"b").await.0);
    for _ in 0..10 {
        reports.push(send_mutation(&mut rig, Method::AttachmentViewport, &report).await);
    }
    keys.push(send_key(&mut rig, b"c").await.0);
    // The keys sent before the reports past the read-ahead are answered while the stall holds. A
    // worker that reads nothing meanwhile answers nothing, and this gives up with the watchdog.
    let mut answers = Answers::default();
    let _ = answers
        .until(&mut rig.client, keys[1], Duration::from_secs(5))
        .await;
    let _ = letting_go.finish();
    // Whatever the stall still held is let go; a stall already let go has nothing to send to.
    let _ = standing.release.send(());

    for id in keys.iter().chain(&reports) {
        let answer = answers.until(&mut rig.client, *id, LIVENESS_DEADLINE).await;
        assert!(
            matches!(answer, Some(kr_protocol::envelope::Outcome::Ok(_))),
            "request {id:?} was answered {answer:?}"
        );
    }
    let mut seen = answers.order.clone();
    seen.sort();
    seen.dedup();
    assert_eq!(
        seen.len(),
        answers.order.len(),
        "a request was answered twice: {:?}",
        answers.order
    );
    assert_eq!(answers.order.len(), keys.len() + reports.len());
    assert!(
        rig.until_everything_typed_arrived().await.is_some(),
        "the application did not receive the keys in the order they were sent: {:?}",
        rig.received()
    );
    rig.close().await;
}

/// KR-PERF-002: a key frame cut part way when the mutation it follows ends is read whole.
///
/// The worker reads ahead of the mutation, and the mutation can end while the key is part read. The
/// rest of the key arrives afterwards and the key is answered once, accepted and delivered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_key_frame_cut_part_way_when_the_mutation_before_it_ends_is_read_whole() {
    let mut rig = Rig::start(HOST_EVENT_OUTPUT).await;
    let report = viewport_report(&rig);
    let (standing, viewport) = stall_own(&mut rig, Method::AttachmentViewport, &report).await;
    let id = kr_protocol::ids::RequestId::new(OWN_REQUESTS + rig.sequence);
    let frame = key_frame(&rig, id, b"k");
    rig.sequence += 1;
    rig.typed.extend_from_slice(b"k");
    let bytes =
        kr_ipc::framed::FrameWriter::encode(kr_protocol::frame::StreamKind::Control, &frame)
            .expect("encodes");
    let cut = 4 + (bytes.len() - 4) / 2;
    rig.client
        .writer()
        .write_frame(&bytes[..cut])
        .await
        .expect("the first part is written");
    // The task reading ahead takes the first part while the mutation finishes its remaining
    // commits, and a task that has not yet taken it leaves the whole frame to the loop. The frame
    // is read whole and answered once either way, which is all this case asserts.
    standing.release.send(()).expect("lets the stall go");
    let mut answers = Answers::default();
    let answer = answers
        .until(&mut rig.client, viewport, LIVENESS_DEADLINE)
        .await;
    assert!(matches!(
        answer,
        Some(kr_protocol::envelope::Outcome::Ok(_))
    ));
    rig.client
        .writer()
        .write_frame(&bytes[cut..])
        .await
        .expect("the rest is written");
    let answer = answers.until(&mut rig.client, id, LIVENESS_DEADLINE).await;
    assert!(
        matches!(answer, Some(kr_protocol::envelope::Outcome::Ok(_))),
        "the key was answered {answer:?}"
    );
    assert_eq!(answers.order, vec![viewport, id]);
    assert!(
        rig.until_everything_typed_arrived().await.is_some(),
        "the application did not receive the key: {:?}",
        rig.received()
    );
    rig.close().await;
}

/// KR-PERF-002: a client that goes away after a key sent behind a mutation leaves nothing behind.
///
/// The peer is gone when the worker answers the key, and when the mutation ends. Neither writes to
/// a stream that cannot take it, and the connection's attachment is given up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_that_goes_after_a_key_sent_behind_its_mutation_leaves_nothing_held() {
    let mut rig = Rig::start(HOST_EVENT_OUTPUT).await;
    let report = viewport_report(&rig);
    let (standing, _) = stall_own(&mut rig, Method::AttachmentViewport, &report).await;
    let _ = send_key(&mut rig, b"x").await;
    let Rig {
        client,
        wired,
        attachment,
        ..
    } = rig;
    drop(client);
    standing.release.send(()).expect("lets the stall go");
    tokio::time::timeout(LIVENESS_DEADLINE, async {
        while wired
            .runtime
            .session()
            .attachment_capabilities(attachment)
            .is_some()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the connection's attachment was given up");
    wired.close().await;
}

/// A paired device's attachment on the control daemon's proxy link to the worker, holding the
/// input lease, with an application that keeps what it reads.
///
/// The daemon forwards a device's frames over a link of its own that declares itself a proxy, so
/// this is the connection a device's keys reach the worker on.
struct Proxied {
    _kept: tempfile::TempDir,
    received: std::path::PathBuf,
    link: BoundLink,
    actor: kr_protocol::actor::ActorEnvelope,
    attachment: AttachmentId,
    epoch: kr_protocol::ids::InputLeaseEpoch,
    sequence: u64,
    typed: Vec<u8>,
    // Declared last: the directory is removed after every field above has let go of its files.
    wired: Wired,
}

impl Proxied {
    async fn start() -> Self {
        Self::start_with(None, None).await
    }

    /// As [`Self::start`], with the worker's drafts joined to a control daemon that follows
    /// `daemon` when one is given.
    async fn start_with(daemon: Option<ScriptedHost>, basis: Option<ScreenBasis>) -> Self {
        let kept = tempfile::tempdir().expect("a directory for what the application keeps");
        let received = kept.path().join("received");
        let wired = wired_in(
            &format!(
                "stty raw -echo; printf '\\033[?2004hkr-ready.'; exec tee {}",
                kr_worker::testing::shell_quoted(&received)
            ),
            None,
            daemon,
        )
        .await;
        retained_within(&wired.runtime, b"kr-ready.", LIVENESS_DEADLINE).await;
        let mut link = BoundLink::connect(&wired.endpoint, build())
            .await
            .expect("connects");
        let role = kr_protocol::local::ControllerConnectionRole::Proxy;
        link.send(&ControlFrame::ControllerRole(role))
            .await
            .expect("declares the role");
        match link.recv().await.expect("the worker answers") {
            ControlFrame::ControllerRole(declared) => assert_eq!(declared, role),
            other => panic!("the worker answered {other:?}"),
        }
        let identity = Arc::clone(&wired.controller);
        let boot = wired.boot.clone();
        link.present_generation(move |nonce| {
            identity
                .generation_token(ControllerGeneration::new(1), &boot, nonce)
                .map_err(kr_ipc::IpcError::from)
        })
        .await
        .expect("the worker accepts the generation");
        // What the daemon does before it forwards a device's mutation: the worker acknowledges the
        // revision, over the authority connection.
        common::announced_over_a_link_of_its_own(
            &wired.endpoint,
            &wired.controller,
            &wired.boot,
            wired.environment_id,
            1,
            1,
        )
        .await;
        let actor = kr_protocol::actor::ActorEnvelope {
            actor_id: kr_protocol::ids::ActorId::new("device:phone").expect("an actor"),
            ingress: ActorIngress::PairedDevice,
            device_id: Nullable::some(kr_protocol::ids::DeviceId::new(kr_ipc::new_uuid())),
            grant_id: Nullable::null(),
            grant_revision: Nullable::null(),
            controller_generation: ControllerGeneration::new(1),
            connection_id: connection(),
        };
        let mut proxied = Self {
            _kept: kept,
            received,
            wired,
            link,
            actor,
            attachment: AttachmentId::new(kr_ipc::new_uuid()),
            epoch: kr_protocol::ids::InputLeaseEpoch::new(0),
            sequence: 0,
            typed: Vec::new(),
        };
        let attached = proxied.attach(basis).await;
        proxied.attachment = attached.attachment.attachment_id;
        let lease: kr_protocol::input::InputAcquireResult = proxied
            .forward(
                Method::InputAcquire,
                &InputAcquireParams {
                    session_id: proxied.wired.session_id,
                    attachment_id: proxied.attachment,
                    expected_epoch: Nullable::null(),
                },
            )
            .await
            .expect("the device takes the lease")
            .to_typed()
            .expect("a lease");
        proxied.epoch = lease.lease.epoch;
        proxied
    }

    /// The daemon names the grant behind the attachment. A live history scope alone does not
    /// distinguish a pairing from a share.
    async fn attach(
        &mut self,
        basis: Option<ScreenBasis>,
    ) -> kr_protocol::attachment::SessionAttachResult {
        let params = terminal(self.wired.session_id, Some("xterm-256color"));
        let id = self
            .send_forwarded(Method::SessionAttach, &params, basis)
            .await;
        let reply = tokio::time::timeout(LIVENESS_DEADLINE, self.link.recv())
            .await
            .expect("the worker answered the attach in time")
            .expect("the worker answers");
        let ControlFrame::Response(response) = reply else {
            panic!("expected the attach response, received {reply:?}");
        };
        assert_eq!(response.request_id, id);
        let kr_protocol::envelope::Outcome::Ok(value) = response.outcome else {
            panic!("the attach was refused: {:?}", response.outcome);
        };
        value.to_typed().expect("an attachment")
    }

    /// The mutation `method`, as the daemon forwards it for the device, and its answer.
    async fn forward<T: serde::Serialize>(
        &mut self,
        method: Method,
        params: &T,
    ) -> Result<kr_protocol::envelope::ParamsValue, kr_protocol::error::ProtocolError> {
        let mutation = self.mutation(method, params).await;
        self.forward_mutation(&mutation, Self::deadline()).await
    }

    async fn mutation<T: serde::Serialize>(
        &mut self,
        method: Method,
        params: &T,
    ) -> kr_protocol::envelope::MutationRequest {
        self.link
            .compose(
                method,
                ActionId::new(kr_ipc::new_uuid()),
                self.wired.target(),
                params,
            )
            .await
            .expect("the mutation is composed")
    }

    /// Forwards a composed mutation under its original deadline.
    async fn forward_mutation(
        &mut self,
        mutation: &kr_protocol::envelope::MutationRequest,
        deadline: kr_protocol::scalars::U64,
    ) -> Result<kr_protocol::envelope::ParamsValue, kr_protocol::error::ProtocolError> {
        self.link
            .forward(
                mutation,
                &self.actor,
                &self.rights(),
                deadline,
                Some(common::a_lease(1, 1)),
            )
            .await
            .expect("reaches the worker")
    }

    fn rights(&self) -> CanonicalSet<kr_protocol::rights::ActionRight> {
        [
            kr_protocol::rights::ActionRight::SessionView,
            kr_protocol::rights::ActionRight::TerminalInput,
        ]
        .into_iter()
        .collect()
    }

    fn deadline() -> kr_protocol::scalars::U64 {
        kr_protocol::scalars::U64::new(kr_ipc::clock::boot_elapsed_ms() + 120_000)
    }

    /// Sends a forwarded mutation without waiting for its answer.
    async fn send_forwarded<T: serde::Serialize>(
        &mut self,
        method: Method,
        params: &T,
        screen_basis: Option<ScreenBasis>,
    ) -> kr_protocol::ids::RequestId {
        let mutation = self.mutation(method, params).await;
        self.send_mutation(mutation, Self::deadline(), screen_basis)
            .await
    }

    async fn send_mutation(
        &mut self,
        mutation: kr_protocol::envelope::MutationRequest,
        accepted_deadline_boot_ms: kr_protocol::scalars::U64,
        screen_basis: Option<ScreenBasis>,
    ) -> kr_protocol::ids::RequestId {
        let id = mutation.request_id;
        let history = (mutation.method == Method::SessionAttach.into())
            .then(common::a_scope_with_the_live_screen);
        self.link
            .send(&ControlFrame::Forwarded(Box::new(
                kr_protocol::local::ForwardedMutation {
                    mutation,
                    actor: self.actor.clone(),
                    grant_rights: self.rights(),
                    accepted_deadline_boot_ms,
                    history,
                    screen_basis,
                    workflow_run_id: None,
                    lease: Some(common::a_lease(1, 1)),
                    items_readable: false,
                    file_items_readable: false,
                },
            )))
            .await
            .expect("the mutation is written");
        id
    }

    /// Sends a forwarded `input.write` without waiting for its answer.
    async fn send_key(&mut self, bytes: &[u8]) -> (kr_protocol::ids::RequestId, Instant) {
        let id = kr_protocol::ids::RequestId::new(OWN_REQUESTS + self.sequence);
        let params = InputWriteParams {
            session_id: self.wired.session_id,
            attachment_id: self.attachment,
            epoch: self.epoch,
            sequence: kr_protocol::ids::InputSequence::new(self.sequence),
            input: InputContent::Bytes {
                bytes: Bytes::new(bytes.to_vec()),
            },
        };
        self.sequence += 1;
        self.typed.extend_from_slice(bytes);
        let began = Instant::now();
        self.link
            .send(&ControlFrame::ForwardedRead(Box::new(
                kr_protocol::local::ForwardedRequest {
                    request: kr_protocol::envelope::Request {
                        request_id: id,
                        method: Method::InputWrite.into(),
                        method_version: MethodVersion::V1,
                        params: kr_protocol::envelope::ParamsValue::from_typed(&params)
                            .expect("encodes"),
                    },
                    actor: self.actor.clone(),
                    authority_deadline_boot_ms: Nullable::null(),
                    history: None,
                    items_readable: false,
                    file_items_readable: false,
                },
            )))
            .await
            .expect("the key is written");
        (id, began)
    }

    fn received(&self) -> Vec<u8> {
        std::fs::read(&self.received).unwrap_or_default()
    }
}

/// KR-PERF-002: a key the control daemon forwards for a paired device reaches the application while
/// the device's own mutation, forwarded on the same link before it, is stopped in its commit.
///
/// The daemon forwards a device's frames on one link of its own, which is a controller connection.
/// The worker used to read nothing more from such a connection until the mutation ahead had
/// returned, so a key the daemon forwarded behind it waited for the mutation's commits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forwarded_key_sent_after_a_forwarded_mutation_reaches_the_application_while_the_mutation_is_stalled()
 {
    let mut proxied = Proxied::start().await;
    let (reached, release) = {
        let mut session = proxied.wired.runtime.session();
        let journal = session.journal_mut().expect("this session keeps a journal");
        journal.stall_next_marker()
    };
    let report = kr_protocol::attachment::AttachmentViewportParams {
        attachment_id: proxied.attachment,
        dimensions: Dimensions::new(80, 24),
        position: Nullable::null(),
        column: kr_protocol::scalars::U64::new(0),
    };
    let viewport = proxied
        .send_forwarded(Method::AttachmentViewport, &report, None)
        .await;
    tokio::time::timeout(LIVENESS_DEADLINE, reached)
        .await
        .expect("the mutation reached its stall")
        .expect("the stall was not dropped");

    let letting_go = LetGo::after(release.clone(), Duration::from_secs(5));
    let (escape, began) = proxied.send_key(b"\x1b").await;
    let arrived = tokio::time::timeout(LIVENESS_DEADLINE, async {
        loop {
            if proxied.received() == proxied.typed {
                return Instant::now();
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await;
    let had_to_be_let_go = letting_go.finish();
    eprintln!(
        "a forwarded Escape behind a stalled forwarded viewport report: received {:?} after the write began",
        arrived.as_ref().map(|at| at.duration_since(began))
    );
    assert!(
        !had_to_be_let_go,
        "the forwarded Escape was kept waiting until the mutation before it was let go"
    );
    assert!(arrived.is_ok(), "the application never received the Escape");

    // The key is answered ahead of the mutation, which is still stopped.
    let first = loop {
        match tokio::time::timeout(LIVENESS_DEADLINE, proxied.link.recv()).await {
            Ok(Ok(ControlFrame::Response(response))) => break response,
            Ok(Ok(_)) => {}
            other => panic!("the link ended before the key was answered: {other:?}"),
        }
    };
    assert_eq!(first.request_id, escape, "the key was answered first");
    assert!(matches!(
        first.outcome,
        kr_protocol::envelope::Outcome::Ok(_)
    ));

    release.send(()).expect("lets the stall go");
    let second = loop {
        match tokio::time::timeout(LIVENESS_DEADLINE, proxied.link.recv()).await {
            Ok(Ok(ControlFrame::Response(response))) => break response,
            Ok(Ok(_)) => {}
            other => panic!("the link ended before the mutation was answered: {other:?}"),
        }
    };
    assert_eq!(second.request_id, viewport);
    assert!(matches!(
        second.outcome,
        kr_protocol::envelope::Outcome::Ok(_)
    ));
    drop(proxied.link);
    proxied.wired.close().await;
}

// ---------------------------------------------------------------------------------------------
// KR-REQ-08.53: key records, spelled by the worker for the terminal.
// ---------------------------------------------------------------------------------------------

/// A session that echoes what its terminal receives, with the input lease held by the companion's
/// view, which can take the keys under every encoding the tests below negotiate.
///
/// The application puts the terminal into raw mode with the echo off and copies its input to its
/// output, so the session's retained output is, in order, the bytes the application received.
struct Typing {
    client: LocalClient,
    attachment: AttachmentId,
    epoch: kr_protocol::ids::InputLeaseEpoch,
    sequence: u64,
    // Declared last: the directory is removed after every field above has let go of its files.
    wired: Wired,
}

impl Typing {
    async fn close(self) {
        drop(self.client);
        self.wired.close().await;
    }

    async fn start(backend: Option<kr_term::policy::Backend>) -> Self {
        let wired = wired_for("stty raw -echo; printf 'kr-ready.'; exec cat", backend).await;
        retained_within(&wired.runtime, b"kr-ready.", LIVENESS_DEADLINE).await;
        let mut client = LocalClient::connect(&wired.endpoint, LocalClientKind::Cli, build())
            .await
            .expect("connects");
        let attachment = attach_over(&mut client, &wired, Some("kalareach-companion")).await;
        let lease = acquire_over(&mut client, &wired, attachment)
            .await
            .expect("acquires");
        Self {
            wired,
            client,
            attachment,
            epoch: lease.lease.epoch,
            sequence: 0,
        }
    }

    /// Writes `input` at the next sequence number, which a refused write leaves where it was.
    async fn write(
        &mut self,
        input: InputContent,
    ) -> Result<InputWriteResult, kr_protocol::error::ProtocolError> {
        let written = write_content_over(
            &mut self.client,
            &self.wired,
            self.attachment,
            self.epoch,
            self.sequence,
            input,
        )
        .await;
        if written.is_ok() {
            self.sequence += 1;
        }
        written
    }

    async fn bytes(&mut self, bytes: &[u8]) {
        self.write(InputContent::Bytes {
            bytes: Bytes::new(bytes.to_vec()),
        })
        .await
        .expect("the bytes are accepted");
    }

    /// Has the application write `negotiation`, which changes what it reads its keys as, and then
    /// `marker`. The marker is waited for, and the session is taken once so that the batch that
    /// carried both has been through the engine and has published what it set.
    async fn negotiates(&mut self, negotiation: &[u8], marker: &[u8]) {
        let mut wrote = negotiation.to_vec();
        wrote.extend_from_slice(marker);
        self.bytes(&wrote).await;
        retained_within(&self.wired.runtime, marker, LIVENESS_DEADLINE).await;
        drop(self.wired.runtime.session());
    }

    /// Waits for `marker` and returns what the terminal received between `first` and it.
    async fn received_between(&self, first: &[u8], marker: &[u8]) -> Vec<u8> {
        let seen = retained_within(&self.wired.runtime, marker, LIVENESS_DEADLINE).await;
        let from = seen
            .windows(first.len())
            .position(|window| window == first)
            .expect("the first marker arrived")
            + first.len();
        let to = from
            + seen[from..]
                .windows(marker.len())
                .position(|window| window == marker)
                .expect("the last marker arrived");
        seen[from..to].to_vec()
    }
}

/// A key the console reported, from a virtual key and the character it made.
fn console_key(virtual_key: u16, unicode: u16, key_down: bool) -> kr_protocol::input::ConsoleKey {
    kr_protocol::input::ConsoleKey {
        virtual_key,
        scan_code: 0x1e,
        unicode,
        key_down,
        control_keys: 0,
        repeat: 1,
    }
}

fn the_up_arrow() -> InputContent {
    InputContent::ConsoleKeys {
        keys: vec![console_key(0x26, 0, true), console_key(0x26, 0, false)],
    }
}

/// KR-REQ-08.53: records written to a session whose backend never asked for them reach the
/// terminal as the legacy input a terminal would have sent, with the arrows in the form the
/// application's DEC mode 1 asks for; and while the application has negotiated an encoding that
/// legacy input cannot express, the write is refused by name and nothing is written, and the same
/// sequence number is accepted again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console begins its output with mode sequences of its own and is the other backend; the real pseudo-console case is in windows.rs"
)]
async fn key_records_reach_the_terminal_as_legacy_input_in_the_mode_the_application_set() {
    let mut typing = Typing::start(None).await;

    // The ordinary cursor keys, and a key coming up, which legacy input cannot say.
    typing.bytes(b"kr-a.").await;
    typing.write(the_up_arrow()).await.expect("accepted");
    typing.bytes(b"kr-b.").await;
    assert_eq!(typing.received_between(b"kr-a.", b"kr-b.").await, b"\x1b[A");

    // A key coming up on its own spells nothing, and the write is still accepted.
    let released = InputContent::ConsoleKeys {
        keys: vec![console_key(0x26, 0, false)],
    };
    let accepted = typing.write(released).await.expect("accepted");
    assert_eq!(accepted.forwarded_bytes.get(), 0);

    // Application cursor keys, which an application sets with DEC mode 1: the same key is SS3 A.
    typing.negotiates(b"\x1b[?1h", b"kr-c.").await;
    typing.write(the_up_arrow()).await.expect("accepted");
    typing.bytes(b"kr-d.").await;
    assert_eq!(typing.received_between(b"kr-c.", b"kr-d.").await, b"\x1bOA");

    // And back: the mode the application last set is the mode a write is spelled in.
    typing.negotiates(b"\x1b[?1l", b"kr-e.").await;
    typing.write(the_up_arrow()).await.expect("accepted");
    typing.bytes(b"kr-f.").await;
    assert_eq!(typing.received_between(b"kr-e.", b"kr-f.").await, b"\x1b[A");

    // modifyOtherKeys: Ctrl and I would reach the application as a tab, so the write is refused,
    // whole, and the terminal receives nothing for it. The sequence number it asked for is the one
    // the next write is accepted at.
    typing.negotiates(b"\x1b[>4;2m", b"kr-g.").await;
    let ctrl_i = InputContent::ConsoleKeys {
        keys: vec![kr_protocol::input::ConsoleKey {
            control_keys: 0x08,
            ..console_key(0x49, 0x09, true)
        }],
    };
    let refused = typing.write(ctrl_i.clone()).await.expect_err("refused");
    assert_eq!(refused.code, ErrorCode::InputIncompatible);
    typing.bytes(b"kr-h.").await;
    assert_eq!(
        typing.received_between(b"kr-g.", b"kr-h.").await,
        b"",
        "nothing of the refused write reached the terminal"
    );

    // Back to the ordinary encoding, the same write is accepted and spelled.
    typing.negotiates(b"\x1b[>4;0m", b"kr-i.").await;
    typing.write(ctrl_i).await.expect("accepted");
    typing.bytes(b"kr-j.").await;
    assert_eq!(typing.received_between(b"kr-i.", b"kr-j.").await, b"\t");
    typing.close().await;
}

/// KR-REQ-08.53: records written to a session whose backend asked for them are spelled in the
/// documented `CSI Vk;Sc;Uc;Kd;Cs;Rc _` sequence with every field, a key coming up and the scan
/// code the console gave included; and legacy again once the backend turns the mode off.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "the real pseudo-console case is in windows.rs; this one runs the pseudo-console's policy on an engine whose terminal is not one"
)]
async fn key_records_reach_the_terminal_as_records_while_the_backend_asks_for_them() {
    let mut typing = Typing::start(Some(kr_term::policy::Backend::ConPty)).await;
    let a = [
        console_key(0x41, u16::from(b'a'), true),
        console_key(0x41, u16::from(b'a'), false),
    ];
    let keys = || InputContent::ConsoleKeys { keys: a.to_vec() };

    // Until the backend asks, the engine is at legacy input.
    typing.bytes(b"kr-a.").await;
    typing.write(keys()).await.expect("accepted");
    typing.bytes(b"kr-b.").await;
    assert_eq!(typing.received_between(b"kr-a.", b"kr-b.").await, b"a");

    // The backend asks for win32 input mode, as a pseudo-console does.
    typing.negotiates(b"\x1b[?9001h", b"kr-c.").await;
    typing.write(keys()).await.expect("accepted");
    typing.bytes(b"kr-d.").await;
    assert_eq!(
        typing.received_between(b"kr-c.", b"kr-d.").await,
        b"\x1b[65;30;97;1;0;1_\x1b[65;30;97;0;0;1_",
        "every field, the scan code and the release included"
    );

    // And turns it off again.
    typing.negotiates(b"\x1b[?9001l", b"kr-e.").await;
    typing.write(keys()).await.expect("accepted");
    typing.bytes(b"kr-f.").await;
    assert_eq!(typing.received_between(b"kr-e.", b"kr-f.").await, b"a");
    typing.close().await;
}

/// KR-REQ-08.53: bytes and key records on one lease are one ordered stream, and a write refused for
/// the size of what it spells takes no sequence number.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console begins its output with mode sequences of its own and is the other backend; the real pseudo-console case is in windows.rs"
)]
async fn bytes_and_key_records_share_one_stream_and_a_refused_write_spends_no_number() {
    let mut typing = Typing::start(None).await;

    typing.bytes(b"kr-a.").await;
    typing.bytes(b"x").await;
    let a_down = InputContent::ConsoleKeys {
        keys: vec![console_key(0x41, u16::from(b'a'), true)],
    };
    typing.write(a_down).await.expect("accepted");
    typing.bytes(b"y").await;
    typing.bytes(b"kr-b.").await;
    assert_eq!(
        typing.received_between(b"kr-a.", b"kr-b.").await,
        b"xay",
        "the three writes arrived in the order they were made"
    );

    // One record that repeats as many times as a record can spells more than an input frame may
    // carry. It is refused for its size, and the sequence number it asked for is accepted next.
    let held = InputContent::ConsoleKeys {
        keys: vec![kr_protocol::input::ConsoleKey {
            repeat: u16::MAX,
            ..console_key(0x26, 0, true)
        }],
    };
    let refused = typing.write(held).await.expect_err("too long");
    assert_eq!(refused.code, ErrorCode::InvalidArgument);
    typing.bytes(b"kr-c.").await;
    assert_eq!(
        typing.received_between(b"kr-b.", b"kr-c.").await,
        b"",
        "nothing of the refused write reached the terminal"
    );
    typing.close().await;
}

// ---------------------------------------------------------------------------------------------
// A request whose client has gone does not serve the keys behind it, and a living one does.
// ---------------------------------------------------------------------------------------------

/// The worker's dispatch boundary, held on a thread of its own until it is let go: what a mutation
/// that is under way holds. A holder that is dropped by a case that failed lets go too, so that the
/// requests that wait for it end and the program ends with the case's own message.
struct BoundaryHeld {
    release: Option<std::sync::mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl BoundaryHeld {
    async fn take(service: &Arc<WorkerService>) -> Self {
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let (held, confirmed) = tokio::sync::oneshot::channel::<()>();
        let service = Arc::clone(service);
        let thread = std::thread::spawn(move || {
            let _boundary = service.hold_the_dispatch_boundary();
            let _ = held.send(());
            let _ = wait.recv();
        });
        tokio::time::timeout(Duration::from_secs(60), confirmed)
            .await
            .expect("the boundary is held in time")
            .expect("the holder ended without holding the boundary");
        Self {
            release: Some(release),
            thread: Some(thread),
        }
    }

    fn release(mut self) {
        drop(self.release.take());
        if let Some(thread) = self.thread.take() {
            thread.join().expect("the holding thread finishes");
        }
    }
}

impl Drop for BoundaryHeld {
    fn drop(&mut self) {
        drop(self.release.take());
    }
}

/// Waits until `settled` holds, or fifteen seconds have passed, and says whether it held.
async fn settles(mut settled: impl FnMut() -> bool) -> bool {
    let end = tokio::time::Instant::now() + Duration::from_secs(15);
    while !settled() {
        if tokio::time::Instant::now() >= end {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    true
}

/// A key sent behind a mutation that is alive waits through the hold of the boundary, and the
/// mutation is answered before the key.
///
/// The mutation is Blocking, so the key keeps its place behind it: the application has nothing while
/// the mutation waits, though the wait has gone through its tries up to the cap. At the release the
/// mutation is carried out, then the key is accepted, and the application has the key. This is the
/// rule that the next case's dropped mutation leaves, for a client that is still there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_key_behind_a_living_mutation_waits_through_the_hold_and_is_answered_after_it() {
    let mut rig = Rig::start(HOST_EVENT_OUTPUT).await;
    let service = Arc::clone(&rig.wired.service);
    assert!(
        settles(|| service.maintenance_passes_for_tests() >= 1).await,
        "the first maintenance pass finishes"
    );
    let boundary = BoundaryHeld::take(&service).await;
    let attach = terminal(rig.wired.session_id, Some("xterm-256color"));
    let mutation = send_mutation(&mut rig, Method::SessionAttach, &attach).await;
    let (key, _) = send_key(&mut rig, b"k").await;
    assert!(
        settles(|| service.mutations_waiting_for_tests() == 1).await,
        "the mutation waits at the held boundary"
    );
    assert!(
        settles(|| service.largest_boundary_step_for_tests() >= Duration::from_millis(250)).await,
        "the wait never reached the cap: {:?}",
        service.largest_boundary_step_for_tests()
    );
    let mut answers = Answers::default();
    assert!(
        answers
            .until(&mut rig.client, key, Duration::from_millis(300))
            .await
            .is_none(),
        "the key was answered while the mutation before it waited"
    );
    assert!(
        rig.received().is_empty(),
        "the key reached the application while the mutation before it waited: {:?}",
        rig.received()
    );
    boundary.release();
    let answered = answers
        .until(&mut rig.client, mutation, LIVENESS_DEADLINE)
        .await;
    assert!(
        matches!(answered, Some(kr_protocol::envelope::Outcome::Ok(_))),
        "the mutation was answered {answered:?}"
    );
    let accepted = answers.until(&mut rig.client, key, LIVENESS_DEADLINE).await;
    assert!(
        matches!(accepted, Some(kr_protocol::envelope::Outcome::Ok(_))),
        "the key was answered {accepted:?}"
    );
    assert_eq!(answers.order, vec![mutation, key]);
    assert!(
        rig.until_everything_typed_arrived().await.is_some(),
        "the application did not receive the key: {:?}",
        rig.received()
    );
    drop(service);
    rig.close().await;
}

/// Keys sent behind a mutation whose client has gone do not reach the application.
///
/// Unix only. The client sends a Blocking mutation, more keys than the worker reads ahead of a key,
/// and a last key frame cut part way, and then closes. The worker finds its peer gone beside the
/// bytes that are still queued, drops the mutation and ends the connection, and serves none of the
/// keys: the connection's place is given back while the boundary is held and the input domain was
/// handed no key. A Windows pipe counts the queued bytes as waiting and takes its peer as there until they
/// are read, which the worker does not do at the wait, so there the request would wait for the
/// release; the rule for a client that is there is
/// `a_key_behind_a_living_mutation_waits_through_the_hold_and_is_answered_after_it`.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keys_behind_a_mutation_whose_client_has_gone_do_not_reach_the_application() {
    let mut rig = Rig::start(HOST_EVENT_OUTPUT).await;
    let service = Arc::clone(&rig.wired.service);
    assert!(
        settles(|| service.maintenance_passes_for_tests() >= 1).await,
        "the first maintenance pass finishes"
    );
    let start = service.connections_held_for_tests();
    let boundary = BoundaryHeld::take(&service).await;
    let queued_before = service.runtime().input().lease_batches_queued();
    let attach = terminal(rig.wired.session_id, Some("xterm-256color"));
    let _ = send_mutation(&mut rig, Method::SessionAttach, &attach).await;
    assert!(
        settles(|| service.mutations_waiting_for_tests() == 1).await,
        "the mutation waits at the held boundary"
    );
    for _ in 0..20 {
        let _ = send_key(&mut rig, b"k").await;
    }
    let id = kr_protocol::ids::RequestId::new(OWN_REQUESTS + rig.sequence);
    let frame = key_frame(&rig, id, b"z");
    let bytes =
        kr_ipc::framed::FrameWriter::encode(kr_protocol::frame::StreamKind::Control, &frame)
            .expect("encodes");
    let cut = 4 + (bytes.len() - 4) / 2;
    rig.client
        .writer()
        .write_frame(&bytes[..cut])
        .await
        .expect("the first part of the last frame is written");
    let Rig {
        client,
        _kept,
        wired,
        ..
    } = rig;
    drop(client);
    assert!(
        settles(|| service.connections_held_for_tests() == start - 1
            && service.mutations_waiting_for_tests() == 0)
        .await,
        "the connection of the client that went is given back while the boundary is held: {} held, {start} at the start, {} waiting",
        service.connections_held_for_tests(),
        service.mutations_waiting_for_tests()
    );
    // The connection has ended, so it served every key it was going to serve before it did: a key
    // that the worker had accepted would have entered the input domain's queue by now, whether or
    // not the writer has written it since.
    assert_eq!(
        service.runtime().input().lease_batches_queued(),
        queued_before,
        "a key behind a mutation whose client had gone entered the input domain"
    );
    boundary.release();
    drop(service);
    wired.close().await;
}

// ---------------------------------------------------------------------------------------------
// The room for input that waits for the terminal: a refused frame keeps its sequence number, the
// queue is bounded in frames as well as in bytes, and a frame is charged what the worker stores.
// ---------------------------------------------------------------------------------------------

/// A frame of `len` bytes that names itself: a counter first, then filler, so that a frame that
/// arrives twice, out of order or not at all shows in what the terminal was given.
fn counted_frame(n: usize, len: usize) -> Vec<u8> {
    let mut frame = format!("<{n:05}>").into_bytes();
    frame.resize(len.max(frame.len()), b'.');
    frame
}

fn bytes_content(bytes: Vec<u8>) -> InputContent {
    InputContent::Bytes {
        bytes: Bytes::new(bytes),
    }
}

/// What the writer gave the terminal for the lease, in the order it gave it.
fn written_for_the_lease(typing: &Typing) -> Vec<u8> {
    typing
        .wired
        .runtime
        .input()
        .terminal_writes()
        .into_iter()
        .filter(|write| write.of_a_lease)
        .flat_map(|write| write.bytes)
        .collect()
}

/// Says where two byte strings first differ, without printing a megabyte.
fn assert_same_bytes(got: &[u8], want: &[u8], what: &str) {
    let first_difference = got.iter().zip(want).position(|(got, want)| got != want);
    assert!(
        got == want,
        "{what}: {} bytes where {} were expected, first difference at {first_difference:?}",
        got.len(),
        want.len()
    );
}

/// Holds the writer at the first frame it takes, which this offers, and returns what lets it go.
///
/// The first frame is accepted and the writer stands in it, so everything accepted after it waits
/// behind a writer that takes nothing.
async fn hold_the_writer(typing: &mut Typing, first: Vec<u8>) -> std::sync::mpsc::Sender<()> {
    let (arrived, release) = typing.wired.runtime.input().writer_hold().arm();
    typing
        .write(bytes_content(first))
        .await
        .expect("the first frame is accepted");
    arrived.await.expect("the writer took the first frame");
    release
}

/// Offers `input` at the sequence number the rig is at until the room has come back for it, and
/// returns how many times it was refused for room first.
///
/// Every try is a request of its own, so this waits on the worker's answers and not on a clock.
/// What it refuses to wait through is any refusal that is not for room.
async fn until_there_is_room(typing: &mut Typing, input: InputContent) -> usize {
    let mut refused = 0;
    tokio::time::timeout(LIVENESS_DEADLINE, async {
        loop {
            match typing.write(input.clone()).await {
                Ok(_) => return refused,
                Err(error) => {
                    assert_eq!(
                        error.code,
                        ErrorCode::ResourceUnavailable,
                        "only room is lacking: {error:?}"
                    );
                    refused += 1;
                }
            }
        }
    })
    .await
    .expect("the room came back once the writer was let go")
}

/// A frame the room refuses takes no place in the sequence: offered again at the same number, it is
/// refused for room again while there is none, accepted when there is, and the terminal then has
/// every accepted byte once and in order.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console begins its output with mode sequences of its own and is the other backend; the real pseudo-console case is in windows.rs"
)]
async fn a_frame_refused_for_room_keeps_its_sequence_and_arrives_once_and_in_order() {
    const FRAME: usize = 32 * 1024;
    let mut typing = Typing::start(None).await;
    let first = counted_frame(0, 64);
    let mut expected = first.clone();
    let release = hold_the_writer(&mut typing, first).await;

    let mut n = 1;
    let (refused_frame, refusal) = loop {
        let frame = counted_frame(n, FRAME);
        match typing.write(bytes_content(frame.clone())).await {
            Ok(_) => {
                expected.extend_from_slice(&frame);
                n += 1;
            }
            Err(error) => break (frame, error),
        }
        assert!(
            n <= 64,
            "the room is bounded, so a writer that is held fills it"
        );
    };
    assert_eq!(refusal.code, ErrorCode::ResourceUnavailable);
    let its_sequence = typing.sequence;

    // Offered again while the room has not changed, it is refused for room again. Had the first
    // refusal taken its place in the sequence, this would be refused for being out of order.
    for _ in 0..2 {
        let again = typing
            .write(bytes_content(refused_frame.clone()))
            .await
            .expect_err("there is still no room");
        assert_eq!(
            again.code,
            ErrorCode::ResourceUnavailable,
            "a refused frame keeps its place, so it is refused for room and not for its number: {again:?}"
        );
    }

    release.send(()).expect("the writer is waiting");
    until_there_is_room(&mut typing, bytes_content(refused_frame.clone())).await;
    assert_eq!(
        typing.sequence,
        its_sequence + 1,
        "the frame was accepted at the number it was refused at"
    );
    expected.extend_from_slice(&refused_frame);
    until_there_is_room(&mut typing, bytes_content(b"kr-end.".to_vec())).await;
    expected.extend_from_slice(b"kr-end.");
    retained_within(&typing.wired.runtime, b"kr-end.", LIVENESS_DEADLINE).await;

    assert_same_bytes(
        &written_for_the_lease(&typing),
        &expected,
        "the terminal was given every accepted frame once and in order, and the refused ones not at all",
    );
    typing.close().await;
}

/// The queue for the terminal is bounded in frames beside bytes: a program that does not read is
/// refused for room after a bounded number of one-byte frames, in the same words as for bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console begins its output with mode sequences of its own and is the other backend; the real pseudo-console case is in windows.rs"
)]
async fn the_queue_for_the_terminal_is_bounded_in_frames_as_well_as_in_bytes() {
    let limit = kr_worker::session::MAX_QUEUED_INPUT_FRAMES;
    let mut typing = Typing::start(None).await;
    let release = hold_the_writer(&mut typing, b"k".to_vec()).await;

    let mut accepted = 1_usize;
    let refusal = loop {
        match typing.write(bytes_content(b"k".to_vec())).await {
            Ok(_) => accepted += 1,
            Err(error) => break error,
        }
        assert!(
            accepted <= limit + 8,
            "{accepted} one-byte frames are waiting for a writer that takes nothing, and the \
             frame bound is {limit}"
        );
    };
    assert_eq!(refusal.code, ErrorCode::ResourceUnavailable);
    assert!(
        refusal
            .message
            .contains("writes are already waiting for it, so these bytes were not accepted"),
        "{refusal:?}"
    );
    // Every accepted write is promised the place of the entry the recogniser can still add after
    // it, for as long as the write's batch waits, and an entry that is already queued is counted
    // beside that promise until the write is done with. A stalled writer therefore leaves room
    // for half the bound in one-byte writes, and the queue never holds more frames than the bound.
    assert_eq!(accepted, limit / 2, "frames accepted before the refusal");

    release.send(()).expect("the writer is waiting");
    until_there_is_room(&mut typing, bytes_content(b"kr-end.".to_vec())).await;
    retained_within(&typing.wired.runtime, b"kr-end.", LIVENESS_DEADLINE).await;
    let mut expected = vec![b'k'; accepted];
    expected.extend_from_slice(b"kr-end.");
    assert_same_bytes(
        &written_for_the_lease(&typing),
        &expected,
        "every accepted frame reached the terminal once",
    );
    typing.close().await;
}

/// A frame is charged what the worker stores for it. A key record of a few bytes on the wire spells
/// thousands, and the room is spent by the spelling: a window sized in encoded bytes would let a
/// thousand of them through.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console begins its output with mode sequences of its own and is the other backend; the real pseudo-console case is in windows.rs"
)]
async fn a_key_record_is_charged_the_bytes_it_spells_and_not_the_bytes_it_takes_on_the_wire() {
    const REPEAT: u16 = 10_000;
    const SPELLED: usize = 3 * REPEAT as usize;
    let mut typing = Typing::start(None).await;
    let release = hold_the_writer(&mut typing, b"k".to_vec()).await;
    let held = || InputContent::ConsoleKeys {
        keys: vec![kr_protocol::input::ConsoleKey {
            repeat: REPEAT,
            ..console_key(0x26, 0, true)
        }],
    };

    let mut accepted = 0_usize;
    let refusal = loop {
        match typing.write(held()).await {
            Ok(_) => accepted += 1,
            Err(error) => break error,
        }
        assert!(accepted <= 64, "the room is bounded");
    };
    assert_eq!(refusal.code, ErrorCode::ResourceUnavailable);
    let paste_end = 6;
    assert_eq!(
        accepted,
        (kr_worker::session::MAX_QUEUED_INPUT_BYTES - 1 - paste_end) / SPELLED,
        "the room is spent by what each record spells, however little it takes on the wire"
    );

    release.send(()).expect("the writer is waiting");
    typing.close().await;
}

/// Waits until the room holds `cost`, which the writer reaches by itself once it is let go.
///
/// The count is given back by the writer's own thread, a moment after the terminal has the bytes,
/// so a reader that has just seen the application's echo can still find an entry charged. This
/// yields to the other tasks between reads and waits on no clock.
async fn until_the_room_holds(
    room: &kr_worker::input_room::InputRoom,
    cost: kr_worker::input_room::Cost,
) {
    tokio::time::timeout(LIVENESS_DEADLINE, async {
        while room.held() != cost {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the room holds {:?} and not {cost:?}", room.held()));
}

/// The room is charged by what the worker holds, entry and bytes, from the moment a write is
/// accepted: while it waits behind the writer, and while the writer has it in hand. The writer
/// gives it back, and it is whole again once the terminal has everything.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console begins its output with mode sequences of its own and is the other backend; the real pseudo-console case is in windows.rs"
)]
async fn the_room_is_charged_while_the_worker_holds_a_write_and_whole_when_it_is_done() {
    use kr_worker::input_room::Cost;

    let mut typing = Typing::start(None).await;
    let room = typing.wired.runtime.input().lock().input_room();
    assert_eq!(room.held(), Cost::default());

    // The writer has taken the first write and stands in it: it is in hand, and still charged.
    let release = hold_the_writer(&mut typing, counted_frame(0, 8)).await;
    assert_eq!(
        room.held(),
        Cost {
            frames: 1,
            bytes: 8
        }
    );
    // Three more wait behind it, each charged one entry and its own bytes.
    let mut expected = counted_frame(0, 8);
    for (n, len) in [(1, 10), (2, 20), (3, 30)] {
        let frame = counted_frame(n, len);
        typing
            .write(bytes_content(frame.clone()))
            .await
            .expect("accepted");
        expected.extend_from_slice(&frame);
    }
    assert_eq!(
        room.held(),
        Cost {
            frames: 4,
            bytes: 68
        }
    );

    release.send(()).expect("the writer is waiting");
    until_the_room_holds(&room, Cost::default()).await;
    typing.bytes(b"kr-end.").await;
    expected.extend_from_slice(b"kr-end.");
    retained_within(&typing.wired.runtime, b"kr-end.", LIVENESS_DEADLINE).await;
    until_the_room_holds(&room, Cost::default()).await;
    assert_same_bytes(
        &written_for_the_lease(&typing),
        &expected,
        "the terminal was given every write once and in order",
    );
    typing.close().await;
}

/// A lease that ends does not give its room back at once, because the worker still holds what the
/// lease queued: the writer drops it when it reaches it, never writes it, and only then is the room
/// whole. The next holder's writes take their place in a sequence of their own and are written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    windows,
    ignore = "a Windows pseudo-console begins its output with mode sequences of its own and is the other backend; the real pseudo-console case is in windows.rs"
)]
async fn the_room_of_an_ended_lease_comes_back_when_the_writer_drops_what_it_queued() {
    use kr_worker::input_room::Cost;

    let mut typing = Typing::start(None).await;
    let room = typing.wired.runtime.input().lock().input_room();
    let release = hold_the_writer(&mut typing, counted_frame(0, 8)).await;
    for (n, len) in [(1, 100), (2, 200)] {
        typing
            .write(bytes_content(counted_frame(n, len)))
            .await
            .expect("accepted");
    }
    let before = room.held();
    assert_eq!(
        before,
        Cost {
            frames: 3,
            bytes: 308
        }
    );

    // Another attachment takes the keys.
    let mut other = LocalClient::connect(&typing.wired.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let attachment = attach_over(&mut other, &typing.wired, Some("kalareach-companion")).await;
    let taken = acquire_over(&mut other, &typing.wired, attachment)
        .await
        .expect("takes the keys");
    assert_eq!(
        room.held(),
        before,
        "the takeover discards the old lease's input, and the worker still holds it"
    );

    release.send(()).expect("the writer is waiting");
    until_the_room_holds(&room, Cost::default()).await;
    let new_frame = counted_frame(9, 40);
    write_content_over(
        &mut other,
        &typing.wired,
        attachment,
        taken.lease.epoch,
        0,
        bytes_content(new_frame.clone()),
    )
    .await
    .expect("the new holder's first write is accepted at sequence zero");
    let mut expected = new_frame;
    write_over(
        &mut other,
        &typing.wired,
        attachment,
        taken.lease.epoch,
        1,
        b"kr-end.",
    )
    .await
    .expect("accepted");
    expected.extend_from_slice(b"kr-end.");
    retained_within(&typing.wired.runtime, b"kr-end.", LIVENESS_DEADLINE).await;
    until_the_room_holds(&room, Cost::default()).await;
    assert_same_bytes(
        &written_for_the_lease(&typing),
        &expected,
        "nothing the ended lease queued was written, and the new holder's writes were",
    );
    drop(other);
    typing.close().await;
}

// ---------------------------------------------------------------------------------------------
// A pasted path: what the terminal's writer says became of the batch.
// ---------------------------------------------------------------------------------------------

use kr_worker::input_room::Delivered;
use kr_worker::paste_path::PastePath;
use kr_worker::session::InputAuthority;

/// The program of an application that asks for bracketed paste, reads raw and echoes what it is
/// given.
const PASTING_ECHO: &str = "printf '\\033[?2004h'; stty raw -echo; printf 'kr-ready.'; exec cat";

/// The program of an application that asks for bracketed paste and reads what it is given without
/// answering.
const PASTING_SILENT: &str =
    "printf '\\033[?2004h'; stty raw -echo; printf 'kr-ready.'; exec cat > /dev/null";

/// Waits until the worker has learnt that the application asked for bracketed paste.
async fn until_the_application_has_asked_for_paste(runtime: &SessionRuntime) {
    tokio::time::timeout(LIVENESS_DEADLINE, async {
        while !runtime.input().lock().bracketed_paste_enabled() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the worker learnt that the application asked for bracketed paste");
}

fn authority_until(boot_ms: Option<u64>) -> InputAuthority {
    InputAuthority {
        boot_ms,
        utc_ms: None,
    }
}

/// The writer's word on a batch, which a case waits for within the liveness bound.
async fn told(settled: tokio::sync::oneshot::Receiver<Delivered>) -> Delivered {
    tokio::time::timeout(LIVENESS_DEADLINE, settled)
        .await
        .expect("the writer says what became of the batch")
        .expect("the writer sent a word and did not drop the batch")
}

/// A paste the terminal took whole is Complete, reaches the application as the one quoted word, and
/// leaves the holder's stream where it was: the next frame carries the same number and lands behind
/// the path.
#[tokio::test(flavor = "multi_thread")]
async fn a_pasted_path_reaches_the_application_whole_and_the_writer_says_complete() {
    let (_host, runtime, _clock, _session_id, holder, epoch) = running_session(PASTING_ECHO).await;
    until_the_application_has_asked_for_paste(&runtime).await;
    let path = PastePath::new("/state/a b/it's.png").expect("a path that can be quoted");
    let settled = {
        let mut session = runtime.session();
        let settled = session
            .paste_path(
                holder,
                epoch,
                0,
                &path,
                authority_until(None),
                Instant::now(),
            )
            .expect("accepted");
        session
            .write_input(holder, epoch, 0, b"kr-after", None, Instant::now())
            .expect("the key after the paste takes the number the paste was checked against");
        runtime.flush_input();
        settled
    };
    assert_eq!(told(settled).await, Delivered::Complete);
    let seen = retained_within(&runtime, b"kr-after", LIVENESS_DEADLINE).await;
    let quoted = b"'/state/a b/it'\\''s.png'";
    let at = seen
        .windows(quoted.len())
        .position(|window| window == quoted)
        .unwrap_or_else(|| panic!("the quoted path reached the application: {seen:?}"));
    let after = seen
        .windows(b"kr-after".len())
        .position(|window| window == b"kr-after")
        .expect("the key after the paste reached the application");
    assert!(at < after, "the path comes before the key sent after it");
    close_session(&runtime).await;
}

/// A batch whose authority ran out while it waited for the writer is never written, and the
/// writer says that none of it was.
#[tokio::test(flavor = "multi_thread")]
async fn a_pasted_path_whose_authority_ran_out_before_the_writer_took_it_says_cut_with_nothing() {
    let (_host, runtime, clock, _session_id, holder, epoch) = running_session(PASTING_ECHO).await;
    until_the_application_has_asked_for_paste(&runtime).await;
    let path = PastePath::new("/state/never-written/x.png").expect("a path that can be quoted");
    let deadline = kr_ipc::clock::SharedClock::boot_elapsed_ms(&clock) + 1_000;
    let settled = {
        let mut session = runtime.session();
        let settled = session
            .paste_path(
                holder,
                epoch,
                0,
                &path,
                authority_until(Some(deadline)),
                Instant::now(),
            )
            .expect("accepted while the authority stood");
        clock.advance(Duration::from_secs(5));
        runtime.flush_input();
        settled
    };
    assert_eq!(told(settled).await, Delivered::Cut { delivered: 0 });

    // The next epoch writes, and its echo settles what the first did.
    {
        let mut session = runtime.session();
        session
            .release_input(holder, epoch, None)
            .expect("the holder releases");
        let next = session
            .acquire_input(holder, connection(), None)
            .expect("the holder takes the keys again")
            .lease
            .epoch
            .get();
        let later = kr_ipc::clock::SharedClock::boot_elapsed_ms(&clock) + 60_000;
        session
            .write_input(holder, next, 0, b"kr-next", Some(later), Instant::now())
            .expect("accepted");
        runtime.flush_input();
    }
    let seen = retained_within(&runtime, b"kr-next", LIVENESS_DEADLINE).await;
    assert!(
        !contains(&seen, b"never-written"),
        "nothing of the path reached the application: {seen:?}"
    );
    close_session(&runtime).await;
}

/// A paste the writer was part way through when its authority ended says how many bytes the
/// terminal took, which is more than none and less than the whole.
///
/// The application waits on a named pipe, which a Windows host cannot make this way.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_pasted_path_the_writer_abandons_part_way_says_cut_with_what_the_terminal_took() {
    const PATH_LEN: usize = 59_000;
    let host = kr_ipc::testing::TempHost::create();
    let kept = tempfile::tempdir().expect("a directory for the pipe");
    let go = kept.path().join("go");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&go)
            .status()
            .expect("mkfifo runs")
            .success(),
        "the pipe for the application was made"
    );
    let config = configuration(
        &host,
        &format!(
            "printf '\\033[?2004h'; stty raw -echo; printf 'kr-ready.'; read go < {}; exec cat",
            kr_worker::testing::shell_quoted(&go)
        ),
    );
    let session_id = config.session_id;
    let mut session = Session::open(config).expect("opens");
    session.launch().expect("launches");
    let id = attach(&mut session, &terminal(session_id, Some("xterm-256color")));
    let epoch = session
        .acquire_input(id, connection(), None)
        .expect("the keys")
        .lease
        .epoch
        .get();
    let clock = kr_ipc::clock::ManualSharedClock::new();
    let runtime = Arc::new(
        SessionRuntime::start(session, std::sync::Arc::new(clock.clone())).expect("starts"),
    );
    retained_within(&runtime, b"kr-ready.", LIVENESS_DEADLINE).await;
    until_the_application_has_asked_for_paste(&runtime).await;
    let path = PastePath::new(&format!("/{}", "a".repeat(PATH_LEN))).expect("a path that fits");
    let whole = path.bytes().len();
    let deadline = kr_ipc::clock::SharedClock::boot_elapsed_ms(&clock) + 1_000;
    let settled = {
        let mut session = runtime.session();
        let settled = session
            .paste_path(
                id,
                epoch,
                0,
                &path,
                authority_until(Some(deadline)),
                Instant::now(),
            )
            .expect("accepted");
        runtime.flush_input();
        settled
    };

    // The writer is part way through the batch once the lease's count has fallen below the whole.
    let queued = runtime.input().lock().queued_lease_bytes();
    tokio::time::timeout(LIVENESS_DEADLINE, async {
        while queued.load() >= whole {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the terminal took a first piece of the batch");
    clock.advance(Duration::from_secs(5));
    let pipe = go.clone();
    tokio::task::spawn_blocking(move || std::fs::write(pipe, b"go\n"))
        .await
        .expect("the write ran")
        .expect("the application was let go");
    let Delivered::Cut { delivered } = told(settled).await else {
        panic!("the batch was cut part way");
    };
    assert!(
        delivered > 0 && delivered < whole,
        "the terminal took part of the batch: {delivered} of {whole}"
    );
    close_session(&runtime).await;
}

/// A terminal that refuses the write ends the writer, and the writer says so before it ends: it is
/// not known how much of the batch the terminal took.
#[tokio::test(flavor = "multi_thread")]
async fn a_pasted_path_the_terminal_refused_says_the_terminal_is_gone() {
    let (_host, runtime, _clock, _session_id, holder, epoch) =
        running_session(PASTING_SILENT).await;
    until_the_application_has_asked_for_paste(&runtime).await;
    let path = PastePath::new("/state/a/b.png").expect("a path that can be quoted");
    let (writer_stopped, release_writer) = runtime.input().writer_hold().arm();
    let settled = {
        let mut session = runtime.session();
        let settled = session
            .paste_path(
                holder,
                epoch,
                0,
                &path,
                authority_until(None),
                Instant::now(),
            )
            .expect("accepted");
        runtime.flush_input();
        settled
    };
    tokio::time::timeout(Duration::from_secs(20), writer_stopped)
        .await
        .expect("the writer takes the batch")
        .expect("the writer's stop fires");
    runtime.input().fail_terminal_writes();
    drop(release_writer);
    assert_eq!(told(settled).await, Delivered::Gone);
    close_session(&runtime).await;
}

// ---------------------------------------------------------------------------------------------
// The paste of a file's path as a paired device asks for it, against a running service, a real
// terminal and a scripted control daemon. No case starts an agent program: the program in front is
// a stand-in value for the worker's read of it, and the process that reads the terminal is the
// one the case's own shell started.
// ---------------------------------------------------------------------------------------------

#[cfg(unix)]
mod device_paste {
    use super::*;
    use kr_protocol::ids::{DraftRevision, InputSequence};
    use kr_protocol::insertion::PasteSettlement;
    use kr_protocol::paste::{
        InputPastePathParams, InputPastePathResult, PasteOutcome, PasteReason,
    };
    use kr_worker::application::Holder;
    use kr_worker::daemon_link::scripted_paste::{GRANT_PATH, draft, next_report, transfer};

    /// The path the scripted daemon grants, as the terminal receives it.
    fn quoted() -> Vec<u8> {
        format!("'{GRANT_PATH}'").into_bytes()
    }

    impl Proxied {
        async fn finish_paste_session(self) {
            drop(self.link);
            self.wired.close().await;
        }

        async fn paired(script: Script) -> Self {
            Self::paired_with_floor(script, true).await
        }

        async fn paired_with_floor(script: Script, with_floor: bool) -> Self {
            let host = ScriptedHost { script, with_floor };
            let device = Self::start_with(Some(host), Some(ScreenBasis::Pairing)).await;
            assert_eq!(
                kr_protocol::local::stated_utc_floor(&device.link.acknowledgement().capabilities)
                    .is_some(),
                with_floor
            );
            assert!(
                !device
                    .wired
                    .runtime
                    .session()
                    .is_drawn_the_previewed_screen(device.attachment)
            );
            device
        }

        /// Has the worker read the program in front as `claude` holding the terminal's present
        /// foreground group, and returns the group. The value is a stand-in: nothing is started.
        fn claude_in_front(&self) -> i32 {
            let group = self
                .wired
                .runtime
                .session()
                .foreground_group()
                .expect("the terminal has a foreground group");
            self.wired
                .service
                .application()
                .observe_holder(Holder::Program {
                    name: Some("claude".to_owned()),
                    group,
                });
            group
        }

        fn paste_params(&self) -> InputPastePathParams {
            InputPastePathParams {
                session_id: self.wired.session_id,
                attachment_id: self.attachment,
                epoch: self.epoch,
                next_sequence: InputSequence::new(self.sequence),
                draft_id: draft(),
                transfer_id: transfer(),
                shown_revision: DraftRevision::new(6),
                binding_occurrence: DraftRevision::new(4),
            }
        }

        /// The paste of the scripted daemon's file, as the daemon forwards it for the device.
        async fn paste(
            &mut self,
        ) -> Result<InputPastePathResult, kr_protocol::error::ProtocolError> {
            let params = self.paste_params();
            self.forward(Method::InputPastePath, &params)
                .await
                .map(|answer| answer.to_typed().expect("a paste result"))
        }

        /// What the scripted daemon was asked, and nothing else.
        fn daemon(&mut self) -> &mut Daemon {
            self.wired.daemon.as_mut().expect("a scripted daemon")
        }

        /// Waits until the application has received `needle`, within the liveness bound.
        async fn received_within(&self, needle: &[u8]) {
            tokio::time::timeout(LIVENESS_DEADLINE, async {
                while !contains(&self.received(), needle) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the application received what was written");
        }

        /// Sends a key behind whatever was written before it and waits until it is received, so that
        /// everything written before it has been received too.
        async fn after_everything_written(&mut self) -> Vec<u8> {
            self.send_key(b"kr-after").await;
            self.received_within(b"kr-after").await;
            self.received()
        }
    }

    async fn preview_cannot_paste(basis: Option<ScreenBasis>) {
        let host = ScriptedHost {
            script: Script::ANSWERS,
            with_floor: true,
        };
        let mut device = Proxied::start_with(Some(host), basis).await;
        assert!(
            device
                .wired
                .runtime
                .session()
                .is_drawn_the_previewed_screen(device.attachment)
        );
        device.claude_in_front();
        let refused = device.paste().await.expect_err("a preview cannot paste");
        assert_eq!(refused.code, PasteReason::NotAvailable.code());
        assert_eq!(refused.message, PasteReason::NotAvailable.words());
        assert_eq!(device.after_everything_written().await, b"kr-after");
        assert!(matches!(
            device.daemon().seen.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
        device.finish_paste_session().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_share_with_an_input_lease_cannot_paste() {
        preview_cannot_paste(Some(ScreenBasis::Share)).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_attachment_without_a_screen_basis_cannot_paste() {
        preview_cannot_paste(None).await;
    }

    /// The proxy must receive the recorded result on a repeat, without another claim or report.
    async fn paste_and_repeat(
        proxied: &mut Proxied,
        outcome: PasteOutcome,
        settlement: PasteSettlement,
    ) {
        proxied.claude_in_front();
        let params = proxied.paste_params();
        let mutation = proxied.mutation(Method::InputPastePath, &params).await;
        let deadline = Proxied::deadline();
        let first = proxied
            .forward_mutation(&mutation, deadline)
            .await
            .expect("the paste is accepted");
        let expected = InputPastePathResult {
            outcome,
            draft_revision: DraftRevision::new(8),
        };
        assert_eq!(
            first
                .to_typed::<InputPastePathResult>()
                .expect("a paste result"),
            expected
        );
        assert_eq!(
            first,
            kr_protocol::envelope::ParamsValue::from_typed(&expected)
                .expect("only the outcome and revision")
        );
        assert!(matches!(proxied.daemon().seen.try_recv(), Ok(Seen::Facts)));
        assert!(matches!(proxied.daemon().seen.try_recv(), Ok(Seen::Begin)));
        assert!(matches!(
            proxied.daemon().seen.try_recv(),
            Ok(Seen::Report(actual, _)) if actual.outcome == settlement
        ));
        assert_eq!(proxied.wired.runtime.input().lease_batches_queued(), 1);

        let id = proxied.send_mutation(mutation, deadline, None).await;
        let repeat = tokio::time::timeout(LIVENESS_DEADLINE, proxied.link.recv())
            .await
            .expect("the repeat was answered in time")
            .expect("the worker answers");
        let ControlFrame::RetainedResponse(answer) = repeat else {
            panic!("the proxy expected a retained response, received {repeat:?}");
        };
        assert_eq!(answer.request_id, id);
        assert_eq!(answer.outcome, kr_protocol::envelope::Outcome::Ok(first));
        assert_eq!(proxied.wired.runtime.input().lease_batches_queued(), 1);
        assert!(matches!(
            proxied.daemon().seen.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
    }

    fn assert_dispatching(runtime: &SessionRuntime, action: ActionId) {
        let mut session = runtime.session();
        let journal = session.journal_mut().expect("the paired session journals");
        let (_, receipt) = journal
            .find_any(action)
            .expect("read the receipt")
            .expect("the paste has a receipt");
        assert_eq!(
            receipt.state,
            kr_protocol::receipt::ReceiptState::Dispatching
        );
        assert_eq!(runtime.input().lease_batches_queued(), 1);
        assert!(
            runtime
                .input()
                .terminal_writes()
                .iter()
                .all(|w| !w.of_a_lease)
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_wait_after_delivery_changes_the_answer_and_the_kept_receipt() {
        let mut proxied = Proxied::paired(Script::ANSWERS).await;
        proxied.claude_in_front();
        let params = proxied.paste_params();
        let mutation = proxied.mutation(Method::InputPastePath, &params).await;
        let runtime = Arc::clone(&proxied.wired.runtime);
        let service = Arc::clone(&proxied.wired.service);
        let received = proxied.received.clone();
        let (taken, release) = runtime.input().writer_hold().arm();
        let deadline = Proxied::deadline();
        let (answer, written) =
            tokio::join!(proxied.forward_mutation(&mutation, deadline), async {
                tokio::time::timeout(LIVENESS_DEADLINE, taken)
                    .await
                    .expect("the writer took the batch")
                    .expect("the writer paused");
                assert_dispatching(&runtime, mutation.action_id);
                // The wait for a hook starts after the write, even if the writer had to wait for room.
                tokio::time::sleep(Duration::from_millis(150)).await;
                drop(release);
                let expected = [PASTE_START, &quoted(), PASTE_END].concat();
                tokio::time::timeout(LIVENESS_DEADLINE, async {
                    while std::fs::read(&received).unwrap_or_default() != expected {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                })
                .await
                .expect("the application received the whole frame");
                let last = runtime
                    .input()
                    .terminal_writes()
                    .into_iter()
                    .rev()
                    .find(|write| write.of_a_lease)
                    .expect("the writer recorded the delivery");
                tokio::time::sleep(Duration::from_millis(100)).await;
                assert!(service.record_wait_during_paste_for_test());
                last.at
            });
        let first = answer.expect("the paste was delivered");
        assert_eq!(
            first
                .to_typed::<InputPastePathResult>()
                .expect("the answer"),
            InputPastePathResult {
                outcome: PasteOutcome::PastedWithOpenRequest,
                draft_revision: DraftRevision::new(8),
            }
        );
        assert!(written.elapsed() >= Duration::from_secs(1));
        assert_eq!(
            next_report(&mut proxied.daemon().seen).await.0,
            PasteSettlement::PastedWithOpenRequest
        );
        let id = proxied.send_mutation(mutation, deadline, None).await;
        let replay = tokio::time::timeout(LIVENESS_DEADLINE, proxied.link.recv())
            .await
            .expect("the replay was answered in time")
            .expect("the worker answered");
        let ControlFrame::RetainedResponse(answer) = replay else {
            panic!("expected the retained answer, received {replay:?}");
        };
        assert_eq!(answer.request_id, id);
        assert_eq!(answer.outcome, kr_protocol::envelope::Outcome::Ok(first));
        assert_eq!(runtime.input().lease_batches_queued(), 1);
        assert_eq!(
            proxied.received(),
            [PASTE_START, &quoted(), PASTE_END].concat()
        );
        proxied.finish_paste_session().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_close_after_the_marker_but_before_delivery_discards_the_whole_frame() {
        let mut proxied = Proxied::paired(Script::ANSWERS).await;
        proxied.claude_in_front();
        let params = proxied.paste_params();
        let mutation = proxied.mutation(Method::InputPastePath, &params).await;
        let runtime = Arc::clone(&proxied.wired.runtime);
        let (taken, release) = runtime.input().writer_hold().arm();
        let deadline = Proxied::deadline();
        let (answer, gate) = tokio::join!(proxied.forward_mutation(&mutation, deadline), async {
            tokio::time::timeout(LIVENESS_DEADLINE, taken)
                .await
                .expect("the writer took the batch")
                .expect("the writer paused");
            assert_dispatching(&runtime, mutation.action_id);
            let (acceptance, gate) = runtime.close(ClosureReason::CloseRequested);
            assert!(acceptance.initiated);
            drop(release);
            gate
        });
        gate.release();
        let result: InputPastePathResult = answer
            .expect("the writer proved a cut before the first byte")
            .to_typed()
            .expect("the answer");
        assert_eq!(result.outcome, PasteOutcome::NotPasted);
        assert_eq!(
            next_report(&mut proxied.daemon().seen).await.0,
            PasteSettlement::Restored
        );
        tokio::time::timeout(LIVENESS_DEADLINE, runtime.wait_closed())
            .await
            .expect("the session closed");
        assert!(
            runtime
                .input()
                .terminal_writes()
                .iter()
                .all(|w| !w.of_a_lease)
        );
        assert!(proxied.received().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_writer_still_held_at_timeout_leaves_the_paste_unknown() {
        let mut proxied = Proxied::paired(Script::ANSWERS).await;
        proxied.claude_in_front();
        let params = proxied.paste_params();
        let mutation = proxied.mutation(Method::InputPastePath, &params).await;
        let runtime = Arc::clone(&proxied.wired.runtime);
        let (taken, release) = runtime.input().writer_hold().arm();
        let deadline = Proxied::deadline();
        let wait = async {
            tokio::time::timeout(LIVENESS_DEADLINE, taken)
                .await
                .expect("the writer took the batch")
                .expect("the writer paused");
            assert_dispatching(&runtime, mutation.action_id);
        };
        let call = proxied.forward_mutation(&mutation, deadline);
        let (answer, ()) = tokio::join!(tokio::time::timeout(LIVENESS_DEADLINE, call), wait);
        let error = answer
            .expect("the handler has a bound")
            .expect_err("unknown");
        assert_eq!(error.message, PasteReason::PartMayBePasted.words());
        assert_eq!(
            next_report(&mut proxied.daemon().seen).await.0,
            PasteSettlement::Unknown
        );
        let state = runtime
            .session()
            .journal_mut()
            .expect("a journal")
            .find_any(mutation.action_id)
            .expect("read the receipt")
            .expect("the receipt exists")
            .1
            .state;
        assert_eq!(state, kr_protocol::receipt::ReceiptState::Unknown);
        let (acceptance, gate) = runtime.close(ClosureReason::CloseRequested);
        assert!(acceptance.initiated);
        drop(release);
        gate.release();
        tokio::time::timeout(LIVENESS_DEADLINE, runtime.wait_closed())
            .await
            .expect("the session closed");
        assert!(
            runtime
                .input()
                .terminal_writes()
                .iter()
                .all(|w| !w.of_a_lease)
        );
        assert!(proxied.received().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_paste_completed_before_expiry_still_settles_after_the_window_ends() {
        let mut proxied = Proxied::paired(Script::ANSWERS).await;
        proxied.claude_in_front();
        let params = proxied.paste_params();
        let mutation = proxied.mutation(Method::InputPastePath, &params).await;
        let deadline = kr_protocol::scalars::U64::new(kr_ipc::clock::boot_elapsed_ms() + 950);
        let first = proxied
            .forward_mutation(&mutation, deadline)
            .await
            .expect("delivery finished before expiry");
        let result: InputPastePathResult = first.to_typed().expect("the result");
        assert_eq!(result.outcome, PasteOutcome::Pasted);
        let (settled, at) = next_report(&mut proxied.daemon().seen).await;
        assert_eq!(settled, PasteSettlement::Pasted);
        assert!(at >= deadline.get(), "settlement skipped the hook wait");
        let received = proxied.after_everything_written().await;
        assert_eq!(
            received,
            [PASTE_START, &quoted(), PASTE_END, b"kr-after"].concat()
        );
        proxied.finish_paste_session().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_paste_reaches_the_application_once_and_a_repeat_makes_no_second_write() {
        let mut proxied = Proxied::paired(Script::ANSWERS).await;
        paste_and_repeat(&mut proxied, PasteOutcome::Pasted, PasteSettlement::Pasted).await;
        let received = proxied.after_everything_written().await;
        assert_eq!(
            received,
            [PASTE_START, &quoted(), PASTE_END, b"kr-after"].concat()
        );
        proxied.finish_paste_session().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_paste_without_a_utc_floor_is_restored_and_never_written_even_on_repeat() {
        let mut proxied = Proxied::paired_with_floor(Script::ANSWERS, false).await;
        paste_and_repeat(
            &mut proxied,
            PasteOutcome::NotPasted,
            PasteSettlement::Restored,
        )
        .await;

        // A dropped batch ends its lease. Only the next holder can write the marker.
        tokio::time::timeout(LIVENESS_DEADLINE, async {
            while proxied.wired.runtime.session().lease().holder.is_present() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the worker ended the lease of the dropped batch");
        assert!(proxied.wired.runtime.input().terminal_writes().is_empty());
        let (mut client, attachment, epoch) = typist(&proxied.wired).await;
        assert!(epoch.get() > proxied.epoch.get());
        write_over(
            &mut client,
            &proxied.wired,
            attachment,
            epoch,
            0,
            b"kr-after",
        )
        .await
        .expect("the new holder writes a marker");
        proxied.received_within(b"kr-after").await;
        assert_eq!(proxied.received(), b"kr-after");
        drop(client);
        proxied.finish_paste_session().await;
    }

    /// The program in front is read by its group, which does not show which of its processes reads
    /// the terminal: the path goes to the process that does, whatever the program's name says. Here
    /// the process that reads is the case's own shell program, and the worker has been told that
    /// the program in front is another.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_paste_goes_to_whichever_process_of_the_group_reads_the_terminal() {
        let mut proxied = Proxied::paired(Script::ANSWERS).await;
        proxied.claude_in_front();
        let pasted = proxied.paste().await.expect("the paste is accepted");
        assert_eq!(pasted.outcome, PasteOutcome::Pasted);
        proxied.received_within(&quoted()).await;
        proxied.finish_paste_session().await;
    }

    /// A file whose grant has expired is refused before anything is written, and the daemon is told
    /// that the binding is put back.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_file_whose_grant_has_expired_is_refused_restored_and_not_written() {
        let mut proxied = Proxied::paired(Script {
            grant_live: false,
            ..Script::ANSWERS
        })
        .await;
        proxied.claude_in_front();
        let refused = proxied.paste().await.expect_err("an expired grant");
        assert_eq!(refused.message, PasteReason::FileUnavailable.words());
        assert_eq!(
            next_report(&mut proxied.daemon().seen).await.0,
            PasteSettlement::Restored
        );
        let received = proxied.after_everything_written().await;
        assert_eq!(count(&received, &quoted()), 0, "the path was written");
        proxied.finish_paste_session().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_request_already_open_blocks_the_paste_before_the_draft_read() {
        let mut device = Proxied::paired(Script::ANSWERS).await;
        device.claude_in_front();
        assert!(device.wired.service.record_wait_during_paste_for_test());
        let result = device.paste().await;
        assert_eq!(
            result.as_ref().err().map(|e| (e.code, e.message.as_str())),
            Some((
                PasteReason::RequestOpen.code(),
                PasteReason::RequestOpen.words()
            ))
        );
        assert!(matches!(
            device.daemon().seen.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
        assert_eq!(device.after_everything_written().await, b"kr-after");
        device.finish_paste_session().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_request_opened_during_the_claim_blocks_the_paste_before_delivery() {
        let mut device = Proxied::paired(Script::ANSWERS).await;
        device.claude_in_front();
        let service = Arc::clone(&device.wired.service);
        *device.daemon().at_claim.lock().expect("the slot") = Some(Box::new(move || {
            assert!(service.record_wait_during_paste_for_test());
        }));
        let result = device.paste().await;
        assert_eq!(
            result.as_ref().err().map(|e| (e.code, e.message.as_str())),
            Some((
                PasteReason::RequestOpen.code(),
                PasteReason::RequestOpen.words()
            ))
        );
        assert!(matches!(device.daemon().seen.try_recv(), Ok(Seen::Facts)));
        assert!(matches!(device.daemon().seen.try_recv(), Ok(Seen::Begin)));
        assert_eq!(
            next_report(&mut device.daemon().seen).await.0,
            PasteSettlement::Refused
        );
        assert_eq!(device.after_everything_written().await, b"kr-after");
        device.finish_paste_session().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_shell_or_an_unrecognised_foreground_gets_no_paste_or_claim() {
        let mut device = Proxied::paired(Script::ANSWERS).await;
        let group = device.claude_in_front();
        for holder in [
            Holder::Shell,
            Holder::Unread,
            Holder::Program { name: None, group },
            Holder::Program {
                name: Some("editor".to_owned()),
                group,
            },
        ] {
            device.wired.service.application().observe_holder(holder);
            let result = device.paste().await;
            assert_eq!(
                result.as_ref().err().map(|e| (e.code, e.message.as_str())),
                Some((
                    PasteReason::ProgramInFront.code(),
                    PasteReason::ProgramInFront.words()
                ))
            );
            assert!(matches!(
                device.daemon().seen.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty)
            ));
        }
        assert_eq!(device.after_everything_written().await, b"kr-after");
        device.finish_paste_session().await;
    }

    async fn assert_front_change_refused(name: &'static str, group_offset: i32) {
        let mut proxied = Proxied::paired(Script::ANSWERS).await;
        let group = proxied.claude_in_front();
        let producer = Arc::clone(proxied.wired.service.application());
        *proxied.daemon().at_claim.lock().expect("the slot") = Some(Box::new(move || {
            producer.observe_holder(Holder::Program {
                name: Some(name.to_owned()),
                group: group + group_offset,
            });
        }));
        let result = proxied.paste().await;
        assert_eq!(
            result.as_ref().err().map(|e| (e.code, e.message.as_str())),
            Some((
                PasteReason::ProgramInFront.code(),
                PasteReason::ProgramInFront.words()
            ))
        );
        assert!(matches!(proxied.daemon().seen.try_recv(), Ok(Seen::Facts)));
        assert!(matches!(proxied.daemon().seen.try_recv(), Ok(Seen::Begin)));
        assert_eq!(
            next_report(&mut proxied.daemon().seen).await.0,
            PasteSettlement::Refused
        );
        assert_eq!(proxied.after_everything_written().await, b"kr-after");
        proxied.finish_paste_session().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_program_that_took_the_front_after_the_claim_is_refused_at_the_write() {
        assert_front_change_refused("claude", 1).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_different_product_in_the_same_group_cannot_use_the_paste_claim() {
        // Both names pass the foreground lookup. Only the product differs from the claim.
        assert_eq!(
            kr_worker::signals::product_of("codex"),
            Some(kr_protocol::signal::SignalAgent::Codex)
        );
        assert_front_change_refused("codex", 0).await;
    }

    /// A device that lost the lease to another device is refused before the daemon is asked
    /// anything, and nothing is written.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_device_that_lost_the_lease_to_another_is_refused_before_the_daemon_is_asked() {
        let mut proxied = Proxied::paired(Script::ANSWERS).await;
        proxied.claude_in_front();
        let other = typist(&proxied.wired).await;
        let refused = proxied.paste().await.expect_err("the lease is another's");
        assert_eq!(refused.message, PasteReason::TerminalControlChanged.words());
        assert!(
            proxied.daemon().seen.try_recv().is_err(),
            "the daemon was asked about a paste that the first pass refused"
        );
        assert_eq!(count(&proxied.received(), &quoted()), 0);
        drop(other);
        proxied.finish_paste_session().await;
    }
}
