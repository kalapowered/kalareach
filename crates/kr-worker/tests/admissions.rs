//! The control daemon's plugin admissions at the worker's endpoint.
//!
//! A snapshot of admissions arrives in parts on the daemon's authority connection and is applied
//! whole, inside the authority's own boundary. Its packages are read and checked before that
//! boundary is taken, so a read that stalls holds its own snapshot and nothing a replacement of the
//! authority needs; and a snapshot whose connection was replaced while its packages were read
//! publishes nothing. These tests use the real endpoint, the real handshake and the real
//! signatures, because that is where a replacement either lands or does not.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use kr_ipc::client::{BoundLink, LocalClient};
use kr_ipc::endpoint::Listener;
use kr_ipc::verify::{ControllerIdentity, WorkerIdentity};
use kr_protocol::admission::{
    AdmissionRevocation, AdmittedPackage, FrameId, PluginAdmissions, ReleaseOrigin, ReleaseState,
    RevocationPolicy,
};
use kr_protocol::envelope::ControlFrame;
use kr_protocol::hello::PROTOCOL_VERSION;
use kr_protocol::identity::{DesktopBinding, WorkerProfile};
use kr_protocol::ids::{BuildId, ControllerGeneration, EnvironmentId, SessionEpoch, SessionId};
use kr_protocol::local::LocalClientKind;
use kr_protocol::scalars::{Nullable, U64};
use kr_protocol::session::{Dimensions, DisplayNumber, ShellMode};
use kr_worker::broker::connectors::{ConnectorSource, fixture};
use kr_worker::runtime::SessionRuntime;
use kr_worker::service::{ServiceBinding, WorkerService};
use kr_worker::session::{Session, SessionConfig};

#[path = "common/shutdown.rs"]
mod shutdown;

/// The time each part of an exchange has in these tests.
const PER_PART: Duration = Duration::from_secs(5);

/// How long a replacement of the authority may take while a snapshot's reads are stalled: far
/// longer than it needs, and far shorter than the stall.
const REPLACEMENT: Duration = Duration::from_secs(5);

struct Host {
    service: Arc<WorkerService>,
    endpoint: kr_ipc::paths::Endpoint,
    controller: Arc<ControllerIdentity>,
    boot: kr_protocol::identity::BootIdentity,
    environment_id: EnvironmentId,
    _shutdown: shutdown::Shutdown,
    // Declared last: the directory is removed after every field above has let go of its files.
    _temp: kr_ipc::testing::TempHost,
}

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

/// A worker spawned by the daemon generation 1, serving its endpoint in this process.
async fn host() -> Host {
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
        ControllerIdentity::initialise(store.store.as_ref(), environment_id)
            .expect("a controller identity"),
    );
    let config = SessionConfig {
        session_id,
        session_epoch: SessionEpoch::V1,
        environment_id,
        display_number: DisplayNumber::new(1),
        shell: kr_worker::testing::posix_script("sleep 30"),
        shell_mode: ShellMode::NativeCompat,
        worker_profile: WorkerProfile::HeadlessUser,
        desktop: DesktopBinding::none(),
        dimensions: Dimensions::new(80, 24),
        journal_path: Some(environment.journal_database(session_id)),
        spool_directory: Some(environment.session_spool(session_id)),
        worker_endpoint: None,
        send_queue_bytes: 1024 * 1024,
        resident_bytes: 64 * 1024,
        time: kr_worker::action::time::TimeSources::system(),
        launch_profile: kr_protocol::session::LaunchProfile::default(),
    };
    let mut session = Session::open(config).expect("opens the session");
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
    let shutdown = shutdown::Shutdown::new(&temp, service.runtime(), Some(serving));
    Host {
        _shutdown: shutdown,
        _temp: temp,
        service,
        endpoint,
        controller,
        boot,
        environment_id,
    }
}

/// Connects as the daemon of `generation`, on the authority connection, and proves it.
async fn daemon(host: &Host, generation: u64) -> BoundLink {
    let client = BoundLink::connect(&host.endpoint, build())
        .await
        .expect("connects");
    prove_generation(host, generation, client).await
}

