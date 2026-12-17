//! What the companion's suites share: this computer as a device on parts a test gives, and as the
//! owner device of kr-controller's in-process host.
//!
//! The parts are a secret store in memory rather than this computer's own, the host's room or a
//! test's, and endpoints on loopback. Each suite that uses this includes kr-controller's network
//! support as `net_support`.

#![allow(dead_code)]

pub mod call;
pub mod closing;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use companion_platform::PlatformError;
use companion_platform::scan::{Scan, Sources};
use companion_tauri::connection::CONNECT_WITHIN;
use companion_tauri::device::{Device, Parts};
use companion_tauri::owner::{Owner, RequestView};
use companion_tauri::pairing::Source;
use kr_client::pairing::candidate::{AttemptState, CandidateRoom};
use kr_client::pairing::clock::DeviceClock;
use kr_client::pairing::paired::PairedHost;
use kr_crypto::keys::DeviceKeys;
use kr_crypto::store::{MemoryStore, SecretStore, store_device_keys};
use kr_protocol::envelope::ControlFrame;
use kr_protocol::ids::DeviceKeyRevision;
use kr_transport::reconnect::BACKOFF_MAX;

use crate::net_support::pairing::{self as calls, Signer};
use crate::net_support::{Host, proposal};
use kr_client::pairing::BoxFuture;
use kr_client::pairing::owner::{Ceremony, CeremonyKind, CeremonyOutcome};
use kr_protocol::invitation::{InviteEntry, InviteGrantKind};
use kr_protocol::rights::ActionRight;
use serde_json::json;

/// How long a test waits for a step before it fails as stuck.
pub const WATCHDOG: Duration = Duration::from_secs(60);

/// How long one reconnect round can take by the product's own bounds: the longest delay the client
/// library draws before a try, and the longest a try may run. A try dials, asks the host who it is
/// and opens the session, and [`CONNECT_WITHIN`] bounds each of those three steps.
pub const RECONNECT_ROUND: Duration = BACKOFF_MAX.saturating_add(CONNECT_WITHIN.saturating_mul(3));

/// How long a test waits for a step that comes after `rounds` reconnect rounds: each round at its
/// bound, then the ordinary watchdog for the step itself.
pub const fn through_rounds(rounds: u32) -> Duration {
    RECONNECT_ROUND
        .saturating_mul(rounds)
        .saturating_add(WATCHDOG)
}

/// Takes the host up now, as the application does at its start, and waits for it at most
/// [`WATCHDOG`]: a take-up that does not end fails the case at its own bound.
pub async fn took_up<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    tokio::time::timeout(WATCHDOG, companion_tauri::hosts::take_up_now(app))
        .await
        .expect("the take-up ends within its bound");
}

/// The file the record of the slow phone-session waits is kept in, in the run's evidence folder.
pub const WAIT_RECORD: &str = "companion-phone-session-waits.txt";

/// Appends `line` to the record of the phone-session waits that took longer than the ordinary
/// watchdog, in the run's evidence folder (the one the hosted jobs keep), and prints it. The record
/// is optional: where the variable that names the folder is not set, or its value is refused, or the
/// file cannot be written, one line says so with the file's name and a fixed category, never the
/// folder, which a log that other people read must not name; and nothing fails, since the wait the
/// line records came or failed on its own account.
pub fn keep_wait(line: &str) {
    eprintln!("{line}");
    let kept = wait_folder(kr_test_artifacts::named_directory())
        .and_then(|folder| write_wait(&folder, line));
    if let Err(why) = kept {
        eprintln!("{why}");
    }
}

/// The folder the record goes in, or the words that say it has none: the variable is not set, or
/// its value is refused. The refusal's own words are not passed on: they name the value it was
/// given.
pub fn wait_folder(
    named: Option<Result<std::path::PathBuf, kr_test_artifacts::Refused>>,
) -> Result<std::path::PathBuf, String> {
    match named {
        Some(Ok(folder)) => Ok(folder),
        Some(Err(_refused)) => Err(wait_not_kept(
            "the evidence folder the run names is refused",
        )),
        None => Err(wait_not_kept("the evidence folder is not set")),
    }
}

/// Appends `line` to the record in `folder`. Why it could not is one line that names the record's
/// file and the kind of the failure and never `folder`.
pub fn write_wait(folder: &std::path::Path, line: &str) -> Result<(), String> {
    use std::io::Write as _;

    let failed =
        |step: &str, error: &std::io::Error| wait_not_kept(&format!("{step} ({:?})", error.kind()));
    std::fs::create_dir_all(folder)
        .map_err(|error| failed("the folder could not be made", &error))?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(folder.join(WAIT_RECORD))
        .map_err(|error| failed("the file could not be opened", &error))?;
    // The line and its newline go out in one write, so that two waits that end at the same time
    // cannot mix their lines in the file.
    file.write_all(format!("{line}\n").as_bytes())
        .map_err(|error| failed("the line could not be written", &error))
}

fn wait_not_kept(why: &str) -> String {
    format!("this wait's record could not be kept in {WAIT_RECORD}: {why}")
}

/// What a wait for a phone's main connection reads of the phone.
pub trait ConnectionRead {
    /// The page's answer to `connection_state`.
    fn connection_state(&self) -> serde_json::Value;

    /// What the device's link was asked for a connection to its paired host since `began`, and what
    /// each ask came to, in the words of [`LinkTrace::takeup_since`].
    fn takeup_since(&self, began: std::time::Instant) -> String;

    /// Whether a wait that took longer than the ordinary watchdog is kept in the evidence folder. A
    /// case on a paused clock reads a scripted phone, which keeps nothing.
    fn keeps_slow_waits(&self) -> bool {
        true
    }
}

impl ConnectionRead for Companion {
    fn connection_state(&self) -> serde_json::Value {
        self.call("connection_state", json!({}))
            .expect("the connection's state")
    }

    fn takeup_since(&self, began: std::time::Instant) -> String {
        self.trace.takeup_since(began)
    }
}

/// Waits until the phone's main connection is up for the first time. A wait that follows a pairing
/// begins as the pairing ends. The first try comes with no delay before it, so the wait is the
/// ordinary watchdog and has no reconnect round in it. A wait that runs out fails with the words of
/// [`wait_ended`].
pub async fn connected(companion: &impl ConnectionRead) {
    connected_within(companion, WATCHDOG).await;
}

/// Waits until the phone's main connection is up again after tries that did not make it. It waits
/// through two reconnect rounds: a try that stalls at its bounds and fails, and the next one, which
/// makes the connection.
pub async fn reconnected(companion: &impl ConnectionRead) {
    connected_within(companion, through_rounds(2)).await;
}

/// Waits until the phone's main connection is up, for at most `wait`.
pub async fn connected_within(companion: &impl ConnectionRead, wait: Duration) {
    let began = std::time::Instant::now();
    let outcome = until_connected(companion, wait).await;
    wait_ended("the connection comes up", companion, began, wait, outcome);
}

/// As [`connected_within`] for a wait that is expected to run out: the words it would fail with, or
/// nothing when the connection came. Nothing is kept in the evidence folder.
pub async fn unconnected_within(companion: &impl ConnectionRead, wait: Duration) -> Option<String> {
    let began = std::time::Instant::now();
    let outcome = until_connected(companion, wait).await;
    let took = began.elapsed();
    outcome.err().map(|_| {
        connection_stood(
            "the connection comes up",
            "ran out",
            companion,
            took,
            wait,
            began,
        )
    })
}

