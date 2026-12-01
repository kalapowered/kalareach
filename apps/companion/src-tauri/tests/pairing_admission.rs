//! This computer asks the managed service to admit it through a relay as it dials a host, and holds
//! that ask behind the signed release matrix.
//!
//! The device is this crate's own [`Device`], made from the parts a test gives, with the managed
//! service the stand-in the other suites use, held to the Worker's source. What is under test is
//! the construction the application's own parts make: the link carries the admission service, the
//! device's authorisation key signs the request, the service it is addressed to is the one whose
//! relays the device names to it, and a release matrix that lists no tier for this build closes the
//! gate in front of that request. The relay admission itself, the cache around it and the reader of
//! the matrix are `kr-client`'s own suites.
//!
//! The matrix is served over a loopback socket where a case holds a read, and in process where a
//! case needs the read to end without the runtime running anything else. No case sleeps, and none
//! waits for a condition by looking at it again: a wait is on an event, bounded by a limit whose
//! expiry fails the case. The one other bound is a dial's: a case does not wait for a dial to end,
//! so the dial's own short bound passes.
#![cfg(desktop)]

#[path = "../../../../crates/kr-controller/tests/net_support/mod.rs"]
mod net_support;
mod support;

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use companion_tauri::device::{AfterTheLook, Device, ManagedService, RELEASE_MATRIX_DIRECTORY};
use kr_client::pairing::BoxFuture;
use kr_client::pairing::candidate::{AttemptState, CandidateRoom};
use kr_client::pairing::failure::{FailureKind, PairingFailure};
use kr_client::pairing::link::HostLink;
use kr_client::pairing::room::{RoomError, RoomSocket};
use kr_client::services::matrix::reader::PERIOD;
use kr_client::services::matrix::{self, Pins, Saved, record};
use kr_client::services::{
    Alternative, HttpDeadlines, HttpService, ServiceHttp, managed_response_limits,
};
use kr_crypto::keys::AuthorisationKeyPair;
use kr_crypto::store::{MemoryStore, SecretStore};
use kr_protocol::hello::{PACKAGE_VERSION, PackageVersion};
use kr_protocol::pairing::{Locator, NetworkConfig, NetworkHint, QrPayload, RendezvousOrigin};
use kr_protocol::scalars::{EndpointKey, Nullable, TimestampMs};
use kr_protocol::service::{GatewayOrigin, ServiceRequestSigner};
use kr_service_stand_in::{Moment, Served, ServiceWeb, serve, signed_release_matrix};
use serde_json::{Value, json};
use tokio::sync::watch;

/// A room that serves nothing: nothing here pairs.
struct NoRoom;

impl CandidateRoom for NoRoom {
    fn open<'a>(
        &'a self,
        origin: &'a RendezvousOrigin,
        _locator: &'a Locator,
    ) -> BoxFuture<'a, Result<RoomSocket, RoomError>> {
        Box::pin(async move {
            Err(RoomError::Unreachable {
                origin: origin.as_str().to_owned(),
                reason: "a test room that serves nothing".to_owned(),
            })
        })
    }
}

fn network(relay: &str) -> NetworkConfig {
    NetworkConfig {
        relay_urls: vec![NetworkHint::new(relay).expect("a hint")],
        pkarr_publisher_url: Nullable::null(),
        pkarr_resolver_url: Nullable::null(),
        dns_origin: Nullable::null(),
        direct_addresses: Vec::new(),
    }
}

