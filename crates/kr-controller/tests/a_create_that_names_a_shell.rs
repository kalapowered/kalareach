//! What a paired device that may create sessions and may not type in terminals can make the host
//! start.
//!
//! A create that names a shell names the program its session runs, so the network door refuses a
//! create that parses and names one to a device that may not type in terminals in every session,
//! in either shell mode, before it claims the action identifier, reserves a session or records the
//! request. A create that names none, a create from a device that may type in every session and a
//! create at the owner's local door are taken as they always were. A create that does not parse is
//! let through by that check, and spends its identifier as it always did.
//!
//! One real daemon on the loopback network and one real paired device over the transport. The
//! directory the sessions' directories lie in is a file, so a create that gets past the door is
//! refused after the host has reserved its session: the code of the refusal and the reservations
//! the registry holds tell a create the door let through from one it stopped. This host starts no
//! worker, so the cases that run a real program are in the network suite.
#![cfg(unix)]

mod net_support;

use std::time::Duration;

use iroh::endpoint::ConnectionError;
use kr_controller::service::net::devices::DeviceRecord;
use kr_controller::service::net::dispatch::WITHDRAWN;
use kr_crypto::keys::DeviceKeys;
use kr_protocol::envelope::{ActionTarget, ParamsValue};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::grant::SessionSelector;
use kr_protocol::hostinfo::configuration::Change;
use kr_protocol::ids::{ActionId, SessionId};
use kr_protocol::method::Method;
use kr_protocol::pairing::ProposedGrant;
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::Nullable;
use kr_protocol::session::{Presentation, SessionCreateParams, ShellMode};

use net_support::{Device, Host, RawDevice, on_the_host, pair_with, proposal, refusal};

/// What a person needs from the refusal: the right the device lacks.
const THE_MISSING_RIGHT: &str = "right to type in terminals";

/// How long a step of a case may take before the case fails. The waits that this file adds are
/// bound by it: a create's whole call where a case sends one itself, the host's close of a
/// connection, and the change of the ceiling. The other waits of a case, such as the start of the
/// world, `World::create`'s send, the reconnect, the local door's call and the stop, are bound by
/// the helpers' own request life.
const PATIENCE: Duration = Duration::from_secs(30);

/// A device that may create sessions and view them, and may not type.
const WITHOUT_TYPING: &[ActionRight] = &[ActionRight::SessionView, ActionRight::SessionCreate];

/// A device that may also type.
const WITH_TYPING: &[ActionRight] = &[
    ActionRight::SessionView,
    ActionRight::SessionCreate,
    ActionRight::TerminalInput,
];

/// A host whose sessions cannot be given a directory, and a device paired with the rights given.
struct World {
    host: Host,
    device: RawDevice,
    /// The program a create names: a path in the case's own folder, which this host never starts.
    program: String,
    paired: Device,
    record: DeviceRecord,
    // Declared last: the directory is removed after every field above has let go of its files.
    _scratch: kr_ipc::testing::PrivateTempDir,
}

impl World {
    async fn start(rights: &[ActionRight]) -> Self {
        Self::start_granted(proposal(rights)).await
    }

    /// Starts the host and pairs a device with the grant given.
    async fn start_granted(proposed: ProposedGrant) -> Self {
        Self::start_ceilinged(proposed, None).await
    }

    /// Starts the host, pairs a device with the grant given, and, when `ceiling` is given, has the
    /// host's configuration keep paired devices to those rights before the device connects.
    async fn start_ceilinged(proposed: ProposedGrant, ceiling: Option<&[ActionRight]>) -> Self {
        let scratch = kr_ipc::testing::PrivateTempDir::create();
        let home = scratch.path().join("marge");
        std::fs::create_dir_all(&home).expect("a home directory");
        let program = scratch.path().join("the-shell").display().to_string();
        let owner = DeviceKeys::generate().expect("owner keys");
        let host = Host::start_under(&owner, &home).await;
        let paired = Device::create().await;
        let record = pair_with(&host, &paired, &owner, proposed).await;
        if let Some(ceiling) = ceiling {
            keep_devices_to(&host, ceiling).await;
        }
        let device = RawDevice::connect(&host, &paired, &record).await;
        let workers = host.workers_dir();
        std::fs::remove_dir_all(&workers).expect("the directory is there to remove");
        std::fs::write(&workers, b"not a directory").expect("a file in its place");
        Self {
            host,
            device,
            program,
            paired,
            record,
            _scratch: scratch,
        }
    }

    /// Has the device connect again, as it does after the host ended its connection.
    async fn reconnect(&mut self) {
        self.device.close();
        self.device = RawDevice::connect(&self.host, &self.paired, &self.record).await;
    }