async fn until_connected(
    companion: &impl ConnectionRead,
    wait: Duration,
) -> Result<(), tokio::time::error::Elapsed> {
    tokio::time::timeout(wait, async {
        loop {
            if companion.connection_state()["connected"] == true {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
}

/// What the connection's state says: whether the main connection is up, and why not.
pub fn connection_reason(companion: &impl ConnectionRead) -> (bool, Option<String>) {
    let state = companion.connection_state();
    (
        state["connected"] == true,
        state["reason"].as_str().map(str::to_owned),
    )
}

/// Where a wait for the main connection stands, in words: how long it ran against its bound, the
/// last answer of `connection_state` whole, and what the device's link was asked for a connection to
/// the paired host since `began`, with what each ask came to.
fn connection_stood(
    what: &str,
    how: &str,
    companion: &impl ConnectionRead,
    took: Duration,
    wait: Duration,
    began: std::time::Instant,
) -> String {
    format!(
        "{what}: {how} after {took:.1?} of {wait:?}; the last answer of connection_state, whole: \
         {}; {}",
        companion.connection_state(),
        companion.takeup_since(began)
    )
}

/// What the end of a wait for the main connection leaves behind. A wait that took longer than the
/// ordinary watchdog, whether it came or ran out, writes one line to the run's evidence folder with
/// the words of [`connection_stood`]. A wait that ran out fails with the same words.
pub fn wait_ended<T>(
    what: &str,
    companion: &impl ConnectionRead,
    began: std::time::Instant,
    wait: Duration,
    outcome: Result<T, tokio::time::error::Elapsed>,
) -> T {
    let took = began.elapsed();
    match outcome {
        Ok(value) => {
            if took > WATCHDOG && companion.keeps_slow_waits() {
                keep_wait(&connection_stood(
                    what, "came", companion, took, wait, began,
                ));
            }
            value
        }
        Err(_) => {
            let words = connection_stood(what, "ran out", companion, took, wait, began);
            if companion.keeps_slow_waits() {
                keep_wait(&words);
            }
            panic!("{words}")
        }
    }
}

pub fn loopback() -> SocketAddr {
    "127.0.0.1:0".parse().expect("loopback")
}

/// A host's endpoint on the loopback network whose configuration names `relay` and resolves
/// through `resolver`. Nothing answers at either, so a device reaches the host at its direct
/// address; what the two services decide is which of this device's endpoints may be open at once.
pub fn on_relay(relay: &str, resolver: &str) -> kr_transport::config::EndpointConfig {
    kr_transport::config::EndpointConfig {
        bind_addr: Some(loopback()),
        relay_urls: vec![relay.parse().expect("a relay URL")],
        discovery: kr_transport::config::DiscoveryConfig {
            pkarr_resolver_url: Some(resolver.parse().expect("a resolver URL")),
            ..kr_transport::config::DiscoveryConfig::default()
        },
        ..kr_transport::config::EndpointConfig::default()
    }
}

/// Makes the page's call of `command` with `body` in `window`, and waits for what the page receives.
fn invoke(
    window: &tauri::WebviewWindow<tauri::test::MockRuntime>,
    command: String,
    body: serde_json::Value,
) -> Result<serde_json::Value, serde_json::Value> {
    let answered = tauri::test::get_ipc_response(
        window,
        tauri::webview::InvokeRequest {
            cmd: command,
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: BUNDLE.parse().expect("the bundle's address"),
            body: tauri::ipc::InvokeBody::Json(body),
            headers: Default::default(),
            invoke_key: tauri::test::INVOKE_KEY.to_owned(),
        },
    );
    match answered {
        Ok(answer) => Ok(answer.deserialize().expect("an answer the page can read")),
        Err(refusal) => Err(refusal),
    }
}

/// Everything the page could have been sent, as the text it would have received.
#[derive(Default)]
pub struct Capture {
    texts: Mutex<Vec<String>>,
    kept: tokio::sync::Notify,
}

impl Capture {
    pub fn keep(&self, value: &impl serde::Serialize) {
        self.keep_text(serde_json::to_string(value).expect("serialises"));
    }

    /// Keeps text exactly as the page would receive it.
    pub fn keep_text(&self, text: impl Into<String>) {
        self.texts.lock().expect("the capture").push(text.into());
        self.kept.notify_waiters();
    }

    pub fn texts(&self) -> Vec<String> {
        self.texts.lock().expect("the capture").clone()
    }

    /// How many texts were kept.
    pub fn len(&self) -> usize {
        self.texts.lock().expect("the capture").len()
    }

    /// Waits until more than `seen` texts were kept, which a caller counted before it read what it
    /// is waiting on, so that nothing kept after the read goes unseen.
    pub async fn kept_beyond(&self, seen: usize) {
        loop {
            let kept = self.kept.notified();
            tokio::pin!(kept);
            kept.as_mut().enable();
            if self.len() > seen {
                return;
            }
            kept.await;
        }
    }

    /// Waits until a kept text is one `wanted` accepts, and returns it. It decides by what was
    /// kept and wakes when more is, so it ends when the text is kept and never by a time.
    pub async fn text_where(&self, wanted: impl Fn(&str) -> bool) -> String {
        loop {
            let kept = self.kept.notified();
            tokio::pin!(kept);
            kept.as_mut().enable();
            if let Some(found) = self.texts().into_iter().find(|text| wanted(text)) {
                return found;
            }
            kept.await;
        }
    }
}

/// Tauri's event listeners, held busy for as long as this lives. An emit that asks which of the
/// listeners its event is for holds them while it asks, and the filter it asks with can take as
/// long as a test lets it. An emit that comes meanwhile finds them busy and is queued, and a queued
/// emit is delivered by the next emit that reaches a listener.
pub struct ListenersHeld {
    release: Option<std::sync::mpsc::Sender<()>>,
    emit: Option<std::thread::JoinHandle<()>>,
}

/// The event that [`ListenersHeld`] emits, to which each try adds one application listener.
const HOLDING_EVENT: &str = "kr://test-listeners-held";

impl ListenersHeld {
    /// Holds `app`'s listeners, and returns once they are held. The application's start tells the
    /// page from tasks of its own, so a listener or an emit made here can meet the listeners busy.
    /// Tauri then queues it and does not do it at once, and the emit's filter is never asked. A try
    /// that did not hold the listeners is made again; the start tells the page a few times only.
    pub fn take(app: &tauri::AppHandle<tauri::test::MockRuntime>) -> Self {
        use tauri::{Emitter as _, Listener as _};

        loop {
            // A listener for the application, not for any target, so that the filter is asked about it.
            app.listen(HOLDING_EVENT, |_| {});
            let (entered, held) = std::sync::mpsc::channel();
            let (release, released) = std::sync::mpsc::channel::<()>();
            let app = app.clone();
            let emit = std::thread::spawn(move || {
                let _ = app.emit_filter(HOLDING_EVENT, (), |_| {
                    let _ = entered.send(());
                    let _ = released.recv();
                    false
                });
            });
            // The filter says it is asked, inside the listeners' lock, before it waits. A try whose
            // emit was queued, or whose listener was, never asks the filter: its thread ends, which
            // ends the channel.
            if held.recv().is_ok() {
                return Self {
                    release: Some(release),
                    emit: Some(emit),
                };
            }
            emit.join()
                .expect("the emit that tries to hold the listeners ends without a panic");
        }
    }
}

impl Drop for ListenersHeld {
    fn drop(&mut self) {
        drop(self.release.take());
        if let Some(emit) = self.emit.take() {
            let _ = emit.join();
        }
    }
}

/// A device on this test's parts, whose every change the capture keeps.
pub fn device(
    data: &std::path::Path,
    secrets: Arc<dyn SecretStore>,
    room: Arc<dyn CandidateRoom>,
    capture: &Arc<Capture>,
) -> Arc<Device> {
    device_in_boot(
        data,
        secrets,
        room,
        capture,
        DeviceClock::current().expect("a clock"),
    )
}

/// A device on this test's parts, running in the boot `clock` belongs to.
pub fn device_in_boot(
    data: &std::path::Path,
    secrets: Arc<dyn SecretStore>,
    room: Arc<dyn CandidateRoom>,
    capture: &Arc<Capture>,
    clock: DeviceClock,
) -> Arc<Device> {
    device_on(
        data,
        Parts {
            secrets,
            name: a_name(),
            room,
            bind: Some(loopback()),
            clock: Arc::new(clock),
            link: None,
            managed: None,
            leases: None,
        },
        capture,
    )
}

/// A device made of `parts`, whose every change the capture keeps. It is started as a launch of the
/// application starts it, so it takes up, or ends, an attempt that a run before it left.
pub fn device_on(data: &std::path::Path, parts: Parts, capture: &Arc<Capture>) -> Arc<Device> {
    let held: Arc<OnceLock<Arc<Device>>> = Arc::new(OnceLock::new());
    let (seen, kept) = (Arc::clone(capture), Arc::clone(&held));
    let device = Device::with(data, parts, move || {
        if let Some(device) = kept.get() {
            seen.keep(&device.view());
        }
    })
    .expect("the device opens");
    let _ = held.set(Arc::clone(&device));
    device.start();
    device
}

/// Waits until the device's attempt reaches a state `until` accepts, or ends. A watchdog that
/// runs out says the state the attempt was left in.
pub async fn reached(device: &Device, until: impl Fn(&AttemptState) -> bool) -> AttemptState {
    let mut last = None;
    let waited = tokio::time::timeout(WATCHDOG, async {
        loop {
            let state = device.view().state;
            if until(&state) || matches!(state, AttemptState::Ended { .. }) {
                return state;
            }
            last = Some(state);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    waited.unwrap_or_else(|_| {
        panic!("the attempt did not get there within the watchdog; it was left at {last:?}")
    })
}

/// This computer as the host's owner device: the owner's keys in its store and its record of
/// the host.
pub fn owner_device(host: &Host, owner_keys: &DeviceKeys, data: &std::path::Path) -> Arc<Device> {
    owner_device_with(host, owner_keys, data, &Arc::new(Capture::default()))
}

/// The host's owner device, whose every change the capture keeps.
pub fn owner_device_with(
    host: &Host,
    owner_keys: &DeviceKeys,
    data: &std::path::Path,
    capture: &Arc<Capture>,
) -> Arc<Device> {
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    store_device_keys(&*secrets, "device", owner_keys).expect("the owner's keys are kept");
    let device = device(data, secrets, Arc::new(host.room.clone()), capture);
    record_owned(&device, host, "the test host");
    device
}

/// The host's owner device, whose connections to the host `control` governs.
pub fn owner_device_governed(
    host: &Host,
    owner_keys: &DeviceKeys,
    data: &std::path::Path,
    control: &Arc<LinkControl>,
) -> Arc<Device> {
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    store_device_keys(&*secrets, "device", owner_keys).expect("the owner's keys are kept");
    let mut governed = parts(secrets, Arc::new(host.room.clone()));
    govern(&mut governed, control);
    let device = Device::with(data, governed, || {}).expect("the device opens");
    device.start();
    record_owned(&device, host, "the test host");
    device
}

/// Records `host`, which was started with this computer's keys as its owner, as a host this
/// computer owns, named `name`.
pub fn record_owned(device: &Device, host: &Host, name: &str) {
    let record = host.owner.clone().expect("the owner device");
    let identity = host.network().pairing().identity();
    device
        .pairing()
        .hosts
        .record(PairedHost {
            host_device_id: identity.device_id,
            host_key_revision: DeviceKeyRevision::new(1),
            host_keys: identity.keys,
            host_endpoint_id: host.network().endpoint_id(),
            network_config: host.network().network_config().expect("the configuration"),
            device_id: record.device_id,
            grant_id: record.grant.grant_id,
            proposed_grant: kr_pairing::grants::personal_owner_grant(),
            name: Some(name.to_owned()),
            paired_at_ms: record.paired_at_ms.get(),
            device_key_revision: kr_protocol::ids::DeviceKeyRevision::new(1),
        })
        .expect("the host is recorded");
}

/// The record of `host`, which was started with this computer's keys as its owner, as a host this
/// computer owns whose grant answers to the organisation `requirement` names, as far as this
/// computer's own record goes. The caller records it.
pub fn owned_under(
    host: &Host,
    name: &str,
    requirement: kr_protocol::grant::OrganisationRequirement,
) -> PairedHost {
    let record = host.owner.clone().expect("the owner device");
    let identity = host.network().pairing().identity();
    PairedHost {
        host_device_id: identity.device_id,
        host_key_revision: DeviceKeyRevision::new(1),
        host_keys: identity.keys,
        host_endpoint_id: host.network().endpoint_id(),
        network_config: host.network().network_config().expect("the configuration"),
        device_id: record.device_id,
        grant_id: record.grant.grant_id,
        proposed_grant: kr_protocol::pairing::ProposedGrant {
            organisation: kr_protocol::scalars::Nullable::some(requirement),
            ..kr_pairing::grants::personal_owner_grant()
        },
        name: Some(name.to_owned()),
        paired_at_ms: record.paired_at_ms.get(),
        device_key_revision: DeviceKeyRevision::new(1),
    }
}

/// Whether this computer is in contact with the host named `name`, as the pairing screen shows it.
pub fn in_contact_with(device: &Device, name: &str) -> Option<bool> {
    device
        .view()
        .hosts
        .iter()
        .find(|host| host.name == name)
        .and_then(|host| host.in_contact)
}

/// A host this computer owns that takes its connection, completes the authorised handshake, and
/// then answers nothing, holding every connection open.
pub struct SilentHost {
    /// This computer's record of it.
    pub record: PairedHost,
    accepted: Arc<std::sync::atomic::AtomicUsize>,
    endpoint: iroh::Endpoint,
    serving: tokio::task::JoinHandle<()>,
}

/// The one device a silent host knows.
#[derive(Debug)]
struct OnlyDevice(kr_crypto::connect::PairedPeer);

impl kr_transport::handshake::PairedDirectory for OnlyDevice {
    fn paired_peer(
        &self,
        endpoint_id: &kr_protocol::scalars::EndpointKey,
    ) -> Option<kr_crypto::connect::PairedPeer> {
        (*endpoint_id == self.0.endpoint_id).then_some(self.0)
    }
}

impl SilentHost {
    /// Starts a silent host on the loopback network whose owner device holds `device_keys`.
    pub async fn start(device_keys: &DeviceKeys, name: &str) -> Self {
        use kr_protocol::ids::{BootEpoch, ClockEpoch, DeviceId, GrantId};
        use kr_transport::handshake::{Admitted, HostEpochs, LocalIdentity};

        let host_keys = DeviceKeys::generate().expect("keys");
        let config = kr_transport::config::EndpointConfig {
            bind_addr: Some(loopback()),
            ..kr_transport::config::EndpointConfig::default()
        };
        let endpoint = kr_transport::endpoint::bind_listener(&config, &host_keys.transport)
            .await
            .expect("a listening endpoint");
        let host_device_id = DeviceId::new(kr_ipc::new_uuid());
        let device_id = DeviceId::new(kr_ipc::new_uuid());
        let identity = Arc::new(LocalIdentity::new(
            host_device_id,
            DeviceKeyRevision::new(1),
            *host_keys.transport.public(),
            host_keys.authorisation.clone(),
            kr_protocol::ids::BuildId::new("kr-test/0").expect("a build"),
        ));
        let directory = Arc::new(OnlyDevice(kr_crypto::connect::PairedPeer {
            device_id,
            device_key_revision: DeviceKeyRevision::new(1),
            authorisation: *device_keys.authorisation.public(),
            endpoint_id: *device_keys.transport.public(),
        }));
        let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let serving = tokio::spawn({
            let (endpoint, accepted) = (endpoint.clone(), Arc::clone(&accepted));
            async move {
                let mut held = Vec::new();
                while let Some(incoming) = endpoint.accept().await {
                    let Ok(connection) = incoming.await else {
                        continue;
                    };
                    let clock: Arc<dyn kr_transport::clock::ContinuousClock> =
                        Arc::new(kr_transport::clock::ManualClock::new());
                    let windows = kr_transport::window::ActionWindowIssuer::new(
                        clock,
                        kr_transport::window::MAX_WINDOW_VALIDITY,
                    );
                    let challenges = Arc::new(std::sync::Mutex::new(
                        kr_crypto::connect::ChallengeLedger::with_limit(16),
                    ));
                    let admitted = kr_transport::handshake::accept(
                        &connection,
                        &identity,
                        HostEpochs {
                            boot_epoch: BootEpoch::new(1),
                            clock_epoch: ClockEpoch::new(1),
                        },
                        directory.as_ref(),
                        &challenges,
                        &windows,
                    )
                    .await;
                    if let Ok(Admitted::Authorised(authorised)) = admitted {
                        accepted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        // Kept, and never read: every question on it goes unanswered.
                        held.push((connection, authorised));
                    }
                }
            }
        });
        let mut network_config = config.to_network_config().expect("a configuration");
        network_config.direct_addresses = endpoint
            .bound_sockets()
            .into_iter()
            .map(|socket| {
                kr_protocol::pairing::NetworkHint::new(socket.to_string()).expect("a hint")
            })
            .collect();
        let record = PairedHost {
            host_device_id,
            host_key_revision: DeviceKeyRevision::new(1),
            host_keys: host_keys.public_keys(),
            host_endpoint_id: *host_keys.transport.public(),
            network_config,
            device_id,
            grant_id: GrantId::new(kr_ipc::new_uuid()),
            proposed_grant: kr_pairing::grants::personal_owner_grant(),
            name: Some(name.to_owned()),
            paired_at_ms: kr_ipc::now_ms().get(),
            device_key_revision: kr_protocol::ids::DeviceKeyRevision::new(1),
        };
        Self {
            record,
            accepted,
            endpoint,
            serving,
        }
    }

    /// Waits until this computer has completed `count` handshakes with the host.
    pub async fn accepted(&self, count: usize) {
        tokio::time::timeout(WATCHDOG, async {
            while self.accepted.load(std::sync::atomic::Ordering::SeqCst) < count {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("this computer reached the silent host");
    }

    /// Stops the host.
    pub async fn stop(self) {
        self.serving.abort();
        self.endpoint.close().await;
    }
}

/// Whether this computer is in contact with the host it owns, as the pairing screen shows it.
pub fn owned_host_in_contact(device: &Device) -> Option<bool> {
    device
        .view()
        .hosts
        .iter()
        .find(|host| host.owner)
        .and_then(|host| host.in_contact)
}

/// Waits until the pairing screen shows the owned host `in_contact` or not.
pub async fn owned_host_shown(device: &Device, in_contact: bool) {
    tokio::time::timeout(WATCHDOG, async {
        while owned_host_in_contact(device) != Some(in_contact) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the owned host is shown so");
}

/// Waits until `owner` lists a request `matching` accepts, and returns it.
pub async fn listed(owner: &Owner, matching: impl Fn(&RequestView) -> bool) -> RequestView {
    tokio::time::timeout(WATCHDOG, async {
        loop {
            if let Some(request) = owner.view().requests.into_iter().find(&matching) {
                return request;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the owner device lists the request")
}

/// A pasteboard, a scanner and an alert a test controls: the text the pasteboard holds, the codes
/// the scanner and the picker will read, and the answer the person gives when an invitation names
/// another service. It counts what it was asked.
#[derive(Debug, Default)]
pub struct StubIntake {
    text: Mutex<Option<String>>,
    accepts: std::sync::atomic::AtomicBool,
    /// What the scanner and the picker answer next, one for each time they are asked.
    scans: Mutex<std::collections::VecDeque<std::result::Result<Scan, PlatformError>>>,
    /// Which sources the device offers besides the pasteboard.
    offered: Mutex<Sources>,
    /// An alert held until the test answers it, instead of answered at once.
    held_alert: Mutex<Option<tokio::sync::oneshot::Receiver<bool>>>,
    /// A reading held until the test answers it, instead of answered at once.
    held_read:
        Mutex<Option<tokio::sync::oneshot::Receiver<std::result::Result<Scan, PlatformError>>>>,
    /// The services the person was asked about, each with the one this computer is set to use.
    pub asked: Mutex<Vec<(String, String)>>,
    /// Each source a code was read from.
    pub read_from: Mutex<Vec<Source>>,
}

impl StubIntake {
    /// A pasteboard holding `text`, whose person answers `accepts` when asked.
    pub fn holding(text: &str, accepts: bool) -> Arc<Self> {
        let stub = Self::default();
        *stub.text.lock().expect("the pasteboard") = Some(text.to_owned());
        stub.accepts
            .store(accepts, std::sync::atomic::Ordering::SeqCst);
        Arc::new(stub)
    }

    /// What the pasteboard holds now.
    pub fn held(&self) -> Option<String> {
        self.text.lock().expect("the pasteboard").clone()
    }

    /// Copies `text` to the pasteboard, and answers `accepts` from now on.
    pub fn copy(&self, text: &str, accepts: bool) {
        *self.text.lock().expect("the pasteboard") = Some(text.to_owned());
        self.accepts
            .store(accepts, std::sync::atomic::Ordering::SeqCst);
    }

    /// Offers the camera and the picker, as a phone does.
    pub fn offering(&self, sources: Sources) {
        *self.offered.lock().expect("the sources") = sources;
    }

    /// The scanner or the picker will read `text` the next time it is asked.
    pub fn will_read(&self, text: &str) {
        self.scans
            .lock()
            .expect("the scans")
            .push_back(Ok(Scan::Text(zeroize::Zeroizing::new(text.to_owned()))));
    }

    /// The scanner or the picker will answer `scan` the next time it is asked.
    pub fn will_answer(&self, scan: Scan) {
        self.scans.lock().expect("the scans").push_back(Ok(scan));
    }

    /// The scanner or the picker will fail the next time it is asked.
    pub fn will_fail(&self) {
        self.scans
            .lock()
            .expect("the scans")
            .push_back(Err(PlatformError("the scanner could not start".to_owned())));
    }

    /// The next reading by the scanner or the picker waits until the returned sender answers it.
    pub fn hold_the_read(
        &self,
    ) -> tokio::sync::oneshot::Sender<std::result::Result<Scan, PlatformError>> {
        let (answer, held) = tokio::sync::oneshot::channel();
        *self.held_read.lock().expect("the reading") = Some(held);
        answer
    }

    /// The next alert waits until the returned sender answers it.
    pub fn hold_the_alert(&self) -> tokio::sync::oneshot::Sender<bool> {
        let (answer, held) = tokio::sync::oneshot::channel();
        *self.held_alert.lock().expect("the alert") = Some(held);
        answer
    }
}

impl companion_tauri::pairing::IntakePlatform for StubIntake {
    fn text(&self) -> Option<String> {
        self.held()
    }

    fn clear(&self) -> bool {
        *self.text.lock().expect("the pasteboard") = None;
        true
    }

    fn sources(&self) -> kr_client::pairing::BoxFuture<'_, Sources> {
        let offered = *self.offered.lock().expect("the sources");
        Box::pin(async move { offered })
    }

    fn read_code(
        &self,
        source: Source,
    ) -> kr_client::pairing::BoxFuture<'_, std::result::Result<Scan, PlatformError>> {
        self.read_from.lock().expect("the record").push(source);
        let held = self.held_read.lock().expect("the reading").take();
        let answer = self
            .scans
            .lock()
            .expect("the scans")
            .pop_front()
            .unwrap_or(Ok(Scan::Cancelled));
        Box::pin(async move {
            match held {
                Some(held) => held.await.unwrap_or(Ok(Scan::Cancelled)),
                None => answer,
            }
        })
    }

    fn use_another_service<'a>(
        &'a self,
        named: &'a kr_protocol::pairing::RendezvousOrigin,
        configured: &'a str,
    ) -> kr_client::pairing::BoxFuture<'a, bool> {
        self.asked
            .lock()
            .expect("the record")
            .push((named.as_str().to_owned(), configured.to_owned()));
        let accepts = self.accepts.load(std::sync::atomic::Ordering::SeqCst);
        let held = self.held_alert.lock().expect("the alert").take();
        Box::pin(async move {
            match held {
                Some(held) => held.await.unwrap_or(false),
                None => accepts,
            }
        })
    }
}

/// Where the bundle's pages are served from, which is where the page's calls come from.
#[cfg(windows)]
const BUNDLE: &str = "http://tauri.localhost";
#[cfg(not(windows))]
const BUNDLE: &str = "tauri://localhost";

/// This computer's companion backend on the mock runtime, made of a test's parts: the pairing
/// commands the application registers, called as the page calls them, and everything the page is
/// sent, as the page receives it: each command's answer or refusal, and each of the two events.
pub struct Companion {
    pub app: tauri::App<tauri::test::MockRuntime>,
    window: tauri::WebviewWindow<tauri::test::MockRuntime>,
    /// Each event the page was sent, as its payload, as a listener on the event system hears it.
    /// A listener misses an event that is told while another emit holds the listeners, so a wait
    /// for an event reads [`Self::told`], and this serves what a scan reads over everything heard.
    pub heard: Arc<Capture>,
    /// Each pairing and confirmations event the backend told the page, as its payload, as the
    /// backend handed it over: no other emit holds one back.
    pub told: Arc<Capture>,
    /// Each command's answer or refusal, as the page received it.
    pub answered: Arc<Capture>,
    /// Each change of an opened session's standing, as the backend handed it over.
    pub standing: Arc<Capture>,
    /// Each time the application told the page where its connection stands, as the backend handed
    /// it over.
    pub connection: Arc<Capture>,
    /// Every state each channel a command was given was sent.
    pub channels: Arc<Mutex<std::collections::BTreeMap<u32, Vec<serde_json::Value>>>>,
    /// What a test does to this phone's connections to a paired host, when it was given the means.
    pub control: Option<Arc<LinkControl>>,
    /// What this device's link was asked and what each ask came to, as the device saw it.
    pub trace: Arc<LinkTrace>,
}

/// The inbox an `attention_read` answer carries: the answer is the owner's key and the host's result,
/// and a superseded answer carries no result.
pub fn inbox_of(reply: &serde_json::Value) -> &serde_json::Value {
    assert!(
        reply.get("key").is_some(),
        "an answer carries its key: {reply}"
    );
    &reply["result"]
}

/// The parameters of a read of the whole inbox's first page, as the page sends them.
pub fn inbox_read() -> serde_json::Value {
    serde_json::json!({ "params": {
        "session_id": null,
        "include_acknowledged": false,
        "max_items": "200",
        "after": null
    } })
}

/// The next active read to reach the hold the owner keeps after a read has its answer.
pub async fn next_read_hold(
    holds: &mut tokio::sync::mpsc::UnboundedReceiver<companion_tauri::contact::testing::ReadHold>,
) -> companion_tauri::contact::testing::ReadHold {
    tokio::time::timeout(WATCHDOG, holds.recv())
        .await
        .expect("a read reaches the hold")
        .expect("a hold")
}

/// Detaches blocking work from runtime shutdown. The caller bounds the receiver.
pub fn on_thread<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> tokio::task::JoinHandle<T> {
    let (answer, receiver) = tokio::sync::oneshot::channel();
    let runtime = tokio::runtime::Handle::current();
    std::thread::spawn(move || {
        let _entered = runtime.enter();
        let _ = answer.send(work());
    });
    tokio::spawn(async move { receiver.await.expect("the worker answered") })
}

impl Companion {
    /// Starts the backend on `parts`, with its records under `data`, answering confirmations
    /// through `ceremony` and pasting through `paste`.
    pub fn start(
        data: &std::path::Path,
        parts: Parts,
        ceremony: Arc<dyn kr_client::pairing::owner::Ceremony>,
        paste: Arc<dyn companion_tauri::pairing::IntakePlatform>,
    ) -> Self {
        Self::start_with_voice(
            data,
            parts,
            ceremony,
            paste,
            companion_tauri::voice::Calls::absent(),
            companion_tauri::account::AccountSlot::new(Box::new(|| {
                Box::pin(async { Err("no account runs in this suite".to_owned()) })
            })),
        )
    }

    /// Starts the backend as [`Self::start`] does, holding the voice calls `calls` and the account
    /// `account`.
    pub fn start_with_voice(
        data: &std::path::Path,
        mut parts: Parts,
        ceremony: Arc<dyn kr_client::pairing::owner::Ceremony>,
        paste: Arc<dyn companion_tauri::pairing::IntakePlatform>,
        calls: companion_tauri::voice::Calls,
        account: companion_tauri::account::AccountSlot,
    ) -> Self {
        use tauri::Listener as _;

        // The record stands outside whatever the test put the link behind, so it holds what the
        // device itself was told.
        let trace = LinkTrace::new();
        let behind = parts.link.take();
        let recorded = Arc::clone(&trace);
        parts.link = Some(Box::new(move |own, pool| {
            let link = match behind {
                Some(behind) => behind(own, pool),
                None => own,
            };
            Arc::new(TracedLink {
                inner: link,
                trace: recorded,
            }) as Arc<dyn kr_client::pairing::link::HostLink>
        }));

        let state = companion_tauri::AppState::new();
        state.keep_under(data);
        let channels: Arc<Mutex<std::collections::BTreeMap<u32, Vec<serde_json::Value>>>> =
            Arc::default();
        let heard_on_channels = Arc::clone(&channels);
        let told = Arc::new(Capture::default());
        let standing = Arc::new(Capture::default());
        let connection = Arc::new(Capture::default());
        let tap = {
            let (told, standing, connection) = (
                Arc::clone(&told),
                Arc::clone(&standing),
                Arc::clone(&connection),
            );
            companion_tauri::told::Tap::new(move |event, text| match event {
                companion_tauri::connection::CONNECTION_EVENT => connection.keep_text(text),
                companion_tauri::standing::STANDING_EVENT => standing.keep_text(text),
                companion_tauri::pairing::PAIRING_EVENT
                | companion_tauri::pairing::CONFIRMATIONS_EVENT => told.keep_text(text),
                // The settings views are read by the suite that starts the settings sync.
                companion_tauri::settings::SETTINGS_EVENT => {}
                other => panic!("the tap was handed {other}, which no capture keeps"),
            })
        };
        let builder = tauri::test::mock_builder()
            .manage(tap)
            .manage(state)
            .manage(calls)
            .manage(account)
            .manage(companion_tauri::agent::WorkerLinks::local())
            .channel_interceptor(move |_webview, callback, _index, body| {
                if let tauri::ipc::InvokeResponseBody::Json(json) = body {
                    let state: serde_json::Value =
                        serde_json::from_str(json).expect("a state the page reads");
                    heard_on_channels
                        .lock()
                        .expect("the record")
                        .entry(callback.0)
                        .or_default()
                        .push(state);
                }
                true
            })
            .invoke_handler(tauri::generate_handler![
                companion_tauri::commands::account_services,
                companion_tauri::commands::account_machines,
                companion_tauri::commands::account_machine_remove,
                companion_tauri::commands::question_read,
                companion_tauri::commands::question_answer,
                companion_tauri::commands::question_kept,
                companion_tauri::commands::device_drafts,
                companion_tauri::commands::device_draft_save,
                companion_tauri::commands::device_draft_retarget,
                companion_tauri::commands::device_draft_discard,
                companion_tauri::commands::device_draft_mark_removal,
                companion_tauri::commands::pairing_set_origin,
                companion_tauri::commands::pairing_view,
                companion_tauri::commands::pairing_start_code,
                companion_tauri::commands::pairing_paste,
                companion_tauri::commands::pairing_scan,
                companion_tauri::commands::pairing_scan_photo,
                companion_tauri::commands::pairing_keep_awake,
                companion_tauri::commands::pairing_start_read,
                companion_tauri::commands::pairing_stop,
                companion_tauri::commands::camera_access,
                companion_tauri::commands::app_open_settings,
                companion_tauri::commands::app_leave,
                companion_tauri::commands::owner_confirmations,
                companion_tauri::commands::owner_confirmation_review,
                companion_tauri::commands::setup_list,
                companion_tauri::commands::setup_ask,
                companion_tauri::commands::setup_cancel,
                companion_tauri::commands::setup_finish,
                companion_tauri::commands::revocation_view,
                companion_tauri::commands::revocation_revoke,
                companion_tauri::commands::hosts_use,
                companion_tauri::commands::hosts_forget,
                companion_tauri::commands::inbox_hosts,
                companion_tauri::commands::connection_state,
                companion_tauri::commands::connection_since,
                companion_tauri::commands::session_list,
                companion_tauri::commands::session_read,
                companion_tauri::commands::session_describe,
                companion_tauri::commands::session_close,
                companion_tauri::commands::session_open,
                companion_tauri::commands::session_leave,
                companion_tauri::commands::terminal_view_open,
                companion_tauri::commands::terminal_view_resize,
                companion_tauri::commands::terminal_view_move,
                companion_tauri::commands::terminal_view_input,
                companion_tauri::commands::terminal_view_close,
                companion_tauri::commands::terminal_view_launch_surface,
                companion_tauri::commands::terminal_view_launch,
                companion_tauri::commands::session_agents,
                companion_tauri::commands::session_conversation,
                companion_tauri::commands::agent_capabilities,
                companion_tauri::commands::agent_snapshot,
                companion_tauri::commands::agent_commands,
                companion_tauri::commands::agent_terminal_commands,
                companion_tauri::commands::agent_approval_inspect,
                companion_tauri::commands::agent_prompt_submit,
                companion_tauri::commands::agent_prompt_queue,
                companion_tauri::commands::agent_turn_steer,
                companion_tauri::commands::agent_turn_cancel,
                companion_tauri::commands::agent_approval_respond,
                companion_tauri::commands::plugin_action_invoke,
                companion_tauri::commands::agent_action_settle,
                companion_tauri::commands::action_read,
                companion_tauri::commands::action_cancel,
                companion_tauri::commands::history_page,
                companion_tauri::commands::session_images,
                companion_tauri::commands::question_settle,
                companion_tauri::commands::question_send_kept,
                companion_tauri::commands::link_item_view,
                companion_tauri::commands::link_item_open,
                companion_tauri::commands::link_item_dismiss,
                companion_tauri::commands::launch_surface,
                companion_tauri::commands::launch_commands_list,
                companion_tauri::commands::launch_commands_save,
                companion_tauri::commands::launch_commands_remove,
                companion_tauri::commands::draft_create,
                companion_tauri::commands::draft_add_attachment,
                companion_tauri::commands::attachment_upload,
                companion_tauri::commands::attachment_upload_bytes,
                companion_tauri::commands::uploads_open,
                companion_tauri::commands::upload_cancel,
                companion_tauri::commands::draft_end,
                companion_tauri::commands::draft_read,
                companion_tauri::commands::draft_remove_local,
                companion_tauri::commands::draft_set_text,
                companion_tauri::commands::host_info,
                companion_tauri::commands::attention_read,
                companion_tauri::commands::session_numbers,
                companion_tauri::commands::review_read,
                companion_tauri::commands::changeset_read,
                companion_tauri::commands::device_list,
                companion_tauri::commands::grant_held,
                companion_tauri::commands::voice_prepare,
                companion_tauri::commands::voice_context,
                companion_tauri::commands::voice_allow,
                companion_tauri::commands::voice_scope,
                companion_tauri::commands::voice_start,
                companion_tauri::commands::voice_stop,
                companion_tauri::commands::voice_set_muted,
                companion_tauri::commands::voice_call_state,
                companion_tauri::commands::voice_dismiss_start,
                companion_tauri::commands::settings_view,
                companion_tauri::commands::settings_devices_refresh,
                companion_tauri::commands::settings_device_share,
            ]);
        let app = companion_tauri::terminal::install(
            builder,
            companion_tauri::terminal::TerminalViews::local(),
        )
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .expect("an application");
        companion_tauri::contact::serve(app.handle());
        // The calls ask the application how this device is paired, as the application's own start
        // tells them.
        {
            use tauri::Manager as _;
            app.state::<companion_tauri::voice::Calls>()
                .know_pairings(companion_tauri::hosts::pairing_known(app.handle().clone()));
        }
        let window = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .expect("a window");
        let heard = Arc::new(Capture::default());
        for event in [
            companion_tauri::pairing::PAIRING_EVENT,
            companion_tauri::pairing::CONFIRMATIONS_EVENT,
        ] {
            let heard = Arc::clone(&heard);
            app.listen_any(event, move |published| heard.keep_text(published.payload()));
        }
        companion_tauri::start_pairing(
            app.handle(),
            data,
            parts,
            Arc::clone(&ceremony),
            ceremony,
            paste,
        )
        .expect("this computer opens as a device that pairs");
        Self {
            app,
            window,
            heard,
            told,
            answered: Arc::new(Capture::default()),
            standing,
            connection,
            channels,
            control: None,
            trace,
        }
    }

    /// The pairing and confirmations events the page was sent, and every answer. An event may be
    /// here twice, once as a listener heard it and once as the backend handed it over: the
    /// listener misses an event that is queued behind another emit, and the tap misses an emit
    /// that is not tapped.
    pub fn sent(&self) -> Vec<String> {
        let mut sent = self.heard.texts();
        sent.extend(self.told.texts());
        sent.extend(self.answered.texts());
        sent
    }

    /// This computer as a device, for what a test does around the page.
    pub fn device(&self) -> Arc<Device> {
        use tauri::Manager as _;
        self.app
            .state::<companion_tauri::AppState>()
            .device()
            .expect("opened")
    }

    /// Calls `command` with `body` as the page does, through the invoke path, and returns what the
    /// page receives: the command's answer, or its refusal. Both are kept with what the page was
    /// sent.
    pub fn call(
        &self,
        command: &str,
        body: serde_json::Value,
    ) -> Result<serde_json::Value, serde_json::Value> {
        assert!(
            companion_tauri::commands::NAMED_COMMANDS
                .iter()
                .any(|(name, _)| *name == command),
            "{command} is a command the application registers"
        );
        let answered = tokio::task::block_in_place(|| {
            tauri::test::get_ipc_response(
                &self.window,
                tauri::webview::InvokeRequest {
                    cmd: command.into(),
                    callback: tauri::ipc::CallbackFn(0),
                    error: tauri::ipc::CallbackFn(1),
                    url: BUNDLE.parse().expect("the bundle's address"),
                    body: tauri::ipc::InvokeBody::Json(body),
                    headers: Default::default(),
                    invoke_key: tauri::test::INVOKE_KEY.to_owned(),
                },
            )
        });
        match answered {
            Ok(answer) => {
                let answer: serde_json::Value =
                    answer.deserialize().expect("an answer the page can read");
                self.answered.keep(&answer);
                Ok(answer)
            }
            Err(refusal) => {
                self.answered.keep(&refusal);
                Err(refusal)
            }
        }
    }

    /// Calls `command` with `bytes` as its raw body and `headers` beside it, as the page hands a
    /// file over, and returns what the page receives.
    pub fn call_bytes(
        &self,
        command: &str,
        bytes: Vec<u8>,
        headers: &[(&str, &str)],
    ) -> Result<serde_json::Value, serde_json::Value> {
        self.call_with_body(command, tauri::ipc::InvokeBody::Raw(bytes), headers)
    }

    /// Calls `command` with `text` as its whole body, a JSON string, and `headers` beside it, as an
    /// Android phone hands a file over: its web view gives no raw body.
    pub fn call_text(
        &self,
        command: &str,
        text: &str,
        headers: &[(&str, &str)],
    ) -> Result<serde_json::Value, serde_json::Value> {
        self.call_with_body(
            command,
            tauri::ipc::InvokeBody::Json(serde_json::Value::String(text.to_owned())),
            headers,
        )
    }

    fn call_with_body(
        &self,
        command: &str,
        body: tauri::ipc::InvokeBody,
        headers: &[(&str, &str)],
    ) -> Result<serde_json::Value, serde_json::Value> {
        let mut map = tauri::http::HeaderMap::new();
        for (name, value) in headers {
            map.insert(
                tauri::http::HeaderName::from_bytes(name.as_bytes()).expect("a header name"),
                tauri::http::HeaderValue::from_str(value).expect("a header value"),
            );
        }
        let answered = tokio::task::block_in_place(|| {
            tauri::test::get_ipc_response(
                &self.window,
                tauri::webview::InvokeRequest {
                    cmd: command.into(),
                    callback: tauri::ipc::CallbackFn(0),
                    error: tauri::ipc::CallbackFn(1),
                    url: BUNDLE.parse().expect("the bundle's address"),
                    body,
                    headers: map,
                    invoke_key: tauri::test::INVOKE_KEY.to_owned(),
                },
            )
        });
        match answered {
            Ok(answer) => {
                let answer: serde_json::Value =
                    answer.deserialize().expect("an answer the page can read");
                self.answered.keep(&answer);
                Ok(answer)
            }
            Err(refusal) => {
                self.answered.keep(&refusal);
                Err(refusal)
            }
        }
    }

    /// Calls `command` as `call` does and keeps what the page receives as `call` keeps it, but waits
    /// for the answer at most `within`: a call that does not answer fails the case at its own bound.
    /// The call runs on a plain thread of its own and answers through a channel; at the bound the
    /// thread is left behind, and the end of the runtime does not wait for it.
    pub async fn call_within(
        &self,
        command: &str,
        body: serde_json::Value,
        within: Duration,
    ) -> Result<serde_json::Value, serde_json::Value> {
        let answered = tokio::time::timeout(within, self.start_call(command, body))
            .await
            .unwrap_or_else(|_| panic!("{command} answers within {within:?}"))
            .expect("the call ran");
        match &answered {
            Ok(answer) => self.answered.keep(answer),
            Err(refusal) => self.answered.keep(refusal),
        }
        answered
    }

    /// Starts `command` as `call` makes it, and returns at once with what will answer: the call
    /// goes on while the test does something else, as a page's call does.
    pub fn start_call(
        &self,
        command: &str,
        body: serde_json::Value,
    ) -> tokio::task::JoinHandle<Result<serde_json::Value, serde_json::Value>> {
        let window = self.window.clone();
        let command = command.to_owned();
        on_thread(move || invoke(&window, command, body))
    }

    /// Every state `channel` has been sent so far.
    pub fn states(&self, channel: u32) -> Vec<serde_json::Value> {
        self.channels
            .lock()
            .expect("the record")
            .get(&channel)
            .cloned()
            .unwrap_or_default()
    }

    /// Waits until a state `channel` was sent satisfies `until`, and returns it.
    pub async fn state_where(
        &self,
        channel: u32,
        until: impl Fn(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        tokio::time::timeout(WATCHDOG, async {
            loop {
                if let Some(state) = self.states(channel).iter().find(|state| until(state)) {
                    return state.clone();
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "no state on channel {channel} within the watchdog; it was sent {:?}",
                self.states(channel)
            )
        })
    }

    /// Asks for the pairing screen's state until `until` accepts it, as the page would read it.
    ///
    /// An attempt that has ended gets nowhere more, so a state `until` does not accept that says
    /// it ended fails the case there and then, with the words the attempt ended with, and not
    /// after the watchdog. A watchdog that runs out says the states the screen went through and
    /// when, the device's own state, and what the device's link was asked for in the time of the
    /// wait and what each ask came to, and never the verification value.
    pub async fn reached(&self, until: impl Fn(&serde_json::Value) -> bool) -> serde_json::Value {
        self.try_reached(WATCHDOG, until)
            .await
            .unwrap_or_else(|report| panic!("{report}"))
    }

    /// As [`Self::reached`], for a wait of at most `bound`: a wait that runs out is returned as the
    /// report that [`Self::reached`] fails with.
    pub async fn try_reached(
        &self,
        bound: Duration,
        until: impl Fn(&serde_json::Value) -> bool,
    ) -> Result<serde_json::Value, String> {
        let began = std::time::Instant::now();
        let mut reads = 0_usize;
        let mut seen: Vec<(String, u128)> = Vec::new();
        let waited = tokio::time::timeout(bound, async {
            loop {
                let view = self
                    .call("pairing_view", serde_json::json!({}))
                    .expect("the pairing screen's state");
                reads += 1;
                if until(&view["state"]) {
                    return view;
                }
                assert!(
                    view["state"]["state"] != "ended",
                    "the attempt ended before it got there: {} ({:?}); recent link calls relative to the start of the wait: {}",
                    view["state"],
                    self.device().view().state,
                    self.trace.recent(began)
                );
                let name = view["state"]["state"].as_str().unwrap_or("?");
                if seen.last().is_none_or(|(last, _)| last != name) {
                    seen.push((name.to_owned(), began.elapsed().as_millis()));
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await;
        waited.map_err(|_| {
            let states = seen
                .iter()
                .rev()
                .take(32)
                .rev()
                .map(|(name, at)| format!("{name}@{at}"))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "the attempt did not get there within the watchdog: the screen was read {reads} \
                 times; its states, each with the milliseconds since the wait began at which it was \
                 first seen, were [{states}]; the device's own state is {:?}; {}",
                self.device().view().state,
                self.trace.since(began)
            )
        })
    }

    /// Asks for the owner confirmations until one `matching` accepts is listed, and returns it.
    pub async fn listed(&self, matching: impl Fn(&serde_json::Value) -> bool) -> serde_json::Value {
        tokio::time::timeout(WATCHDOG, async {
            loop {
                let view = self
                    .call("owner_confirmations", serde_json::json!({}))
                    .expect("the confirmations");
                if let Some(request) = view["requests"]
                    .as_array()
                    .and_then(|requests| requests.iter().find(|request| matching(request)))
                {
                    return request.clone();
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("the owner device lists the request")
    }
}

/// The name a test's device offers a host.
pub fn a_name() -> kr_protocol::pairing::DeviceName {
    kr_protocol::pairing::DeviceName::new("a test computer").expect("a name")
}

/// The parts a test's device is made of: secrets in `secrets`, rooms through `room`, endpoints on
/// loopback, and this boot's clock.
pub fn parts(secrets: Arc<dyn SecretStore>, room: Arc<dyn CandidateRoom>) -> Parts {
    Parts {
        secrets,
        name: a_name(),
        room,
        bind: Some(loopback()),
        clock: Arc::new(DeviceClock::current().expect("a clock")),
        link: None,
        managed: None,
        leases: None,
    }
}

/// A ceremony nobody is asked: these devices own nothing.
pub struct NoOwner;

impl Ceremony for NoOwner {
    fn kind(&self) -> CeremonyKind {
        CeremonyKind::TouchId
    }

    fn verify<'a>(&'a self, _reason: &'a str, _within: Duration) -> BoxFuture<'a, CeremonyOutcome> {
        Box::pin(async { CeremonyOutcome::NotConfirmed })
    }
}

/// This computer as a phone: its backend, the pasteboard the person copies an invitation to, the
/// secret store its keys live in and the directory its records live in.
pub struct Phone {
    pub companion: Companion,
    pub paste: Arc<StubIntake>,
    pub secrets: Arc<dyn SecretStore>,
    pub room: Arc<dyn CandidateRoom>,
    pub data: tempfile::TempDir,
}

/// A phone that has paired with nothing.
pub fn unpaired_phone(host: &Host) -> Phone {
    let data = tempfile::tempdir().expect("a directory");
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let room: Arc<dyn CandidateRoom> = Arc::new(host.room.clone());
    let paste = StubIntake::holding("", false);
    let companion = Companion::start(
        data.path(),
        parts(Arc::clone(&secrets), Arc::clone(&room)),
        Arc::new(NoOwner),
        Arc::clone(&paste) as Arc<dyn companion_tauri::pairing::IntakePlatform>,
    );
    Phone {
        companion,
        paste,
        secrets,
        room,
        data,
    }
}

/// A room that serves nothing: a phone made with it can pair with no host.
struct NoRoom;

impl CandidateRoom for NoRoom {
    fn open<'a>(
        &'a self,
        origin: &'a kr_protocol::pairing::RendezvousOrigin,
        _locator: &'a kr_protocol::pairing::Locator,
    ) -> BoxFuture<
        'a,
        Result<kr_client::pairing::room::RoomSocket, kr_client::pairing::room::RoomError>,
    > {
        Box::pin(async move {
            Err(kr_client::pairing::room::RoomError::Unreachable {
                origin: origin.as_str().to_owned(),
                reason: "a test room that serves nothing".to_owned(),
            })
        })
    }
}

/// A phone that has no host to reach and nothing to pair with: its backend is up and its keeper is
/// started by no one, so a case can run a keeper of its own against it.
pub fn hostless_phone() -> Phone {
    let data = tempfile::tempdir().expect("a directory");
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let room: Arc<dyn CandidateRoom> = Arc::new(NoRoom);
    let paste = StubIntake::holding("", false);
    let companion = Companion::start(
        data.path(),
        parts(Arc::clone(&secrets), Arc::clone(&room)),
        Arc::new(NoOwner),
        Arc::clone(&paste) as Arc<dyn companion_tauri::pairing::IntakePlatform>,
    );
    Phone {
        companion,
        paste,
        secrets,
        room,
        data,
    }
}

/// `phone` paired with `host` as a device holding `rights`, by a direct invitation the person
/// pastes and the host's owner approves.
pub async fn pair(phone: &Phone, host: &Host, owner: &DeviceKeys, rights: &[ActionRight]) {
    pair_under(phone, host, owner, proposal(rights)).await;
}

/// `phone` paired with `host` under the grant `proposed`, by a direct invitation the person pastes
/// and the host's owner approves.
pub async fn pair_under(
    phone: &Phone,
    host: &Host,
    owner: &DeviceKeys,
    proposed: kr_protocol::pairing::ProposedGrant,
) {
    let awaiting = awaiting_under(phone, host, owner, proposed).await;
    awaiting.approved(phone, host, owner).await;
}

/// A device that waits for the owner's approval of a direct invitation, and the invitation.
pub struct Awaiting {
    invitation_id: kr_protocol::ids::InvitationId,
}

impl Awaiting {
    /// The owner approves, and the device ends paired.
    pub async fn approved(self, phone: &Phone, host: &Host, owner: &DeviceKeys) {
        self.approved_without_waiting(host, owner).await;
        phone
            .companion
            .reached(|state| state["state"] == "paired")
            .await;
    }

    /// The owner approves, and nothing more is waited for.
    pub async fn approved_without_waiting(self, host: &Host, owner: &DeviceKeys) {
        let mut client = host.client().await;
        calls::confirm_candidate(
            host.environment_id,
            &mut client,
            self.invitation_id,
            &Signer::OwnerDevice(owner),
        )
        .await
        .expect("the owner approves");
    }
}

/// `phone` pasted a direct invitation for `host` under the grant `proposed` and waits for the
/// owner, who has not decided.
pub async fn awaiting_under(
    phone: &Phone,
    host: &Host,
    owner: &DeviceKeys,
    proposed: kr_protocol::pairing::ProposedGrant,
) -> Awaiting {
    let invitation_id = invited_under(phone, host, owner, proposed).await;
    phone
        .companion
        .reached(|state| state["state"] == "awaiting_approval")
        .await;
    Awaiting { invitation_id }
}

/// `phone` pasted a direct invitation for `host` under the grant `proposed` and started to pair,
/// and nothing more is waited for: the invitation's identifier.
pub async fn invited_under(
    phone: &Phone,
    host: &Host,
    owner: &DeviceKeys,
    proposed: kr_protocol::pairing::ProposedGrant,
) -> kr_protocol::ids::InvitationId {
    let mut client = host.client().await;
    let signer = Signer::OwnerDevice(owner);
    let invited = calls::invite_direct(
        host.environment_id,
        &mut client,
        InviteGrantKind::SessionInvitation,
        &proposed,
        &signer,
    )
    .await
    .expect("a direct invitation");
    let InviteEntry::Direct { qr_text } = &invited.entry else {
        panic!("a direct invitation");
    };
    phone.paste.copy(qr_text.as_str(), false);
    let companion = &phone.companion;
    companion
        .call_within("pairing_paste", json!({}), WATCHDOG)
        .await
        .expect("the invitation is read");
    companion
        .call_within("pairing_start_read", json!({}), WATCHDOG)
        .await
        .expect("pairing starts");
    invited.invitation_id
}

/// A phone paired with `host` as a device holding `rights`.
pub async fn phone_paired_with(host: &Host, owner: &DeviceKeys, rights: &[ActionRight]) -> Phone {
    let phone = unpaired_phone(host);
    pair(&phone, host, owner, rights).await;
    phone
}

/// Pauses inside the network writer's admission callback. The writer checks
/// once on entry, then for the length prefix and again for the payload.
pub struct WriterHold {
    method: kr_protocol::method::Method,
    admission: usize,
    reached: tokio::sync::Notify,
    release: (
        std::sync::mpsc::Sender<()>,
        Mutex<std::sync::mpsc::Receiver<()>>,
    ),
    pub written: Mutex<Option<(kr_client::transport::SendOutcome, bool)>>,
}

impl WriterHold {
    pub fn install(
        control: &LinkControl,
        method: kr_protocol::method::Method,
        admission: usize,
    ) -> &Self {
        let (tx, rx) = std::sync::mpsc::channel();
        control.setup_writer.get_or_init(|| Self {
            method,
            admission,
            reached: tokio::sync::Notify::new(),
            release: (tx, Mutex::new(rx)),
            written: Mutex::new(None),
        })
    }

    pub async fn reached(&self) {
        tokio::time::timeout(WATCHDOG, self.reached.notified())
            .await
            .expect("writer admission");
    }

    pub fn release(&self) {
        self.release.0.send(()).expect("release writer");
    }

    fn pause(&self) {
        self.reached.notify_one();
        self.release
            .1
            .lock()
            .expect("writer")
            .recv_timeout(WATCHDOG)
            .expect("writer released");
    }
}

#[cfg(target_os = "linux")]
type PromptFilter = Box<dyn Fn(&ControlFrame) -> Option<ControlFrame> + Send + Sync>;

/// What a test does to the connections a phone makes to its host: holds them until it says, makes
/// them fail as a host that cannot be reached does, or makes the host refuse them at admission.
#[derive(Default)]
pub struct LinkControl {
    /// Pause delivery after the controller has answered a bind.
    pub next_bind_reply: Mutex<Option<Arc<tokio::sync::Notify>>>,
    pub next_review_reply: Mutex<Option<Arc<tokio::sync::Notify>>>,
    pub next_text_reply: Mutex<Option<Arc<tokio::sync::Notify>>>,
    pub without_clear: std::sync::atomic::AtomicBool,
    pub discard_frames: Mutex<Vec<kr_protocol::envelope::MutationRequest>>,
    pub setup_writer: OnceLock<WriterHold>,
    #[cfg(target_os = "linux")]
    pub prompt_filter: OnceLock<PromptFilter>,
    pub next_prompt_reply: Mutex<Option<Arc<tokio::sync::Notify>>>,
    pub next_action_reply: Mutex<Option<Arc<tokio::sync::Notify>>>,
    pub setup_spends: Mutex<Vec<kr_protocol::ids::ActionId>>,
    pub hide_setup: std::sync::atomic::AtomicBool,
    pub draft_revision_main_only: OnceLock<kr_protocol::ids::ConnectionId>,
    pub setup_busy: std::sync::atomic::AtomicBool,
    pub setup_clock: std::sync::OnceLock<Arc<kr_pairing::platform::TestClock>>,
    pub account: std::sync::OnceLock<
        tokio::sync::watch::Receiver<kr_client::services::account::AccountStatus>,
    >,
    pub lease_lost: std::sync::atomic::AtomicBool,
    /// How many times the device dialled a host, paired or not.
    dials: std::sync::atomic::AtomicUsize,
    /// How many connections to a paired host were asked for.
    asked: std::sync::atomic::AtomicUsize,
    /// When each of them was asked for.
    asked_at: Mutex<Vec<std::time::Instant>>,
    /// How many of them each host was asked for.
    asked_of: Mutex<std::collections::BTreeMap<kr_protocol::scalars::EndpointKey, usize>>,
    /// The pool that the connections of the device this governs stand on.
    pool: Mutex<Option<Arc<kr_client::pairing::link::EndpointPool>>>,
    /// What a case looks at when the link is told to forget a host, before the link goes on.
    forgetting: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    state: Mutex<LinkState>,
    /// Told each time a connection has presented its lease.
    presentations: tokio::sync::Notify,
    /// Told when the connections held after their presentation are let go.
    released: tokio::sync::Notify,
    /// Told when a request is held before it is sent, and when it is let go.
    request_arrived: tokio::sync::Notify,
    request_released: tokio::sync::Notify,
    /// Told each time an answer from a host has been read.
    answers: tokio::sync::Notify,
    /// How many held requests have been let go and have since been carried or withheld, and told
    /// each time.
    requests_passed: std::sync::atomic::AtomicUsize,
    request_passes: tokio::sync::Notify,
    /// How many connections a device made through this control were closed by their owner.
    closed: std::sync::atomic::AtomicUsize,
    /// How many pre-authorisation surfaces the device opened.
    surfaces: std::sync::atomic::AtomicUsize,
    /// Whether the first surface answers nothing more: an answer it has not given is withheld, and
    /// so is one that has been read.
    first_surface_silent: std::sync::atomic::AtomicBool,
    /// How many status questions the host did not answer, how many of those it refused, and how
    /// many it answered.
    statuses_failed: std::sync::atomic::AtomicUsize,
    statuses_refused: std::sync::atomic::AtomicUsize,
    statuses_answered: std::sync::atomic::AtomicUsize,
}

/// A change a case makes to the voice result that carries a challenge.
type ChallengeChange = Arc<
    dyn Fn(&mut kr_protocol::voice::VoiceDelegateResult, &kr_protocol::voice::VoiceDelegateParams)
        + Send
        + Sync,
>;

/// What an answer becomes: the outcome the host gave, and the outcome the caller is handed.
#[derive(Clone)]
struct AnswerChange(
    Arc<dyn Fn(&kr_protocol::envelope::Outcome) -> kr_protocol::envelope::Outcome + Send + Sync>,
);

impl std::fmt::Debug for AnswerChange {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("AnswerChange")
    }
}

#[derive(Default)]
struct LinkState {
    holding: bool,
    /// Whether the connections the application makes for the host in use are held, and the ones a
    /// test makes by [`as_a_visit`] are not.
    holding_own: bool,
    unreachable: bool,
    /// The host whose connections are held once the device endpoint has taken the host in, before the
    /// caller is given the connection, and what is told each time one is held.
    holding_dialled: Option<(
        kr_protocol::scalars::EndpointKey,
        std::sync::mpsc::Sender<()>,
    )>,
    /// The connections held that way, each let go by its sender.
    dialled_waiting: Vec<tokio::sync::oneshot::Sender<()>>,
    /// Whether a connection that is let through is ended as it is made, as a network that drops it
    /// at once does.
    ending: bool,
    refusing: Option<kr_protocol::error::ErrorCode>,
    /// The code the host refuses the connection with after it is admitted, as an error with
    /// request identifier zero that ends the connection, as a host does that cannot take another.
    refusing_connection: Option<kr_protocol::error::ErrorCode>,
    /// The method whose next answer is read as the host's refusal of the connection it comes on, and
    /// the code of that refusal: once.
    refusing_the_answer_to: Option<(String, kr_protocol::error::ErrorCode)>,
    /// The method of the requests the host refuses, on any connection to it, and its refusal: the
    /// connection is admitted and every other request is answered.
    refusing_request: Option<(String, kr_protocol::error::ProtocolError)>,
    /// The method of the requests whose answer reaches the caller as a frame that breaks the
    /// bytes' own rules, on any connection to the host: the host acts on each, and the read of the
    /// frame fails.
    breaking_the_bytes_of_the_answer_to: Option<String>,
    /// The method of the requests whose answer is lost: each is sent to the host, which acts on it,
    /// and the connection then fails for the caller as one that ended.
    losing_answer_to: Option<String>,
    /// How many requests of that method are sent whole before the answers begin to be lost.
    losing_answer_after: usize,
    /// Whether only the request after the first `losing_answer_after` is answered by loss.
    losing_only_one: bool,
    /// What to do to the host's next answer that is a challenge for a spoken request's
    /// confirmation, once: the host answers, and the caller is handed the answer as this changed it.
    altering_challenge: Option<ChallengeChange>,
    /// A change to make to the next result that says a request was performed, once.
    altering_performed: Option<ChallengeChange>,
    /// The parameters of the latest `voice.delegate` sent, which a change to a challenge is made
    /// beside: what the digest it carries is computed over.
    delegate_params: Option<kr_protocol::voice::VoiceDelegateParams>,
    /// Whether the next `voice.delegate` is answered with a receipt, as a host that held the action
    /// and said no more would, and not with the method's result.
    receipting_delegate: bool,
    /// Whether the next `voice.delegate` is answered as a host that took the action and did not
    /// dispatch it would answer, with an admission in place of the performed result.
    admitting_delegate: bool,
    /// Whether the next answer to a `session.read` is for another session than the one asked for,
    /// as a host at fault would give.
    answering_read_for_another: bool,
    /// Whether the next answer to a `voice.control` heartbeat is a refusal that the host holds no
    /// such call, as a host that does not know the call for this device would give.
    answering_control_unknown: bool,
    /// The connections made so far, to be ended by [`LinkControl::end_live_connections`].
    live: Vec<std::sync::Weak<Tapped>>,
    /// The method of the requests whose answer is replaced, and what replaces it: the host
    /// answers, and the caller is handed something else.
    garbling_answer_to: Option<(String, AnswerChange)>,
    /// What the result in the answer to each method becomes, by method: the host answers what it
    /// answers, and the caller is handed the change of it.
    changing_answers: std::collections::BTreeMap<String, AnswerChange>,
    /// How many requests and mutations of each method were sent to a host, on any connection.
    sent: std::collections::BTreeMap<String, usize>,
    /// Which connections sent a request or a mutation of each method, each by the number it was
    /// asked for under.
    carriers: std::collections::BTreeMap<String, std::collections::BTreeSet<usize>>,
    /// The action each mutation sent to a host was sent under, by method, in the order sent.
    sent_actions: std::collections::BTreeMap<String, Vec<String>>,
    last_grant: std::collections::BTreeMap<String, Option<kr_protocol::ids::GrantId>>,
    /// Whether a connection to a host whose grant answers to an organisation is held the moment its
    /// lease has been presented, before anything else is done on it.
    holding_presented: bool,
    /// How many connections to such a host have presented their lease.
    presented: usize,
    /// What every presentation fails with, when it does.
    failing_presentation: Option<kr_client::organisation::LeaseStop>,
    /// Whether a connection goes on whatever the host says of the lease it was given, as to a host
    /// that needs none.
    ignoring_presentation: bool,
    /// The method of the next request or mutation, on any connection, that is held before it is
    /// sent, once that many of the method have been carried to the host, and whether one is held
    /// now.
    holding_request: Option<(String, usize)>,
    request_held: bool,
    /// How many answers to requests and mutations of each method were read from a host, on any
    /// connection, whoever was still waiting for them.
    answered: std::collections::BTreeMap<String, usize>,
    waiting: Vec<Option<tokio::sync::oneshot::Sender<()>>>,
}

impl LinkControl {
    /// A control that lets every connection through.
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// From now on the first pre-authorisation surface answers no question, as a connection that
    /// went quiet would, whatever the host says to it.
    pub fn silence_the_first_surface(&self) {
        self.first_surface_silent
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// How many pre-authorisation surfaces the device has opened.
    pub fn surfaces_opened(&self) -> usize {
        self.surfaces.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many status questions the host did not answer.
    pub fn statuses_failed(&self) -> usize {
        self.statuses_failed
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many status questions the host refused in a frame the device read.
    pub fn statuses_refused(&self) -> usize {
        self.statuses_refused
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many status questions the host answered, on a surface that was not silent.
    pub fn statuses_answered(&self) -> usize {
        self.statuses_answered
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Holds each connection asked for from now on until the test releases it.
    pub fn hold(&self) {
        self.state.lock().expect("the record").holding = true;
    }

    /// Holds each connection the application makes for the host in use from now on, as it
    /// reconnects, until the test releases it; a connection made by [`as_a_visit`] is let through.
    pub fn hold_own(&self) {
        self.state.lock().expect("the record").holding_own = true;
    }

    /// Lets connections through again. Those held stay held until released.
    pub fn stop_holding(&self) {
        self.state.lock().expect("the record").holding = false;
    }

    /// Runs `look` each time the link is told to forget a host, at that call and before the link
    /// forgets it: what the case reads in `look` is what stands when the endpoint is asked.
    pub fn at_the_forget(&self, look: impl Fn() + Send + Sync + 'static) {
        *self.forgetting.lock().expect("the record") = Some(Arc::new(look));
    }

    /// Holds the next dial of `host` that holds the host's lock in the device endpoint, has decided
    /// on its pairing and is about to introduce the host, until the hold is released.
    ///
    /// # Panics
    ///
    /// Panics when the control governs no device.
    pub fn hold_next_introduce_of(
        &self,
        host: &kr_protocol::scalars::EndpointKey,
    ) -> kr_client::pairing::link::IntroduceHold {
        self.pool
            .lock()
            .expect("the record")
            .as_ref()
            .expect("the control governs a device")
            .hold_next_introduce_of(host)
    }

    /// Asks the device's endpoint for the host `host` names, as the pairing that record is, as the
    /// dial of a visit that began under the record does: what such a visit asks of the endpoint
    /// after the record is gone.
    ///
    /// # Errors
    ///
    /// Returns why the endpoint refused the host.
    ///
    /// # Panics
    ///
    /// Panics when the control governs no device.
    pub async fn dial_as(
        &self,
        host: &kr_client::pairing::paired::PairedHost,
    ) -> Result<(), kr_client::pairing::link::LinkError> {
        let pool = self
            .pool
            .lock()
            .expect("the record")
            .clone()
            .expect("the control governs a device");
        pool.endpoint(
            &host.network_config,
            &host.host_endpoint_id,
            kr_client::pairing::link::Standing::Paired(host.device_id),
        )
        .await
        .map(|_| ())
    }

    /// Holds each connection to `host` once the device endpoint has taken the host in and the
    /// connection is made, before the caller is given it, until [`Self::release_dialled`]. The
    /// receiver is told each time a connection arrives at the hold.
    pub fn hold_dialled(
        &self,
        host: kr_protocol::scalars::EndpointKey,
    ) -> std::sync::mpsc::Receiver<()> {
        let (told, arrivals) = std::sync::mpsc::channel();
        self.state.lock().expect("the record").holding_dialled = Some((host, told));
        arrivals
    }

    /// Lets go the connections held by [`Self::hold_dialled`] and holds no more.
    pub fn release_dialled(&self) {
        let waiting = {
            let mut state = self.state.lock().expect("the record");
            state.holding_dialled = None;
            std::mem::take(&mut state.dialled_waiting)
        };
        for sender in waiting {
            let _ = sender.send(());
        }
    }

    /// How many connections have been asked for `host`, held ones included.
    pub fn asked_of(&self, host: &kr_protocol::scalars::EndpointKey) -> usize {
        self.asked_of
            .lock()
            .expect("the record")
            .get(host)
            .copied()
            .unwrap_or(0)
    }

    /// How many connections were closed by their owner.
    pub fn closed(&self) -> usize {
        self.closed.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many times the device dialled a host, paired or not: an attempt that is taken up again
    /// dials its host before anything else.
    pub fn dialled(&self) -> usize {
        self.dials.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many connections have been asked for, held ones included.
    pub fn asked(&self) -> usize {
        self.asked.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// When the connections asked for since `since` were asked for, with the last one before it,
    /// each against `since`. It records when a try began, not when it ended or what it came to: a
    /// long gap between two entries is a slow try or a long delay, and the connection's own reason
    /// says what the last try came to.
    pub fn tries_since(&self, since: std::time::Instant) -> String {
        let asked_at = self.asked_at.lock().expect("the record");
        let from = asked_at.iter().rposition(|at| *at < since).unwrap_or(0);
        let seen: Vec<String> = asked_at[from..]
            .iter()
            .map(|at| {
                if *at >= since {
                    format!("+{:.2?}", at.duration_since(since))
                } else {
                    format!("-{:.2?}", since.duration_since(*at))
                }
            })
            .collect();
        if seen.is_empty() {
            "no try was asked for".to_owned()
        } else {
            format!(
                "tries asked for, against the wait's start: [{}]",
                seen.join(", ")
            )
        }
    }

    /// The relays in the device's one endpoint's relay map now, as the pool the connections stand
    /// on holds them: none before the device has dialled a host.
    ///
    /// # Panics
    ///
    /// Panics when the control governs no device.
    pub async fn relay_urls(&self) -> std::collections::BTreeSet<String> {
        let pool = self
            .pool
            .lock()
            .expect("the record")
            .clone()
            .expect("the control governs a device");
        pool.relay_urls()
            .await
            .into_iter()
            .map(|url| url.to_string())
            .collect()
    }

    /// How many connections are held now.
    pub fn held(&self) -> usize {
        self.state
            .lock()
            .expect("the record")
            .waiting
            .iter()
            .filter(|each| each.is_some())
            .count()
    }

    /// Releases the held connection that was asked for `index`th among the held ones (counting
    /// from 0).
    pub fn release(&self, index: usize) {
        let sender = self
            .state
            .lock()
            .expect("the record")
            .waiting
            .get_mut(index)
            .and_then(Option::take);
        if let Some(sender) = sender {
            let _ = sender.send(());
        }
    }

    /// Releases every held connection.
    pub fn release_all(&self) {
        let waiting: Vec<_> = self
            .state
            .lock()
            .expect("the record")
            .waiting
            .iter_mut()
            .filter_map(Option::take)
            .collect();
        for sender in waiting {
            let _ = sender.send(());
        }
    }

    /// Makes every connection fail as one to a host that cannot be reached does, or stops that.
    pub fn unreachable(&self, down: bool) {
        self.state.lock().expect("the record").unreachable = down;
    }

    /// Makes every connection that is let through end as it is made, or stops that. The caller finds
    /// a connection that is closed: its first send or read fails.
    pub fn end_connections(&self, ending: bool) {
        self.state.lock().expect("the record").ending = ending;
    }

    /// Makes the host refuse every connection at admission with `code`, or stops that.
    pub fn refuse(&self, code: Option<kr_protocol::error::ErrorCode>) {
        self.state.lock().expect("the record").refusing = code;
    }

    /// Makes the host refuse every connection it admits from now on with `code`, as an error with
    /// request identifier zero that ends the connection, or stops that. The connection is made, and
    /// its first read is answered with the refusal, as a host answers that cannot take another.
    /// Connections made before stay as they are.
    pub fn refuse_the_connection(&self, code: Option<kr_protocol::error::ErrorCode>) {
        self.state.lock().expect("the record").refusing_connection = code;
    }

    /// Makes the host answer the next request of `method`, on any connection to it, as it answers
    /// when it refuses the connection that request comes on: with an error of request identifier
    /// zero, which the connection's session keeps and answers every call with. The connections made
    /// before are the ones it reaches, and it happens once. The connection is not closed here: what
    /// the application does about it is what a case looks at.
    pub fn refuse_the_connection_at_the_next(
        &self,
        method: kr_protocol::method::Method,
        code: kr_protocol::error::ErrorCode,
    ) {
        self.state
            .lock()
            .expect("the record")
            .refusing_the_answer_to = Some((method.as_str().to_owned(), code));
    }

    /// Makes the host refuse every request of `method`, on any connection to it, with `refusal`, or
    /// stops that. The connection is admitted and the other requests are answered.
    pub fn refuse_request(
        &self,
        refusal: Option<(
            kr_protocol::method::Method,
            kr_protocol::error::ProtocolError,
        )>,
    ) {
        self.state.lock().expect("the record").refusing_request =
            refusal.map(|(method, refusal)| (method.as_str().to_owned(), refusal));
    }

    /// Makes the read of the answer to every request of `method`, on any connection to the host,
    /// fail with the error that the transport gives for a frame that breaks the bytes' own rules:
    /// the answer itself decodes, and the error is made here, so the connection ends for the
    /// caller. Or stops that.
    pub fn break_the_bytes_of_the_answer_to(&self, method: Option<kr_protocol::method::Method>) {
        self.state
            .lock()
            .expect("the record")
            .breaking_the_bytes_of_the_answer_to = method.map(|method| method.as_str().to_owned());
    }

    /// Makes the answer to every request of `method`, on any connection to the host, lost: it is
    /// sent and the host acts on it, and the caller is told the connection ended. Or stops that.
    pub fn lose_the_answer_to(&self, method: Option<kr_protocol::method::Method>) {
        self.state.lock().expect("the record").losing_answer_to =
            method.map(|method| method.as_str().to_owned());
    }

    /// As [`Self::lose_the_answer_to`], for the requests after the first `skip` of that method:
    /// those are answered, and the ones after them are not.
    pub fn lose_the_answer_to_after(&self, skip: usize, method: kr_protocol::method::Method) {
        let mut state = self.state.lock().expect("the record");
        state.losing_answer_to = Some(method.as_str().to_owned());
        state.losing_answer_after = skip;
        state.losing_only_one = false;
    }

    /// As [`Self::lose_the_answer_to_after`], for the one request after the first `skip` of that
    /// method alone: the ones after it are answered, whenever they are sent.
    pub fn lose_only_the_answer_after(&self, skip: usize, method: kr_protocol::method::Method) {
        let mut state = self.state.lock().expect("the record");
        state.losing_answer_to = Some(method.as_str().to_owned());
        state.losing_answer_after = skip;
        state.losing_only_one = true;
    }

    /// Changes the next challenge the host answers a spoken request with, once, before the caller
    /// reads it: the host issued what it issued and the caller is handed `change` of it, given the
    /// parameters of the request it answers.
    pub fn change_the_next_challenge(
        &self,
        change: impl Fn(
            &mut kr_protocol::voice::VoiceDelegateResult,
            &kr_protocol::voice::VoiceDelegateParams,
        ) + Send
        + Sync
        + 'static,
    ) {
        self.state.lock().expect("the record").altering_challenge = Some(Arc::new(change));
    }

    /// Changes the next result that says a spoken request was performed, once, before the caller
    /// reads it: the host performed what it performed and the caller is handed `change` of its
    /// result, given the parameters of the request it answers.
    pub fn change_the_next_performed_result(
        &self,
        change: impl Fn(
            &mut kr_protocol::voice::VoiceDelegateResult,
            &kr_protocol::voice::VoiceDelegateParams,
        ) + Send
        + Sync
        + 'static,
    ) {
        self.state.lock().expect("the record").altering_performed = Some(Arc::new(change));
    }

    /// Answers the next `voice.delegate` with a receipt for its action, as a host that held the
    /// action and said no more would, in place of the method's result: the host acts on the request
    /// all the same, and the caller is handed the receipt.
    pub fn answer_the_next_delegation_with_a_receipt(&self) {
        self.state.lock().expect("the record").receipting_delegate = true;
    }

    /// Answers the next `voice.delegate` as a host that took the action and did not dispatch it
    /// would: the host reads the request and acts on it for real, and the caller is handed an
    /// admission of the action in place of the result. The host's own grammar reads no request that
    /// it admits and does not perform, so this is the one way a case gives a call that answer.
    pub fn answer_the_next_delegation_as_admitted(&self) {
        self.state.lock().expect("the record").admitting_delegate = true;
    }

    /// Makes the next answer to a `voice.control` heartbeat, once, a refusal that the host holds no
    /// such call, as a host that does not know the call for this device gives, whether or not it
    /// still holds the call.
    pub fn answer_the_next_control_as_unknown_call(&self) {
        self.state
            .lock()
            .expect("the record")
            .answering_control_unknown = true;
    }

    /// Ends every connection made so far, as a network that drops them would: the next send or read
    /// on each fails. Connections made afterwards are not touched.
    pub fn end_live_connections(&self) {
        let live = std::mem::take(&mut self.state.lock().expect("the record").live);
        for connection in live.iter().filter_map(std::sync::Weak::upgrade) {
            kr_client::transport::ControlTransport::close(&*connection);
        }
    }

    /// Makes every connection made so far write no more while it stands, as a local link whose
    /// peer went from under a write: a frame offered to one is withheld, none of it having gone,
    /// and `can_send` says that nothing can be written. The connection is not closed, so nothing
    /// that reads it learns of an end. Connections made afterwards are not touched.
    pub fn lose_the_write_side_of_live_connections(&self) {
        let live = self.state.lock().expect("the record").live.clone();
        for connection in live.iter().filter_map(std::sync::Weak::upgrade) {
            connection
                .write_side_lost
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Makes the next answer to a `session.read`, once, a read of another session than the one
    /// asked for: the host answers, and the caller is handed the answer with that session's
    /// identity replaced by a session the caller did not ask about.
    pub fn answer_the_next_session_read_for_another_session(&self) {
        self.state
            .lock()
            .expect("the record")
            .answering_read_for_another = true;
    }

    /// Makes the answer to every request of `method`, on any connection to the host, a result that
    /// is no result of that method: the host answers, and what the caller is handed cannot be read
    /// as the method's result. Or stops that.
    pub fn garble_the_answer_to(&self, method: Option<kr_protocol::method::Method>) {
        self.state.lock().expect("the record").garbling_answer_to = method.map(|method| {
            let garbled = AnswerChange(Arc::new(|_| {
                kr_protocol::envelope::Outcome::Ok(
                    kr_protocol::envelope::ParamsValue::from_typed(&"not a result of the method")
                        .expect("a text encodes"),
                )
            }));
            (method.as_str().to_owned(), garbled)
        });
    }

    /// Changes the result in the answer to every request of `method`, on any connection to the
    /// host: the host answers what it answers, and the caller is handed `change` of the result. A
    /// refusal is handed over as it is. The answers to more than one method can be changed at
    /// once. Stopped by [`Self::stop_changing_the_answers`].
    pub fn change_the_answer_to(
        &self,
        method: kr_protocol::method::Method,
        change: impl Fn(&kr_cbor::CanonicalValue) -> kr_cbor::CanonicalValue + Send + Sync + 'static,
    ) {
        let changed = AnswerChange(Arc::new(move |outcome| match outcome {
            kr_protocol::envelope::Outcome::Ok(result) => kr_protocol::envelope::Outcome::Ok(
                kr_protocol::envelope::ParamsValue::new(change(result.as_value())),
            ),
            refusal => refusal.clone(),
        }));
        self.state
            .lock()
            .expect("the record")
            .changing_answers
            .insert(method.as_str().to_owned(), changed);
    }

    /// Stops every change that [`Self::change_the_answer_to`] made.
    pub fn stop_changing_the_answers(&self) {
        self.state
            .lock()
            .expect("the record")
            .changing_answers
            .clear();
    }

    pub fn last_grant(
        &self,
        method: kr_protocol::method::Method,
    ) -> Option<kr_protocol::ids::GrantId> {
        self.state
            .lock()
            .expect("the record")
            .last_grant
            .get(method.as_str())
            .copied()
            .flatten()
    }

    /// The action each mutation of `method` was sent under, in the order sent, on any connection.
    pub fn sent_actions(&self, method: kr_protocol::method::Method) -> Vec<String> {
        self.state
            .lock()
            .expect("the record")
            .sent_actions
            .get(method.as_str())
            .cloned()
            .unwrap_or_default()
    }

    /// How many requests and mutations of `method` were sent to a host, on any connection.
    pub fn sent(&self, method: kr_protocol::method::Method) -> usize {
        self.state
            .lock()
            .expect("the record")
            .sent
            .get(method.as_str())
            .copied()
            .unwrap_or(0)
    }

    /// How many connections sent a request or a mutation of `method` to a host: a session that is
    /// kept counts once however many times it asks, and a session opened anew counts again.
    pub fn connections_that_sent(&self, method: kr_protocol::method::Method) -> usize {
        self.state
            .lock()
            .expect("the record")
            .carriers
            .get(method.as_str())
            .map_or(0, std::collections::BTreeSet::len)
    }

    /// Observe the last live connection that sent this method without keeping it open.
    pub fn still_open(&self, method: kr_protocol::method::Method) -> impl Fn() -> bool {
        let state = self.state.lock().expect("the record");
        let carriers = state
            .carriers
            .get(method.as_str())
            .expect("the method was sent");
        let connection = state
            .live
            .iter()
            .rev()
            .filter_map(std::sync::Weak::upgrade)
            .find(|link| carriers.contains(&link.number) && !link.inner.is_closed())
            .expect("the connection that sent the request is open");
        let original = Arc::downgrade(&connection);
        move || {
            original
                .upgrade()
                .is_some_and(|link| !link.inner.is_closed())
        }
    }

    /// Holds each connection to a host whose grant answers to an organisation, from now on, the
    /// moment its lease has been presented and before anything else is done on it, until the test
    /// releases them.
    pub fn hold_after_presenting(&self) {
        self.state.lock().expect("the record").holding_presented = true;
    }

    /// Lets the connections held after their presentation go on.
    pub fn release_presented(&self) {
        self.state.lock().expect("the record").holding_presented = false;
        self.released.notify_waiters();
    }

    /// How many connections to a host whose grant answers to an organisation have presented a lease.
    pub fn presented(&self) -> usize {
        self.state.lock().expect("the record").presented
    }

    /// Waits until `count` presentations in all have been made.
    pub async fn until_presented(&self, count: usize) {
        tokio::time::timeout(WATCHDOG, async {
            loop {
                let arrived = self.presentations.notified();
                tokio::pin!(arrived);
                arrived.as_mut().enable();
                if self.presented() >= count {
                    return;
                }
                arrived.await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{} presentations were made, not {count}", self.presented()));
    }

    /// Makes every presentation of a lease fail, on every connection to any host, as a device that
    /// cannot get its lease does, with the failure the application makes of `stop`, or stops that.
    pub fn fail_presentation(&self, stop: Option<kr_client::organisation::LeaseStop>) {
        self.state.lock().expect("the record").failing_presentation = stop;
    }

    /// Holds the next request or mutation of `method`, on any connection, before it is sent, until
    /// the test releases it.
    pub fn hold_next_request(&self, method: kr_protocol::method::Method) {
        self.hold_request_after(0, method);
    }

    /// Holds the first request or mutation of `method`, on any connection, that is sent after the
    /// next `skip` of them have been carried to the host, before it is sent, until the test
    /// releases it.
    pub fn hold_request_after(&self, skip: usize, method: kr_protocol::method::Method) {
        let mut state = self.state.lock().expect("the record");
        let carried = state.sent.get(method.as_str()).copied().unwrap_or(0);
        state.holding_request = Some((method.as_str().to_owned(), carried + skip));
    }

    /// Waits until the host has answered `count` requests or mutations of `method` in all, on any
    /// connection, and the answers have been read, whether or not anything was still waiting for
    /// them: the host has finished what it was asked to do.
    pub async fn until_the_host_answers(&self, count: usize, method: kr_protocol::method::Method) {
        tokio::time::timeout(WATCHDOG, async {
            loop {
                let answered = self.answers.notified();
                tokio::pin!(answered);
                answered.as_mut().enable();
                if self
                    .state
                    .lock()
                    .expect("the record")
                    .answered
                    .get(method.as_str())
                    .copied()
                    .unwrap_or(0)
                    >= count
                {
                    return;
                }
                answered.await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the host answered {count} requests of {}", method.as_str()));
    }

    /// Waits until the newest heartbeat that the phone sent has been answered with an answer that
    /// tells the call is over: a state that is closed, or news that carries the call's end. The
    /// phone's loop reads an answer only inside its miss bound and while it waits for it, so an
    /// answer to an earlier heartbeat does not count. A heartbeat that goes out after the answer
    /// clears the count, but a wait that has returned does not begin again by itself: a case that
    /// must not act while a later heartbeat waits looks again after its window, with
    /// `the_call_is_told_over`. The wait does not say when the loop has done with the answer: the
    /// wait for the heartbeats to stop covers that hand-over by time and not by a signal. Two
    /// residues stay. An answer to the newest heartbeat that lands after the loop's miss bound and
    /// before its next write is counted, and the loop never reads it. The tap counts an answer
    /// when it arrives, and the loop's miss timer wraps the link's write, which reads the answer
    /// and settles the action before it returns, so the tap can count an answer that lands just
    /// inside the miss bound and the timer can then cut it. It gives up at the watchdog; a case
    /// that cannot wait that long bounds it by its own timings.
    pub async fn until_the_call_is_told_over(&self) -> Result<(), tokio::time::error::Elapsed> {
        tokio::time::timeout(WATCHDOG, async {
            loop {
                let answered = self.answers.notified();
                tokio::pin!(answered);
                answered.as_mut().enable();
                if self.the_call_is_told_over() {
                    return;
                }
                answered.await;
            }
        })
        .await
    }

    /// Whether the newest heartbeat stands answered with an answer that tells the call is over,
    /// read now, with no wait.
    pub fn the_call_is_told_over(&self) -> bool {
        self.state
            .lock()
            .expect("the record")
            .answered
            .get(CALL_OVER_ANSWER)
            .copied()
            .unwrap_or(0)
            >= 1
    }

    /// Forgets that the newest heartbeat was answered with the call's end: another goes out.
    fn a_heartbeat_goes_out(&self) {
        self.state
            .lock()
            .expect("the record")
            .answered
            .remove(CALL_OVER_ANSWER);
    }

    /// Counts an answer to a request of `method` that was read from a host.
    fn answer_read(&self, method: &str) {
        *self
            .state
            .lock()
            .expect("the record")
            .answered
            .entry(method.to_owned())
            .or_default() += 1;
        self.answers.notify_waiters();
    }

    /// Whether a request is held before it is sent now, for a wait on a thread of its own while the
    /// hold stands on the path that is waited on.
    pub fn request_is_held(&self) -> bool {
        self.state.lock().expect("the record").request_held
    }

    /// Waits until a request is held before it is sent.
    pub async fn until_request_held(&self) {
        tokio::time::timeout(WATCHDOG, async {
            loop {
                let arrived = self.request_arrived.notified();
                tokio::pin!(arrived);
                arrived.as_mut().enable();
                if self.state.lock().expect("the record").request_held {
                    return;
                }
                arrived.await;
            }
        })
        .await
        .expect("a request was held");
    }

    /// Lets the held request go on to be sent.
    pub fn release_request(&self) {
        self.state.lock().expect("the record").request_held = false;
        self.request_released.notify_waiters();
    }

    /// Waits until a request that was held, and let go, has been carried to the host or withheld by
    /// the transport it waited in. A case that says nothing reached the host says it after this,
    /// when whatever the request was going to do has been done.
    pub async fn until_the_held_request_has_passed(&self) {
        tokio::time::timeout(WATCHDOG, async {
            loop {
                let passed = self.request_passes.notified();
                tokio::pin!(passed);
                passed.as_mut().enable();
                if self
                    .requests_passed
                    .load(std::sync::atomic::Ordering::SeqCst)
                    > 0
                {
                    return;
                }
                passed.await;
            }
        })
        .await
        .expect("the held request was carried or withheld");
    }

    /// What the host answers `frame` with when the test made it refuse that request.
    fn refusal_of(&self, frame: &ControlFrame) -> Option<kr_protocol::error::ProtocolError> {
        let method = method_of(frame)?;
        let state = self.state.lock().expect("the record");
        state
            .refusing_request
            .as_ref()
            .filter(|(refused, _)| refused == method)
            .map(|(_, refusal)| refusal.clone())
    }

    /// Counts `frame`, sent on the connection asked for as number `connection`, among the requests
    /// sent, and says whether its answer is to be lost.
    fn sent_and_lost(&self, frame: &ControlFrame, connection: usize) -> bool {
        let Some(method) = method_of(frame) else {
            return false;
        };
        let mut state = self.state.lock().expect("the record");
        *state.sent.entry(method.to_owned()).or_default() += 1;
        state
            .carriers
            .entry(method.to_owned())
            .or_default()
            .insert(connection);
        if let ControlFrame::Mutation(request) = frame {
            if method == kr_protocol::method::Method::DraftDiscard.as_str() {
                self.discard_frames
                    .lock()
                    .unwrap()
                    .push((**request).clone());
            }
            use kr_protocol::confirmation::{ConfirmationSubject, OwnerConfirmationRequestParams};
            if let Ok(OwnerConfirmationRequestParams {
                subject: ConfirmationSubject::PluginSetup(plan),
            }) = request.params.to_typed::<OwnerConfirmationRequestParams>()
            {
                self.setup_spends
                    .lock()
                    .expect("setup record")
                    .push(plan.action_id);
            }
            state
                .last_grant
                .insert(method.to_owned(), request.grant_id.0);
            state
                .sent_actions
                .entry(method.to_owned())
                .or_default()
                .push(request.action_id.to_string());
            if let Ok(params) = request.params.to_typed() {
                state.delegate_params = Some(params);
            }
        }
        let sent = state.sent.get(method).copied().unwrap_or(0);
        state.losing_answer_to.as_deref() == Some(method)
            && if state.losing_only_one {
                sent == state.losing_answer_after + 1
            } else {
                sent > state.losing_answer_after
            }
    }

    /// The action `frame` carries, when it is a `voice.delegate` whose answer is to be a receipt.
    fn receipted_request(
        &self,
        frame: &ControlFrame,
    ) -> Option<(kr_protocol::ids::RequestId, kr_protocol::ids::ActionId)> {
        let ControlFrame::Mutation(request) = frame else {
            return None;
        };
        if request.method.as_str() != kr_protocol::method::Method::VoiceDelegate.as_str() {
            return None;
        }
        let mut state = self.state.lock().expect("the record");
        std::mem::take(&mut state.receipting_delegate)
            .then_some((request.request_id, request.action_id))
    }

    /// The request `frame` is, when it is a `voice.delegate` whose answer is to be an admission.
    fn admitted_request(&self, frame: &ControlFrame) -> Option<kr_protocol::ids::RequestId> {
        let ControlFrame::Mutation(request) = frame else {
            return None;
        };
        if request.method.as_str() != kr_protocol::method::Method::VoiceDelegate.as_str() {
            return None;
        }
        let mut state = self.state.lock().expect("the record");
        std::mem::take(&mut state.admitting_delegate).then_some(request.request_id)
    }

    /// What the next challenge is to be changed to, taking it, when `response` carries one.
    fn challenge_changed(
        &self,
        response: &kr_protocol::envelope::Response,
    ) -> Option<kr_protocol::envelope::Response> {
        self.result_changed(
            response,
            |outcome| {
                matches!(
                    outcome,
                    kr_protocol::voice::VoiceDelegationOutcome::ConfirmationRequired { .. }
                )
            },
            |state| state.altering_challenge.take(),
        )
    }

    /// What the next performed result is to be changed to, taking it, when `response` carries one.
    fn performed_changed(
        &self,
        response: &kr_protocol::envelope::Response,
    ) -> Option<kr_protocol::envelope::Response> {
        self.result_changed(
            response,
            |outcome| {
                matches!(
                    outcome,
                    kr_protocol::voice::VoiceDelegationOutcome::Performed { .. }
                )
            },
            |state| state.altering_performed.take(),
        )
    }

    /// `response` with the result of a spoken request changed by the change `take` takes, when the
    /// result's outcome is one `wanted` accepts and a change is waiting.
    fn result_changed(
        &self,
        response: &kr_protocol::envelope::Response,
        wanted: fn(&kr_protocol::voice::VoiceDelegationOutcome) -> bool,
        take: fn(&mut LinkState) -> Option<ChallengeChange>,
    ) -> Option<kr_protocol::envelope::Response> {
        let kr_protocol::envelope::Outcome::Ok(value) = &response.outcome else {
            return None;
        };
        let mut result: kr_protocol::voice::VoiceDelegateResult = value.to_typed().ok()?;
        if !wanted(&result.outcome) {
            return None;
        }
        let (change, params) = {
            let mut state = self.state.lock().expect("the record");
            state.delegate_params.as_ref()?;
            (take(&mut state)?, state.delegate_params.clone()?)
        };
        change(&mut result, &params);
        let mut response = response.clone();
        response.outcome = kr_protocol::envelope::Outcome::Ok(
            kr_protocol::envelope::ParamsValue::from_typed(&result).ok()?,
        );
        Some(response)
    }

    /// `response` with its session replaced by another, taking the change, when it is the answer to
    /// a `session.read` and the test asked for the next one to be changed.
    fn session_read_changed(
        &self,
        response: &kr_protocol::envelope::Response,
    ) -> Option<kr_protocol::envelope::Response> {
        let kr_protocol::envelope::Outcome::Ok(value) = &response.outcome else {
            return None;
        };
        let mut result: kr_protocol::session::SessionReadResult = value.to_typed().ok()?;
        if !std::mem::take(
            &mut self
                .state
                .lock()
                .expect("the record")
                .answering_read_for_another,
        ) {
            return None;
        }
        result.session.session_id = kr_protocol::ids::SessionId::new(kr_ipc::new_uuid());
        let mut response = response.clone();
        response.outcome = kr_protocol::envelope::Outcome::Ok(
            kr_protocol::envelope::ParamsValue::from_typed(&result).ok()?,
        );
        Some(response)
    }

    /// `response` as a refusal that the host holds no such call, taking the change, when it is the
    /// answer to a heartbeat and the test asked for the next one to be changed.
    fn control_made_unknown(
        &self,
        response: &kr_protocol::envelope::Response,
    ) -> Option<kr_protocol::envelope::Response> {
        use kr_protocol::voice_host::{VoiceControlAnswer, VoiceHostRefusal};
        let kr_protocol::envelope::Outcome::Ok(value) = &response.outcome else {
            return None;
        };
        let answer: VoiceControlAnswer = value.to_typed().ok()?;
        if !matches!(answer, VoiceControlAnswer::Heartbeat { .. }) {
            return None;
        }
        if !std::mem::take(
            &mut self
                .state
                .lock()
                .expect("the record")
                .answering_control_unknown,
        ) {
            return None;
        }
        let mut response = response.clone();
        response.outcome = kr_protocol::envelope::Outcome::Ok(
            kr_protocol::envelope::ParamsValue::from_typed(&VoiceControlAnswer::Refused {
                reason: VoiceHostRefusal::UnknownCall,
            })
            .ok()?,
        );
        Some(response)
    }

    /// The request `frame` is, with what its answer is to be replaced by, when its answer is to be
    /// replaced.
    fn garbled_request(
        &self,
        frame: &ControlFrame,
    ) -> Option<(kr_protocol::ids::RequestId, AnswerChange)> {
        let method = method_of(frame)?;
        let change = {
            let state = self.state.lock().expect("the record");
            state.changing_answers.get(method).cloned().or_else(|| {
                state
                    .garbling_answer_to
                    .as_ref()
                    .filter(|(garbled, _)| garbled == method)
                    .map(|(_, change)| change.clone())
            })?
        };
        match frame {
            ControlFrame::Request(request) => Some((request.request_id, change)),
            ControlFrame::Mutation(request) => Some((request.request_id, change)),
            _ => None,
        }
    }

    /// Holds `frame` before it is sent when it is the request the test asked to hold, and says
    /// whether it did.
    async fn before_sending(&self, frame: &ControlFrame) -> bool {
        let method = match frame {
            ControlFrame::Request(request) => request.method.as_str(),
            ControlFrame::Mutation(request) => request.method.as_str(),
            _ => return false,
        };
        {
            let mut state = self.state.lock().expect("the record");
            let carried = state.sent.get(method).copied().unwrap_or(0);
            match &state.holding_request {
                Some((held, after)) if held == method && carried >= *after => {}
                _ => return false,
            }
            state.holding_request = None;
            state.request_held = true;
        }
        self.request_arrived.notify_waiters();
        loop {
            let released = self.request_released.notified();
            tokio::pin!(released);
            released.as_mut().enable();
            if !self.state.lock().expect("the record").request_held {
                return true;
            }
            released.await;
        }
    }

    /// A request that was held has been carried to the host or withheld.
    fn held_request_passed(&self) {
        self.requests_passed
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.request_passes.notify_waiters();
    }

    /// Makes a connection go on whatever the host says of the lease it is given: a host that needs
    /// none refuses one, and the connection is the device's to use all the same.
    pub fn ignore_presentation(&self) {
        self.state.lock().expect("the record").ignoring_presentation = true;
    }

    /// Counts a presentation, and waits while the test holds the connections that made one.
    async fn after_presenting(&self) {
        self.state.lock().expect("the record").presented += 1;
        self.presentations.notify_waiters();
        loop {
            let released = self.released.notified();
            tokio::pin!(released);
            released.as_mut().enable();
            if !self.state.lock().expect("the record").holding_presented {
                return;
            }
            released.await;
        }
    }
}

tokio::task_local! {
    /// Set for the connection that a test asks for as a visit: a look at a host in the background,
    /// which a hold on the application's own connections lets through.
    static VISITING: ();
}

/// Runs `connection`, whose connection to a paired host is a visit's: [`LinkControl::hold_own`]
/// does not hold it.
pub async fn as_a_visit<F: std::future::Future>(connection: F) -> F::Output {
    VISITING.scope((), connection).await
}

/// A pre-authorisation surface that counts the questions the host did not answer, and that answers
/// nothing once its test says so when it is the first surface the device opened.
struct Silenceable {
    inner: Box<dyn kr_client::pairing::link::Preauth>,
    control: Arc<LinkControl>,
    first: bool,
}

impl Silenceable {
    fn silent(&self) -> bool {
        self.first
            && self
                .control
                .first_surface_silent
                .load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl kr_client::pairing::link::Preauth for Silenceable {
    fn selection(&self) -> &kr_protocol::hello::HostSelection {
        self.inner.selection()
    }

    fn finish<'a>(
        &'a mut self,
        request: &'a kr_protocol::pairing::PairFinishRequest,
    ) -> kr_client::pairing::BoxFuture<
        'a,
        Result<kr_protocol::preauth::PairFinishResult, kr_client::pairing::link::LinkError>,
    > {
        self.inner.finish(request)
    }

    fn redeem<'a>(
        &'a mut self,
        params: &'a kr_protocol::preauth::PairRedeemParams,
    ) -> kr_client::pairing::BoxFuture<
        'a,
        Result<kr_protocol::preauth::PairRedeemResult, kr_client::pairing::link::LinkError>,
    > {
        self.inner.redeem(params)
    }

    fn status<'a>(
        &'a mut self,
        params: &'a kr_protocol::preauth::PairStatusParams,
    ) -> kr_client::pairing::BoxFuture<
        'a,
        Result<kr_protocol::preauth::PairStatusResult, kr_client::pairing::link::LinkError>,
    > {
        Box::pin(async move {
            if self.silent() {
                std::future::pending::<()>().await;
            }
            let answer = self.inner.status(params).await;
            if self.silent() {
                std::future::pending::<()>().await;
            }
            let counted = std::sync::atomic::Ordering::SeqCst;
            if answer.is_ok() {
                self.control.statuses_answered.fetch_add(1, counted);
            }
            if let Err(error) = &answer {
                // The refusal is counted before the failure, so a case that has seen the failure
                // has seen every refusal that came with it.
                if matches!(error, kr_client::pairing::link::LinkError::Refused(_)) {
                    self.control.statuses_refused.fetch_add(1, counted);
                }
                self.control.statuses_failed.fetch_add(1, counted);
            }
            answer
        })
    }
}

/// The phone's way to its host, with a test's control over the connections to a paired host.
struct ControlledLink {
    own: Arc<dyn kr_client::pairing::link::HostLink>,
    control: Arc<LinkControl>,
}

impl ControlledLink {
    /// Lets a connection through as the control says.
    async fn controlled(
        &self,
        host: &kr_client::pairing::paired::HostCredentials,
        identity: &kr_transport::handshake::LocalIdentity,
    ) -> Result<Arc<dyn kr_client::transport::ControlTransport>, kr_client::pairing::link::LinkError>
    {
        self.control
            .asked_at
            .lock()
            .expect("the record")
            .push(std::time::Instant::now());
        let number = self
            .control
            .asked
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        *self
            .control
            .asked_of
            .lock()
            .expect("the record")
            .entry(host.host_endpoint_id)
            .or_default() += 1;
        let held = {
            let mut state = self.control.state.lock().expect("the record");
            let visiting = VISITING.try_with(|()| ()).is_ok();
            if state.holding || (state.holding_own && !visiting) {
                let (sender, receiver) = tokio::sync::oneshot::channel();
                state.waiting.push(Some(sender));
                Some(receiver)
            } else {
                None
            }
        };
        if let Some(receiver) = held {
            let _ = receiver.await;
        }
        // What the host does is decided when the connection is let through, so a test can change it
        // while the connection is held.
        let (refusing, unreachable, ending, refusing_connection) = {
            let state = self.control.state.lock().expect("the record");
            (
                state.refusing,
                state.unreachable,
                state.ending,
                state.refusing_connection,
            )
        };
        if let Some(code) = refusing {
            return Err(kr_client::pairing::link::LinkError::Refused(
                kr_protocol::error::ProtocolError::new(code, "the host refused the device"),
            ));
        }
        if unreachable {
            return Err(kr_client::pairing::link::LinkError::Lost(
                "the host could not be reached".to_owned(),
            ));
        }
        let transport = self.own.connect_paired_transport(host, identity).await?;
        let held_after = {
            let mut state = self.control.state.lock().expect("the record");
            match state.holding_dialled.clone() {
                Some((key, told)) if key == host.host_endpoint_id => {
                    let (sender, receiver) = tokio::sync::oneshot::channel();
                    state.dialled_waiting.push(sender);
                    let _ = told.send(());
                    Some(receiver)
                }
                _ => None,
            }
        };
        if let Some(receiver) = held_after {
            let _ = receiver.await;
        }
        if ending {
            transport.close();
        }
        let tapped = Arc::new(Tapped {
            inner: transport,
            control: Arc::clone(&self.control),
            number,
            garbled: Mutex::new(Vec::new()),
            receipted: Mutex::new(Vec::new()),
            admitted: Mutex::new(Vec::new()),
            asked: Mutex::new(std::collections::HashMap::new()),
            newest_beat: Mutex::new(None),
            refusing_connection,
            refused: std::sync::atomic::AtomicBool::new(false),
            write_side_lost: std::sync::atomic::AtomicBool::new(false),
        });
        self.control
            .state
            .lock()
            .expect("the record")
            .live
            .push(Arc::downgrade(&tapped));
        if let Some(status) = self.control.account.get() {
            // Leave the watcher asleep so only the writer can observe a change.
            let (_, asleep) = tokio::sync::watch::channel(status.borrow().clone());
            let control = Arc::clone(&self.control);
            return Ok(companion_tauri::bound::BoundTransport::over(
                tapped,
                "first".into(),
                status.clone(),
                asleep,
                Arc::new(move || {
                    if control.lease_lost.load(std::sync::atomic::Ordering::SeqCst) {
                        Err(kr_client::organisation::LeaseStop::NotAMember)
                    } else {
                        Ok(())
                    }
                }),
            ));
        }
        Ok(tapped)
    }
}

/// The receipt of a host that holds the action and says no more than that it holds it.
fn receipt_for(
    request_id: kr_protocol::ids::RequestId,
    action_id: kr_protocol::ids::ActionId,
) -> kr_protocol::receipt::ReceiptResponse {
    kr_protocol::receipt::ReceiptResponse {
        request_id,
        receipt: kr_protocol::receipt::Receipt {
            action_id,
            actor_id: kr_protocol::ids::ActorId::new("a-paired-device").expect("an actor"),
            method: kr_protocol::method::Method::VoiceDelegate.into(),
            method_version: kr_protocol::method::Method::VoiceDelegate.entry().version,
            revision: kr_protocol::scalars::U64::new(1),
            state: kr_protocol::receipt::ReceiptState::Accepted,
            reason: kr_protocol::scalars::Nullable::null(),
            payload_digest: kr_protocol::scalars::Digest256::from_bytes([0; 32]),
            accepted_deadline_ms: kr_protocol::scalars::Nullable::null(),
            error: kr_protocol::scalars::Nullable::null(),
            error_withheld: false,
            updated_at_ms: kr_protocol::scalars::TimestampMs::new(0),
        },
    }
}

/// The platform's ceremony as a test describes it: what the person does, whether they are kept
/// waiting, and what they were asked.
pub struct ScriptedCeremony {
    outcome: Mutex<CeremonyOutcome>,
    asked: Mutex<Vec<String>>,
    holding: tokio::sync::watch::Sender<bool>,
}

impl ScriptedCeremony {
    /// A ceremony the person completes at once.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            outcome: Mutex::new(CeremonyOutcome::Confirmed),
            asked: Mutex::new(Vec::new()),
            holding: tokio::sync::watch::channel(false).0,
        })
    }

    /// What the person does from the next question on.
    pub fn answer_with(&self, outcome: CeremonyOutcome) {
        *self.outcome.lock().expect("the record") = outcome;
    }

    /// Keeps the person on the dialog, from the next question on, until [`Self::release`].
    pub fn hold(&self) {
        self.holding.send_replace(true);
    }

    /// Lets the person answer.
    pub fn release(&self) {
        self.holding.send_replace(false);
    }

    /// What the dialog was told to print each time it was shown.
    pub fn asked(&self) -> Vec<String> {
        self.asked.lock().expect("the record").clone()
    }

    /// Waits until the person has been asked `count` times.
    pub async fn until_asked(&self, count: usize) {
        tokio::time::timeout(WATCHDOG, async {
            while self.asked().len() < count {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the person is asked");
    }
}

impl Ceremony for ScriptedCeremony {
    fn kind(&self) -> CeremonyKind {
        CeremonyKind::FaceId
    }

    fn verify<'a>(&'a self, reason: &'a str, _within: Duration) -> BoxFuture<'a, CeremonyOutcome> {
        Box::pin(async move {
            self.asked
                .lock()
                .expect("the record")
                .push(reason.to_owned());
            let mut holding = self.holding.subscribe();
            while *holding.borrow_and_update() {
                if holding.changed().await.is_err() {
                    break;
                }
            }
            *self.outcome.lock().expect("the record")
        })
    }
}

/// The method a request or a mutation frame names, and none for any other frame.
fn method_of(frame: &ControlFrame) -> Option<&str> {
    match frame {
        ControlFrame::Request(request) => Some(request.method.as_str()),
        ControlFrame::Mutation(request) => Some(request.method.as_str()),
        _ => None,
    }
}

/// A transport that holds the request a test asked to hold, and otherwise carries every frame, and
/// every question, as the transport under it does.
#[derive(Debug)]
struct Tapped {
    inner: Arc<dyn kr_client::transport::ControlTransport>,
    control: Arc<LinkControl>,
    /// The requests on this connection whose answers are replaced, with what replaces each:
    /// request identifiers are counted for the lifetime of one connection.
    garbled: Mutex<Vec<(kr_protocol::ids::RequestId, AnswerChange)>>,
    /// The requests on this connection whose answers are to be a receipt, with the action each
    /// carried.
    receipted: Mutex<Vec<(kr_protocol::ids::RequestId, kr_protocol::ids::ActionId)>>,
    /// The requests on this connection whose answers are to be an admission of the action in place
    /// of the performed result.
    admitted: Mutex<Vec<kr_protocol::ids::RequestId>>,
    /// The number this connection was asked for under: the count of connections asked for before
    /// it.
    number: usize,
    /// The method of each request sent on this connection that has not been answered.
    asked: Mutex<std::collections::HashMap<kr_protocol::ids::RequestId, String>>,
    /// The newest heartbeat request sent on this connection.
    newest_beat: Mutex<Option<kr_protocol::ids::RequestId>>,
    /// What the host refuses this connection with, as an error with request identifier zero, when
    /// it was made while the test had the host refuse the connections it admits.
    refusing_connection: Option<kr_protocol::error::ErrorCode>,
    /// Whether the host's refusal of the connection has been read from it.
    refused: std::sync::atomic::AtomicBool,
    /// Whether this connection can write no more while it stands: nothing is sent on it, and
    /// nothing tells its reader.
    write_side_lost: std::sync::atomic::AtomicBool,
}

impl std::fmt::Debug for LinkControl {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("LinkControl")
    }
}

/// The name under which an answer that tells a call is over is counted among the answers read.
const CALL_OVER_ANSWER: &str = "voice.control: the call is over";

/// Whether `response` is a heartbeat's answer that tells the call is over: a state that is closed,
/// or news that carries the call's end. A refusal does not: it carries no word of the provider's
/// close, and the case that waits for the end needs that word.
fn tells_the_call_is_over(response: &kr_protocol::envelope::Response) -> bool {
    use kr_protocol::voice_host::{VoiceControlAnswer, VoiceHostCallState, VoiceNewsItem};
    let kr_protocol::envelope::Outcome::Ok(value) = &response.outcome else {
        return false;
    };
    let Ok(VoiceControlAnswer::Heartbeat { state, news, .. }) =
        value.to_typed::<VoiceControlAnswer>()
    else {
        return false;
    };
    matches!(state, VoiceHostCallState::Closed { .. })
        || news
            .iter()
            .any(|each| matches!(each.item, VoiceNewsItem::Ended { .. }))
}

/// Whether `params` are those of a heartbeat of the phone's control, which is the request whose
/// answer the phone's loop waits for; a note, a mute and a heard are not. Two limits. The look for
/// the host's final status sends the same arm, and the loop does not wait for its answer; the
/// tap takes it for the newest heartbeat, and the case that waits for the end does not meet it,
/// because the look runs only after the stop has been answered. If a change of the protocol made
/// the arm of the loop's beat read as something else here, no id would be kept and no answer
/// counted: every wait on the count would run to its own bound, and the case would pass on a
/// correct product, slower, with no case to show the loss.
fn is_a_heartbeat(params: &kr_protocol::envelope::ParamsValue) -> bool {
    use kr_protocol::voice_host::{VoiceControlArm, VoiceControlParams};
    matches!(
        params.to_typed::<VoiceControlParams>(),
        Ok(VoiceControlParams {
            arm: VoiceControlArm::Heartbeat { .. },
            ..
        })
    )
}

impl Tapped {
    /// Remembers the method of the request `frame` is, to name the answer when it is read.
    fn note_asked(&self, frame: &ControlFrame) {
        #[cfg(target_os = "linux")]
        if let Some(filter) = self.control.prompt_filter.get() {
            assert!(filter(frame).is_none());
        }
        let (request_id, method, params) = match frame {
            ControlFrame::Request(request) => {
                (request.request_id, request.method.as_str(), &request.params)
            }
            ControlFrame::Mutation(request) => {
                (request.request_id, request.method.as_str(), &request.params)
            }
            _ => return,
        };
        if method == kr_protocol::method::Method::VoiceControl.as_str() && is_a_heartbeat(params) {
            // The id is taken and the count is cleared under one hold of the lock that
            // `note_answered` takes to compare and count, so that an answer cannot be counted for a
            // heartbeat that is no longer the newest.
            let mut newest = self.newest_beat.lock().expect("the record");
            *newest = Some(request_id);
            self.control.a_heartbeat_goes_out();
        }
        self.asked
            .lock()
            .expect("the record")
            .insert(request_id, method.to_owned());
    }

    /// Whether a test asked that the answer `response` is reach the caller as a frame that breaks
    /// the bytes' own rules, at the method of the request it answers.
    fn its_bytes_are_broken(&self, response: &kr_protocol::envelope::Response) -> bool {
        let Some(method) = self
            .asked
            .lock()
            .expect("the record")
            .get(&response.request_id)
            .cloned()
        else {
            return false;
        };
        self.control
            .state
            .lock()
            .expect("the record")
            .breaking_the_bytes_of_the_answer_to
            .as_deref()
            == Some(method.as_str())
    }

    /// The host's refusal of this connection, in place of `response`, when a test asked for it at the
    /// method of the request `response` answers.
    fn the_connection_refused_at(
        &self,
        response: &kr_protocol::envelope::Response,
    ) -> Option<ControlFrame> {
        let method = self
            .asked
            .lock()
            .expect("the record")
            .get(&response.request_id)
            .cloned()?;
        let code = {
            let mut state = self.control.state.lock().expect("the record");
            if state
                .refusing_the_answer_to
                .as_ref()
                .is_some_and(|(wanted, _)| *wanted == method)
            {
                state.refusing_the_answer_to.take().map(|(_, code)| code)
            } else {
                None
            }
        }?;
        Some(ControlFrame::Response(kr_protocol::envelope::Response {
            request_id: kr_protocol::ids::RequestId::new(0),
            outcome: kr_protocol::envelope::Outcome::Error(kr_protocol::error::ProtocolError::new(
                code,
                "the host refused the connection",
            )),
        }))
    }

    /// Counts an answer read from the host, by the method of the request it answers.
    fn note_answered(
        &self,
        response: &kr_protocol::envelope::Response,
    ) -> Option<Arc<tokio::sync::Notify>> {
        let method = self
            .asked
            .lock()
            .expect("the record")
            .remove(&response.request_id);
        if let Some(method) = method {
            if method == kr_protocol::method::Method::VoiceControl.as_str()
                && tells_the_call_is_over(response)
            {
                // The comparison and the count are made whole under the lock that a heartbeat going
                // out takes; no wait stands under it.
                let newest = self.newest_beat.lock().expect("the record");
                if *newest == Some(response.request_id) {
                    self.control.answer_read(CALL_OVER_ANSWER);
                }
            }
            let delay = if method == kr_protocol::method::Method::AgentPromptSubmit.as_str()
                || method == kr_protocol::method::Method::AgentPromptQueue.as_str()
            {
                self.control
                    .next_prompt_reply
                    .lock()
                    .expect("prompt reply")
                    .take()
            } else if method == kr_protocol::method::Method::ActionRead.as_str() {
                self.control
                    .next_action_reply
                    .lock()
                    .expect("receipt reply")
                    .take()
            } else if method == kr_protocol::method::Method::AgentDraftAddAttachment.as_str() {
                self.control
                    .next_bind_reply
                    .lock()
                    .expect("bind reply")
                    .take()
            } else if method == kr_protocol::method::Method::DraftUpdate.as_str() {
                self.control
                    .next_text_reply
                    .lock()
                    .expect("text reply")
                    .take()
            } else if method == kr_protocol::method::Method::DraftRead.as_str() {
                self.control
                    .next_review_reply
                    .lock()
                    .expect("review reply")
                    .take()
            } else {
                None
            };
            self.control.answer_read(&method);
            return delay;
        }
        None
    }

    /// Carries `frame` to the host.
    async fn carry(&self, frame: &ControlFrame) -> kr_client::Result<()> {
        if let Some(refusal) = self.control.refusal_of(frame) {
            return Err(kr_client::ClientError::Host(refusal));
        }
        let lost = self.control.sent_and_lost(frame, self.number);
        self.note_asked(frame);
        if let Some(request) = self.control.garbled_request(frame) {
            self.garbled.lock().expect("the record").push(request);
        }
        if let Some(receipted) = self.control.receipted_request(frame) {
            self.receipted.lock().expect("the record").push(receipted);
        }
        if let Some(request) = self.control.admitted_request(frame) {
            self.admitted.lock().expect("the record").push(request);
        }
        self.inner.send(frame).await?;
        if lost {
            // The host has the request and acts on it; the caller never hears.
            return Err(kr_client::ClientError::ConnectionEnded);
        }
        Ok(())
    }

    /// The outcome the caller is handed for `response`, when a test asked to change the answer to
    /// the request it answers.
    fn garbled_outcome(
        &self,
        response: &kr_protocol::envelope::Response,
    ) -> Option<kr_protocol::envelope::Outcome> {
        self.garbled
            .lock()
            .expect("the record")
            .iter()
            .find(|(garbled, _)| *garbled == response.request_id)
            .map(|(_, change)| (change.0)(&response.outcome))
    }

    /// `response` as an admission of the action it performed, when it answers a request a test
    /// asked to have answered so: the host performed it, and the caller is handed the admission.
    fn admitted_answer(
        &self,
        response: &kr_protocol::envelope::Response,
    ) -> Option<kr_protocol::envelope::Response> {
        let at = self
            .admitted
            .lock()
            .expect("the record")
            .iter()
            .position(|request| *request == response.request_id)?;
        let kr_protocol::envelope::Outcome::Ok(value) = &response.outcome else {
            return None;
        };
        let mut result: kr_protocol::voice::VoiceDelegateResult = value.to_typed().ok()?;
        let kr_protocol::voice::VoiceDelegationOutcome::Performed { action_id, .. } =
            result.outcome
        else {
            return None;
        };
        result.outcome = kr_protocol::voice::VoiceDelegationOutcome::Admitted {
            action_id,
            note: kr_protocol::voice::VOICE_ADMISSION_NOTE.to_owned(),
        };
        let mut response = response.clone();
        response.outcome = kr_protocol::envelope::Outcome::Ok(
            kr_protocol::envelope::ParamsValue::from_typed(&result).ok()?,
        );
        self.admitted.lock().expect("the record").remove(at);
        Some(response)
    }

    /// Carries `frame` to the host unless the time has run out or the caller no longer wants it.
    async fn carry_before(
        &self,
        frame: &ControlFrame,
        not_after: tokio::time::Instant,
        wanted: &(dyn Fn() -> bool + Send + Sync),
    ) -> kr_client::Result<kr_client::transport::SendOutcome> {
        if tokio::time::Instant::now() > not_after
            || !wanted()
            || !kr_client::transport::ControlTransport::can_send(self)
        {
            return Ok(kr_client::transport::SendOutcome::NoneWent);
        }
        if let Some(refusal) = self.control.refusal_of(frame) {
            return Err(kr_client::ClientError::Host(refusal));
        }
        let setup = matches!(method_of(frame), Some(method) if [
            kr_protocol::method::Method::OwnerConfirmationRequest,
            kr_protocol::method::Method::OwnerConfirmationComplete,
            kr_protocol::method::Method::PluginSetup,
        ].iter().any(|item| method == item.as_str()));
        let lost = !setup && self.control.sent_and_lost(frame, self.number);
        self.note_asked(frame);
        if let Some(request) = self.control.garbled_request(frame) {
            self.garbled.lock().expect("the record").push(request);
        }
        if let Some(receipted) = self.control.receipted_request(frame) {
            self.receipted.lock().expect("the record").push(receipted);
        }
        if let Some(request) = self.control.admitted_request(frame) {
            self.admitted.lock().expect("the record").push(request);
        }
        let outcome = if let Some(hold) = self
            .control
            .setup_writer
            .get()
            .filter(|hold| method_of(frame) == Some(hold.method.as_str()))
        {
            let count = std::sync::atomic::AtomicUsize::new(0);
            let check = || {
                if count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1 == hold.admission {
                    hold.pause();
                }
                wanted()
            };
            let sent = self.inner.send_before(frame, not_after, &check).await?;
            *hold.written.lock().expect("writer result") = Some((sent, self.inner.is_closed()));
            sent
        } else {
            self.inner.send_before(frame, not_after, wanted).await?
        };
        if outcome != kr_client::transport::SendOutcome::Whole {
            return Ok(outcome);
        }
        if lost || (setup && self.control.sent_and_lost(frame, self.number)) {
            // The host has the request and acts on it; the caller never hears.
            return Err(kr_client::ClientError::ConnectionEnded);
        }
        Ok(kr_client::transport::SendOutcome::Whole)
    }
}

impl kr_client::transport::ControlTransport for Tapped {
    fn supports_draft_clear(&self) -> bool {
        !self
            .control
            .without_clear
            .load(std::sync::atomic::Ordering::SeqCst)
            && self.inner.supports_draft_clear()
    }

    fn supports_draft_revision(&self) -> bool {
        self.control
            .draft_revision_main_only
            .get()
            .is_none_or(|id| *id == self.inner.connection_id())
            && self.inner.supports_draft_revision()
    }

    fn supports_plugin_setup(&self) -> bool {
        self.inner.supports_plugin_setup()
    }

    fn host_states_placement_reading(&self) -> bool {
        self.inner.host_states_placement_reading()
    }

    fn connection_id(&self) -> kr_protocol::ids::ConnectionId {
        self.inner.connection_id()
    }

    fn limits(&self) -> kr_protocol::hello::ReceiveLimits {
        self.inner.limits()
    }

    fn initial_action_window(&self) -> kr_protocol::hello::ActionWindow {
        self.inner.initial_action_window()
    }

    fn reach(&self) -> Option<kr_client::transport::Reach> {
        self.inner.reach()
    }

    fn ended_by_this_device(&self) -> Option<kr_client::transport::DeviceEnd> {
        self.inner.ended_by_this_device()
    }

    fn send<'a>(
        &'a self,
        frame: &'a ControlFrame,
    ) -> kr_client::transport::TransportFuture<'a, ()> {
        Box::pin(async move {
            let held = self.control.before_sending(frame).await;
            let outcome = self.carry(frame).await;
            if held {
                self.control.held_request_passed();
            }
            outcome
        })
    }

    fn send_before<'a>(
        &'a self,
        frame: &'a ControlFrame,
        not_after: tokio::time::Instant,
        wanted: &'a (dyn Fn() -> bool + Send + Sync),
    ) -> kr_client::transport::TransportFuture<'a, kr_client::transport::SendOutcome> {
        Box::pin(async move {
            // A request the test holds waits here, where a transport waits for its writer, and the
            // time and what the caller wants are looked at once it is let go.
            let held = self.control.before_sending(frame).await;
            let outcome = self.carry_before(frame, not_after, wanted).await;
            if held {
                self.control.held_request_passed();
            }
            outcome
        })
    }

    fn claim_receiver(&self) -> kr_client::Result<()> {
        self.inner.claim_receiver()
    }

    fn stream_opener(&self) -> Option<std::sync::Arc<dyn kr_client::transport::StreamOpener>> {
        self.inner.stream_opener()
    }

    fn recv(&self) -> kr_client::transport::TransportFuture<'_, Option<ControlFrame>> {
        Box::pin(async move {
            if let Some(code) = self.refusing_connection {
                // The host refuses the connection and ends it: the refusal is read once, and then
                // there is nothing more.
                if self.refused.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    return Ok(None);
                }
                return Ok(Some(ControlFrame::Response(
                    kr_protocol::envelope::Response {
                        request_id: kr_protocol::ids::RequestId::new(0),
                        outcome: kr_protocol::envelope::Outcome::Error(
                            kr_protocol::error::ProtocolError::new(
                                code,
                                "the host refused the connection",
                            ),
                        ),
                    },
                )));
            }
            let mut frame = self.inner.recv().await?;
            if let Some(ControlFrame::Response(response)) = &mut frame
                && self
                    .control
                    .hide_setup
                    .load(std::sync::atomic::Ordering::Acquire)
            {
                use kr_protocol::confirmation::OwnerConfirmationPendingResult;
                use kr_protocol::envelope::{Outcome, ParamsValue};
                use kr_protocol::error::{ErrorCode, ProtocolError};
                use kr_protocol::method::Method;
                let asked = self.asked.lock().expect("methods");
                let method = asked.get(&response.request_id).map(String::as_str);
                if method == Some(Method::OwnerConfirmationPending.as_str())
                    && let Outcome::Ok(answer) = &response.outcome
                    && let Ok(mut pending) = answer.to_typed::<OwnerConfirmationPendingResult>()
                {
                    pending.pending.clear();
                    response.outcome =
                        Outcome::Ok(ParamsValue::from_typed(&pending).expect("filtered"));
                }
                if method == Some(Method::OwnerConfirmationRequest.as_str()) {
                    assert!(
                        matches!(&response.outcome, Outcome::Error(error) if error.code == ErrorCode::OwnerConfirmationRequired)
                    );
                    if self
                        .control
                        .setup_busy
                        .load(std::sync::atomic::Ordering::Acquire)
                    {
                        response.outcome = Outcome::Error(ProtocolError::new(
                            ErrorCode::ResourceUnavailable,
                            "catalogue busy",
                        ));
                    }
                }
            }
            if let Some(ControlFrame::Response(response)) = &frame
                && self.its_bytes_are_broken(response)
            {
                return Err(kr_client::ClientError::from(
                    kr_transport::TransportError::from(kr_cbor::CborError::NonShortestInteger {
                        offset: 0,
                    }),
                ));
            }
            if let Some(ControlFrame::Response(response)) = &frame
                && let Some(refusal) = self.the_connection_refused_at(response)
            {
                return Ok(Some(refusal));
            }
            if let Some(ControlFrame::Response(response)) = &frame
                && let Some(release) = self.note_answered(response)
            {
                release.notified().await;
            }
            #[cfg(target_os = "linux")]
            if let Some(filter) = self.control.prompt_filter.get()
                && let Some(changed) = frame.as_ref().and_then(filter)
            {
                return Ok(Some(changed));
            }
            Ok(frame.map(|frame| match frame {
                ControlFrame::Response(mut response) => {
                    if let Some(outcome) = self.garbled_outcome(&response) {
                        response.outcome = outcome;
                        return ControlFrame::Response(response);
                    }
                    let receipted = {
                        let mut receipted = self.receipted.lock().expect("the record");
                        receipted
                            .iter()
                            .position(|(request, _)| *request == response.request_id)
                            .map(|position| receipted.remove(position))
                    };
                    match receipted {
                        Some((request_id, action_id)) => {
                            ControlFrame::Receipt(Box::new(receipt_for(request_id, action_id)))
                        }
                        None => match self
                            .control
                            .challenge_changed(&response)
                            .or_else(|| self.control.performed_changed(&response))
                            .or_else(|| self.control.session_read_changed(&response))
                            .or_else(|| self.admitted_answer(&response))
                            .or_else(|| self.control.control_made_unknown(&response))
                        {
                            Some(changed) => ControlFrame::Response(changed),
                            None => ControlFrame::Response(response),
                        },
                    }
                }
                other => other,
            }))
        })
    }

    fn revoke_streams(&self) {
        self.inner.revoke_streams();
    }

    fn close(&self) {
        self.control
            .closed
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.inner.close();
    }

    fn is_closed(&self) -> bool {
        self.inner.is_closed()
    }

    fn can_send(&self) -> bool {
        !self
            .write_side_lost
            .load(std::sync::atomic::Ordering::SeqCst)
            && self.inner.can_send()
    }
}

impl kr_client::pairing::link::HostLink for ControlledLink {
    fn dial<'a>(
        &'a self,
        network: &'a kr_protocol::pairing::NetworkConfig,
        endpoint: &'a kr_protocol::scalars::EndpointKey,
    ) -> kr_client::pairing::BoxFuture<
        'a,
        Result<iroh::endpoint::Connection, kr_client::pairing::link::LinkError>,
    > {
        self.control
            .dials
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.own.dial(network, endpoint)
    }

    fn relay_refusal(
        &self,
        network: &kr_protocol::pairing::NetworkConfig,
        endpoint: &kr_protocol::scalars::EndpointKey,
    ) -> Option<kr_client::services::RelayRefusal> {
        self.own.relay_refusal(network, endpoint)
    }

    fn open_unpaired<'a>(
        &'a self,
        connection: &'a iroh::endpoint::Connection,
        identity: &'a kr_transport::handshake::LocalIdentity,
    ) -> kr_client::pairing::BoxFuture<
        'a,
        Result<Box<dyn kr_client::pairing::link::Preauth>, kr_client::pairing::link::LinkError>,
    > {
        let first = self
            .control
            .surfaces
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            == 0;
        let control = Arc::clone(&self.control);
        Box::pin(async move {
            let inner = self.own.open_unpaired(connection, identity).await?;
            Ok(Box::new(Silenceable {
                inner,
                control,
                first,
            }) as Box<dyn kr_client::pairing::link::Preauth>)
        })
    }

    fn connect_paired_transport<'a>(
        &'a self,
        host: &'a kr_client::pairing::paired::HostCredentials,
        identity: &'a kr_transport::handshake::LocalIdentity,
    ) -> kr_client::pairing::BoxFuture<
        'a,
        Result<
            Arc<dyn kr_client::transport::ControlTransport>,
            kr_client::pairing::link::LinkError,
        >,
    > {
        Box::pin(self.controlled(host, identity))
    }

    fn present_membership<'a>(
        &'a self,
        session: &'a kr_client::session::Session,
        host: &'a kr_client::pairing::paired::HostCredentials,
        identity: &'a kr_transport::handshake::LocalIdentity,
        presentation: kr_client::pairing::link::Presentation,
    ) -> kr_client::pairing::BoxFuture<'a, Result<(), kr_client::pairing::link::LinkError>> {
        Box::pin(async move {
            let failing = self
                .control
                .state
                .lock()
                .expect("the record")
                .failing_presentation
                .clone();
            if let Some(stop) = failing {
                return Err(companion_tauri::lease::failed(&stop));
            }
            let presented = self
                .own
                .present_membership(session, host, identity, presentation)
                .await;
            if !self
                .control
                .state
                .lock()
                .expect("the record")
                .ignoring_presentation
            {
                presented?;
            }
            if presentation == kr_client::pairing::link::Presentation::First
                && host.organisation.as_ref().is_some()
            {
                self.control.after_presenting().await;
            }
            Ok(())
        })
    }

    fn forget_host<'a>(
        &'a self,
        host: &'a kr_client::pairing::paired::PairedHost,
    ) -> kr_client::pairing::BoxFuture<'a, ()> {
        let look = self.control.forgetting.lock().expect("the record").clone();
        if let Some(look) = look {
            look();
        }
        self.own.forget_host(host)
    }
}

/// How many asks of a device's link its record keeps: the oldest go first.
const TRACE_KEPT: usize = 256;

/// How many asks a failed wait prints, and how many characters of each.
const TRACE_PRINTED: usize = 64;
const TRACE_LINE: usize = 240;

/// The asks of a device's link that are a connection to a paired host, and how many of them a wait
/// that ran out prints.
const TAKE_UP: [&str; 2] = ["connect_paired", "connect_paired_transport"];
const TAKE_UP_PRINTED: usize = 16;

/// What one ask of a device's link came to.
enum Came {
    /// It has not ended.
    Running,
    /// It was answered, with a note when the answer was not what the ask wanted.
    Answered(String),
    /// It failed, with the kind and the words of the link's error.
    Failed(String),
    /// Its caller stopped waiting for it.
    Dropped,
}

/// One ask of a device's link: what it was, when it began, how long it took and what it came to.
struct Asked {
    number: usize,
    what: &'static str,
    at: std::time::Instant,
    took: Option<Duration>,
    came: Came,
}

#[derive(Default)]
struct TraceRecord {
    made: usize,
    kept: std::collections::VecDeque<Asked>,
}

/// What a device's link was asked for, the dials and the questions of its pairing among them, and
/// what each ask came to, as the device was told. A wait that runs out says it, so a pairing that
/// stays at one state names why: which question or dial failed, when, and with what error.
///
/// Recorded: `dial`, `open_unpaired`, the three pre-authorisation questions (`pair.finish`,
/// `pair.redeem`, `pair.status`), `connect_paired_transport`, `connect_paired` (one ask that spans
/// the dial, the handshake and the first presentation of the membership) and `present_membership`
/// as the product asks it again on a kept connection. Not recorded: `forget_host`, `relay_refusal`,
/// the host's facts and the opening of a try (the product reads them on the session, not on the
/// link), and what the transport does under a dial. The words inside the `Lost` and `Configuration`
/// errors are printed; every maker of those words uses the shown-text type, so no key, token or
/// code reaches a log through them.
#[derive(Default)]
pub struct LinkTrace {
    record: Mutex<TraceRecord>,
}

impl LinkTrace {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// The record, whether or not a thread that held it failed: a guard that ends an ask reads it
    /// as that thread unwinds.
    fn lock(&self) -> std::sync::MutexGuard<'_, TraceRecord> {
        self.record
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Records an ask that begins now.
    fn begin(self: &Arc<Self>, what: &'static str) -> Asking {
        let at = std::time::Instant::now();
        let mut record = self.lock();
        record.made += 1;
        let number = record.made;
        if record.kept.len() == TRACE_KEPT {
            record.kept.pop_front();
        }
        record.kept.push_back(Asked {
            number,
            what,
            at,
            took: None,
            came: Came::Running,
        });
        drop(record);
        Asking {
            trace: Arc::clone(self),
            number,
            at,
            ended: false,
        }
    }

    fn end(&self, number: usize, at: std::time::Instant, came: Came) {
        let mut record = self.lock();
        if let Some(asked) = record
            .kept
            .iter_mut()
            .rev()
            .find(|asked| asked.number == number)
        {
            asked.took = Some(at.elapsed());
            asked.came = came;
        }
    }

    // A direct request can finish before the first read of the pairing screen.
    fn recent(&self, began: std::time::Instant) -> String {
        self.lock()
            .kept
            .iter()
            .rev()
            .take(TRACE_PRINTED)
            .rev()
            .map(|asked| asked.line(began))
            .collect::<Vec<_>>()
            .join(" | ")
    }

    /// Says what the link was asked for in the time since `began`, the asks that ended before it
    /// left out: how many of each kind were asked, failed or got no answer, and the last
    /// [`TRACE_PRINTED`] of them, each with the milliseconds since `began` at which it began, how
    /// long it took and what it came to.
    pub fn since(&self, began: std::time::Instant) -> String {
        let record = self.lock();
        let within: Vec<&Asked> = record
            .kept
            .iter()
            .filter(|asked| asked.took.is_none_or(|took| asked.at + took >= began))
            .collect();
        if within.is_empty() {
            return format!(
                "the device's link was asked for nothing in the time of the wait ({} asks since it \
                 started)",
                record.made
            );
        }
        let mut kinds: std::collections::BTreeMap<&str, [usize; 3]> =
            std::collections::BTreeMap::new();
        for asked in &within {
            let counts = kinds.entry(asked.what).or_default();
            counts[0] += 1;
            match asked.came {
                Came::Failed(_) => counts[1] += 1,
                Came::Running | Came::Dropped => counts[2] += 1,
                Came::Answered(_) => {}
            }
        }
        let summary = kinds
            .iter()
            .map(|(what, [asked, failed, unanswered])| {
                format!("{what}: {asked} asked, {failed} failed, {unanswered} not answered")
            })
            .collect::<Vec<_>>()
            .join("; ");
        let lines = within
            .iter()
            .rev()
            .take(TRACE_PRINTED)
            .rev()
            .map(|asked| format!("\n  {}", asked.line(began)))
            .collect::<String>();
        format!(
            "the device's link was asked {} times in the time of the wait ({} since it started): \
             {summary}; the last {} of them, each with the milliseconds since the wait began at \
             which it began, how long it took and what it came to:{lines}",
            within.len(),
            record.made,
            within.len().min(TRACE_PRINTED)
        )
    }

    /// Says what the device's link was asked for a connection to its paired host since `began`, in
    /// words that tell the ways a phone with no connection can stand apart:
    ///
    /// - no ask since the pairing ended: the take-up never started;
    /// - one ask that has not ended, with its age: a stalled try, at the dial and the handshake,
    ///   which are the one step of a try's three that the link records;
    /// - several asks, each with its end and the gap before the next: tries that came again after
    ///   delays, or tries that each ran into the bound.
    ///
    /// The asks that ended before `began` are left out, but the last of them is named when no ask
    /// has come since. Each ask is shown with the milliseconds since `began` at which it began, how
    /// long it took and what it came to.
    pub fn takeup_since(&self, began: std::time::Instant) -> String {
        let now = std::time::Instant::now();
        let record = self.lock();
        let (before, within): (Vec<&Asked>, Vec<&Asked>) = record
            .kept
            .iter()
            .filter(|asked| TAKE_UP.contains(&asked.what))
            .partition(|asked| asked.took.is_some_and(|took| asked.at + took < began));
        let age = |asked: &Asked| now.saturating_duration_since(asked.at).as_millis();
        let count =
            |wanted: fn(&Came) -> bool| within.iter().filter(|asked| wanted(&asked.came)).count();
        let reading = match (within.as_slice(), before.last()) {
            ([], None) => format!(
                "NO ask: the take-up never started, for none of the {} asks of the device's link \
                 since it started was a connection to a paired host",
                record.made
            ),
            ([], Some(last)) => format!(
                "NO ask since the wait began, which is {} ms ago; the last one before it ended: {}; \
                 the take-up has not tried again",
                now.saturating_duration_since(began).as_millis(),
                last.line(began)
            ),
            ([only], _) if matches!(only.came, Came::Running) => format!(
                "ONE ask that has not ended, age {} ms: a stalled try, which stands at the dial and \
                 the handshake, the one step of a try's three that the link records (the product \
                 ends that step at {CONNECT_WITHIN:?})",
                age(only)
            ),
            ([.., last], _) if matches!(last.came, Came::Running) => format!(
                "{} asks, the last one has not ended, age {} ms: a stalled try after {} that ended",
                within.len(),
                age(last),
                within.len() - 1
            ),
            ([.., last], _) if matches!(last.came, Came::Answered(_)) => format!(
                "{} ask(s), the last one answered: the dial and the handshake came, so the try \
                 stands at the host's facts or the opening, which the link does not record (the \
                 product ends each at {CONNECT_WITHIN:?})",
                within.len()
            ),
            ([only], _) => format!(
                "ONE ask, which has ended, and none since in {} ms: the take-up is in the delay \
                 before its next try, or has stopped; {}",
                age(only).saturating_sub(only.took.map_or(0, |took| took.as_millis())),
                only.line(began)
            ),
            _ => format!(
                "{} asks, each with its end and the gap before the next: tries that came again \
                 after delays",
                within.len()
            ),
        };
        let counts = format!(
            "{} failed, {} given up on by the device at its bound, {} answered, {} not ended",
            count(|came| matches!(came, Came::Failed(_))),
            count(|came| matches!(came, Came::Dropped)),
            count(|came| matches!(came, Came::Answered(_))),
            count(|came| matches!(came, Came::Running))
        );
        let first = within.len().saturating_sub(TAKE_UP_PRINTED);
        let lines = within[first..]
            .iter()
            .enumerate()
            .map(|(place, asked)| {
                let gap = within.get(first + place + 1).zip(asked.took).map_or_else(
                    String::new,
                    |(next, took)| {
                        format!(
                            "; {} ms before the next ask",
                            next.at
                                .saturating_duration_since(asked.at + took)
                                .as_millis()
                        )
                    },
                );
                format!("\n  {}{gap}", asked.line(began))
            })
            .collect::<String>();
        format!(
            "{reading}. The asks for a connection to the paired host in the time of the wait \
             ({counts}; {} asks of the link since it started), each with the milliseconds since the \
             wait began at which it began, how long it took, what it came to and the gap before the \
             next:{lines}",
            record.made
        )
    }
}

impl Asked {
    /// This ask in one line, cut at [`TRACE_LINE`] characters.
    fn line(&self, began: std::time::Instant) -> String {
        let at = if self.at >= began {
            format!("+{}ms", self.at.duration_since(began).as_millis())
        } else {
            format!("-{}ms", began.duration_since(self.at).as_millis())
        };
        let took = self.took.map_or_else(
            || "was still running".to_owned(),
            |took| format!("took {}ms", took.as_millis()),
        );
        let came = match &self.came {
            Came::Running => String::new(),
            Came::Answered(note) if note.is_empty() => ", answered".to_owned(),
            Came::Answered(note) => format!(", answered: {note}"),
            Came::Failed(words) => format!(", failed: {words}"),
            Came::Dropped => ", dropped: the device stopped waiting for it".to_owned(),
        };
        format!("#{} {} at {at}, {took}{came}", self.number, self.what)
            .chars()
            .take(TRACE_LINE)
            .collect()
    }
}

/// An ask that has begun. It is ended by what the ask came to, or, when the device stops waiting
/// and drops the call, as dropped.
struct Asking {
    trace: Arc<LinkTrace>,
    number: usize,
    at: std::time::Instant,
    ended: bool,
}

impl Asking {
    fn end(mut self, came: Came) {
        self.ended = true;
        self.trace.end(self.number, self.at, came);
    }

    /// Ends the ask with the answer the call gave.
    fn answered<T>(self, answer: &Result<T, kr_client::pairing::link::LinkError>) {
        match answer {
            Ok(_) => self.end(Came::Answered(String::new())),
            Err(error) => self.end(Came::Failed(link_error_words(error))),
        }
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        if !self.ended {
            self.trace.end(self.number, self.at, Came::Dropped);
        }
    }
}

/// The kind of a link error and the words it carries: the variant, and the host's code and message,
/// or the text the library kept for a connection lost, which the error's own `Display` leaves out.
fn link_error_words(error: &kr_client::pairing::link::LinkError) -> String {
    use kr_client::pairing::link::LinkError;
    match error {
        LinkError::Lost(words) => format!("lost: {words}"),
        LinkError::Configuration(words) => format!("configuration: {words}"),
        LinkError::Refused(refusal) => {
            format!("refused: {}: {}", refusal.code, refusal.message)
        }
        LinkError::Membership(refusal, _) => {
            format!("membership: {}: {}", refusal.code, refusal.message)
        }
        LinkError::ConnectionRefused(refusal) => {
            format!("connection refused: {}: {}", refusal.code, refusal.message)
        }
        LinkError::Declined(refusal) => {
            format!("declined: {}: {}", refusal.code, refusal.message)
        }
        LinkError::Selection(_) => format!("selection: {error}"),
    }
}

/// A device's link, behind which the device's own is, with every ask of it recorded.
struct TracedLink {
    inner: Arc<dyn kr_client::pairing::link::HostLink>,
    trace: Arc<LinkTrace>,
}

impl kr_client::pairing::link::HostLink for TracedLink {
    fn dial<'a>(
        &'a self,
        network: &'a kr_protocol::pairing::NetworkConfig,
        endpoint: &'a kr_protocol::scalars::EndpointKey,
    ) -> kr_client::pairing::BoxFuture<
        'a,
        Result<iroh::endpoint::Connection, kr_client::pairing::link::LinkError>,
    > {
        let asking = self.trace.begin("dial");
        let call = self.inner.dial(network, endpoint);
        Box::pin(async move {
            let answer = call.await;
            match &answer {
                Ok(connection)
                    if kr_client::pairing::link::ConnectionPeer::of(connection).endpoint()
                        != *endpoint =>
                {
                    asking.end(Came::Answered(
                        "another endpoint than the one dialled answered".to_owned(),
                    ));
                }
                _ => asking.answered(&answer),
            }
            answer
        })
    }

    fn open_unpaired<'a>(
        &'a self,
        connection: &'a iroh::endpoint::Connection,
        identity: &'a kr_transport::handshake::LocalIdentity,
    ) -> kr_client::pairing::BoxFuture<
        'a,
        Result<Box<dyn kr_client::pairing::link::Preauth>, kr_client::pairing::link::LinkError>,
    > {
        let asking = self.trace.begin("open_unpaired");
        let call = self.inner.open_unpaired(connection, identity);
        let trace = Arc::clone(&self.trace);
        Box::pin(async move {
            let answer = call.await;
            asking.answered(&answer);
            answer.map(|inner| {
                Box::new(TracedPreauth { inner, trace })
                    as Box<dyn kr_client::pairing::link::Preauth>
            })
        })
    }

    fn connect_paired_transport<'a>(
        &'a self,
        host: &'a kr_client::pairing::paired::HostCredentials,
        identity: &'a kr_transport::handshake::LocalIdentity,
    ) -> kr_client::pairing::BoxFuture<
        'a,
        Result<
            Arc<dyn kr_client::transport::ControlTransport>,
            kr_client::pairing::link::LinkError,
        >,
    > {
        let asking = self.trace.begin("connect_paired_transport");
        let call = self.inner.connect_paired_transport(host, identity);
        Box::pin(async move {
            let answer = call.await;
            asking.answered(&answer);
            answer
        })
    }

    fn connect_paired<'a>(
        &'a self,
        host: &'a kr_client::pairing::paired::HostCredentials,
        identity: &'a kr_transport::handshake::LocalIdentity,
    ) -> kr_client::pairing::BoxFuture<
        'a,
        Result<kr_client::session::Session, kr_client::pairing::link::LinkError>,
    > {
        let asking = self.trace.begin("connect_paired");
        let call = self.inner.connect_paired(host, identity);
        Box::pin(async move {
            let answer = call.await;
            asking.answered(&answer);
            answer
        })
    }

    fn present_membership<'a>(
        &'a self,
        session: &'a kr_client::session::Session,
        host: &'a kr_client::pairing::paired::HostCredentials,
        identity: &'a kr_transport::handshake::LocalIdentity,
        presentation: kr_client::pairing::link::Presentation,
    ) -> kr_client::pairing::BoxFuture<'a, Result<(), kr_client::pairing::link::LinkError>> {
        let asking = self.trace.begin("present_membership");
        let call = self
            .inner
            .present_membership(session, host, identity, presentation);
        Box::pin(async move {
            let answer = call.await;
            asking.answered(&answer);
            answer
        })
    }

    fn forget_host<'a>(
        &'a self,
        host: &'a kr_client::pairing::paired::PairedHost,
    ) -> kr_client::pairing::BoxFuture<'a, ()> {
        self.inner.forget_host(host)
    }

    fn relay_refusal(
        &self,
        network: &kr_protocol::pairing::NetworkConfig,
        endpoint: &kr_protocol::scalars::EndpointKey,
    ) -> Option<kr_client::services::RelayRefusal> {
        self.inner.relay_refusal(network, endpoint)
    }
}

/// The pre-authorisation surface a device opened, with every question put to it recorded.
struct TracedPreauth {
    inner: Box<dyn kr_client::pairing::link::Preauth>,
    trace: Arc<LinkTrace>,
}

impl kr_client::pairing::link::Preauth for TracedPreauth {
    fn selection(&self) -> &kr_protocol::hello::HostSelection {
        self.inner.selection()
    }

    fn finish<'a>(
        &'a mut self,
        request: &'a kr_protocol::pairing::PairFinishRequest,
    ) -> kr_client::pairing::BoxFuture<
        'a,
        Result<kr_protocol::preauth::PairFinishResult, kr_client::pairing::link::LinkError>,
    > {
        let asking = self.trace.begin("pair.finish");
        let call = self.inner.finish(request);
        Box::pin(async move {
            let answer = call.await;
            asking.answered(&answer);
            answer
        })
    }

    fn redeem<'a>(
        &'a mut self,
        params: &'a kr_protocol::preauth::PairRedeemParams,
    ) -> kr_client::pairing::BoxFuture<
        'a,
        Result<kr_protocol::preauth::PairRedeemResult, kr_client::pairing::link::LinkError>,
    > {
        let asking = self.trace.begin("pair.redeem");
        let call = self.inner.redeem(params);
        Box::pin(async move {
            let answer = call.await;
            asking.answered(&answer);
            answer
        })
    }

    fn status<'a>(
        &'a mut self,
        params: &'a kr_protocol::preauth::PairStatusParams,
    ) -> kr_client::pairing::BoxFuture<
        'a,
        Result<kr_protocol::preauth::PairStatusResult, kr_client::pairing::link::LinkError>,
    > {
        let asking = self.trace.begin("pair.status");
        let call = self.inner.status(params);
        Box::pin(async move {
            let answer = call.await;
            asking.answered(&answer);
            answer
        })
    }
}

/// The words of the dial and of the question that [`losing_the_host`] fails.
pub const NO_ROUTE: &str = "the stand-in has no route to the host";
pub const QUESTION_LOST: &str = "the stand-in lost the question";

/// A way to a host that reaches it for the first dial and no more, and that loses every question put
/// to the surface it opens: the way of a phone whose host went quiet and then away. `dials` counts
/// the dials it was asked for.
pub fn losing_the_host(
    dials: Arc<std::sync::atomic::AtomicUsize>,
) -> companion_tauri::device::LinkWrap {
    Box::new(move |own, _pool| {
        Arc::new(LosingLink { own, dials }) as Arc<dyn kr_client::pairing::link::HostLink>
    })
}

struct LosingLink {
    own: Arc<dyn kr_client::pairing::link::HostLink>,
    dials: Arc<std::sync::atomic::AtomicUsize>,
}

impl kr_client::pairing::link::HostLink for LosingLink {
    fn dial<'a>(
        &'a self,
        network: &'a kr_protocol::pairing::NetworkConfig,
        endpoint: &'a kr_protocol::scalars::EndpointKey,
    ) -> kr_client::pairing::BoxFuture<
        'a,
        Result<iroh::endpoint::Connection, kr_client::pairing::link::LinkError>,
    > {
        let before = self.dials.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if before == 0 {
            return self.own.dial(network, endpoint);
        }
        Box::pin(async {
            Err(kr_client::pairing::link::LinkError::Lost(
                NO_ROUTE.to_owned(),
            ))
        })
    }

    fn open_unpaired<'a>(
        &'a self,
        connection: &'a iroh::endpoint::Connection,
        identity: &'a kr_transport::handshake::LocalIdentity,
    ) -> kr_client::pairing::BoxFuture<
        'a,
        Result<Box<dyn kr_client::pairing::link::Preauth>, kr_client::pairing::link::LinkError>,
    > {
        let call = self.own.open_unpaired(connection, identity);
        Box::pin(async move {
            let inner = call.await?;
            Ok(Box::new(LosingSurface { inner }) as Box<dyn kr_client::pairing::link::Preauth>)
        })
    }

    fn connect_paired_transport<'a>(
        &'a self,
        host: &'a kr_client::pairing::paired::HostCredentials,
        identity: &'a kr_transport::handshake::LocalIdentity,
    ) -> kr_client::pairing::BoxFuture<
        'a,
        Result<
            Arc<dyn kr_client::transport::ControlTransport>,
            kr_client::pairing::link::LinkError,
        >,
    > {
        self.own.connect_paired_transport(host, identity)
    }

    fn present_membership<'a>(
        &'a self,
        session: &'a kr_client::session::Session,
        host: &'a kr_client::pairing::paired::HostCredentials,
        identity: &'a kr_transport::handshake::LocalIdentity,
        presentation: kr_client::pairing::link::Presentation,
    ) -> kr_client::pairing::BoxFuture<'a, Result<(), kr_client::pairing::link::LinkError>> {
        self.own
            .present_membership(session, host, identity, presentation)
    }

    fn relay_refusal(
        &self,
        network: &kr_protocol::pairing::NetworkConfig,
        endpoint: &kr_protocol::scalars::EndpointKey,
    ) -> Option<kr_client::services::RelayRefusal> {
        self.own.relay_refusal(network, endpoint)
    }

    fn forget_host<'a>(
        &'a self,
        host: &'a kr_client::pairing::paired::PairedHost,
    ) -> kr_client::pairing::BoxFuture<'a, ()> {
        self.own.forget_host(host)
    }
}

struct LosingSurface {
    inner: Box<dyn kr_client::pairing::link::Preauth>,
}

impl kr_client::pairing::link::Preauth for LosingSurface {
    fn selection(&self) -> &kr_protocol::hello::HostSelection {
        self.inner.selection()
    }

    fn finish<'a>(
        &'a mut self,
        request: &'a kr_protocol::pairing::PairFinishRequest,
    ) -> kr_client::pairing::BoxFuture<
        'a,
        Result<kr_protocol::preauth::PairFinishResult, kr_client::pairing::link::LinkError>,
    > {
        self.inner.finish(request)
    }

    fn redeem<'a>(
        &'a mut self,
        params: &'a kr_protocol::preauth::PairRedeemParams,
    ) -> kr_client::pairing::BoxFuture<
        'a,
        Result<kr_protocol::preauth::PairRedeemResult, kr_client::pairing::link::LinkError>,
    > {
        self.inner.redeem(params)
    }

    fn status<'a>(
        &'a mut self,
        _params: &'a kr_protocol::preauth::PairStatusParams,
    ) -> kr_client::pairing::BoxFuture<
        'a,
        Result<kr_protocol::preauth::PairStatusResult, kr_client::pairing::link::LinkError>,
    > {
        Box::pin(async {
            Err(kr_client::pairing::link::LinkError::Lost(
                QUESTION_LOST.to_owned(),
            ))
        })
    }
}