/// KR-REQ-10.39: the device the application builds from its parts asks the managed service for an
/// admission, signed by its own key, for the relay of the service it is about to dial, and names no
/// relay of any other service to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn this_computer_asks_the_managed_service_to_admit_it_as_it_dials_a_host() {
    // The service answers from a loopback origin, so the relay it carries is one on this machine and
    // the dial that follows the request ends at once with nothing to reach.
    let service = Arc::new(ServiceWeb::at("http://127.0.0.1:9"));
    let origin = GatewayOrigin::new(service.origin()).expect("an origin");
    let reaching: Arc<Mutex<Option<Arc<dyn HostLink>>>> = Arc::new(Mutex::new(None));
    let kept = Arc::clone(&reaching);
    let mut parts = support::parts(
        Arc::new(MemoryStore::new()) as Arc<dyn SecretStore>,
        Arc::new(NoRoom),
    );
    parts.managed = Some(ManagedService {
        origin,
        http: Arc::clone(&service) as _,
        // No matrix is read here, so no gate stands: the release matrix is the cases below.
        pins: None,
        after_the_look: None,
    });
    parts.link = Some(Box::new(move |own, _pool| {
        *kept.lock().expect("the link") = Some(Arc::clone(&own));
        own
    }));
    let data = tempfile::tempdir().expect("a directory");
    let device = Device::with(data.path(), parts, || {}).expect("the device opens");
    let link = reaching
        .lock()
        .expect("the link")
        .clone()
        .expect("the device was given its link");
    let host = EndpointKey::from_bytes([0x11; 32]);

    // A relay of another service: nothing is asked.
    let _ = tokio::time::timeout(
        Duration::from_secs(4),
        link.dial(&network("https://relay.other.invalid/"), &host),
    )
    .await;
    assert!(
        service.relay_admission_requests().is_empty(),
        "a relay that is not the service's was named to it"
    );

    // A relay of the service: it is asked, with this device's own key. The stand-in lists a request
    // for an admission only when it accepted the credential.
    let _ = tokio::time::timeout(
        Duration::from_secs(4),
        link.dial(&network("http://127.0.0.1:9/"), &host),
    )
    .await;
    let asked = service.relay_admission_requests();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0].host, host);
    assert_eq!(
        asked[0].candidate,
        *device.identity().keys.transport.public()
    );
    assert_eq!(
        asked[0].relay_url.trim_end_matches('/'),
        "http://127.0.0.1:9"
    );

    // The request was signed as an installation by this device's own authorisation key: the stand-in
    // keeps the kind and the key each request arrived signed with, and the one that was accepted is
    // the only one.
    let signed = service
        .arrived()
        .into_iter()
        .filter(|arrived| arrived.path == "/api/relay/admission")
        .map(|arrived| arrived.signed_by)
        .collect::<Vec<_>>();
    assert_eq!(
        signed,
        vec![Some((
            ServiceRequestSigner::Installation,
            *device.identity().keys.authorisation.public()
        ))]
    );
}

/* -------------------------------------------------------------------------- */
/* The release matrix                                                          */
/* -------------------------------------------------------------------------- */

/// A relay of the service: the cache compares hosts only, so the invitation can name a closed
/// loopback port while the stand-in serves on another.
const RELAY: &str = "http://127.0.0.1:9/";

/// The path of a request for an admission.
const ADMISSION: &str = "/api/relay/admission";

/// The words the page shows for the third path the matrix names.
const DISCOVERY_WORDS: &str = "A discovery server that the host's owner runs.";

/// How long a case lets an attempt or a request take before it fails.
const LIMIT: Duration = Duration::from_secs(30);

/// A matrix whose two tiers both list the clients from 0.1.0 up to `highest`.
fn listing(revision: &str, highest: &str) -> Value {
    let tier = |id: &str, compatible: bool| {
        json!({
            "id": id,
            "compatible": compatible,
            "note": "",
            "client": { "minimum": "0.1.0", "maximum": highest },
            "relay": { "minimum": "1.2.0", "maximum": "1.2.99" },
            "discovery": { "minimum": "1.2.0", "maximum": "1.2.99" },
        })
    };
    json!({
        "schemaVersion": 1,
        "revision": revision,
        "issuedAt": "2026-10-27",
        "installedClientWindowDays": 90,
        "alternatives": ["direct", "self-hosted-relay", "self-hosted-discovery"],
        "tiers": [tier("compatible", true), tier("current", false)],
    })
}

/// A matrix that lists this build.
fn supporting(revision: &str) -> Value {
    listing(
        revision,
        &format!("{}.{}.99", PACKAGE_VERSION.major, PACKAGE_VERSION.minor),
    )
}

/// A matrix that lists every minor version below this build's and no tier for this one.
fn skewing(revision: &str) -> Value {
    const { assert!(PACKAGE_VERSION.minor > 1, "a build with a version below it") };
    listing(
        revision,
        &format!("{}.{}.99", PACKAGE_VERSION.major, PACKAGE_VERSION.minor - 1),
    )
}