async fn prove_generation(host: &Host, generation: u64, mut client: BoundLink) -> BoundLink {
    let identity = Arc::clone(&host.controller);
    let boot = host.boot.clone();
    client
        .present_generation(move |nonce| {
            identity
                .generation_token(ControllerGeneration::new(generation), &boot, nonce)
                .map_err(kr_ipc::IpcError::from)
        })
        .await
        .expect("the worker accepts the generation");
    client
}

fn frame(generation: u64, revision: u64, round: u64) -> FrameId {
    FrameId {
        generation: ControllerGeneration::new(generation),
        revision: U64::new(revision),
        round: U64::new(round),
    }
}

/// What an installation hands over for one package the fixture wrote.
fn admitted(source: &ConnectorSource) -> AdmittedPackage {
    AdmittedPackage {
        plugin_id: kr_protocol::ids::PluginId::new("kalareach/claude-code").expect("an identifier"),
        publisher_id: kr_protocol::ids::PublisherId::new("kalareach").expect("an identifier"),
        version: "1.0.0".to_owned(),
        package_digest: source.package_digest,
        origin: ReleaseOrigin {
            repository_id: "official".to_owned(),
            enrolment_key: "0123456789abcdef0123456789abcdef".to_owned(),
        },
        repository_generation: kr_protocol::ids::RepositoryGeneration::new(1),
        package_dir: source.package_dir.display().to_string(),
        grants: source
            .granted
            .iter()
            .map(|capability| capability.as_str().to_owned())
            .collect(),
        bridge: Nullable::null(),
        builds: Vec::new(),
        component: Nullable::null(),
    }
}

/// One snapshot at `frame`, in `parts` parts, with every package in the first.
fn snapshot(
    host: &Host,
    frame: FrameId,
    parts: u32,
    packages: Vec<AdmittedPackage>,
) -> Vec<PluginAdmissions> {
    let mut packages = Some(packages);
    (1..=parts)
        .map(|part| PluginAdmissions {
            environment_id: host.environment_id,
            frame,
            part,
            parts,
            policy: RevocationPolicy::WarnOnly,
            packages: packages.take().unwrap_or_default(),
            releases: Vec::new(),
        })
        .collect()
}

/// A package with a connector table, written on the internal disk.
fn package(root: &Path) -> ConnectorSource {
    fixture::claude_code_package(root, Path::new("/opt/kalareach/bin/kr-hook"))
        .expect("the package is written")
}

/// A snapshot whose package read stalls holds nothing a replacement of the authority needs: the
/// replacement completes while the read is stalled, the stalled snapshot then publishes nothing and
/// is refused, and the replacement's own snapshot applies.
///
/// The runtime has one thread, so a read that held it would hold everything the replacement needs
/// too: the listener, its connection and the timers. The bound on the replacement is therefore
/// kept by a thread of its own, which lets the reads go on once it has passed and says whether it
/// had to.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_stalled_package_read_holds_no_replacement_and_its_snapshot_publishes_nothing() {
    let host = host().await;
    let root = tempfile::tempdir().expect("a directory");
    let source = package(root.path());
    let admissions = Arc::clone(host.service.plugin_admissions());
    let (arrived, release) = admissions.pause_reads();

    let mut first = daemon(&host, 1).await;
    let stalled = snapshot(&host, frame(1, 1, 1), 1, vec![admitted(&source)]);
    let exchange = tokio::spawn(async move {
        first
            .exchange_admissions(stalled, Duration::from_secs(60))
            .await
    });
    tokio::task::spawn_blocking(move || arrived.recv())
        .await
        .expect("the wait ends")
        .expect("the snapshot's reads began");

    // A newer daemon takes the authority while the read is stalled, without waiting for it.
    let (replaced, watched) = std::sync::mpsc::channel::<()>();
    let watchdog = std::thread::spawn(move || {
        let late = watched.recv_timeout(REPLACEMENT).is_err();
        release.send(()).expect("the reads go on");
        late
    });
    let mut replacement = daemon(&host, 2).await;
    let _ = replaced.send(());
    assert!(
        !watchdog.join().expect("the watchdog ends"),
        "a stalled package read holds nothing the replacement needs"
    );
    let refused = exchange.await.expect("the exchange ends");
    assert!(
        refused.is_err(),
        "a snapshot whose connection was replaced is refused: {refused:?}"
    );
    assert_eq!(admissions.frame(), None, "nothing was published");
    assert!(
        host.service
            .connector_sources()
            .for_command(fixture::COMMAND)
            .is_none(),
        "no connector reached the command backends"
    );

    let report = replacement
        .exchange_admissions(
            snapshot(&host, frame(2, 1, 1), 1, vec![admitted(&source)]),
            PER_PART,
        )
        .await
        .expect("the authority's snapshot is applied");
    assert_eq!(report[0].frame, frame(2, 1, 1));
    assert_eq!(admissions.frame(), Some(frame(2, 1, 1)));
    assert!(
        host.service
            .connector_sources()
            .for_command(fixture::COMMAND)
            .is_some()
    );
}