/// `parts`, with the connections to a paired host governed by `control`.
pub fn govern(parts: &mut Parts, control: &Arc<LinkControl>) {
    if let Some(clock) = control.setup_clock.get() {
        parts.clock = clock.clone();
    }
    let control = Arc::clone(control);
    parts.link = Some(Box::new(move |own, pool| {
        *control.pool.lock().expect("the record") = Some(pool);
        Arc::new(ControlledLink { own, control }) as Arc<dyn kr_client::pairing::link::HostLink>
    }));
}

/// A phone that has paired with nothing, whose way to its host is put behind `link`.
pub fn unpaired_phone_behind(host: &Host, link: companion_tauri::device::LinkWrap) -> Phone {
    let data = tempfile::tempdir().expect("a directory");
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let room: Arc<dyn CandidateRoom> = Arc::new(host.room.clone());
    let paste = StubIntake::holding("", false);
    let mut behind = parts(Arc::clone(&secrets), Arc::clone(&room));
    behind.link = Some(link);
    let companion = Companion::start(
        data.path(),
        behind,
        Arc::new(NoOwner),
        Arc::clone(&paste) as Arc<dyn companion_tauri::pairing::IntakePlatform>,
    );
    Phone {
        companion,
        paste,
        secrets,
        room,
        data,
    }
}