/// The package version of another build.
fn another_build() -> String {
    PackageVersion::new(
        PACKAGE_VERSION.major,
        PACKAGE_VERSION.minor,
        PACKAGE_VERSION.patch + 1,
    )
    .to_string()
}

fn now_ms() -> u64 {
    kr_ipc::now_ms().get()
}

/// A copy the device keeps in its folder, as an earlier run left it.
struct Kept {
    matrix: Value,
    read_by: String,
    fetched_at_ms: u64,
    /// Whether the document is signed by a key that the device does not pin.
    by_a_stranger: bool,
}

impl Kept {
    /// A copy this build read just now.
    fn by_this_build(matrix: Value) -> Self {
        Self {
            matrix,
            read_by: PACKAGE_VERSION.to_string(),
            fetched_at_ms: now_ms(),
            by_a_stranger: false,
        }
    }

    fn read_by(mut self, build: String) -> Self {
        self.read_by = build;
        self
    }

    fn fetched_at(mut self, fetched_at_ms: u64) -> Self {
        self.fetched_at_ms = fetched_at_ms;
        self
    }

    fn signed_by_a_stranger(mut self) -> Self {
        self.by_a_stranger = true;
        self
    }
}

/// How a rig is made.
struct Setup {
    /// Whether the service answers over a loopback socket (a read can be held) or in process.
    served: bool,
    /// Whether the folder of the copy exists when the device opens.
    folder: bool,
    kept: Option<Kept>,
    published: Option<Value>,
    after_the_look: Option<AfterTheLook>,
}

impl Setup {
    fn served() -> Self {
        Self {
            served: true,
            folder: true,
            kept: None,
            published: None,
            after_the_look: None,
        }
    }

    fn in_process() -> Self {
        Self {
            served: false,
            ..Self::served()
        }
    }

    fn keeping(mut self, kept: Kept) -> Self {
        self.kept = Some(kept);
        self
    }

    fn publishing(mut self, matrix: Value) -> Self {
        self.published = Some(matrix);
        self
    }

    fn without_the_folder(mut self) -> Self {
        self.folder = false;
        self
    }

    fn after_the_look(mut self, hook: AfterTheLook) -> Self {
        self.after_the_look = Some(hook);
        self
    }
}

/// The stand-in, the key its matrix is signed with and the device pins, the device's folder, and
/// the device, which is not started.
struct Rig {
    web: Arc<ServiceWeb>,
    /// Keeps the loopback socket up.
    _served: Option<Served>,
    key: AuthorisationKeyPair,
    data: tempfile::TempDir,
    device: Arc<Device>,
    link: Arc<dyn HostLink>,
    /// Told each time the device tells the page.
    changes: watch::Sender<u64>,
}