/// A snapshot is applied only once every part has come: one whose connection ends part way applies
/// nothing, and the same snapshot sent whole on the next connection applies and is answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_snapshot_applies_only_whole_and_never_from_a_connection_that_ended_part_way() {
    let host = host().await;
    let root = tempfile::tempdir().expect("a directory");
    let source = package(root.path());
    let admissions = Arc::clone(host.service.plugin_admissions());
    let whole = snapshot(&host, frame(1, 1, 1), 2, vec![admitted(&source)]);

    let partial = daemon(&host, 1).await;
    let (reader, mut writer, _) = partial.into_halves();
    writer
        .write(&ControlFrame::PluginAdmissions(Box::new(whole[0].clone())))
        .await
        .expect("the first part is written");
    // Given the part time to arrive, and then the connection ends before the second part.
    tokio::time::sleep(Duration::from_millis(200)).await;
    drop((reader, writer));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(admissions.frame(), None, "a part applies nothing");

    let mut next = daemon(&host, 1).await;
    let report = next
        .exchange_admissions(whole, PER_PART)
        .await
        .expect("the whole snapshot is applied");
    assert_eq!(report[0].frame, frame(1, 1, 1));
    assert_eq!(admissions.frame(), Some(frame(1, 1, 1)));
}

/// Only the daemon's authority connection hands this worker admissions: a local client's snapshot
/// is refused by name and applies nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_the_authority_connection_hands_the_worker_admissions() {
    let host = host().await;
    let mut local = LocalClient::connect(&host.endpoint, LocalClientKind::Cli, build())
        .await
        .expect("connects");
    let refused = local
        .exchange_admissions(snapshot(&host, frame(1, 1, 1), 1, Vec::new()), PER_PART)
        .await
        .expect_err("a local client hands over no admissions");
    assert!(
        refused.to_string().contains("authority connection"),
        "{refused}"
    );
    assert_eq!(host.service.plugin_admissions().frame(), None);
}

/// Even a worker that states the capability must receive the old shape on a retained link.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retained_link_cannot_negotiate_an_unknown_revocation() {
    use kr_controller::catalogue::admissions::{Recipient, Snapshot};
    use kr_protocol::retained::{Level, RETAINED};
    use kr_worker::broker::catalogue::testing;

    let host = host().await;
    let client = BoundLink::connect_at(&host.endpoint, build(), Level::retained(&RETAINED[0]))
        .await
        .expect("connect at the retained level");
    let mut link = prove_generation(&host, 1, client).await;
    assert!(
        link.acknowledgement()
            .capabilities
            .iter()
            .any(|id| id.as_str() == kr_protocol::local::UNKNOWN_REVOCATION)
    );
    let recipient = Recipient::for_link(&link);
    assert_eq!(recipient, Recipient::Legacy);

    let root = tempfile::tempdir().expect("store");
    let held = testing::admitted(&package(root.path()));
    let mut partial = Snapshot::nothing(7);
    partial.releases.push(testing::release_of(&held));
    partial
        .withheld
        .insert((held.plugin_id, held.package_digest, held.origin));
    let next = frame(1, 7, 1);
    let parts = partial
        .parts(host.environment_id, next, recipient)
        .expect("parts");
    let reply = link
        .exchange_admissions(parts, PER_PART)
        .await
        .expect("retained exchange");
    assert_eq!(reply[0].frame, next);
    let releases = host.service.plugin_admissions().releases();
    assert_eq!(releases.len(), 1);
    let mut expected = partial.releases[0].clone();
    expected.ends_at_next_boundary = true;
    assert_eq!(releases, [expected]);
}