/// A phone that has paired with nothing, whose connections to a paired host `control` governs.
pub fn unpaired_phone_controlled(host: &Host, control: &Arc<LinkControl>) -> Phone {
    controlled_with_ceremony(host, control, Arc::new(NoOwner))
}

pub fn controlled_with_ceremony(
    host: &Host,
    control: &Arc<LinkControl>,
    ceremony: Arc<dyn Ceremony>,
) -> Phone {
    let data = tempfile::tempdir().expect("a directory");
    let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
    let room: Arc<dyn CandidateRoom> = Arc::new(host.room.clone());
    let paste = StubIntake::holding("", false);
    let mut governed = parts(Arc::clone(&secrets), Arc::clone(&room));
    govern(&mut governed, control);
    let mut companion = Companion::start(
        data.path(),
        governed,
        ceremony,
        Arc::clone(&paste) as Arc<dyn companion_tauri::pairing::IntakePlatform>,
    );
    companion.control = Some(Arc::clone(control));
    Phone {
        companion,
        paste,
        secrets,
        room,
        data,
    }
}

impl Companion {
    /// What the page was told of the connection, in the order it was told: each state as the page
    /// received it.
    pub fn told_connection(&self) -> Vec<serde_json::Value> {
        self.connection
            .texts()
            .iter()
            .map(|text| serde_json::from_str(text).expect("a connection state"))
            .collect()
    }