    /// The request a create carries, naming `shell` when there is one.
    fn params(&self, shell: Option<&str>, shell_mode: ShellMode) -> SessionCreateParams {
        SessionCreateParams {
            environment_id: self.host.environment_id,
            presentation: Presentation::Attach,
            shell: Nullable(shell.map(str::to_owned)),
            shell_mode,
            cwd: Nullable::some(self.host.work().display().to_string()),
            dimensions: Nullable::null(),
            worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
            palette: Nullable::null(),
            environment_snapshot: Vec::new(),
            launch_profile: kr_protocol::session::LaunchProfile::default(),
            terminal: Nullable::null(),
        }
    }

    /// Submits the create under `action` as the paired device, and returns what refused it: every
    /// create in this host is refused, at the door or after the reservation.
    async fn create(&self, action: ActionId, params: &SessionCreateParams) -> ProtocolError {
        refusal(
            self.device
                .mutate(
                    Method::SessionCreate,
                    action,
                    on_the_host(&self.host),
                    params,
                )
                .await,
        )
    }

    /// Submits the create as [`Self::create`] does, and returns what the host answered with, or
    /// `None` when it ended the connection instead of answering. The whole call, the send
    /// included, is bound by [`PATIENCE`].
    async fn try_create(
        &self,
        action: ActionId,
        params: &SessionCreateParams,
    ) -> Option<Result<ParamsValue, ProtocolError>> {
        tokio::time::timeout(
            PATIENCE,
            self.device.try_mutate(
                Method::SessionCreate,
                action,
                on_the_host(&self.host),
                params,
            ),
        )
        .await
        .expect("the host answered the create or ended the connection in time")
    }

    /// Waits, for no longer than [`PATIENCE`], until the host has ended this device's connection,
    /// and returns how it ended it. The device itself has not closed it: it is the host's own close
    /// that this sees.
    async fn ended_by_the_host(&self) -> ConnectionError {
        tokio::time::timeout(PATIENCE, async {
            loop {
                if let Some(closed) = self.device.close_reason() {
                    return closed;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the host ended the connection in time")
    }

    /// How many sessions the host's registry holds a reservation for.
    fn reservations(&self) -> i64 {
        let registry = rusqlite::Connection::open_with_flags(
            self.host.registry_database(),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .expect("opens the registry to read");
        registry
            .query_row("SELECT COUNT(*) FROM reservations", [], |row| row.get(0))
            .expect("counts the reservations")
    }

    async fn stop(self) {
        self.device.close();
        self.host.stop().await;
    }
}

fn a_new_action() -> ActionId {
    ActionId::new(kr_ipc::new_uuid())
}

/// Has the host's configuration keep paired devices to `rights`, as the owner's ceiling does. The
/// change is bound by [`PATIENCE`]: it waits on the host's barrier, which the case does not own.
async fn keep_devices_to(host: &Host, rights: &[ActionRight]) {
    let change = Change::GrantRights(Some(
        rights
            .iter()
            .map(|right| right.as_str().to_owned())
            .collect(),
    ));
    tokio::time::timeout(PATIENCE, host.controller().apply_configuration(&change))
        .await
        .expect("the host applied the ceiling in time")
        .expect("a ceiling this host accepts");
}

/// The gap: a device that may create sessions and may not type names a program for a session in the
/// stock-shell mode, and is refused, naming the right it lacks. Nothing is reserved for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_may_not_type_cannot_name_the_program_a_stock_session_starts() {
    let world = World::start(WITHOUT_TYPING).await;
    let named = world.params(Some(&world.program), ShellMode::NativeCompat);

    let refused = world.create(a_new_action(), &named).await;

    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(refused.message.contains(THE_MISSING_RIGHT), "{refused:?}");
    assert_eq!(
        world.reservations(),
        0,
        "the refused create reserved a session"
    );

    world.stop().await;
}

/// The same device naming a shell for a managed session is refused the same way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_may_not_type_cannot_name_the_shell_a_managed_session_starts() {
    let world = World::start(WITHOUT_TYPING).await;
    let named = world.params(Some("a-shell-of-the-case"), ShellMode::Managed);

    let refused = world.create(a_new_action(), &named).await;

    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(refused.message.contains(THE_MISSING_RIGHT), "{refused:?}");
    assert_eq!(
        world.reservations(),
        0,
        "the refused create reserved a session"
    );

    world.stop().await;
}

/// The same device naming no shell is served as it always was: the host's own shell is the one its
/// session would start, and the create goes on to the reservation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_may_not_type_creates_a_session_that_names_no_shell() {
    let world = World::start(WITHOUT_TYPING).await;
    let unnamed = world.params(None, ShellMode::NativeCompat);

    let refused = world.create(a_new_action(), &unnamed).await;

    assert_eq!(refused.code, ErrorCode::ResourceUnavailable, "{refused:?}");
    assert_eq!(
        world.reservations(),
        1,
        "the create went on to its reservation"
    );

    world.stop().await;
}

/// A device that may type names a program for a session in the stock-shell mode as it always could:
/// the create goes on to its reservation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_may_type_names_the_program_a_stock_session_starts() {
    let world = World::start(WITH_TYPING).await;
    let named = world.params(Some(&world.program), ShellMode::NativeCompat);

    let refused = world.create(a_new_action(), &named).await;

    assert_eq!(refused.code, ErrorCode::ResourceUnavailable, "{refused:?}");
    assert_eq!(
        world.reservations(),
        1,
        "the create went on to its reservation"
    );

    world.stop().await;
}

/// A device that may type names a shell for a managed session as it always could: the host looks
/// for a qualified package of that name, finds none, and says so, before it reserves anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_may_type_names_the_shell_a_managed_session_starts() {
    let world = World::start(WITH_TYPING).await;
    let named = world.params(Some("a-shell-of-the-case"), ShellMode::Managed);