impl Rig {
    async fn new(setup: Setup) -> Self {
        let (served, web) = if setup.served {
            let served = serve().await;
            let web = Arc::clone(served.web());
            (Some(served), web)
        } else {
            (None, Arc::new(ServiceWeb::at("http://127.0.0.1:9")))
        };
        let origin = GatewayOrigin::new(web.origin()).expect("an origin");
        let key = AuthorisationKeyPair::generate().expect("a key pair");
        let data = tempfile::tempdir().expect("a directory");
        let folder = data.path().join(RELEASE_MATRIX_DIRECTORY);
        if setup.folder {
            std::fs::create_dir_all(&folder).expect("the folder of the copy");
        }
        if let Some(matrix) = &setup.published {
            web.publish_release_matrix(
                &serde_json::to_vec(&signed_release_matrix(matrix, &key)).expect("a reply"),
            );
        }
        if let Some(kept) = &setup.kept {
            assert!(setup.folder, "a copy is kept in the folder");
            let stranger = AuthorisationKeyPair::generate().expect("a key pair");
            let signer = if kept.by_a_stranger { &stranger } else { &key };
            let body = serde_json::to_string(&signed_release_matrix(&kept.matrix, signer))
                .expect("a reply");
            record::File::in_dir(&folder)
                .write(&Saved {
                    origin: origin.as_str().to_owned(),
                    read_by: kept.read_by.clone(),
                    fetched_at_ms: kept.fetched_at_ms,
                    body,
                })
                .expect("the kept copy is written");
        }
        // Held longer than any case, so that a read held by the stand-in does not end by its own
        // deadline before the case lets it go.
        let http: Arc<dyn ServiceHttp> = if setup.served {
            Arc::new(
                HttpService::with(
                    origin.clone(),
                    HttpDeadlines {
                        connect: Duration::from_secs(5),
                        read: Duration::from_secs(120),
                        total: Duration::from_secs(180),
                    },
                    managed_response_limits(),
                )
                .expect("a transport to the service"),
            )
        } else {
            Arc::clone(&web) as _
        };
        let reaching: Arc<Mutex<Option<Arc<dyn HostLink>>>> = Arc::new(Mutex::new(None));
        let kept_link = Arc::clone(&reaching);
        let mut parts = support::parts(
            Arc::new(MemoryStore::new()) as Arc<dyn SecretStore>,
            Arc::new(NoRoom),
        );
        parts.managed = Some(ManagedService {
            origin,
            http,
            pins: Some(Pins::of(vec![*key.public()])),
            after_the_look: setup.after_the_look,
        });
        parts.link = Some(Box::new(move |own, _pool| {
            *kept_link.lock().expect("the link") = Some(Arc::clone(&own));
            own
        }));
        let (changes, _) = watch::channel(0);
        let told = changes.clone();
        let device = Device::with(data.path(), parts, move || {
            told.send_modify(|count| *count += 1);
        })
        .expect("the device opens");
        let link = reaching
            .lock()
            .expect("the link")
            .clone()
            .expect("the device was given its link");
        Self {
            web,
            _served: served,
            key,
            data,
            device,
            link,
            changes,
        }
    }

    /// Publishes `matrix` as the service's current release matrix, signed by the pinned key.
    fn publish(&self, matrix: &Value) {
        self.web.publish_release_matrix(
            &serde_json::to_vec(&signed_release_matrix(matrix, &self.key)).expect("a reply"),
        );
    }

    fn requests(&self, path: &str) -> usize {
        self.web.requests_to(path)
    }

    /// The file the copy is kept in.
    fn kept_file(&self) -> std::path::PathBuf {
        self.data
            .path()
            .join(RELEASE_MATRIX_DIRECTORY)
            .join(record::FILE_NAME)
    }

    /// Returns once a read of the matrix has ended and its file is written: a read in progress is
    /// waited for, and a call that finds the last read recent has nothing to add. This is the call
    /// whose return proves it; the device's own reads do not.
    async fn a_read_has_ended(&self) {
        let read = self
            .device
            .matrix()
            .expect("the device reads the matrix")
            .read(now_ms());
        assert!(
            tokio::time::timeout(LIMIT, read).await.is_ok(),
            "the read did not end within {LIMIT:?}"
        );
    }

    /// Asks the device to read the matrix if its copy is due, and waits for the read, or fails the
    /// case.
    async fn read_if_due(&self) {
        assert!(
            tokio::time::timeout(LIMIT, self.device.read_if_due())
                .await
                .is_ok(),
            "the read did not end within {LIMIT:?}"
        );
    }

    /// A dial to a host through a relay of the service, as a device that is about to pair makes it.
    /// The dial ends at once or at its own deadline, which the case does not wait for.
    async fn dial(&self, host: u8) {
        let _ = tokio::time::timeout(
            Duration::from_secs(4),
            self.link
                .dial(&network(RELAY), &EndpointKey::from_bytes([host; 32])),
        )
        .await;
    }

    /// Waits until `count` requests have reached the matrix's path, or fails the case.
    async fn matrix_requested(&self, count: usize) {
        assert!(
            tokio::time::timeout(LIMIT, self.web.requests_reach(matrix::PATH, count))
                .await
                .is_ok(),
            "the matrix was not requested {count} time(s) within {LIMIT:?}"
        );
    }

    /// Starts an attempt with a direct invitation that names a relay of the service, and returns
    /// at once. The room serves nothing, so a code attempt would never dial: this one does.
    fn begin_attempt(&self) {
        let invitation = self
            .device
            .read(&direct_invitation())
            .expect("the invitation reads");
        let intake = self.device.begin_intake();
        assert!(
            self.device.hold_for(intake, invitation).is_some(),
            "the invitation is held"
        );
        self.device.start_held().expect("the attempt starts");
    }