    /// Waits until the page has been told the revision the owner stands at, so that nothing the
    /// application changed is still on its way.
    pub async fn told_everything(&self) {
        use tauri::Manager as _;

        let state = self.app.state::<companion_tauri::AppState>();
        let revision = state.contact_owner().revision();
        tokio::time::timeout(WATCHDOG, async {
            while self
                .told_connection()
                .last()
                .map(|told| told["revision"].as_u64())
                != Some(Some(revision))
            {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the publisher tells the last change");
    }
}

/// What the page names `host` by, from the pairing screen, without choosing it.
pub fn reference_for(companion: &Companion, host: &Host) -> String {
    let device = companion.device();
    let view = companion
        .call("pairing_view", json!({}))
        .expect("the pairing screen");
    view["hosts"]
        .as_array()
        .expect("hosts")
        .iter()
        .filter_map(|row| row["reference"].as_str())
        .find(|reference| {
            device
                .host_by_reference(reference)
                .expect("the list is read")
                .is_some_and(|paired| paired.host_endpoint_id == host.network().endpoint_id())
        })
        .expect("the host is listed")
        .to_owned()
}

/// The hosts a pass of the inbox answered with.
pub fn hosts_of(reply: &serde_json::Value) -> &Vec<serde_json::Value> {
    assert!(
        reply["revision"].is_u64(),
        "a pass answers with the revision its rows were read at: {reply}"
    );
    reply["hosts"]
        .as_array()
        .expect("a pass answers with its hosts")
}

/// How the owner says contact with the other host `reference` stands: its entry in `others` in the
/// connection's state, or null when the owner holds no outcome of it.
pub fn contact_of(companion: &Companion, reference: &str) -> serde_json::Value {
    let state = companion
        .call("connection_state", json!({}))
        .expect("the connection's state");
    state["others"]
        .as_array()
        .expect("the other hosts")
        .iter()
        .find(|other| other["reference"] == reference)
        .map_or(serde_json::Value::Null, |other| other["contact"].clone())
}

/// `answer`, a map, with the member `key` set to `value`.
pub fn with_member(
    answer: &kr_cbor::CanonicalValue,
    key: &str,
    value: kr_cbor::CanonicalValue,
) -> kr_cbor::CanonicalValue {
    let kr_cbor::CanonicalValue::Map(map) = answer else {
        panic!("an answer that is a map");
    };
    let others = map
        .entries()
        .iter()
        .filter(|(held, _)| held != key)
        .cloned();
    kr_cbor::CanonicalValue::Map(
        kr_cbor::CanonicalMap::from_entries(others.chain([(key.to_owned(), value)]))
            .expect("members that differ"),
    )
}

/// `answer`, a map, without the member `key`.
pub fn without_member(answer: &kr_cbor::CanonicalValue, key: &str) -> kr_cbor::CanonicalValue {
    let kr_cbor::CanonicalValue::Map(map) = answer else {
        panic!("an answer that is a map");
    };
    let others = map
        .entries()
        .iter()
        .filter(|(held, _)| held != key)
        .cloned();
    kr_cbor::CanonicalValue::Map(
        kr_cbor::CanonicalMap::from_entries(others).expect("members that differ"),
    )
}

/// The member `key` of `answer`, a map.
pub fn member<'a>(answer: &'a kr_cbor::CanonicalValue, key: &str) -> &'a kr_cbor::CanonicalValue {
    let kr_cbor::CanonicalValue::Map(map) = answer else {
        panic!("an answer that is a map");
    };
    map.get(key).expect("an answer that has the member")
}

/// A release of a level other than this build's: the later one or the earlier one.
pub fn release_of_another_level(later: bool) -> kr_protocol::hello::PackageVersion {
    use kr_protocol::hello::{PACKAGE_VERSION, PackageVersion};

    if PACKAGE_VERSION.major == 0 {
        PackageVersion {
            minor: if later {
                PACKAGE_VERSION.minor + 1
            } else {
                PACKAGE_VERSION.minor - 1
            },
            ..PACKAGE_VERSION
        }
    } else {
        PackageVersion {
            major: if later {
                PACKAGE_VERSION.major + 1
            } else {
                PACKAGE_VERSION.major - 1
            },
            minor: 0,
            patch: 0,
        }
    }
}

impl Companion {
    /// The attention desk the application visits the other hosts with.
    pub fn inbox(&self) -> Arc<companion_tauri::inbox::InboxDesk> {
        use tauri::Manager as _;
        self.app.state::<companion_tauri::AppState>().inbox()
    }