    let refused = world.create(a_new_action(), &named).await;

    assert_eq!(
        refused.code,
        ErrorCode::ShellIntegrationUnsupported,
        "{refused:?}"
    );
    assert!(!refused.message.contains(THE_MISSING_RIGHT), "{refused:?}");

    world.stop().await;
}

/// The owner's local door names a shell as it always could: no grant stands behind it, and the
/// right to type is a paired device's. The create goes on to its reservation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_local_door_takes_the_shell_a_create_names() {
    let world = World::start(WITHOUT_TYPING).await;
    let named = world.params(Some(&world.program), ShellMode::NativeCompat);
    let mut local = world.host.client().await;

    let refused = refusal(
        local
            .mutate(
                Method::SessionCreate,
                a_new_action(),
                ActionTarget::environment(world.host.environment_id),
                &named,
            )
            .await
            .expect("the call reaches the daemon"),
    );

    assert_eq!(refused.code, ErrorCode::ResourceUnavailable, "{refused:?}");
    assert_eq!(
        world.reservations(),
        1,
        "the create went on to its reservation"
    );

    world.stop().await;
}

/// A create that was refused for naming a shell used nothing: the same action identifier, with no
/// shell, is served as a first request, not refused as the reuse of an identifier.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_create_leaves_its_action_identifier_free() {
    let world = World::start(WITHOUT_TYPING).await;
    let action = a_new_action();

    let first = world
        .create(
            action,
            &world.params(Some(&world.program), ShellMode::NativeCompat),
        )
        .await;
    assert_eq!(first.code, ErrorCode::PermissionDenied, "{first:?}");
    let then = world
        .create(action, &world.params(None, ShellMode::NativeCompat))
        .await;

    assert_eq!(then.code, ErrorCode::ResourceUnavailable, "{then:?}");
    assert_eq!(
        world.reservations(),
        1,
        "the second create reserved its session"
    );

    world.stop().await;
}

/// A device that may type in one named session only holds the right to type, and not in every
/// session. A create names no session, so the right alone would let such a device choose the
/// program of a new one; it is served as a device that may not type is: a create with no shell is
/// taken, and a create that names one is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_may_type_in_one_session_only_cannot_name_the_program_a_new_session_starts() {
    let mut proposed = proposal(WITH_TYPING);
    proposed.session_selector = SessionSelector::These {
        session_ids: [SessionId::new(kr_ipc::new_uuid())].into_iter().collect(),
    };
    let world = World::start_granted(proposed).await;

    let unnamed = world
        .create(a_new_action(), &world.params(None, ShellMode::NativeCompat))
        .await;
    assert_eq!(unnamed.code, ErrorCode::ResourceUnavailable, "{unnamed:?}");
    let named = world
        .create(
            a_new_action(),
            &world.params(Some(&world.program), ShellMode::NativeCompat),
        )
        .await;

    assert_eq!(named.code, ErrorCode::PermissionDenied, "{named:?}");
    assert!(named.message.contains(THE_MISSING_RIGHT), "{named:?}");
    assert_eq!(
        world.reservations(),
        1,
        "the refused create reserved no session of its own"
    );

    world.stop().await;
}

/// A device whose grant holds the right to type and selects no session at all, the third form of the
/// selector, may not choose the program of a new session either: it is served as the device that
/// may type in one session only is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_may_type_in_no_session_cannot_name_the_program_a_new_session_starts() {
    let mut proposed = proposal(WITH_TYPING);
    proposed.session_selector = SessionSelector::None;
    let world = World::start_granted(proposed).await;

    let unnamed = world
        .create(a_new_action(), &world.params(None, ShellMode::NativeCompat))
        .await;
    assert_eq!(unnamed.code, ErrorCode::ResourceUnavailable, "{unnamed:?}");
    let named = world
        .create(
            a_new_action(),
            &world.params(Some(&world.program), ShellMode::NativeCompat),
        )
        .await;

    assert_eq!(named.code, ErrorCode::PermissionDenied, "{named:?}");
    assert!(named.message.contains(THE_MISSING_RIGHT), "{named:?}");
    assert_eq!(
        world.reservations(),
        1,
        "the refused create reserved no session of its own"
    );

    world.stop().await;
}