    /// Waits for the attempt to end, and returns how. The device tells the page at the end of every
    /// attempt, which is the event this waits on: the receiver is made before the attempt starts.
    async fn attempt_ends(&self, mut changes: watch::Receiver<u64>) -> PairingFailure {
        let ended = tokio::time::timeout(
            LIMIT,
            changes.wait_for(|_| matches!(self.device.view().state, AttemptState::Ended { .. })),
        )
        .await;
        assert!(ended.is_ok(), "the attempt did not end within {LIMIT:?}");
        let AttemptState::Ended { failure, .. } = self.device.view().state else {
            panic!("the attempt ended without a failure");
        };
        failure
    }

    /// An attempt with a direct invitation, from its start to its end.
    async fn attempt(&self) -> PairingFailure {
        let changes = self.changes.subscribe();
        self.begin_attempt();
        self.attempt_ends(changes).await
    }
}

/// A direct invitation that names a relay of the service, made from the published vector.
fn direct_invitation() -> String {
    let document: Value = serde_json::from_str(
        &std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../fixtures/pairing/codes.json"
        ))
        .expect("the fixture"),
    )
    .expect("JSON");
    let text = document
        .pointer("/qr/direct/text")
        .and_then(Value::as_str)
        .expect("the published direct payload");
    let QrPayload::Direct(mut payload) = QrPayload::from_text(text).expect("the vector") else {
        panic!("the direct vector is a direct payload");
    };
    payload.endpoint_id = EndpointKey::from_bytes([0x22; 32]);
    payload.network_config = network(RELAY);
    payload.expires_at_ms = TimestampMs::new(now_ms() + 300_000);
    QrPayload::Direct(payload)
        .to_text()
        .expect("the payload's text")
        .as_str()
        .to_owned()
}

/// What an attempt that failed as a release skew is sent as: the kind's wire name, the three paths
/// the matrix names in the order it signs them in the page's words, and no wait. The cases assert
/// the kind itself in their own bodies.
fn assert_a_release_skew(failure: &PairingFailure) {
    let sent = serde_json::to_value(failure).expect("the failure is sent");
    assert_eq!(sent["kind"], "release_skew");
    assert_eq!(
        sent["alternatives"],
        json!([
            Alternative::DirectConnection.words(),
            Alternative::OwnRelay.words(),
            DISCOVERY_WORDS,
        ])
    );
    assert!(
        sent.get("retry_after_seconds").is_none(),
        "a release skew holds no wait: {sent}"
    );
}

/* ----------------------------- the gate in front of the ask ----------------------------- */

/// KR-REQ-17.46: a companion whose copy of the signed release matrix lists no tier for its build
/// sends no request for an admission, and the attempt that follows ends as a release skew with the
/// paths that still work.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pairing_attempt_against_a_matrix_that_lists_no_tier_for_the_build_sends_no_request_and_fails_as_a_release_skew_with_the_paths()
 {
    let rig = Rig::new(Setup::served().publishing(skewing("7"))).await;
    rig.device.start();
    rig.a_read_has_ended().await;

    let failure = rig.attempt().await;

    assert_eq!(
        rig.requests(ADMISSION),
        0,
        "a request for an admission was sent under a closed gate"
    );
    assert_eq!(failure.kind, FailureKind::ReleaseSkew, "{failure:?}");
    assert_a_release_skew(&failure);
    assert!(
        rig.kept_file().is_file(),
        "the accepted copy is kept in the folder"
    );
}

/// KR-REQ-17.46: a copy this build kept that lists no tier gates the first admission before the
/// first read of the run ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_kept_skew_gates_the_first_admission_before_the_first_read_ends() {
    let rig = Rig::new(
        Setup::served()
            .keeping(Kept::by_this_build(skewing("5")))
            .publishing(skewing("5")),
    )
    .await;
    rig.web.fail(matrix::PATH, 1, Moment::Slow);
    rig.device.start();
    // The read is in flight, and its answer is held.
    rig.matrix_requested(1).await;

    let failure = rig.attempt().await;

    assert_eq!(
        rig.requests(ADMISSION),
        0,
        "a request for an admission was sent while the first read was out"
    );
    assert_eq!(failure.kind, FailureKind::ReleaseSkew, "{failure:?}");
    assert_a_release_skew(&failure);
    // The reader's task holds the device through a read, so the read ends before the rig does.
    rig.web.release_held();
    rig.a_read_has_ended().await;
}