    /// Waits until the page was told a state whose host in use is the one `reference` names.
    pub async fn told_host(&self, reference: &str) {
        tokio::time::timeout(WATCHDOG, async {
            while !self
                .told_connection()
                .iter()
                .any(|state| state["host"]["reference"] == reference)
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the page is told of the host chosen");
    }
}

/// A host this computer owns, scripted by the case that starts it.
///
/// It takes each connection a paired device makes, completes the authorised handshake, serves the
/// frames of the control stream and answers as its script says: what the owner's watcher asks of a
/// host (`host.info`, the owner's pending confirmations and their completion) and the backup
/// checkpoint a host reports (`backup.checkpoint`), by a script the case changes between visits.
/// It logs each connection's beginning and end and each request.
pub mod scripted {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, MutexGuard};
    use std::time::Instant;

    use companion_tauri::device::Device;
    use kr_client::pairing::paired::PairedHost;
    use kr_crypto::connect::PairedPeer;
    use kr_crypto::keys::{DeviceKeys, StoredEnvelopeKeyPair};
    use kr_crypto::sealed::seal_stored_envelope;
    use kr_crypto::sign::SigningTranscript;
    use kr_crypto::store::{MemoryStore, SecretStore, store_device_keys};
    use kr_pairing::confirm::{HostEnrolment, Verifier, verify_confirmation};
    use kr_protocol::backup_checkpoint::{
        BackupCheckpointParams, BackupCheckpointResult, HOST_CHECKPOINT_PROOF_DOMAIN,
        HostCheckpoint, HostCheckpointProof, SealedCheckpointProof,
    };
    use kr_protocol::confirmation::{
        ConfirmationDisplay, OwnerConfirmationCompleteParams, OwnerConfirmationCompleteResult,
        OwnerConfirmationPendingResult, PendingConfirmation,
    };
    use kr_protocol::envelope::{
        ControlFrame, MutationRequest, Outcome, ParamsValue, Request, Response,
    };
    use kr_protocol::error::{ErrorCode, ProtocolError};
    use kr_protocol::hostinfo::HostInfoResult;
    use kr_protocol::ids::{
        ArchiveId, BackupGeneration, BootEpoch, BuildId, ClockEpoch, ConfirmationId,
        ControllerGeneration, DeviceId, DeviceKeyRevision, EnvironmentId, GrantId,
    };
    use kr_protocol::invitation::{InviteGrantKind, InviteModeKind, issuance_digest};
    use kr_protocol::method::Method;
    use kr_protocol::pairing::{OwnerConfirmationProof, OwnerConfirmationRequest, SensitiveAction};
    use kr_protocol::rights::ActionRight;
    use kr_protocol::scalars::{
        Bytes, Digest256, EndpointKey, KeyId, Nonce256, Nullable, StoredEnvelopeKey, TimestampMs,
        U64, Uuid,
    };
    use kr_protocol::service::GatewayOrigin;
    use kr_transport::handshake::{
        Admitted, HostEpochs, LocalIdentity, PairedDirectory, accept as accept_handshake,
    };

    use super::{DeviceClock, NoRoom, Parts, WATCHDOG, loopback};

    /// A checkpoint of the archive that `archive` names, at `generation`. Its manifest hash is one
    /// value for each pair.
    pub fn a_checkpoint(archive: u8, generation: u64) -> HostCheckpoint {
        let mut manifest = [archive; 32];
        manifest[..8].copy_from_slice(&generation.to_be_bytes());
        HostCheckpoint {
            service_origin: GatewayOrigin::new("https://storage.example").expect("an origin"),
            archive_id: ArchiveId::new(Uuid::from_bytes([archive; 16])),
            backup_generation: BackupGeneration::new(generation),
            encrypted_manifest_hash: Digest256::from_bytes(manifest),
        }
    }

    /// The four ways a box fails to show that the host made the answer for this ask.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Form {
        /// The box holds the challenge of another ask.
        Challenge,
        /// The box names another endpoint than the host's.
        Endpoint,
        /// The box holds another checkpoint than the answer names.
        Checkpoint,
        /// The box was sealed by a key other than the one the host's record declares.
        Key,
    }