/// Only a worker that states support on this connection can receive an unknown revocation.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_current_hello_decides_which_release_states_the_worker_can_read() {
    use kr_controller::catalogue::admissions::{Recipient, Snapshot};
    use kr_protocol::retained::{Level, RETAINED};
    use kr_worker::broker::catalogue::testing;
    let host = host().await;
    let root = tempfile::tempdir().expect("store");
    let held = testing::admitted(&package(root.path()));
    let other = fixture::package(
        root.path(),
        Path::new(fixture::FORWARDER),
        &fixture::Shape::gemini_cli(&[]),
    )
    .expect("the other package");
    let healthy = testing::admitted(&other);
    let mut partial = Snapshot::nothing(7);
    partial.packages.push(healthy.clone());
    let known = testing::release_of(&healthy);
    let cap = testing::release_of(&held);
    assert!(!cap.grant_cap.is_empty());
    partial.releases = vec![cap.clone(), known.clone()];
    partial.withheld.insert((
        held.plugin_id.clone(),
        held.package_digest,
        held.origin.clone(),
    ));
    let launch = partial
        .parts(host.environment_id, frame(1, 7, 1), Recipient::Launch)
        .expect("launch");
    assert_eq!(launch[0].packages, partial.packages);
    assert_eq!(launch[0].releases.as_slice(), std::slice::from_ref(&known));

    let mut link = daemon(&host, 1).await;
    let recipient = Recipient::for_link(&link);
    assert_eq!(recipient, Recipient::Explicit, "the worker states support");
    let parts = partial
        .parts(host.environment_id, frame(1, 7, 2), recipient)
        .expect("parts");
    assert_eq!(parts[0].packages, partial.packages);
    assert_eq!(parts[0].releases[1], known);
    assert!(parts[0].releases[0].revocation_unknown);
    assert_eq!(parts[0].releases[0].grant_cap, cap.grant_cap);
    assert!(!parts[0].releases[0].ends_at_next_boundary);
    let retained = Level::retained(&RETAINED[0]);
    let current = ControlFrame::PluginAdmissions(Box::new(parts[0].clone()));
    assert!(
        retained
            .encode(&current, &kr_cbor::Limits::DEFAULT)
            .is_err()
    );
    let reply = link
        .exchange_admissions(parts, PER_PART)
        .await
        .expect("accepted");
    assert_eq!(reply[0].frame, frame(1, 7, 2));
    assert!(host.service.plugin_admissions().releases()[0].revocation_unknown);
    drop(link);

    host.service
        .withhold_capability(kr_protocol::local::UNKNOWN_REVOCATION);
    let mut older = daemon(&host, 2).await;
    assert!(older.level().is_this());
    let recipient = Recipient::for_link(&older);
    assert_eq!(
        recipient,
        Recipient::Legacy,
        "the new hello states no support"
    );
    for (round, policy) in [
        (1, RevocationPolicy::WarnOnly),
        (2, RevocationPolicy::DisableAtNextAdmission),
        (3, RevocationPolicy::DisableAtOnce),
    ] {
        partial.policy = policy;
        let next = frame(2, 7, round);
        let parts = partial
            .parts(host.environment_id, next, recipient)
            .expect("parts");
        let mut ending = cap.clone();
        ending.ends_at_next_boundary = true;
        assert_eq!(parts.len(), 1);
        assert!(parts[0].packages.is_empty(), "no replacement candidates");
        assert_eq!(parts[0].releases, [ending, known.clone()]);
        check_retained_frame(&parts[0]);
        let reply = older
            .exchange_admissions(parts, PER_PART)
            .await
            .expect("accepted");
        assert_eq!(reply[0].frame, next);
    }
    partial.withheld.clear();
    let repaired = partial
        .parts(host.environment_id, frame(2, 7, 4), recipient)
        .expect("repair");
    assert_eq!(repaired[0].packages, partial.packages);
    assert_eq!(repaired[0].releases, partial.releases);
}