/// KR-REQ-17.46: a companion with no copy reads the matrix when it starts, and keeps what it
/// accepted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_companion_with_no_kept_copy_reads_the_matrix_when_it_starts_and_keeps_the_copy() {
    let rig = Rig::new(Setup::served().publishing(supporting("3"))).await;
    rig.web.fail(matrix::PATH, 1, Moment::Slow);
    assert!(!rig.kept_file().exists(), "no copy is kept to begin with");
    let before = now_ms();
    rig.device.start();
    rig.matrix_requested(1).await;
    rig.web.release_held();
    rig.a_read_has_ended().await;
    let after = now_ms();

    assert!(
        rig.kept_file().is_file(),
        "the accepted copy is kept in the folder"
    );
    let kept = record::File::in_dir(&rig.data.path().join(RELEASE_MATRIX_DIRECTORY))
        .load()
        .expect("the kept copy loads");
    assert!(
        (before..=after).contains(&kept.fetched_at_ms),
        "the copy is stamped with the time of its read: {before} <= {} <= {after}",
        kept.fetched_at_ms
    );
}

/* --------------------------- what does not close the gate --------------------------- */

/// KR-REQ-17.46: no copy, a copy another build read and a copy that is not verified by a pinned key
/// close nothing: the request for an admission is sent. Each row is a device that is not started,
/// so that no read of this build comes before the dial and sets the copy's reader.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_admission_is_sent_when_no_copy_another_builds_copy_or_an_unverified_copy_stands() {
    for (row, setup) in [
        ("no copy is kept", Setup::served()),
        (
            "a copy another build read",
            Setup::served().keeping(Kept::by_this_build(skewing("5")).read_by(another_build())),
        ),
        (
            "a copy signed by a key that is not pinned",
            Setup::served().keeping(Kept::by_this_build(skewing("5")).signed_by_a_stranger()),
        ),
    ] {
        let rig = Rig::new(setup).await;
        rig.dial(0x11).await;
        assert_eq!(
            rig.requests(ADMISSION),
            1,
            "{row}: the request for an admission is sent"
        );
    }
}

/// KR-REQ-17.46: an older reply leaves a held copy that lists the build deciding.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_reply_leaves_a_held_copy_that_lists_the_build_deciding() {
    let rig = Rig::new(
        Setup::served()
            .keeping(Kept::by_this_build(supporting("5")))
            .publishing(skewing("4")),
    )
    .await;
    rig.device.start();
    rig.a_read_has_ended().await;
    rig.dial(0x11).await;

    assert_eq!(
        rig.requests(ADMISSION),
        1,
        "an older reply that lists no tier closed the gate"
    );
}

/// KR-REQ-17.46: an older reply, a conflicting reply and a read that fails leave a held skew
/// closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_or_conflicting_reply_or_a_failed_read_never_opens_a_held_skew() {
    type Edge = fn(&Rig);
    let rows: [(&str, Edge); 4] = [
        ("an older revision that lists the build", |rig| {
            rig.publish(&supporting("4"));
        }),
        (
            "the same revision with other signed bytes that list the build",
            |rig| {
                rig.publish(&supporting("5"));
            },
        ),
        ("no matrix published", |_| {}),
        ("a service that refuses", |rig| {
            rig.publish(&supporting("9"));
            rig.web.fail(
                matrix::PATH,
                1,
                Moment::Refuse {
                    status: 503,
                    code: "UNAVAILABLE",
                    retry_after_seconds: None,
                },
            );
        }),
    ];
    for (row, edge) in rows {
        let rig = Rig::new(Setup::served().keeping(Kept::by_this_build(skewing("5")))).await;
        edge(&rig);
        rig.device.start();
        rig.a_read_has_ended().await;
        rig.dial(0x11).await;
        assert_eq!(
            rig.requests(ADMISSION),
            0,
            "{row}: a request for an admission was sent under a held skew"
        );
    }
}

/* ----------------------------- what opens it, and what does not ----------------------------- */