    /// What a scripted host answers `backup.checkpoint` with, until the case scripts another step.
    #[derive(Clone, Debug)]
    pub enum Step {
        /// The checkpoint, in a box that proves it.
        Checkpoint(HostCheckpoint),
        /// That the host has published nothing, in a box that proves it.
        NothingPublished,
        /// An answer that names the checkpoint, in a box that does not prove it, in the given form.
        Unproven(Form, HostCheckpoint),
        /// A refusal as a host of an earlier release gives, which does not serve the method.
        PermissionDenied,
        /// An answer that names a checkpoint of generation 0, which no host publishes, in a box that
        /// proves the rest.
        Malformed,
        /// The step it holds, answered when the case releases the ask ([`ScriptedHost::release`]):
        /// each release lets one held ask through, whenever it comes. The step is the script's at
        /// the time the ask arrives.
        Held(Box<Step>),
        /// The ask is read and never answered. As with a held ask, the host serves no later frame of
        /// that connection: it waits for the connection to end, and another connection is served
        /// meanwhile.
        Silent,
        /// A fault of the stand-in itself, to show that it fails the case that owns the host: the
        /// task that serves the ask panics.
        Panic,
    }

    /// What a scripted host answers `owner.confirmation.pending` with, until the case scripts
    /// another.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Pending {
        /// The challenges the host holds, oldest first.
        Lists,
        /// The refusal a host gives a caller that is not its owner, while every other method is
        /// answered as the script says. A host does not answer so: it refuses a caller that is not
        /// its owner `backup.checkpoint` as well, since both methods need the right to manage the
        /// host, which is also what makes a caller its owner. A case may use the combination to show
        /// that no `backup.checkpoint` request follows a refused `pending`, and must not take the
        /// script's answer to a refused caller for what a host does.
        PermissionDenied,
    }