fn check_retained_frame(part: &PluginAdmissions) {
    use kr_protocol::retained::{Level, RETAINED};

    let legacy = ControlFrame::PluginAdmissions(Box::new(part.clone()));
    let limits = kr_cbor::Limits::DEFAULT;
    let bytes = Level::this().encode(&legacy, &limits).expect("frame");
    for level in &RETAINED {
        let retained = Level::retained(level);
        assert_eq!(retained.encode(&legacy, &limits).expect("old frame"), bytes);
        assert_eq!(
            retained.decode(&bytes, &limits).expect("old reader"),
            legacy
        );
    }
}

/// A move can leave several live bindings of the same package under different grants.
#[test]
fn a_legacy_end_preserves_each_recorded_cap_and_known_revocation() {
    use kr_controller::catalogue::admissions::{Recipient, Snapshot};
    use kr_worker::broker::catalogue::testing;

    let root = tempfile::tempdir().expect("store");
    let candidate = testing::admitted(&package(root.path()));
    let record = |key: u8, grants: &[&str], ended| {
        let mut state = testing::release_of(&candidate);
        state.origin.enrolment_key = format!("{key:032x}");
        state.grant_cap = grants.iter().map(|grant| (*grant).to_owned()).collect();
        state.ends_at_next_boundary = ended;
        state
    };
    let installed = record(
        1,
        &["approval.decode", "approval.respond", "upstream.action"],
        false,
    );
    let withdrawn = record(2, &["approval.decode"], false);
    let excluded = record(3, &[], true);
    let missing = record(4, &[], false);
    let mut revoked = record(5, &["upstream.action"], false);
    revoked.revocation = Nullable::some(AdmissionRevocation {
        reason: "compromised".into(),
        revoked_at: kr_protocol::scalars::TimestampMs::new(5),
        statement: "Do not run this release.".into(),
    });
    let mut partial = Snapshot::nothing(7);
    partial.releases = vec![installed, withdrawn, excluded, missing];
    partial.withheld = partial.covered();
    let mut endings = partial.releases.clone();
    for state in &mut endings {
        state.ends_at_next_boundary = true;
    }
    let known = vec![revoked, testing::release_of(&candidate)];
    endings.extend(known.clone());
    partial.releases.extend(known.clone());
    partial.packages.push(candidate);

    let environment = EnvironmentId::new(kr_protocol::scalars::Uuid::NIL);
    let next = frame(1, 7, 1);
    for policy in [
        RevocationPolicy::WarnOnly,
        RevocationPolicy::DisableAtNextAdmission,
        RevocationPolicy::DisableAtOnce,
    ] {
        partial.policy = policy;
        let parts = partial
            .parts(environment, next, Recipient::Legacy)
            .expect("legacy");
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].policy, policy);
        assert!(parts[0].packages.is_empty());
        assert_eq!(parts[0].releases, endings);
        check_retained_frame(&parts[0]);

        let launch = partial
            .parts(environment, next, Recipient::Launch)
            .expect("launch");
        assert_eq!(launch.len(), 1);
        assert_eq!(launch[0].releases, known);
        assert_eq!(launch[0].packages, partial.packages);
        let explicit = partial
            .parts(environment, next, Recipient::Explicit)
            .expect("current");
        let mut expected = partial.releases.clone();
        for state in &mut expected[..partial.withheld.len()] {
            state.revocation_unknown = true;
        }
        assert_eq!(explicit.len(), 1);
        assert_eq!(explicit[0].releases, expected);
        assert_eq!(explicit[0].packages, partial.packages);

        let mut whole = partial.clone();
        whole.withheld.clear();
        let repaired = whole
            .parts(environment, next, Recipient::Legacy)
            .expect("whole");
        assert_eq!(repaired.len(), 1);
        assert_eq!(repaired[0].releases, whole.releases);
        assert_eq!(repaired[0].packages, whole.packages);
        check_retained_frame(&repaired[0]);
    }
}