/// KR-REQ-17.46: a newer reply that lists the build opens a gate that a held skew closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_newer_reply_that_lists_the_build_opens_the_gate() {
    let rig = Rig::new(
        Setup::served()
            .keeping(Kept::by_this_build(skewing("5")))
            .publishing(supporting("6")),
    )
    .await;
    rig.device.start();
    rig.a_read_has_ended().await;
    rig.dial(0x11).await;

    assert_eq!(
        rig.requests(ADMISSION),
        1,
        "a newer reply that lists the build left the gate closed"
    );
}

/// KR-REQ-17.46: a newer reply that still lists no tier for the build keeps the gate closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_newer_reply_that_still_lists_no_tier_keeps_the_gate_closed() {
    let rig = Rig::new(
        Setup::served()
            .keeping(Kept::by_this_build(skewing("5")))
            .publishing(skewing("6")),
    )
    .await;
    rig.device.start();
    rig.a_read_has_ended().await;
    rig.dial(0x11).await;

    assert_eq!(
        rig.requests(ADMISSION),
        0,
        "a request for an admission was sent under a closed gate"
    );
}

/* ------------------------------- when the copy is read again ------------------------------- */

/// A read of the matrix by this build a period and a second ago.
fn stale() -> Kept {
    Kept::by_this_build(supporting("5")).fetched_at(
        now_ms() - u64::try_from(PERIOD.as_millis()).expect("a period in milliseconds") - 1_000,
    )
}

/// KR-REQ-17.46: a computer that is asked whether its copy is due reads the matrix when there is no
/// copy, when another build read it, when it is a period old and when it is dated later than the
/// clock, and waits for that read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_that_is_due_is_read_when_the_device_asks() {
    let future = u64::try_from(Duration::from_secs(24 * 60 * 60).as_millis()).expect("a day");
    for (row, setup) in [
        ("a copy a period old", Setup::served().keeping(stale())),
        (
            "a copy dated later than the clock",
            Setup::served()
                .keeping(Kept::by_this_build(supporting("5")).fetched_at(now_ms() + future)),
        ),
        (
            "a fresh copy another build read",
            Setup::served().keeping(Kept::by_this_build(supporting("5")).read_by(another_build())),
        ),
        ("no copy", Setup::served()),
    ] {
        let rig = Rig::new(setup.publishing(supporting("5"))).await;
        rig.read_if_due().await;
        assert_eq!(
            rig.requests(matrix::PATH),
            1,
            "{row}: the matrix was read and the read was waited for"
        );
    }
}

/// KR-REQ-17.46: a copy this build read just now is not read again when the device is asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_read_just_now_is_left_when_the_device_asks() {
    let rig = Rig::new(
        Setup::served()
            .keeping(Kept::by_this_build(supporting("5")))
            .publishing(supporting("5")),
    )
    .await;
    rig.read_if_due().await;

    assert_eq!(rig.requests(matrix::PATH), 0, "a fresh copy was read again");
}

/// KR-REQ-17.46: the application's return to the front reads the matrix when the copy is due.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_return_to_the_foreground_reads_the_matrix_when_the_copy_is_due() {
    let rig = Rig::new(Setup::served().keeping(stale()).publishing(supporting("5"))).await;
    rig.device.resumed();
    rig.matrix_requested(1).await;
}

/// KR-REQ-17.46: the start of an attempt reads the matrix when the copy is due, and the attempt
/// goes on to its end.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_start_of_an_attempt_reads_the_matrix_when_the_copy_is_due() {
    let rig = Rig::new(Setup::served().keeping(stale()).publishing(supporting("5"))).await;
    let changes = rig.changes.subscribe();
    rig.begin_attempt();
    rig.matrix_requested(1).await;
    rig.attempt_ends(changes).await;
}

/* -------------------------------------- the folder -------------------------------------- */