    /// What a scripted host saw on a connection.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Event {
        /// The connection was accepted and its handshake completed.
        Began,
        /// A request or a mutation arrived, named by its method.
        Asked(String),
        /// The host holds back the answer to the request of that method that it logged last on the
        /// connection: it waits for a release, or it never answers. A line is one point where the
        /// answer is held back, not one ask. A held `Silent` step and a held step inside a held
        /// step log two lines for the one ask, and a release that comes before the host reads the
        /// ask lets it through and logs none.
        Withheld(String),
        /// The connection ended, whoever ended it.
        Ended,
    }

    /// One line of a scripted host's log.
    #[derive(Clone, Debug)]
    pub struct Seen {
        /// Which connection: they are numbered from 1 in the order they were accepted.
        pub connection: u64,
        /// The device the host authenticated on the connection, as the host knew it then.
        pub device_id: DeviceId,
        /// What happened.
        pub event: Event,
        /// When the host saw it.
        pub at: Instant,
    }

    impl Seen {
        /// The method, when this line is a request.
        pub fn method(&self) -> Option<&str> {
            match &self.event {
                Event::Asked(method) => Some(method),
                Event::Began | Event::Withheld(_) | Event::Ended => None,
            }
        }
    }

    /// The devices a scripted host knows, by the endpoint each one connects from. A case changes who
    /// the host takes an endpoint for, as a host does that pairs a device again.
    #[derive(Debug, Default)]
    struct Directory(Mutex<Vec<PairedPeer>>);

    impl PairedDirectory for Directory {
        fn paired_peer(&self, endpoint_id: &EndpointKey) -> Option<PairedPeer> {
            self.0
                .lock()
                .expect("the directory")
                .iter()
                .find(|peer| peer.endpoint_id == *endpoint_id)
                .copied()
        }
    }

    impl Directory {
        /// Whether the host takes `device_id` for an owner device now.
        fn owns(&self, device_id: DeviceId) -> bool {
            self.0
                .lock()
                .expect("the directory")
                .iter()
                .any(|peer| peer.device_id == device_id)
        }

        /// The owner device whose authorisation key is the one `key_id` names.
        fn signer(&self, key_id: KeyId) -> Option<PairedPeer> {
            self.0
                .lock()
                .expect("the directory")
                .iter()
                .find(|peer| Verifier::Key(peer.authorisation).key_id() == key_id)
                .copied()
        }
    }

    /// The challenges the host holds open for its owner, and the proof and result of each one it
    /// has taken a completion for.
    #[derive(Default)]
    struct Book {
        pending: Vec<PendingConfirmation>,
        answered: Vec<(OwnerConfirmationProof, OwnerConfirmationCompleteResult)>,
    }

    /// What the connections of one scripted host share with its case.
    struct Shared {
        host_device_id: DeviceId,
        endpoint_id: EndpointKey,
        /// The host's stored-envelope pair, which makes each box.
        envelope: StoredEnvelopeKeyPair,
        environment_id: EnvironmentId,
        directory: Directory,
        script: Mutex<Step>,
        listing: Mutex<Pending>,
        holds: tokio::sync::Semaphore,
        numbered: AtomicU64,
        log: Mutex<Vec<Seen>>,
        noted: tokio::sync::Notify,
        open: Mutex<Vec<(u64, iroh::endpoint::Connection)>>,
        book: Mutex<Book>,
        /// The clock the host checks a proof's expiry against.
        clock: DeviceClock,
        /// The panics of the tasks that serve connections, one line each.
        faults: Mutex<Vec<String>>,
    }

    /// What the host decided to answer a frame with when it read the frame, before it logged it.
    struct Prepared {
        /// How many releases the answer waits for.
        holds: usize,
        /// The answer, or none when the host never answers.
        answer: Option<ControlFrame>,
        /// Whether the task serving the frame panics, to show that a fault of the host surfaces.
        panics: bool,
    }

    impl Prepared {
        fn answered(request_id: kr_protocol::ids::RequestId, outcome: Outcome) -> Self {
            Self {
                holds: 0,
                answer: Some(ControlFrame::Response(Response {
                    request_id,
                    outcome,
                })),
                panics: false,
            }
        }
    }

    impl Shared {
        fn entries(&self) -> MutexGuard<'_, Vec<Seen>> {
            self.log.lock().expect("the log")
        }

        fn book(&self) -> MutexGuard<'_, Book> {
            self.book.lock().expect("the book")
        }

        fn note(&self, connection: u64, device_id: DeviceId, event: Event) {
            self.entries().push(Seen {
                connection,
                device_id,
                event,
                at: Instant::now(),
            });
            self.noted.notify_waiters();
        }

        /// The last `count` lines of the log, one per line of text, for a failure to show.
        fn last_lines(&self, count: usize) -> String {
            let log = self.entries();
            let from = log.len().saturating_sub(count);
            log[from..]
                .iter()
                .map(|seen| format!("  connection {}: {:?}", seen.connection, seen.event))
                .collect::<Vec<_>>()
                .join("\n")
        }

        /// Records how a connection's task ended, when it ended by a panic.
        fn settle(&self, ended: Result<(), tokio::task::JoinError>) {
            if let Err(error) = ended
                && error.is_panic()
            {
                let payload = error.into_panic();
                let message = payload
                    .downcast_ref::<&str>()
                    .map(|text| (*text).to_owned())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "a panic with no message".to_owned());
                self.faults.lock().expect("the faults").push(format!(
                    "the scripted host's connection task panicked: {message}"
                ));
                self.noted.notify_waiters();
            }
        }

        /// Fails the case that owns the host when one of its tasks panicked.
        fn check(&self) {
            let faults = self.faults.lock().expect("the faults").join("; ");
            assert!(faults.is_empty(), "{faults}");
        }

        /// The device `keys` belong to is `device_id` to this host from now on.
        fn pair(&self, keys: &DeviceKeys, device_id: DeviceId) {
            let peer = PairedPeer {
                device_id,
                device_key_revision: DeviceKeyRevision::new(1),
                authorisation: *keys.authorisation.public(),
                endpoint_id: *keys.transport.public(),
            };
            let mut directory = self.directory.0.lock().expect("the directory");
            directory.retain(|known| known.endpoint_id != peer.endpoint_id);
            directory.push(peer);
        }

        /// What `host.info` answers: the host's environment and nothing a case reads.
        fn host_info(&self) -> HostInfoResult {
            HostInfoResult {
                build_id: BuildId::new("kr-test/0").expect("a build"),
                protocol_version: kr_protocol::hello::PROTOCOL_VERSION,
                environment_id: self.environment_id,
                generation: ControllerGeneration::new(1),
                boot_identity: kr_protocol::identity::BootIdentity {
                    source: kr_protocol::identity::BootIdentitySource::BootTime,
                    value: Bytes::new(Vec::new()),
                },
                started_at_ms: TimestampMs::new(kr_ipc::now_ms().get()),
                live_sessions: U64::new(0),
                session_limit: U64::new(8),
                default_worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
                power: kr_protocol::desktop::SleepInhibitionState {
                    holder: Nullable::null(),
                    withheld_reason: Nullable::null(),
                    ..kr_protocol::desktop::SleepInhibitionState::off(
                        kr_protocol::desktop::InhibitionMechanism::None,
                        kr_protocol::desktop::PowerSource::Unknown,
                    )
                },
                machine: None,
                privacy: None,
                default_shell_mode: None,
                worker_program: None,
                package_version: None,
            }
        }

        /// What the host answers a read with, decided now: the script's step, the host's challenges
        /// and what the case scripted for `owner.confirmation.pending` are the ones of the moment
        /// the host reads the request, whatever a case does once the log shows it.
        fn read(&self, request: &Request, caller: DeviceId) -> Prepared {
            let method = request.method.as_str();
            let answered = |outcome| Prepared::answered(request.request_id, outcome);
            if method == Method::HostInfo.entry().name {
                return answered(ok(&self.host_info()));
            }
            if method == Method::OwnerConfirmationPending.entry().name {
                let refused = *self.listing.lock().expect("the listing")
                    == Pending::PermissionDenied
                    || !self.directory.owns(caller);
                return answered(if refused {
                    Outcome::Error(ProtocolError::new(
                        ErrorCode::PermissionDenied,
                        "only this host's owner reads its outstanding confirmations",
                    ))
                } else {
                    ok(&OwnerConfirmationPendingResult {
                        pending: self.book().pending.clone(),
                    })
                });
            }
            if method == Method::BackupCheckpoint.entry().name {
                return self.checkpoint(request);
            }
            answered(Outcome::Error(ProtocolError::new(
                ErrorCode::PermissionDenied,
                "this host does not serve the method",
            )))
        }

        /// What the host answers `backup.checkpoint` with, as the script says: a box made from the
        /// functions the host's handler makes its own with, the signing transcript of the proof's
        /// object and the sealing of a stored envelope, never a second copy of the format.
        fn checkpoint(&self, request: &Request) -> Prepared {
            let answered = |outcome| Prepared::answered(request.request_id, outcome);
            let Ok(ask) = request.params.to_typed::<BackupCheckpointParams>() else {
                return answered(Outcome::Error(ProtocolError::new(
                    ErrorCode::InvalidArgument,
                    "the ask names no challenge and no reply key",
                )));
            };
            let mut step = self.script.lock().expect("the script").clone();
            let mut holds = 0;
            while let Step::Held(held) = step {
                holds += 1;
                step = *held;
            }
            let proven = |held: Option<HostCheckpoint>| {
                ok(&BackupCheckpointResult {
                    checkpoint: Nullable(held.clone()),
                    proof: boxed(
                        &self.envelope,
                        &ask.reply_key,
                        ask.challenge,
                        self.endpoint_id,
                        held,
                    ),
                })
            };
            let outcome = match step {
                Step::Checkpoint(held) => proven(Some(held)),
                Step::NothingPublished => proven(None),
                Step::Unproven(form, named) => {
                    let stranger = StoredEnvelopeKeyPair::generate().expect("a key pair");
                    let (sealer, challenge, endpoint, holds) = match form {
                        Form::Challenge => (
                            &self.envelope,
                            Nonce256::from_bytes([0x5A; 32]),
                            self.endpoint_id,
                            named.clone(),
                        ),
                        Form::Endpoint => (
                            &self.envelope,
                            ask.challenge,
                            EndpointKey::from_bytes([0x5B; 32]),
                            named.clone(),
                        ),
                        Form::Checkpoint => {
                            // Another checkpoint of the same archive and generation: its manifest
                            // hash differs, which holds at every generation.
                            let mut hash = *named.encrypted_manifest_hash.as_bytes();
                            hash[31] ^= 0xFF;
                            (
                                &self.envelope,
                                ask.challenge,
                                self.endpoint_id,
                                HostCheckpoint {
                                    encrypted_manifest_hash: Digest256::from_bytes(hash),
                                    ..named.clone()
                                },
                            )
                        }
                        Form::Key => (&stranger, ask.challenge, self.endpoint_id, named.clone()),
                    };
                    ok(&BackupCheckpointResult {
                        checkpoint: Nullable(Some(named)),
                        proof: boxed(sealer, &ask.reply_key, challenge, endpoint, Some(holds)),
                    })
                }
                Step::PermissionDenied => Outcome::Error(ProtocolError::new(
                    ErrorCode::PermissionDenied,
                    "this host does not serve the method",
                )),
                Step::Malformed => proven(Some(HostCheckpoint {
                    backup_generation: BackupGeneration::new(0),
                    ..a_checkpoint(1, 1)
                })),
                Step::Held(_) => unreachable!("every hold was passed above"),
                Step::Silent => {
                    return Prepared {
                        holds,
                        answer: None,
                        panics: false,
                    };
                }
                Step::Panic => {
                    return Prepared {
                        holds,
                        answer: None,
                        panics: true,
                    };
                }
            };
            Prepared {
                holds,
                ..answered(outcome)
            }
        }

        /// The answer to a mutation: the completion of a challenge is answered with the method's own
        /// result in one frame, and the challenge stays listed, answered.
        ///
        /// The proof is checked by the product's own function, `verify_confirmation`: the request
        /// it answers, its channel, the member a channel carries, its expiry, its signer's key
        /// identifier and its signature. Four things that no product function does for a caller
        /// outside the host are refused here, as the host refuses them: a proof that presents a
        /// bootstrap key; a signer that is no owner device; a caller that is not the signer's
        /// device; another proof for a challenge that has been answered. The same proof again is
        /// answered with the result it had. What this host does not check: the sweep of challenges
        /// that ran out, the action that carried the proof (a reused action, a repeat under
        /// another action), whether the request's display is one the caller may confirm, and the
        /// environment the mutation targets.
        fn mutate(&self, mutation: &MutationRequest, caller: DeviceId) -> Outcome {
            let refused = |code, why: &str| Outcome::Error(ProtocolError::new(code, why));
            let required = |why: &str| refused(ErrorCode::OwnerConfirmationRequired, why);
            if mutation.method.as_str() != Method::OwnerConfirmationComplete.entry().name {
                return refused(
                    ErrorCode::PermissionDenied,
                    "this host does not serve the method",
                );
            }
            let Ok(params) = mutation
                .params
                .to_typed::<OwnerConfirmationCompleteParams>()
            else {
                return refused(ErrorCode::InvalidArgument, "the completion names no proof");
            };
            if params.bootstrap_signer.is_present() {
                return required("only a bootstrap proof presents its own key");
            }
            let proof = &params.proof;
            let id = proof.request.confirmation_id;
            let mut book = self.book();
            let Some(listed) = book
                .pending
                .iter()
                .position(|listed| listed.request.confirmation_id == id)
            else {
                return required("that challenge is not outstanding on this host");
            };
            let Some(owner) = self.directory.signer(proof.signer_key_id) else {
                return required("the signer is not an owner device of this host");
            };
            if owner.device_id != caller {
                return required("a device completes the confirmations it signed itself");
            }
            if let Err(error) = verify_confirmation(
                &self.clock,
                &book.pending[listed].request,
                proof,
                &Verifier::Key(owner.authorisation),
                HostEnrolment::Enrolled,
            ) {
                return refused(error.code(), &error.to_string());
            }
            if let Some((taken, result)) = book
                .answered
                .iter()
                .find(|(taken, _)| taken.request.confirmation_id == id)
            {
                return if taken == proof {
                    ok(result)
                } else {
                    required("that challenge has already been answered with another proof")
                };
            }
            book.pending[listed].answered = true;
            let result = OwnerConfirmationCompleteResult {
                confirmation_id: id,
                channel: proof.channel,
                answered_at_ms: TimestampMs::new(kr_ipc::now_ms().get()),
            };
            book.answered.push((proof.clone(), result.clone()));
            ok(&result)
        }

        /// What the host answers `frame` with, decided when the host reads it, or none when `frame`
        /// is no request and no mutation. `caller` is the device the connection was authenticated
        /// as.
        fn prepare(&self, frame: &ControlFrame, caller: DeviceId) -> Option<(String, Prepared)> {
            match frame {
                ControlFrame::Request(request) => Some((
                    request.method.as_str().to_owned(),
                    self.read(request, caller),
                )),
                ControlFrame::Mutation(mutation) => Some((
                    mutation.method.as_str().to_owned(),
                    Prepared::answered(mutation.request_id, self.mutate(mutation, caller)),
                )),
                _ => None,
            }
        }
    }

    /// A result as the host answers a request with it.
    fn ok(result: &impl serde::Serialize) -> Outcome {
        Outcome::Ok(ParamsValue::from_typed(result).expect("a value"))
    }

    /// The box `sender` makes to `reply_key`, holding exactly these four things: the plaintext is
    /// the signing transcript of the proof's object under its domain, as the host's handler writes
    /// it, and the box is the sealing of a stored envelope.
    fn boxed(
        sender: &StoredEnvelopeKeyPair,
        reply_key: &StoredEnvelopeKey,
        challenge: Nonce256,
        endpoint: EndpointKey,
        holds: Option<HostCheckpoint>,
    ) -> SealedCheckpointProof {
        let plaintext = SigningTranscript::from_object(
            HOST_CHECKPOINT_PROOF_DOMAIN,
            &HostCheckpointProof {
                challenge,
                host_endpoint_id: endpoint,
                checkpoint: Nullable(holds),
            },
        )
        .expect("the bytes");
        let (nonce, ciphertext) =
            seal_stored_envelope(sender, reply_key, plaintext.as_bytes()).expect("a box");
        SealedCheckpointProof {
            nonce,
            ciphertext: Bytes::new(ciphertext),
        }
    }

    /// Logs the end of a connection, however its serving ends, and forgets the connection.
    struct Served {
        shared: Arc<Shared>,
        connection: u64,
        device_id: DeviceId,
    }

    impl Drop for Served {
        fn drop(&mut self) {
            self.shared
                .open
                .lock()
                .expect("the connections")
                .retain(|(number, _)| *number != self.connection);
            self.shared
                .note(self.connection, self.device_id, Event::Ended);
        }
    }

    /// Takes connections until the endpoint closes. Each is served by a task of its own, which this
    /// one owns and collects as each ends: a panic of one is recorded for the case that owns the
    /// host, and when this task ends it has joined every task it started.
    async fn serve(endpoint: iroh::Endpoint, identity: Arc<LocalIdentity>, shared: Arc<Shared>) {
        let mut connections = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                incoming = endpoint.accept() => {
                    let Some(incoming) = incoming else { break };
                    connections.spawn(serve_connection(
                        incoming,
                        Arc::clone(&identity),
                        Arc::clone(&shared),
                    ));
                }
                Some(ended) = connections.join_next(), if !connections.is_empty() => {
                    shared.settle(ended);
                }
            }
        }
        while let Some(ended) = connections.join_next().await {
            shared.settle(ended);
        }
    }

    /// Serves one connection: the handshake, then the frames of its control stream until it ends.
    /// Each frame is answered before the next is read, as a host does, so a request that the host
    /// holds holds the frames behind it on its connection. The end of the connection is seen at
    /// once, also while an answer is held.
    async fn serve_connection(
        incoming: iroh::endpoint::Incoming,
        identity: Arc<LocalIdentity>,
        shared: Arc<Shared>,
    ) {
        let Ok(connection) = incoming.await else {
            return;
        };
        let clock: Arc<dyn kr_transport::clock::ContinuousClock> =
            Arc::new(kr_transport::clock::ManualClock::new());
        let windows = kr_transport::window::ActionWindowIssuer::new(
            clock,
            kr_transport::window::MAX_WINDOW_VALIDITY,
        );
        let challenges = Arc::new(Mutex::new(kr_crypto::connect::ChallengeLedger::with_limit(
            16,
        )));
        let Ok(Admitted::Authorised(authorised)) = accept_handshake(
            &connection,
            &identity,
            HostEpochs {
                boot_epoch: BootEpoch::new(1),
                clock_epoch: ClockEpoch::new(1),
            },
            &shared.directory,
            &challenges,
            &windows,
        )
        .await
        else {
            return;
        };
        let number = shared.numbered.fetch_add(1, Ordering::SeqCst) + 1;
        let device_id = authorised.peer_device_id;
        shared
            .open
            .lock()
            .expect("the connections")
            .push((number, connection.clone()));
        let _served = Served {
            shared: Arc::clone(&shared),
            connection: number,
            device_id,
        };
        shared.note(number, device_id, Event::Began);
        let mut reader = authorised.control_reader;
        let mut writer = authorised.control_writer;
        loop {
            let frame = match reader.read_message::<ControlFrame>().await {
                Ok(Some(frame)) => frame,
                _ => return,
            };
            // What the host answers is decided here, before the log shows the request.
            let Some((method, prepared)) = shared.prepare(&frame, device_id) else {
                continue;
            };
            shared.note(number, device_id, Event::Asked(method.clone()));
            assert!(!prepared.panics, "the scripted host was scripted to panic");
            for _ in 0..prepared.holds {
                if let Ok(permit) = shared.holds.try_acquire() {
                    permit.forget();
                    continue;
                }
                shared.note(number, device_id, Event::Withheld(method.clone()));
                tokio::select! {
                    permit = shared.holds.acquire() => {
                        permit.expect("the holds stay open").forget();
                    }
                    _ = connection.closed() => return,
                }
            }
            let Some(answer) = prepared.answer else {
                // A host answers a frame before it serves the next: with no answer to come, the
                // connection serves nothing more until it ends.
                shared.note(number, device_id, Event::Withheld(method));
                connection.closed().await;
                return;
            };
            if writer.write_message(&answer).await.is_err() {
                return;
            }
        }
    }

    /// A host this computer owns, scripted by the case.
    ///
    /// It answers each frame of a connection before it reads the next, as a host does, and decides
    /// what it answers when it reads the frame, before its log shows the frame. It checks a
    /// completion as the host's own confirmation check does (see `Shared::mutate`), and does not
    /// spend a challenge: an answered one stays listed for good, where a host drops it once spent.
    /// It does not sweep challenges that ran out.
    ///
    /// What it does with a replaced identity differs from a host's. A host pairs an endpoint again
    /// only after the earlier record ended and its withdrawal was fenced; it checks the connection's
    /// registration before it reads, dispatches or writes each frame, refuses a withdrawn
    /// connection `PERMISSION_DENIED` and closes it, and the close stops writes that had begun. This
    /// host keeps a connection that it accepted for an identity that `pair` replaced open and
    /// serves it as scripted: it answers `host.info` and `backup.checkpoint` there, refuses
    /// `owner.confirmation.pending` with the code a host gives a caller that is not its owner, and
    /// refuses a proof carried on it with `OWNER_CONFIRMATION_REQUIRED`, where a host gives the
    /// withdrawn refusal or no answer. A case that releases a held answer after `pair` gets an
    /// answer that only this host sends.
    ///
    /// It differs for a caller that is not its owner too: a host refuses such a caller
    /// `backup.checkpoint` as well as `owner.confirmation.pending` (see `Pending::PermissionDenied`),
    /// and this host refuses the second only.
    ///
    /// A panic of one of its tasks fails the case that owns it, at the case's next look at the host
    /// (`until`, `log`, `asked`) or at `stop`.
    pub struct ScriptedHost {
        /// This computer's record of it, as the device it was started for.
        pub record: PairedHost,
        shared: Arc<Shared>,
        endpoint: iroh::Endpoint,
        /// The task that takes connections and has joined every task it started when it ends.
        serving: Option<tokio::task::JoinHandle<()>>,
    }

    impl Drop for ScriptedHost {
        /// A host dropped without `stop` is cancelled with the tasks it started.
        fn drop(&mut self) {
            if let Some(serving) = self.serving.take() {
                serving.abort();
            }
        }
    }

    impl ScriptedHost {
        /// Starts a host on the loopback network that takes the device holding `device_keys` for its
        /// owner. Until the case scripts it, it answers `host.info`, lists no challenge, and answers
        /// `backup.checkpoint` that it has published nothing, in a box that proves it.
        pub async fn start(device_keys: &DeviceKeys, name: &str) -> Self {
            let host_keys = DeviceKeys::generate().expect("keys");
            let config = kr_transport::config::EndpointConfig {
                bind_addr: Some(loopback()),
                ..kr_transport::config::EndpointConfig::default()
            };
            let endpoint = kr_transport::endpoint::bind_listener(&config, &host_keys.transport)
                .await
                .expect("a listening endpoint");
            let host_device_id = DeviceId::new(kr_ipc::new_uuid());
            let device_id = DeviceId::new(kr_ipc::new_uuid());
            let identity = Arc::new(LocalIdentity::new(
                host_device_id,
                DeviceKeyRevision::new(1),
                *host_keys.transport.public(),
                host_keys.authorisation.clone(),
                BuildId::new("kr-test/0").expect("a build"),
            ));
            let shared = Arc::new(Shared {
                host_device_id,
                endpoint_id: *host_keys.transport.public(),
                envelope: host_keys.stored_envelope.clone(),
                environment_id: EnvironmentId::new(kr_ipc::new_uuid()),
                directory: Directory::default(),
                script: Mutex::new(Step::NothingPublished),
                listing: Mutex::new(Pending::Lists),
                holds: tokio::sync::Semaphore::new(0),
                numbered: AtomicU64::new(0),
                log: Mutex::new(Vec::new()),
                noted: tokio::sync::Notify::new(),
                open: Mutex::new(Vec::new()),
                book: Mutex::new(Book::default()),
                clock: DeviceClock::current().expect("a clock"),
                faults: Mutex::new(Vec::new()),
            });
            shared.pair(device_keys, device_id);
            let serving = Some(tokio::spawn(serve(
                endpoint.clone(),
                identity,
                Arc::clone(&shared),
            )));
            let mut network_config = config.to_network_config().expect("a configuration");
            network_config.direct_addresses = endpoint
                .bound_sockets()
                .into_iter()
                .map(|socket| {
                    kr_protocol::pairing::NetworkHint::new(socket.to_string()).expect("a hint")
                })
                .collect();
            let record = PairedHost {
                host_device_id,
                host_key_revision: DeviceKeyRevision::new(1),
                host_keys: host_keys.public_keys(),
                host_endpoint_id: *host_keys.transport.public(),
                network_config,
                device_id,
                grant_id: GrantId::new(kr_ipc::new_uuid()),
                proposed_grant: kr_pairing::grants::personal_owner_grant(),
                name: Some(name.to_owned()),
                paired_at_ms: kr_ipc::now_ms().get(),
                device_key_revision: DeviceKeyRevision::new(1),
            };
            Self {
                record,
                shared,
                endpoint,
                serving,
            }
        }

        /// From now on the host takes the device holding `device_keys` for `device_id`, which
        /// replaces the identity it had for those keys, as a host does that pairs the device again.
        /// A connection made before the call stays open and is served as the doc of
        /// [`ScriptedHost`] says, which a host does not do: it withdraws such a connection. Returns
        /// this computer's record of that pairing, which a connection made with it is authenticated
        /// as.
        pub fn pair(&self, device_keys: &DeviceKeys, device_id: DeviceId) -> PairedHost {
            self.shared.pair(device_keys, device_id);
            PairedHost {
                device_id,
                grant_id: GrantId::new(kr_ipc::new_uuid()),
                ..self.record.clone()
            }
        }

        /// Scripts what the host answers `backup.checkpoint` with from now on.
        pub fn script(&self, step: Step) {
            *self.shared.script.lock().expect("the script") = step;
        }

        /// Lets one held ask through.
        pub fn release(&self) {
            self.shared.holds.add_permits(1);
        }

        /// Makes the host hold a challenge for its owner, as a host does that is asked to issue an
        /// invitation: one the owner's device can check, and which the host lists until it is spent.
        /// This host never spends one.
        pub fn ask_owner(&self) -> ConfirmationId {
            let grant = crate::net_support::proposal(&[ActionRight::SessionView]);
            let request = OwnerConfirmationRequest {
                confirmation_id: ConfirmationId::new(kr_ipc::new_uuid()),
                action: SensitiveAction::IssueInvitation,
                action_digest: issuance_digest(
                    InviteModeKind::Direct,
                    None,
                    InviteGrantKind::SessionInvitation,
                    &grant,
                )
                .expect("a digest"),
                destination_keys: Nullable::null(),
                destination_rights: grant.actions.clone(),
                host_device_id: self.shared.host_device_id,
                host_endpoint_id: self.shared.endpoint_id,
                nonce: kr_transport::random::fresh_nonce().expect("a nonce"),
                expires_at_ms: TimestampMs::new(kr_ipc::now_ms().get() + 10 * 60 * 1000),
            };
            let confirmation_id = request.confirmation_id;
            self.shared.book().pending.push(PendingConfirmation {
                request,
                display: ConfirmationDisplay::IssueInvitation {
                    mode: InviteModeKind::Direct,
                    rendezvous_origin: Nullable::null(),
                    grant_kind: InviteGrantKind::SessionInvitation,
                    proposed_grant: grant,
                },
                answered: false,
            });
            confirmation_id
        }

        /// What the host answered the completions it took with, in order.
        pub fn completions(&self) -> Vec<OwnerConfirmationCompleteResult> {
            self.shared
                .book()
                .answered
                .iter()
                .map(|(_, result)| result.clone())
                .collect()
        }

        /// Everything the host saw, in order.
        pub fn log(&self) -> Vec<Seen> {
            self.shared.check();
            self.shared.entries().clone()
        }

        /// The lines of the log that are requests for `method`, in order.
        pub fn asked(&self, method: Method) -> Vec<Seen> {
            self.shared.check();
            self.shared
                .entries()
                .iter()
                .filter(|seen| seen.method() == Some(method.entry().name))
                .cloned()
                .collect()
        }

        /// Scripts what the host answers `owner.confirmation.pending` with from now on.
        pub fn script_pending(&self, pending: Pending) {
            *self.shared.listing.lock().expect("the listing") = pending;
        }

        /// Waits until the log is one `wanted` accepts. It decides by what was logged and wakes
        /// when more is, so it ends when the line is logged and never by a time. `what` names the
        /// wait in the failure that the watchdog gives.
        pub async fn until(&self, what: &str, wanted: impl Fn(&[Seen]) -> bool) {
            let reached = tokio::time::timeout(WATCHDOG, async {
                loop {
                    let noted = self.shared.noted.notified();
                    tokio::pin!(noted);
                    noted.as_mut().enable();
                    self.shared.check();
                    // `wanted` sees a copy, so that it may look at the host itself.
                    let log = self.shared.entries().clone();
                    if wanted(&log) {
                        return;
                    }
                    noted.await;
                }
            })
            .await;
            assert!(
                reached.is_ok(),
                "the scripted host's log did not reach {what} within the watchdog; its last lines:\n{}",
                self.shared.last_lines(8)
            );
        }

        /// Waits until the host has completed `count` handshakes.
        pub async fn accepted(&self, count: u64) {
            self.until(&format!("{count} accepted connections"), |log| {
                log.iter().filter(|seen| seen.event == Event::Began).count() as u64 >= count
            })
            .await;
        }

        /// Waits until the host has been asked for `method` `count` times.
        pub async fn until_asked(&self, method: Method, count: usize) {
            let name = method.entry().name;
            self.until(&format!("{count} asks for {name}"), |log| {
                log.iter()
                    .filter(|seen| seen.method() == Some(name))
                    .count()
                    >= count
            })
            .await;
        }

        /// Waits until the log holds `count` [`Event::Withheld`] lines: the points where the host
        /// holds an answer back, for a release or for good. It counts lines and not asks, so a case
        /// that waits for the n-th ask counts the lines that the earlier asks log (see
        /// [`Event::Withheld`]).
        pub async fn until_withheld(&self, count: usize) {
            self.until(&format!("{count} withheld answers"), |log| {
                log.iter()
                    .filter(|seen| matches!(seen.event, Event::Withheld(_)))
                    .count()
                    >= count
            })
            .await;
        }

        /// Waits until the host saw connection `connection` end.
        pub async fn until_ended(&self, connection: u64) {
            self.until(&format!("the end of connection {connection}"), |log| {
                log.iter()
                    .any(|seen| seen.connection == connection && seen.event == Event::Ended)
            })
            .await;
        }

        /// Ends the connections the host has accepted and that still stand, and no other.
        pub fn end_connections(&self) {
            for (_, connection) in self.shared.open.lock().expect("the connections").iter() {
                connection.close(7_u32.into(), b"the scripted host ended the connection");
            }
        }

        /// Stops the host: ends its connections and waits until the tasks that served them have
        /// ended. A panic of one of them fails the case here.
        pub async fn stop(mut self) {
            self.endpoint.close().await;
            if let Some(serving) = self.serving.take()
                && let Err(error) = serving.await
                && error.is_panic()
            {
                std::panic::resume_unwind(error.into_panic());
            }
            self.shared.check();
        }
    }

    /// This computer as the owner of `host`: the owner's keys in its store and its record of the
    /// host, whose connections go through the device's own link. The device reports its changes
    /// to no one, so nothing it holds refers back to it, and it ends when the case drops it.
    pub fn owner_device(
        host: &ScriptedHost,
        owner_keys: &DeviceKeys,
        data: &std::path::Path,
    ) -> Arc<Device> {
        let secrets: Arc<dyn SecretStore> = Arc::new(MemoryStore::new());
        store_device_keys(&*secrets, "device", owner_keys).expect("the owner's keys are kept");
        let device = Device::with(
            data,
            Parts {
                secrets,
                name: super::a_name(),
                room: Arc::new(NoRoom),
                bind: Some(loopback()),
                clock: Arc::new(DeviceClock::current().expect("a clock")),
                link: None,
                managed: None,
                leases: None,
            },
            || {},
        )
        .expect("the device opens");
        device.start();
        device
            .pairing()
            .hosts
            .record(host.record.clone())
            .expect("the host is recorded");
        device
    }
}