/// A grant that holds the right to type, under a ceiling that takes it away, holds it no more. The
/// guard reads the rights the host decides the request under, which the configuration narrows, and
/// not the rights the grant itself names.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_whose_ceiling_takes_typing_away_cannot_name_the_program_a_stock_session_starts() {
    let world = World::start_ceilinged(proposal(WITH_TYPING), Some(WITHOUT_TYPING)).await;
    let named = world.params(Some(&world.program), ShellMode::NativeCompat);

    let refused = world.create(a_new_action(), &named).await;

    assert_eq!(refused.code, ErrorCode::PermissionDenied, "{refused:?}");
    assert!(refused.message.contains(THE_MISSING_RIGHT), "{refused:?}");
    assert_eq!(
        world.reservations(),
        0,
        "the refused create reserved a session"
    );

    world.stop().await;
}

/// The ceiling narrows between two requests of one device. A narrowing ends every connection the
/// host admitted before it, so the second request on the connection is not served; the device that
/// connects again is decided under the narrower ceiling, and its create that names a shell is
/// refused. The first request, made while the device could type, went on to its reservation.
///
/// What holds the claim that the old connection is served no create: the host's own close of it,
/// which the case waits for, within a bound, before anything else; the create of the device that
/// connects again, which the guard refuses under the narrower ceiling; and the reservations the
/// registry holds, which are the last assertion, still the first request's only. The line for the
/// second request on the old connection only guards against a SERVED answer: once the host has
/// closed the connection, a request on it can give no answer for any product, so that line carries
/// no part of the claim.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_narrowing_between_two_creates_that_name_a_shell_refuses_the_second() {
    let mut world = World::start(WITH_TYPING).await;
    let named = world.params(Some(&world.program), ShellMode::NativeCompat);
    let first = world.create(a_new_action(), &named).await;
    assert_eq!(first.code, ErrorCode::ResourceUnavailable, "{first:?}");
    keep_devices_to(&world.host, WITHOUT_TYPING).await;

    let closed = world.ended_by_the_host().await;
    assert!(
        matches!(
            closed,
            ConnectionError::ApplicationClosed(ref close) if close.error_code == WITHDRAWN.into()
        ),
        "the host withdrew the connection admitted before the narrowing: {closed:?}"
    );
    // Guards against a served answer only: after the host's close no product answers here.
    let second = world.try_create(a_new_action(), &named).await;
    assert!(
        second.as_ref().is_none_or(|answer| answer
            .as_ref()
            .is_err_and(|refusal| refusal.code != ErrorCode::ResourceUnavailable)),
        "the connection admitted before the narrowing is served no create: {second:?}"
    );
    world.reconnect().await;
    let third = world.create(a_new_action(), &named).await;

    assert_eq!(third.code, ErrorCode::PermissionDenied, "{third:?}");
    assert!(third.message.contains(THE_MISSING_RIGHT), "{third:?}");
    assert_eq!(
        world.reservations(),
        1,
        "only the first create reserved a session"
    );

    world.stop().await;
}

/// A create that does not parse is refused as it always was, for its shape: the guard lets it
/// through before it asks for any right, so it names no missing right. The case runs a device that
/// may not type. The door then claims the route, so this create spends its action identifier, as it
/// did before the guard; the create service refuses the parameters, and reserves and starts
/// nothing. The case shows both: the refusal is for the shape, and the same identifier is no longer
/// free for another request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_that_does_not_parse_is_refused_for_its_shape_and_not_for_its_shell() {
    let world = World::start(WITHOUT_TYPING).await;
    let action = a_new_action();

    let refused = refusal(
        world
            .device
            .mutate(
                Method::SessionCreate,
                action,
                on_the_host(&world.host),
                &serde_json::json!({ "shell": world.program }),
            )
            .await,
    );
    let reused = world
        .create(action, &world.params(None, ShellMode::NativeCompat))
        .await;

    assert_eq!(refused.code, ErrorCode::InvalidArgument, "{refused:?}");
    assert!(!refused.message.contains(THE_MISSING_RIGHT), "{refused:?}");
    assert_eq!(
        reused.code,
        ErrorCode::IdConflict,
        "the identifier the refused create spent is not free: {reused:?}"
    );
    assert_eq!(
        world.reservations(),
        0,
        "the refused create reserved a session"
    );

    world.stop().await;
}