/// KR-REQ-17.46: a data directory with no folder for the copy opens a device with no copy, whose
/// gate is open, and a read still decides in memory: the gate closes for a skew that the read
/// accepted although its copy could not be written, and no copy is kept. The two halves are two
/// devices: an answer to one request can suspend every later one, which would hide the gate.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_data_directory_with_no_folder_for_the_copy_opens_and_a_read_still_decides_in_memory() {
    // No folder and no copy: the device opens, and the request is sent.
    let open = Rig::new(Setup::served().without_the_folder()).await;
    open.dial(0x11).await;
    assert_eq!(
        open.requests(ADMISSION),
        1,
        "no copy is kept: the gate is open"
    );

    // No folder, and a read that finds a skew: the gate closes in memory.
    let rig = Rig::new(
        Setup::served()
            .without_the_folder()
            .publishing(skewing("7")),
    )
    .await;
    rig.device.start();
    rig.a_read_has_ended().await;
    let matrix = rig.device.matrix().expect("the device reads the matrix");
    assert!(
        matrix.report().observed.save_failed,
        "the copy could not be written"
    );
    assert!(
        matrix.gate().closed().is_some(),
        "a skew that a read accepted closes the gate although its copy was not written"
    );
    rig.dial(0x11).await;
    assert_eq!(
        rig.requests(ADMISSION),
        0,
        "a request for an admission was sent under the closed gate"
    );
    assert!(!rig.kept_file().exists(), "no copy is kept");
}

/// KR-REQ-17.46: the application's own start makes the folder for the copy before the device
/// opens, so the first accepted read is kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_application_makes_the_folder_for_the_copy_before_the_device_opens() {
    let web = Arc::new(ServiceWeb::at("http://127.0.0.1:9"));
    let key = AuthorisationKeyPair::generate().expect("a key pair");
    web.publish_release_matrix(
        &serde_json::to_vec(&signed_release_matrix(&supporting("3"), &key)).expect("a reply"),
    );
    let mut parts = support::parts(
        Arc::new(MemoryStore::new()) as Arc<dyn SecretStore>,
        Arc::new(NoRoom),
    );
    parts.managed = Some(ManagedService {
        origin: GatewayOrigin::new(web.origin()).expect("an origin"),
        http: Arc::clone(&web) as _,
        pins: Some(Pins::of(vec![*key.public()])),
        after_the_look: None,
    });
    let data = tempfile::tempdir().expect("a directory");
    assert!(!data.path().join(RELEASE_MATRIX_DIRECTORY).exists());
    let companion = support::Companion::start(
        data.path(),
        parts,
        Arc::new(support::NoOwner),
        support::StubIntake::holding("", false),
    );
    companion
        .device()
        .matrix()
        .expect("the device reads the matrix")
        .read(now_ms())
        .await;

    assert!(
        data.path()
            .join(RELEASE_MATRIX_DIRECTORY)
            .join(record::FILE_NAME)
            .is_file(),
        "the first accepted read was not kept: the folder was not made"
    );
}

/* ---------------------------- the client's own gate (the second layer) ---------------------------- */

/// KR-REQ-17.46: the managed admission refuses by its own gate a request that the cache let through
/// because the gate closed after the cache looked and before the request was made. The cache's hook
/// closes the gate at that moment: the matrix is read in process, which ends its accept before the
/// task that makes the request has run on this runtime's one thread.
#[tokio::test]
async fn the_managed_admissions_own_gate_stops_a_request_when_the_gate_closes_after_the_cache_looked()
 {
    let device: Arc<Mutex<Option<Weak<Device>>>> = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&device);
    let hook: AfterTheLook = Arc::new(move |_candidate| {
        let device = seen.lock().expect("the device").clone();
        Box::pin(async move {
            if let Some(device) = device.and_then(|device| device.upgrade()) {
                device
                    .matrix()
                    .expect("the device reads the matrix")
                    .read(now_ms())
                    .await;
            }
        }) as Pin<Box<dyn Future<Output = ()> + Send>>
    });
    let rig = Rig::new(
        Setup::in_process()
            .publishing(skewing("7"))
            .after_the_look(hook),
    )
    .await;
    *device.lock().expect("the device") = Some(Arc::downgrade(&rig.device));
    let matrix = rig.device.matrix().expect("the device reads the matrix");
    assert!(
        matrix.gate().closed().is_none(),
        "no copy: the gate is open"
    );

    rig.dial(0x11).await;

    assert!(
        matrix.gate().closed().is_some(),
        "the gate closed between the cache's look and the request"
    );
    assert_eq!(
        rig.requests(ADMISSION),
        0,
        "a request for an admission was sent after the gate closed"
    );
}