/// Start with a known release so a rejected snapshot must report the previous frame.
async fn known_release(host: &Host) -> (BoundLink, FrameId, ReleaseState) {
    use kr_worker::broker::catalogue::testing;

    let root = tempfile::tempdir().expect("store");
    let release = testing::release_of(&testing::admitted(&package(root.path())));
    let mut link = daemon(host, 1).await;
    let held = frame(1, 5, 1);
    let mut first = snapshot(host, held, 1, Vec::new());
    first[0].releases.push(release.clone());
    let reply = link
        .exchange_admissions(first, PER_PART)
        .await
        .expect("applied");
    assert_eq!(reply[0].frame, held);
    (link, held, release)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unknown_revocation_cannot_also_carry_a_revocation() {
    let host = host().await;
    let (mut link, held, known) = known_release(&host).await;
    let offered = frame(1, 6, 2);
    let mut parts = snapshot(&host, offered, 2, Vec::new());
    let mut revoked = known.clone();
    revoked.revocation = Nullable::some(AdmissionRevocation {
        reason: "compromised".into(),
        revoked_at: kr_protocol::scalars::TimestampMs::new(5),
        statement: "Do not run this release.".into(),
    });
    parts[1].releases.push(revoked.clone());
    parts[1].releases[0].revocation_unknown = true;
    let reply = link
        .exchange_admissions(parts.clone(), PER_PART)
        .await
        .expect("report");
    assert_eq!(reply[0].frame, held);
    let admissions = host.service.plugin_admissions();
    assert_eq!(admissions.releases(), [known]);

    parts[1].releases[0].revocation_unknown = false;
    let reply = link
        .exchange_admissions(parts, PER_PART)
        .await
        .expect("corrected frame");
    assert_eq!(reply[0].frame, offered);
    assert_eq!(admissions.releases(), [revoked]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_partial_snapshot_cannot_repeat_a_release_key_across_parts() {
    let host = host().await;
    let (mut link, held, known) = known_release(&host).await;
    let offered = frame(1, 6, 2);
    let mut parts = snapshot(&host, offered, 2, Vec::new());
    parts[0].releases.push(known.clone());
    let mut unknown = known.clone();
    unknown.revocation_unknown = true;
    unknown.grant_cap.clear();
    parts[1].releases.push(unknown);
    let reply = link
        .exchange_admissions(parts.clone(), PER_PART)
        .await
        .expect("report");
    assert_eq!(reply[0].frame, held);
    let admissions = host.service.plugin_admissions();
    assert_eq!(
        admissions.releases().as_slice(),
        std::slice::from_ref(&known)
    );

    // Another enrolment of the same package has its own key.
    let mut other = parts[1].releases[0].clone();
    other.origin.enrolment_key = "fedcba9876543210fedcba9876543210".into();
    parts[1].releases[0] = other.clone();
    let reply = link
        .exchange_admissions(parts, PER_PART)
        .await
        .expect("distinct keys");
    assert_eq!(reply[0].frame, offered);
    assert_eq!(admissions.releases(), [known, other]);
}

#[test]
fn a_repeated_known_key_stops_the_first_snapshot_before_package_reads() {
    use kr_worker::broker::catalogue::{Admissions, Applied, testing};
    use kr_worker::broker::connectors::ConnectorSources;

    let root = tempfile::tempdir().expect("store");
    let source =
        fixture::claude_code_package(root.path(), &root.path().join("kr-hook")).expect("package");
    let candidate = testing::admitted(&source);
    let known = testing::release_of(&candidate);
    let mut part = PluginAdmissions {
        environment_id: EnvironmentId::new(kr_ipc::new_uuid()),
        frame: frame(1, 1, 1),
        part: 1,
        parts: 1,
        policy: RevocationPolicy::DisableAtOnce,
        packages: vec![candidate],
        releases: vec![known.clone(), known],
    };
    let admissions = Admissions::new();
    let sources = ConnectorSources::new();
    let (reads, release) = admissions.pause_reads();
    drop(release);
    assert_eq!(
        admissions.apply(std::slice::from_ref(&part), &sources),
        Applied::Older,
        "a repeated known key must reject the first snapshot"
    );
    assert!(reads.try_recv().is_err());
    assert_eq!(admissions.frame(), None);
    assert!(admissions.releases().is_empty());
    assert!(sources.is_empty());

    part.releases.pop();
    assert_eq!(admissions.apply(&[part], &sources), Applied::Newer);
    reads
        .try_recv()
        .expect("only the valid snapshot reads the package");
    assert!(sources.for_command(fixture::COMMAND).is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn conflicting_known_releases_cannot_replace_the_held_snapshot() {
    use kr_worker::broker::catalogue::testing;

    let host = host().await;
    let (mut link, held, previous) = known_release(&host).await;
    let root = tempfile::tempdir().expect("store");
    let source =
        fixture::claude_code_package(root.path(), &root.path().join("kr-hook")).expect("package");
    let candidate = testing::admitted(&source);
    let granted = testing::release_of(&candidate);
    assert!(!granted.grant_cap.is_empty());
    let mut revoked = granted.clone();
    revoked.grant_cap.clear();
    revoked.revocation = Nullable::some(AdmissionRevocation {
        reason: "compromised".into(),
        revoked_at: kr_protocol::scalars::TimestampMs::new(5),
        statement: "Do not run this release.".into(),
    });
    let offered = frame(1, 6, 2);
    let mut parts = snapshot(&host, offered, 3, vec![candidate.clone()]);
    for part in &mut parts {
        part.policy = RevocationPolicy::DisableAtOnce;
    }
    let admissions = host.service.plugin_admissions();
    let sources = host.service.connector_sources();
    for (first, last) in [(&revoked, &granted), (&granted, &revoked)] {
        parts[0].releases = vec![first.clone()];
        parts[2].releases = vec![last.clone()];
        let reply = link
            .exchange_admissions(parts.clone(), PER_PART)
            .await
            .expect("report");
        assert_eq!(
            reply[0].frame, held,
            "conflicting known states must leave the held frame intact"
        );
        assert_eq!(admissions.frame(), Some(held));
        assert_eq!(admissions.policy(), Some(RevocationPolicy::WarnOnly));
        assert_eq!(admissions.releases(), std::slice::from_ref(&previous));
        assert!(admissions.admitted(candidate.package_digest).is_none());
        assert!(sources.is_empty());
        assert!(!host.service.broker().admits_any());
    }

    // The same hash from a different enrolment can have its own revocation.
    revoked.origin.enrolment_key = "fedcba9876543210fedcba9876543210".into();
    parts[2].releases = vec![revoked.clone()];
    let reply = link
        .exchange_admissions(parts, PER_PART)
        .await
        .expect("distinct origins");
    assert_eq!(reply[0].frame, offered);
    assert_eq!(admissions.releases(), [granted, revoked]);
    assert!(admissions.admitted(candidate.package_digest).is_some());
    assert!(sources.for_command(fixture::COMMAND).is_some());
    assert!(host.service.broker().admits_any());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_conflicting_or_stale_snapshot_cannot_replace_an_unknown_revocation() {
    use kr_worker::broker::catalogue::testing;
    let host = host().await;
    let root = tempfile::tempdir().expect("store");
    let package = testing::admitted(&package(root.path()));
    let mut unknown = testing::release_of(&package);
    unknown.revocation_unknown = true;
    let mut link = daemon(&host, 1).await;
    let held = frame(1, 5, 1);
    let mut first = snapshot(&host, held, 2, Vec::new());
    first[1].releases.push(unknown.clone());
    let reply = link
        .exchange_admissions(first, PER_PART)
        .await
        .expect("applied");
    assert_eq!(reply[0].frame, held);
    let admissions = host.service.plugin_admissions();
    for offered in [frame(1, 4, 2), frame(1, 5, 2)] {
        let mut parts = snapshot(&host, offered, 2, vec![package.clone()]);
        let state = if offered < held {
            testing::release_of(&package)
        } else {
            unknown.clone()
        };
        parts[1].releases.push(state);
        let reply = link
            .exchange_admissions(parts, PER_PART)
            .await
            .expect("report");
        assert_eq!(reply[0].frame, held);
        assert_eq!(
            admissions.releases().as_slice(),
            std::slice::from_ref(&unknown)
        );
        assert!(admissions.admitted(package.package_digest).is_none());
    }
    let mut mixed = snapshot(&host, frame(1, 6, 1), 2, Vec::new());
    mixed[0].policy = RevocationPolicy::DisableAtOnce;
    mixed[1].releases.push(testing::release_of(&package));
    assert!(link.exchange_admissions(mixed, PER_PART).await.is_err());
    assert_eq!(admissions.frame(), Some(held));
    assert_eq!(admissions.releases(), [unknown]);
}
