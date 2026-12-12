//! The product's pairing client against the daemon a host runs.
//!
//! The candidate here is kr-client's pairing module, the code a companion application calls: it
//! enters a code through the host's room and finishes over iroh, or redeems a direct invitation,
//! and then waits for the owner and connects as what it became. The owner device is kr-client's
//! confirmation service, answering the challenges the local owner asks for. The daemon is the same
//! network service and controller the binary runs, with its room in this process.

#![cfg(unix)]

#[path = "support/backup_seed.rs"]
mod backup_seed;
mod net_support;
#[path = "../../kr-client/tests/support/room_tls.rs"]
mod room_tls;

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use backup_seed::SeededBackups;
use iroh::endpoint::Connection;
use kr_client::ClientError;
use kr_client::pairing::BoxFuture;
use kr_client::pairing::candidate::{AttemptState, Candidate, CandidateRoom, Pairing, Stage};
use kr_client::pairing::checkpoint::{Acquisition, Held};
use kr_client::pairing::clock::DeviceClock;
use kr_client::pairing::failure::FailureKind;
use kr_client::pairing::invitation::{Invitation, read_invitation};
use kr_client::pairing::link::{EndpointPool, HostLink, IrohLink, LinkError, Preauth};
use kr_client::pairing::owner::{
    CannotCheck, Ceremony, CeremonyKind, CeremonyOutcome, Listed, OwnerChannel, OwnerConfirmations,
    ReviewOutcome, SessionChannel, Subject,
};
use kr_client::pairing::paired::{AttemptMode, PairedHost, PairedHosts};
use kr_client::pairing::room::{RoomError, RoomSocket};
use kr_client::transport::ControlTransport;
use kr_controller::service::net::config::NetworkSettings;
use kr_crypto::keys::DeviceKeys;
use kr_crypto::store::MemoryStore;
use kr_ipc::client::LocalClient;
use kr_pairing::budget::DurableClientBudgetStore;
use kr_pairing::code::EnteredCode;
use kr_pairing::platform::{BootIdentity, ClientBudgetStore, PairingClock};
use kr_protocol::confirmation::{
    ConfirmationDisplay, ConfirmationSubject, DescribedAction, OwnerConfirmationCompleteParams,
    OwnerConfirmationCompleteResult, OwnerConfirmationPendingResult,
};
use kr_protocol::error::ErrorCode;
use kr_protocol::grant::GrantExpiry;
use kr_protocol::hello::HostSelection;
use kr_protocol::hostinfo::configuration::ConfigurationDocument;
use kr_protocol::ids::{BuildId, DeviceKeyRevision, EnvironmentId};
use kr_protocol::invitation::{
    InviteEntry, InviteGrantKind, InviteMode, InviteModeKind, PairInviteParams, PairInviteResult,
    RendezvousMessage, default_rendezvous_origin,
};
use kr_protocol::method::Method;
use kr_protocol::pairing::{
    DeviceName, DevicePlatform, Locator, MAX_CLIENT_ATTEMPTS, MAX_CONFIRMATION_FAILURES,
    NetworkConfig, NetworkHint, PairFinishRequest, PairStatus, ProposedGrant, QrPayload,
    RendezvousOrigin, SensitiveAction, group_verification_value,
};
use kr_protocol::preauth::{
    PairFinishResult, PairRedeemParams, PairRedeemResult, PairStatusParams, PairStatusResult,
};
use kr_protocol::rendezvous::{ClientFrame, ServiceFrame, decode_message, encode_message};
use kr_protocol::rights::ActionRight;
use kr_protocol::scalars::{CanonicalSet, Digest256, EndpointKey, Nullable, SecretBytes32};
use kr_transport::handshake::LocalIdentity;
use kr_transport::preauth::PreAuthLimits;
use net_support::pairing::{self as calls, Signer};
use net_support::{Host, proposal};
use tokio::sync::{mpsc, watch};

/// How long a test waits for a pairing step before it fails as stuck.
const WATCHDOG: Duration = Duration::from_secs(60);

fn keys() -> DeviceKeys {
    DeviceKeys::generate().expect("keys")
}

fn viewer() -> ProposedGrant {
    proposal(&[ActionRight::SessionView])
}

fn build() -> BuildId {
    BuildId::new("kr-test/0").expect("a build identifier")
}

/// How far past its start a short-code attempt's own deadline lies: the invitation's five minutes
/// and the device's margin, and then some.
const PAST_THE_DEADLINE: Duration = Duration::from_secs(7 * 60);

/// A device's clock, which a test can move forward.
struct MovableClock {
    clock: DeviceClock,
    ahead_ms: AtomicU64,
}

impl MovableClock {
    fn advance(&self, by: Duration) {
        self.ahead_ms.fetch_add(
            u64::try_from(by.as_millis()).expect("a short time"),
            Ordering::SeqCst,
        );
    }
}

impl PairingClock for MovableClock {
    fn monotonic_ms(&self) -> u64 {
        self.clock.monotonic_ms()
    }

    fn boot_identity(&self) -> BootIdentity {
        self.clock.boot_identity()
    }

    fn wall_clock_ms(&self) -> u64 {
        self.clock.wall_clock_ms() + self.ahead_ms.load(Ordering::SeqCst)
    }
}

/// A device running the product's pairing client, with its records on the internal disk.
struct ProductDevice {
    pairing: Arc<Pairing>,
    budget: Arc<DurableClientBudgetStore>,
    clock: Arc<MovableClock>,
    keys: DeviceKeys,
    room: Arc<dyn CandidateRoom>,
    directory: tempfile::TempDir,
}

impl ProductDevice {
    /// A device that pairs through `room` and reaches hosts through the link `link` makes of the
    /// product's own.
    fn new(room: Arc<dyn CandidateRoom>, link: impl FnOnce(IrohLink) -> Arc<dyn HostLink>) -> Self {
        Self::with_keys(keys(), room, link)
    }

    fn with_keys(
        keys: DeviceKeys,
        room: Arc<dyn CandidateRoom>,
        link: impl FnOnce(IrohLink) -> Arc<dyn HostLink>,
    ) -> Self {
        let directory = tempfile::tempdir().expect("a directory on the internal disk");
        let budget = Arc::new(
            DurableClientBudgetStore::open(
                directory.path().join("budget"),
                Arc::new(MemoryStore::new()),
                "device",
            )
            .expect("a durable budget"),
        );
        let clock = Arc::new(MovableClock {
            clock: DeviceClock::current().expect("a clock"),
            ahead_ms: AtomicU64::new(0),
        });
        Self {
            pairing: running(&keys, &budget, &clock, &room, directory.path(), link),
            budget,
            clock,
            keys,
            room,
            directory,
        }
    }

    /// The same device started again: its keys, budget, clock and records, and a link of its own.
    fn restarted(&self, link: impl FnOnce(IrohLink) -> Arc<dyn HostLink>) -> Arc<Pairing> {
        running(
            &self.keys,
            &self.budget,
            &self.clock,
            &self.room,
            self.directory.path(),
            link,
        )
    }

    /// Enters `code` for `origin`, and returns the running attempt and what it shows.
    fn enter(
        &self,
        origin: &RendezvousOrigin,
        code: &str,
    ) -> (
        tokio::task::JoinHandle<Result<PairedHost, kr_client::pairing::PairingFailure>>,
        watch::Receiver<AttemptState>,
    ) {
        let (progress, shown) = watch::channel(AttemptState::Idle);
        let pairing = Arc::clone(&self.pairing);
        let origin = origin.clone();
        let code = EnteredCode::parse(code).expect("a code");
        let attempt =
            tokio::spawn(async move { pairing.pair_by_code(&origin, &code, &progress).await });
        (attempt, shown)
    }

    /// Redeems `text`, a direct invitation's QR text, and returns the running attempt.
    fn redeem(
        &self,
        text: &str,
    ) -> (
        tokio::task::JoinHandle<Result<PairedHost, kr_client::pairing::PairingFailure>>,
        watch::Receiver<AttemptState>,
    ) {
        let Invitation::Direct(payload) =
            read_invitation(text, &default_rendezvous_origin()).expect("an invitation")
        else {
            panic!("a direct invitation's text reads as a direct invitation");
        };
        let (progress, shown) = watch::channel(AttemptState::Idle);
        let pairing = Arc::clone(&self.pairing);
        let attempt = tokio::spawn(async move { pairing.pair_directly(&payload, &progress).await });
        (attempt, shown)
    }
}

/// The product's pairing client, running as a device with these keys, budget, clock and records.
fn running(
    keys: &DeviceKeys,
    budget: &Arc<DurableClientBudgetStore>,
    clock: &Arc<MovableClock>,
    room: &Arc<dyn CandidateRoom>,
    directory: &std::path::Path,
    link: impl FnOnce(IrohLink) -> Arc<dyn HostLink>,
) -> Arc<Pairing> {
    let pool = EndpointPool::new(keys.transport.clone())
        .bound_to("127.0.0.1:0".parse().expect("loopback"));
    Arc::new(Pairing {
        candidate: Candidate::new(
            keys.clone(),
            DeviceName::new("A test computer").expect("a name"),
            DevicePlatform::Macos,
            build(),
        ),
        budget: budget.clone(),
        clock: clock.clone(),
        room: Arc::clone(room),
        link: link(IrohLink::new(Arc::new(pool))),
        hosts: Arc::new(PairedHosts::open(directory.join("pairing")).expect("a store")),
    })
}

/// Resumes the attempt the records hold, as a device does when it starts, or answers `None` when
/// none waits.
async fn resumed(
    pairing: &Pairing,
    progress: &watch::Sender<AttemptState>,
) -> Option<Result<PairedHost, kr_client::pairing::failure::PairingFailure>> {
    let attempt = pairing.hosts.waiting_attempt().ok().flatten()?;
    Some(pairing.resume(attempt, progress).await)
}

/// Waits until an attempt shows the value both devices display, and returns it.
async fn awaiting_value(shown: &mut watch::Receiver<AttemptState>) -> String {
    let state = tokio::time::timeout(
        WATCHDOG,
        shown.wait_for(|state| {
            matches!(
                state,
                AttemptState::AwaitingApproval { .. } | AttemptState::Ended { .. }
            )
        }),
    )
    .await
    .expect("the attempt reaches the owner")
    .expect("the attempt runs")
    .clone();
    let AttemptState::AwaitingApproval { value, .. } = state else {
        panic!("the attempt waits for the owner, and did not: {state:?}");
    };
    value
}

/// Waits until an attempt shows a state `until` accepts, or ends, and returns that state.
async fn reached(
    shown: &mut watch::Receiver<AttemptState>,
    mut until: impl FnMut(&AttemptState) -> bool,
) -> AttemptState {
    tokio::time::timeout(
        WATCHDOG,
        shown.wait_for(|state| until(state) || matches!(state, AttemptState::Ended { .. })),
    )
    .await
    .expect("the attempt gets there")
    .expect("the attempt runs")
    .clone()
}

/// Waits for an attempt to end and returns how.
async fn outcome(
    attempt: tokio::task::JoinHandle<Result<PairedHost, kr_client::pairing::PairingFailure>>,
) -> Result<PairedHost, kr_client::pairing::PairingFailure> {
    tokio::time::timeout(WATCHDOG, attempt)
        .await
        .expect("the attempt ends")
        .expect("the attempt ran")
}

/// Records every state an attempt shows, as far as a watcher sees them.
fn record(mut shown: watch::Receiver<AttemptState>) -> Arc<Mutex<Vec<AttemptState>>> {
    let seen = Arc::new(Mutex::new(vec![shown.borrow().clone()]));
    let kept = Arc::clone(&seen);
    tokio::spawn(async move {
        while shown.changed().await.is_ok() {
            let state = shown.borrow_and_update().clone();
            kept.lock().expect("the record").push(state);
        }
    });
    seen
}

/// True when a state shows the value both devices display.
fn shows_a_value(state: &AttemptState) -> bool {
    matches!(
        state,
        AttemptState::AwaitingApproval { .. } | AttemptState::Reconnecting { value: Some(_), .. }
    )
}

fn showed_a_value(seen: &Arc<Mutex<Vec<AttemptState>>>) -> bool {
    seen.lock().expect("the record").iter().any(shows_a_value)
}

/// Issues a code invitation at `origin`, or this host's default origin, once `signer` has
/// confirmed it.
async fn invite_code(
    environment: EnvironmentId,
    client: &mut LocalClient,
    grant: &ProposedGrant,
    origin: Option<&RendezvousOrigin>,
    signer: &Signer<'_>,
) -> PairInviteResult {
    let origin = origin.map_or_else(Nullable::null, |origin| Nullable::some(origin.clone()));
    calls::confirm_subject(
        environment,
        client,
        ConfirmationSubject::IssueInvitation {
            mode: InviteModeKind::Code,
            rendezvous_origin: origin.clone(),
            grant_kind: InviteGrantKind::SessionInvitation,
            proposed_grant: grant.clone(),
        },
        signer,
    )
    .await
    .expect("answered");
    calls::mutate(
        environment,
        client,
        Method::PairInvite,
        &PairInviteParams {
            mode: InviteMode::Code {
                rendezvous_origin: origin,
            },
            grant_kind: InviteGrantKind::SessionInvitation,
            proposed_grant: grant.clone(),
        },
    )
    .await
    .expect("a code invitation")
}

/// The origin, the code and the QR text a code invitation's answer shows.
fn code_of(invited: &PairInviteResult) -> (RendezvousOrigin, String, String) {
    let InviteEntry::Code {
        rendezvous_origin,
        code,
        qr_text,
    } = &invited.entry
    else {
        panic!("a code invitation is offered as a code");
    };
    (
        rendezvous_origin.clone(),
        code.as_str().to_owned(),
        qr_text.as_str().to_owned(),
    )
}

/// Issues a direct invitation for a viewer, once `signer` has confirmed it.
async fn issue_direct(
    environment: EnvironmentId,
    client: &mut LocalClient,
    signer: &Signer<'_>,
) -> PairInviteResult {
    calls::invite_direct(
        environment,
        client,
        InviteGrantKind::SessionInvitation,
        &viewer(),
        signer,
    )
    .await
    .expect("a direct invitation")
}

/// The QR text a direct invitation's answer shows.
fn direct_text(invited: &PairInviteResult) -> String {
    let InviteEntry::Direct { qr_text } = &invited.entry else {
        panic!("a direct invitation is offered as a QR");
    };
    qr_text.as_str().to_owned()
}

/// The owner's view of an invitation's status.
async fn owner_status(client: &mut LocalClient, invited: &PairInviteResult) -> PairStatus {
    calls::owner_status(client, invited.invitation_id)
        .await
        .expect("the owner reads its invitation")
        .status
}

/// The confirmation failures an invitation still allows, as its owner sees them.
async fn allowance(client: &mut LocalClient, invited: &PairInviteResult) -> u32 {
    calls::owner_status(client, invited.invitation_id)
        .await
        .expect("the owner reads its invitation")
        .owner
        .0
        .expect("the owner's view")
        .remaining_confirmations
}

/// A room that carries a candidate's frames through the host's room, altering or recording them.
struct TamperedRoom {
    inner: net_support::room::TestRoom,
    flip_host_tag: bool,
    sent: Arc<Mutex<Vec<RendezvousMessage>>>,
}

impl CandidateRoom for TamperedRoom {
    fn open<'a>(
        &'a self,
        origin: &'a RendezvousOrigin,
        locator: &'a Locator,
    ) -> BoxFuture<'a, Result<RoomSocket, RoomError>> {
        Box::pin(async move {
            let inner = CandidateRoom::open(&self.inner, origin, locator).await?;
            let (to_device, incoming) = mpsc::channel(64);
            let (outgoing, mut from_device) = mpsc::channel::<ClientFrame>(64);
            let flip = self.flip_host_tag;
            let RoomSocket {
                outgoing: to_room,
                incoming: mut from_room,
            } = inner;
            tokio::spawn(async move {
                while let Some(mut frame) = from_room.recv().await {
                    if let ServiceFrame::Relay {
                        attempt_id,
                        payload,
                    } = &frame
                        && flip
                        && let Ok(RendezvousMessage::HostConfirmation { tag }) =
                            decode_message(payload.as_slice())
                    {
                        let mut bytes = *tag.as_bytes();
                        bytes[0] ^= 1;
                        frame = ServiceFrame::Relay {
                            attempt_id: *attempt_id,
                            payload: encode_message(&RendezvousMessage::HostConfirmation {
                                tag: kr_protocol::scalars::Mac256::from_bytes(bytes),
                            })
                            .expect("a message"),
                        };
                    }
                    if to_device.send(frame).await.is_err() {
                        return;
                    }
                }
            });
            let sent = Arc::clone(&self.sent);
            tokio::spawn(async move {
                while let Some(frame) = from_device.recv().await {
                    if let ClientFrame::Relay { payload, .. } = &frame
                        && let Ok(message) = decode_message(payload.as_slice())
                    {
                        sent.lock().expect("the record").push(message);
                    }
                    if to_room.send(frame).await.is_err() {
                        return;
                    }
                }
            });
            Ok(RoomSocket { outgoing, incoming })
        })
    }
}

/// A link that counts what the client asks of the network, and can reach another host, alter
/// what the host answers, lose an answer, or stop reaching the host.
struct WatchedLink {
    inner: IrohLink,
    /// Dial this host instead of the one asked for.
    elsewhere: Option<(NetworkConfig, EndpointKey)>,
    /// Alter the verification value the host answers a finish or a redemption with.
    alter_value: bool,
    /// Let the host take a finish, and lose its answer as a response stream that ended would.
    lose_finish_answer: bool,
    /// Once the host has answered a finish, reach it no more.
    sever_after_finish: bool,
    /// Answer this many status questions, and then none, with the connection held open.
    answers_before_silence: Option<usize>,
    /// Let the host take a finish or a direct proof, and never pass its answer on.
    withhold_submission_answer: bool,
    /// Every dial after the first waits here.
    reconnect_gate: Option<Arc<Gate>>,
    /// Every status question waits here.
    status_gate: Option<Arc<Gate>>,
    /// Every connection as a paired device waits here.
    paired_gate: Option<Arc<Gate>>,
    /// The first this many connections as a paired device fail.
    sever_paired: usize,
    /// Every connection as a paired device proves another authorisation key than the one the
    /// device was committed under, over the same transport key.
    proves_another_key: bool,
    /// The first connection's pre-authorisation surface answers this many status questions of
    /// its own and then none, with the connection held open; every later connection answers.
    first_surface_silence: Option<usize>,
    /// While set, every dial after the first fails, as a network that drops new connections
    /// would: at once, or after `fresh_dial_stall`.
    fresh_dials_fail: Arc<AtomicBool>,
    /// How long a dial that fails takes to fail.
    fresh_dial_stall: Option<Duration>,
    /// Opening the pre-authorisation surface of a connection fails.
    fail_open: bool,
    /// What a failed dial is explained by, as a managed relay's standing answer would.
    relay_refused: Option<kr_client::services::RelayRefusal>,
    /// The first connection's pre-authorisation surface reaches the device this much later than
    /// the host answered its handshake, as a slow network would deliver that answer.
    first_open_delay: Option<Duration>,
    /// When the device began to open its first connection's pre-authorisation surface.
    first_opened: Mutex<Option<tokio::time::Instant>>,
    /// How long each status question and its answer take on the way.
    transit: Arc<Transit>,
    severed: Arc<AtomicBool>,
    statuses: Arc<AtomicUsize>,
    /// Status questions the host answered, counted when the answer reaches the device, after the
    /// time it takes on the way.
    answered: Arc<AtomicUsize>,
    /// Status questions that got no answer from the host: the connection had ended, or the answer
    /// was a refusal.
    failed_statuses: Arc<AtomicUsize>,
    /// Status questions the host refused in a frame the device read, as a refusal.
    refused_statuses: Arc<AtomicUsize>,
    dials: AtomicUsize,
    opened: AtomicUsize,
    paired_connects: AtomicUsize,
}

impl WatchedLink {
    fn new(inner: IrohLink) -> Self {
        Self {
            inner,
            elsewhere: None,
            alter_value: false,
            lose_finish_answer: false,
            sever_after_finish: false,
            answers_before_silence: None,
            withhold_submission_answer: false,
            reconnect_gate: None,
            status_gate: None,
            paired_gate: None,
            sever_paired: 0,
            proves_another_key: false,
            first_surface_silence: None,
            fresh_dials_fail: Arc::new(AtomicBool::new(false)),
            fresh_dial_stall: None,
            fail_open: false,
            relay_refused: None,
            first_open_delay: None,
            first_opened: Mutex::new(None),
            transit: Arc::new(Transit::default()),
            severed: Arc::new(AtomicBool::new(false)),
            statuses: Arc::new(AtomicUsize::new(0)),
            answered: Arc::new(AtomicUsize::new(0)),
            failed_statuses: Arc::new(AtomicUsize::new(0)),
            refused_statuses: Arc::new(AtomicUsize::new(0)),
            dials: AtomicUsize::new(0),
            opened: AtomicUsize::new(0),
            paired_connects: AtomicUsize::new(0),
        }
    }

    /// When the device began to open its first connection's pre-authorisation surface: the
    /// moment it counts that connection's time from.
    fn first_opened(&self) -> Option<tokio::time::Instant> {
        *self.first_opened.lock().expect("the record")
    }
}

/// How long a status question takes to reach the host, and its answer to reach the device. A test
/// can change both while the device waits; a question keeps what they were when it was sent.
#[derive(Default)]
struct Transit {
    question_ms: AtomicU64,
    answer_ms: AtomicU64,
}

impl Transit {
    fn set(&self, question: Duration, answer: Duration) {
        let millis = |delay: Duration| u64::try_from(delay.as_millis()).expect("a short delay");
        self.question_ms.store(millis(question), Ordering::SeqCst);
        self.answer_ms.store(millis(answer), Ordering::SeqCst);
    }

    /// The two delays for a question sent now.
    fn now(&self) -> (Duration, Duration) {
        (
            Duration::from_millis(self.question_ms.load(Ordering::SeqCst)),
            Duration::from_millis(self.answer_ms.load(Ordering::SeqCst)),
        )
    }
}

/// A gate a test opens once. Whatever waits at it passes once it is open, and not before.
struct Gate(watch::Sender<bool>);

impl Gate {
    fn closed() -> Arc<Self> {
        Arc::new(Self(watch::channel(false).0))
    }

    fn open(&self) {
        self.0.send_replace(true);
    }

    async fn passed(&self) {
        let _ = self.0.subscribe().wait_for(|open| *open).await;
    }
}

fn severed() -> LinkError {
    LinkError::Lost("the test cut the host off".to_owned())
}

impl WatchedLink {
    /// A connection to a paired host, counted, cut or gated as the test says.
    fn paired<'a>(
        &'a self,
        host: &'a kr_client::pairing::paired::HostCredentials,
        identity: &'a LocalIdentity,
    ) -> BoxFuture<'a, Result<Arc<dyn ControlTransport>, LinkError>> {
        let earlier = self.paired_connects.fetch_add(1, Ordering::SeqCst);
        if self.severed.load(Ordering::SeqCst) {
            return Box::pin(async { Err(severed()) });
        }
        Box::pin(async move {
            if let Some(gate) = &self.paired_gate {
                gate.passed().await;
            }
            if earlier < self.sever_paired {
                return Err(severed());
            }
            let other_key;
            let identity = if self.proves_another_key {
                other_key = LocalIdentity::new(
                    identity.device_id,
                    identity.device_key_revision,
                    identity.endpoint_id,
                    DeviceKeys::generate()
                        .expect("device keys")
                        .authorisation
                        .clone(),
                    identity.build_id.clone(),
                );
                &other_key
            } else {
                identity
            };
            self.inner.connect_paired_transport(host, identity).await
        })
    }
}

impl HostLink for WatchedLink {
    fn dial<'a>(
        &'a self,
        network: &'a NetworkConfig,
        endpoint: &'a EndpointKey,
    ) -> BoxFuture<'a, Result<Connection, LinkError>> {
        let earlier = self.dials.fetch_add(1, Ordering::SeqCst);
        if self.severed.load(Ordering::SeqCst) {
            return Box::pin(async { Err(severed()) });
        }
        if earlier > 0 && self.fresh_dials_fail.load(Ordering::SeqCst) {
            let stall = self.fresh_dial_stall;
            return Box::pin(async move {
                if let Some(stall) = stall {
                    tokio::time::sleep(stall).await;
                }
                Err(severed())
            });
        }
        let gate = self.reconnect_gate.as_ref().filter(|_| earlier > 0);
        Box::pin(async move {
            if let Some(gate) = gate {
                gate.passed().await;
            }
            match &self.elsewhere {
                Some((network, endpoint)) => self.inner.dial(network, endpoint).await,
                None => self.inner.dial(network, endpoint).await,
            }
        })
    }

    fn relay_refusal(
        &self,
        network: &NetworkConfig,
        endpoint: &EndpointKey,
    ) -> Option<kr_client::services::RelayRefusal> {
        if let Some(refusal) = &self.relay_refused {
            return Some(refusal.clone());
        }
        match &self.elsewhere {
            Some((network, endpoint)) => self.inner.relay_refusal(network, endpoint),
            None => self.inner.relay_refusal(network, endpoint),
        }
    }

    fn open_unpaired<'a>(
        &'a self,
        connection: &'a Connection,
        identity: &'a LocalIdentity,
    ) -> BoxFuture<'a, Result<Box<dyn Preauth>, LinkError>> {
        if self.fail_open {
            return Box::pin(async { Err(severed()) });
        }
        let earlier = self.opened.fetch_add(1, Ordering::SeqCst);
        if earlier == 0 {
            *self.first_opened.lock().expect("the record") = Some(tokio::time::Instant::now());
        }
        let delay = self.first_open_delay.filter(|_| earlier == 0);
        Box::pin(async move {
            let inner = self.inner.open_unpaired(connection, identity).await?;
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }
            Ok(Box::new(Watched {
                inner,
                alter_value: self.alter_value,
                lose_finish_answer: self.lose_finish_answer,
                sever_after_finish: self.sever_after_finish,
                answers_before_silence: self.answers_before_silence,
                silent_after: self.first_surface_silence.filter(|_| earlier == 0),
                asked_here: 0,
                withhold_submission_answer: self.withhold_submission_answer,
                status_gate: self.status_gate.clone(),
                transit: Arc::clone(&self.transit),
                severed: Arc::clone(&self.severed),
                statuses: Arc::clone(&self.statuses),
                answered: Arc::clone(&self.answered),
                failed_statuses: Arc::clone(&self.failed_statuses),
                refused_statuses: Arc::clone(&self.refused_statuses),
            }) as Box<dyn Preauth>)
        })
    }

    fn connect_paired_transport<'a>(
        &'a self,
        host: &'a kr_client::pairing::paired::HostCredentials,
        identity: &'a LocalIdentity,
    ) -> BoxFuture<'a, Result<Arc<dyn ControlTransport>, LinkError>> {
        self.paired(host, identity)
    }

    fn forget_host<'a>(&'a self, host: &'a PairedHost) -> BoxFuture<'a, ()> {
        self.inner.forget_host(host)
    }
}

/// A pre-authorisation surface that does to the host's answers what its link says.
struct Watched {
    inner: Box<dyn Preauth>,
    alter_value: bool,
    lose_finish_answer: bool,
    sever_after_finish: bool,
    answers_before_silence: Option<usize>,
    /// Answer this many questions of this surface's own, and then none.
    silent_after: Option<usize>,
    asked_here: usize,
    withhold_submission_answer: bool,
    status_gate: Option<Arc<Gate>>,
    transit: Arc<Transit>,
    severed: Arc<AtomicBool>,
    statuses: Arc<AtomicUsize>,
    answered: Arc<AtomicUsize>,
    failed_statuses: Arc<AtomicUsize>,
    refused_statuses: Arc<AtomicUsize>,
}

fn altered(value: &str) -> String {
    let mut altered: Vec<char> = value.chars().collect();
    altered[0] = if altered[0] == '0' { '1' } else { '0' };
    altered.into_iter().collect()
}

impl Preauth for Watched {
    fn selection(&self) -> &HostSelection {
        self.inner.selection()
    }

    fn finish<'a>(
        &'a mut self,
        request: &'a PairFinishRequest,
    ) -> BoxFuture<'a, Result<PairFinishResult, LinkError>> {
        Box::pin(async move {
            let mut finished = self.inner.finish(request).await?;
            if self.withhold_submission_answer {
                std::future::pending::<()>().await;
            }
            if self.sever_after_finish {
                self.severed.store(true, Ordering::SeqCst);
            }
            if self.lose_finish_answer {
                // What the transport reports when the response stream ends without an answer.
                return Err(LinkError::from(kr_transport::TransportError::handshake(
                    ErrorCode::ResourceUnavailable,
                    "the host answered nothing",
                )));
            }
            if self.alter_value {
                finished.verification_value = altered(&finished.verification_value);
            }
            Ok(finished)
        })
    }

    fn redeem<'a>(
        &'a mut self,
        params: &'a PairRedeemParams,
    ) -> BoxFuture<'a, Result<PairRedeemResult, LinkError>> {
        Box::pin(async move {
            let redeemed = self.inner.redeem(params).await?;
            if self.withhold_submission_answer && matches!(params, PairRedeemParams::Direct(_)) {
                std::future::pending::<()>().await;
            }
            Ok(match redeemed {
                PairRedeemResult::Locked {
                    attempt_id,
                    verification_value,
                } if self.alter_value => PairRedeemResult::Locked {
                    attempt_id,
                    verification_value: altered(&verification_value),
                },
                other => other,
            })
        })
    }

    fn status<'a>(
        &'a mut self,
        params: &'a PairStatusParams,
    ) -> BoxFuture<'a, Result<PairStatusResult, LinkError>> {
        Box::pin(async move {
            if let Some(gate) = &self.status_gate {
                gate.passed().await;
            }
            if self.severed.load(Ordering::SeqCst) {
                return Err(severed());
            }
            let asked = self.statuses.fetch_add(1, Ordering::SeqCst);
            if self
                .answers_before_silence
                .is_some_and(|answers| asked >= answers)
            {
                std::future::pending::<()>().await;
            }
            self.asked_here += 1;
            if self
                .silent_after
                .is_some_and(|answers| self.asked_here > answers)
            {
                std::future::pending::<()>().await;
            }
            let (question, back) = self.transit.now();
            tokio::time::sleep(question).await;
            let answer = self.inner.status(params).await;
            // The refusal is counted before the failure, so a case that has seen the failure has
            // seen every refusal that came with it.
            if matches!(answer, Err(LinkError::Refused(_))) {
                self.refused_statuses.fetch_add(1, Ordering::SeqCst);
            }
            if answer.is_err() {
                self.failed_statuses.fetch_add(1, Ordering::SeqCst);
            }
            tokio::time::sleep(back).await;
            if answer.is_ok() {
                self.answered.fetch_add(1, Ordering::SeqCst);
            }
            answer
        })
    }
}

/// KR-REQ-10.23, KR-REQ-10.27, KR-REQ-10.32: a device running the product client pairs by code
/// through the host's room with its durable budget, shows the value the owner sees, and once the
/// owner approves connects as the device it became and reads its own status.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_pairs_by_code_through_the_product_client() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = invite_code(environment, &mut client, &viewer(), None, &owner).await;
    let (origin, code, _) = code_of(&invited);

    let device = ProductDevice::new(Arc::new(host.room.clone()), |link| Arc::new(link));
    let (attempt, mut shown) = device.enter(&origin, &code);
    let value = awaiting_value(&mut shown).await;
    let PairStatus::AwaitingApproval {
        verification_value, ..
    } = owner_status(&mut client, &invited).await
    else {
        panic!("the owner is asked to approve the device");
    };
    assert_eq!(value, group_verification_value(&verification_value));
    let confirmed =
        calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
            .await
            .expect("the owner approves");
    let paired = outcome(attempt).await.expect("paired");
    assert_eq!(paired.device_id, confirmed.device_id);
    assert_eq!(paired.grant_id, confirmed.grant_id);
    assert!(matches!(
        &*shown.borrow(),
        AttemptState::Paired { host } if !host.owner
    ));
    assert_eq!(
        device.pairing.hosts.list().expect("readable"),
        vec![paired.clone()],
        "the paired host is recorded"
    );

    // The device reaches the host again as what it became, and the host knows it.
    let session = device
        .pairing
        .link
        .connect_paired(
            &paired.credentials(),
            &device.pairing.paired_identity_for(&paired),
        )
        .await
        .expect("the paired device connects");
    let status: PairStatusResult = session
        .read(
            Method::PairStatus,
            &PairStatusParams {
                invitation_id: invited.invitation_id,
            },
        )
        .await
        .expect("the paired device reads its own status");
    assert_eq!(
        status.status,
        PairStatus::Committed {
            device_id: paired.device_id,
            grant_id: paired.grant_id
        }
    );

    // One try was charged, in the durable budget the device keeps.
    let key = kr_pairing::client::budget_key(
        &*device.budget,
        &origin,
        &EnteredCode::parse(&code).expect("a code"),
    )
    .expect("the budget's key");
    assert_eq!(
        device
            .budget
            .load(&key)
            .expect("readable")
            .map(|record| record.attempts),
        Some(1)
    );
}

/// KR-REQ-10.23: a device checks the host's confirmation tag before it trusts anything the host
/// sent. A room that flips one bit of the host's tag leaves the attempt ambiguous; the device sends
/// no bundle and never dials the host, and the host's allowance of failed confirmations is what it
/// was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_tag_that_does_not_verify_ends_the_attempt_before_anything_is_trusted() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = invite_code(environment, &mut client, &viewer(), None, &owner).await;
    let (origin, code, _) = code_of(&invited);

    let sent = Arc::new(Mutex::new(Vec::new()));
    let watched = Arc::new(Mutex::new(None::<Arc<WatchedLink>>));
    let kept = Arc::clone(&watched);
    let device = ProductDevice::new(
        Arc::new(TamperedRoom {
            inner: host.room.clone(),
            flip_host_tag: true,
            sent: Arc::clone(&sent),
        }),
        move |link| {
            let link = Arc::new(WatchedLink::new(link));
            *kept.lock().expect("the link") = Some(Arc::clone(&link));
            link
        },
    );
    let (attempt, shown) = device.enter(&origin, &code);
    let seen = record(shown);
    let failure = outcome(attempt).await.expect_err("not paired");
    assert_eq!(failure.kind, FailureKind::NotAuthenticated);
    assert!(
        !sent
            .lock()
            .expect("the record")
            .iter()
            .any(|message| matches!(message, RendezvousMessage::Bundle { .. })),
        "no bundle left the device"
    );
    let link = watched.lock().expect("the link").clone().expect("the link");
    assert_eq!(
        link.dials.load(Ordering::SeqCst),
        0,
        "the host was never dialled"
    );
    assert!(!showed_a_value(&seen));
    assert_eq!(
        allowance(&mut client, &invited).await,
        MAX_CONFIRMATION_FAILURES,
        "the device's own tag was right, so the host charged no failed confirmation"
    );
}

/// KR-REQ-10.37: a device shows the value only when the host's value is the one it computed. A
/// layer that alters `pair.finish`'s value ends the attempt as a host that did not match, and no
/// value is shown.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_finish_answered_with_another_value_shows_no_value() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = invite_code(environment, &mut client, &viewer(), None, &owner).await;
    let (origin, code, _) = code_of(&invited);

    let device = ProductDevice::new(Arc::new(host.room.clone()), |link| {
        let mut watched = WatchedLink::new(link);
        watched.alter_value = true;
        Arc::new(watched)
    });
    let (attempt, shown) = device.enter(&origin, &code);
    let seen = record(shown);
    let failure = outcome(attempt).await.expect_err("not paired");
    assert_eq!(failure.kind, FailureKind::HostMismatch);
    assert_eq!(
        failure.tries_left,
        Some(MAX_CLIENT_ATTEMPTS - 1),
        "the attempt was charged, so its ending says how many tries are left"
    );
    assert!(!showed_a_value(&seen), "no value was shown");
    assert!(
        device
            .pairing
            .hosts
            .waiting_attempt()
            .expect("readable")
            .is_none(),
        "nothing is left waiting"
    );
}

/// KR-REQ-10.27: the live peer the device checks is its connection's own. A dialler that reaches
/// a second host ends the attempt before the device offers anything on that connection: no
/// unpaired surface is opened on it and no `pair.finish` is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_finish_is_bound_to_the_endpoint_the_client_authenticated() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let other = Host::start(&keys()).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = invite_code(environment, &mut client, &viewer(), None, &owner).await;
    let (origin, code, _) = code_of(&invited);

    let elsewhere = (
        other
            .network()
            .network_config()
            .expect("the other host's configuration"),
        other.network().endpoint_id(),
    );
    let watched = Arc::new(Mutex::new(None::<Arc<WatchedLink>>));
    let kept = Arc::clone(&watched);
    let device = ProductDevice::new(Arc::new(host.room.clone()), move |link| {
        let mut link = WatchedLink::new(link);
        link.elsewhere = Some(elsewhere);
        let link = Arc::new(link);
        *kept.lock().expect("the link") = Some(Arc::clone(&link));
        link
    });
    let (attempt, _) = device.enter(&origin, &code);
    let failure = outcome(attempt).await.expect_err("not paired");
    assert_eq!(failure.kind, FailureKind::HostMismatch);
    assert_eq!(failure.tries_left, Some(MAX_CLIENT_ATTEMPTS - 1));
    let link = watched.lock().expect("the link").clone().expect("the link");
    assert_eq!(link.dials.load(Ordering::SeqCst), 1, "the device dialled");
    assert_eq!(
        link.opened.load(Ordering::SeqCst),
        0,
        "and opened nothing on a connection to another host"
    );
}

/// A link maker that configures a watched link, and a handle to the link it made.
#[allow(clippy::type_complexity)]
fn watching(
    configure: impl FnOnce(&mut WatchedLink),
) -> (
    Arc<Mutex<Option<Arc<WatchedLink>>>>,
    impl FnOnce(IrohLink) -> Arc<dyn HostLink>,
) {
    let made = Arc::new(Mutex::new(None));
    let kept = Arc::clone(&made);
    let make = move |link| {
        let mut watched = WatchedLink::new(link);
        configure(&mut watched);
        let watched = Arc::new(watched);
        *kept.lock().expect("the link") = Some(Arc::clone(&watched));
        watched as Arc<dyn HostLink>
    };
    (made, make)
}

fn made(handle: &Arc<Mutex<Option<Arc<WatchedLink>>>>) -> Arc<WatchedLink> {
    handle
        .lock()
        .expect("the link")
        .clone()
        .expect("the device made its link")
}

/// KR-REQ-10.32, KR-REQ-10.37: a finish whose answer never arrived is not a refusal. The host
/// took it, so the device keeps its record of the attempt, asks again on a connection of its own,
/// shows the value only once the host has answered with it, and pairs when the owner approves.
/// The test holds the device at each step, its next dial and then its status question, so every
/// state it checks is the one the device is in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_finish_whose_answer_was_lost_is_asked_about_again() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = invite_code(environment, &mut client, &viewer(), None, &owner).await;
    let (origin, code, _) = code_of(&invited);

    let (reconnects, statuses) = (Gate::closed(), Gate::closed());
    let (link, making) = watching({
        let (reconnects, statuses) = (Arc::clone(&reconnects), Arc::clone(&statuses));
        move |link| {
            link.lose_finish_answer = true;
            link.reconnect_gate = Some(reconnects);
            link.status_gate = Some(statuses);
        }
    });
    let device = ProductDevice::new(Arc::new(host.room.clone()), making);
    let (attempt, mut shown) = device.enter(&origin, &code);

    // The answer is lost: the device keeps its record and is about to dial again.
    assert_eq!(
        reached(&mut shown, |state| matches!(
            state,
            AttemptState::Reconnecting { .. }
        ))
        .await,
        AttemptState::Reconnecting {
            value: None,
            expires_at_ms: None,
        },
        "no value is shown before the host has answered with it"
    );
    let kept = device
        .pairing
        .hosts
        .waiting_attempt()
        .expect("readable")
        .expect("the device kept its record of the attempt");
    assert!(!kept.value_confirmed);

    // Connected again and asking, and the host has not answered yet: still no value.
    reconnects.open();
    assert_eq!(
        reached(&mut shown, |state| matches!(
            state,
            AttemptState::Working { .. }
        ))
        .await,
        AttemptState::Working {
            stage: Stage::ReachingHost,
        }
    );
    assert_eq!(
        made(&link).opened.load(Ordering::SeqCst),
        2,
        "the device asked on a connection of its own"
    );

    // The host answers: the value is the one it answered with, which is the owner's.
    statuses.open();
    let value = awaiting_value(&mut shown).await;
    let PairStatus::AwaitingApproval {
        verification_value, ..
    } = owner_status(&mut client, &invited).await
    else {
        panic!("the owner is asked to approve the device");
    };
    assert_eq!(value, group_verification_value(&verification_value));
    let confirmed =
        calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
            .await
            .expect("the owner approves");
    let paired = outcome(attempt).await.expect("paired");
    assert_eq!(paired.device_id, confirmed.device_id);
}

/// KR-REQ-10.32: a host that takes a finish or a direct proof and holds its answer back does not
/// hold the device: after one bounded step the device asks again on a connection of its own, and
/// pairs when the owner approves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_withheld_finish_or_proof_answer_is_asked_about_again() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);

    let invited = invite_code(environment, &mut client, &viewer(), None, &owner).await;
    let (origin, code, _) = code_of(&invited);
    let (link, making) = watching(|link| link.withhold_submission_answer = true);
    let device = ProductDevice::new(Arc::new(host.room.clone()), making);
    let (attempt, mut shown) = device.enter(&origin, &code);
    awaiting_value(&mut shown).await;
    assert_eq!(made(&link).opened.load(Ordering::SeqCst), 2, "code");
    calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
        .await
        .expect("the owner approves");
    outcome(attempt).await.expect("paired by code");

    let invited = issue_direct(environment, &mut client, &owner).await;
    let (link, making) = watching(|link| link.withhold_submission_answer = true);
    let device = ProductDevice::new(Arc::new(host.room.clone()), making);
    let (attempt, mut shown) = device.redeem(&direct_text(&invited));
    awaiting_value(&mut shown).await;
    assert_eq!(made(&link).opened.load(Ordering::SeqCst), 2, "direct");
    calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
        .await
        .expect("the owner approves");
    outcome(attempt).await.expect("paired directly");
}

/// KR-REQ-10.32: the attempt's own deadline holds while the host keeps answering. A device the
/// owner has not approved by then stops asking, says the approval is unknown with the tries it has
/// left, and lets the attempt go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_still_waiting_is_not_asked_past_the_deadline() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = invite_code(environment, &mut client, &viewer(), None, &owner).await;
    let (origin, code, _) = code_of(&invited);

    let device = ProductDevice::new(Arc::new(host.room.clone()), |link| Arc::new(link));
    let (attempt, mut shown) = device.enter(&origin, &code);
    awaiting_value(&mut shown).await;
    device.clock.advance(PAST_THE_DEADLINE);
    let failure = outcome(attempt).await.expect_err("not paired");
    assert_eq!(failure.kind, FailureKind::ApprovalUnknown);
    assert_eq!(failure.tries_left, Some(MAX_CLIENT_ATTEMPTS - 1));
    assert!(
        device
            .pairing
            .hosts
            .waiting_attempt()
            .expect("readable")
            .is_none()
    );
    assert!(
        matches!(
            owner_status(&mut client, &invited).await,
            PairStatus::AwaitingApproval { .. }
        ),
        "the host was still waiting for its owner"
    );
}

/// KR-REQ-10.19: a resumed attempt that cannot read this device's record of its hosts stops, and
/// still says how many tries the device has left with the code.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resume_that_cannot_read_the_records_still_says_how_many_tries_are_left() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = invite_code(environment, &mut client, &viewer(), None, &owner).await;
    let (origin, code, _) = code_of(&invited);

    let device = ProductDevice::new(Arc::new(host.room.clone()), |link| Arc::new(link));
    let (attempt, mut shown) = device.enter(&origin, &code);
    awaiting_value(&mut shown).await;
    attempt.abort();
    let _ = attempt.await;
    std::fs::write(
        device.directory.path().join("pairing").join("hosts.json"),
        b"not a record of hosts",
    )
    .expect("written");

    let restarted = device.restarted(|link| Arc::new(link));
    let (progress, _shown) = watch::channel(AttemptState::Idle);
    let failure = tokio::time::timeout(WATCHDOG, resumed(&restarted, &progress))
        .await
        .expect("the resumed attempt ends")
        .expect("an attempt was waiting")
        .expect_err("not paired");
    assert_eq!(failure.kind, FailureKind::StoreFailed);
    assert_eq!(failure.tries_left, Some(MAX_CLIENT_ATTEMPTS - 1));
}

/// KR-REQ-10.32: a device that stopped after it recorded its host, and before it let the waiting
/// attempt go, finds both when it starts again. It reaches the host through the record, as the
/// device it became, checks that the host reports it so, and never offers itself as a candidate.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_stopped_after_recording_its_host_resumes_through_the_record() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = invite_code(environment, &mut client, &viewer(), None, &owner).await;
    let (origin, code, _) = code_of(&invited);

    let device = ProductDevice::new(Arc::new(host.room.clone()), |link| Arc::new(link));
    let (attempt, mut shown) = device.enter(&origin, &code);
    awaiting_value(&mut shown).await;
    let waiting = device
        .pairing
        .hosts
        .waiting_attempt()
        .expect("readable")
        .expect("the attempt is kept while the owner decides");
    calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
        .await
        .expect("the owner approves");
    let paired = outcome(attempt).await.expect("paired");

    // What a stop between the two writes leaves: the host's record and the attempt it answered.
    device.pairing.hosts.keep_attempt(&waiting).expect("kept");
    let (link, making) = watching(|_| {});
    let restarted = device.restarted(making);
    let (progress, shown) = watch::channel(AttemptState::Idle);
    let resumed = tokio::time::timeout(WATCHDOG, resumed(&restarted, &progress))
        .await
        .expect("the resumed attempt ends")
        .expect("an attempt was waiting")
        .expect("paired");
    assert_eq!(resumed.device_id, paired.device_id);
    assert!(matches!(&*shown.borrow(), AttemptState::Paired { .. }));
    let link = made(&link);
    assert_eq!(link.dials.load(Ordering::SeqCst), 0, "no candidate dialled");
    assert_eq!(
        link.opened.load(Ordering::SeqCst),
        0,
        "and no unpaired offer was made"
    );
    assert!(
        restarted
            .hosts
            .waiting_attempt()
            .expect("readable")
            .is_none(),
        "the attempt is let go once the host reports the device"
    );
}

/// KR-REQ-10.32: an attempt taken up again after its deadline, with the host's record already
/// kept, stops at once: it keeps the record, because the host committed this device, lets the
/// attempt go, and asks the host nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_expired_resume_keeps_the_host_and_asks_nothing() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = invite_code(environment, &mut client, &viewer(), None, &owner).await;
    let (origin, code, _) = code_of(&invited);

    let device = ProductDevice::new(Arc::new(host.room.clone()), |link| Arc::new(link));
    let (attempt, mut shown) = device.enter(&origin, &code);
    awaiting_value(&mut shown).await;
    let waiting = device
        .pairing
        .hosts
        .waiting_attempt()
        .expect("readable")
        .expect("the attempt is kept while the owner decides");
    calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
        .await
        .expect("the owner approves");
    let paired = outcome(attempt).await.expect("paired");

    // Both records, as a stop between the two writes leaves them, found after the deadline.
    device.pairing.hosts.keep_attempt(&waiting).expect("kept");
    device.clock.advance(PAST_THE_DEADLINE);
    let (link, making) = watching(|_| {});
    let restarted = device.restarted(making);
    let (progress, _shown) = watch::channel(AttemptState::Idle);
    let failure = tokio::time::timeout(WATCHDOG, resumed(&restarted, &progress))
        .await
        .expect("the resumed attempt ends")
        .expect("an attempt was waiting")
        .expect_err("not reported as paired");
    assert_eq!(failure.kind, FailureKind::HostUnreachable);
    assert!(
        !failure.invitation_spent,
        "the host had committed this device"
    );
    assert_eq!(failure.tries_left, Some(MAX_CLIENT_ATTEMPTS - 1));
    assert_eq!(
        made(&link).paired_connects.load(Ordering::SeqCst),
        0,
        "nothing was asked past the deadline"
    );
    assert!(
        restarted
            .hosts
            .waiting_attempt()
            .expect("readable")
            .is_none(),
        "the attempt is let go"
    );
    assert_eq!(
        restarted.hosts.list().expect("readable"),
        vec![paired],
        "the record of the host is kept"
    );
}

/// KR-REQ-10.32: the deadline holds while the device connects as what it became. A host that the
/// device cannot reach as the paired device once the attempt's time has run out is not asked
/// again: the device keeps the record and lets the attempt go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_deadline_holds_while_the_device_confirms_what_it_became() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = invite_code(environment, &mut client, &viewer(), None, &owner).await;
    let (origin, code, _) = code_of(&invited);

    let paired_gate = Gate::closed();
    let (link, making) = watching({
        let paired_gate = Arc::clone(&paired_gate);
        move |link| {
            link.paired_gate = Some(paired_gate);
            link.sever_paired = usize::MAX;
        }
    });
    let device = ProductDevice::new(Arc::new(host.room.clone()), making);
    let (attempt, mut shown) = device.enter(&origin, &code);
    awaiting_value(&mut shown).await;
    calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
        .await
        .expect("the owner approves");
    let link = made(&link);
    tokio::time::timeout(WATCHDOG, async {
        while link.paired_connects.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the device connects as the device it became");

    // Its time runs out while that first connection is on its way, and the connection fails.
    device.clock.advance(PAST_THE_DEADLINE);
    paired_gate.open();
    let failure = outcome(attempt).await.expect_err("not reported as paired");
    assert_eq!(failure.kind, FailureKind::HostUnreachable);
    assert!(
        !failure.invitation_spent,
        "the host had committed this device"
    );
    assert_eq!(failure.tries_left, Some(MAX_CLIENT_ATTEMPTS - 1));
    assert_eq!(
        link.paired_connects.load(Ordering::SeqCst),
        1,
        "no connection was tried past the deadline"
    );
    assert!(
        device
            .pairing
            .hosts
            .waiting_attempt()
            .expect("readable")
            .is_none()
    );
    assert_eq!(
        device.pairing.hosts.list().expect("readable").len(),
        1,
        "the record of the host is kept"
    );
}

/// KR-REQ-10.32, KR-REQ-10.19: a device that loses the host before its first status answer,
/// while the owner approves it, cannot learn as a candidate what it became. It asks until the
/// deadline it set when the attempt began, whatever the service advertised, and then says that
/// the approval is unknown, with the tries it has left, and lets the attempt go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_approval_the_device_cannot_learn_by_its_deadline_is_unknown() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = invite_code(environment, &mut client, &viewer(), None, &owner).await;
    let (origin, code, _) = code_of(&invited);

    let (link, making) = watching(|link| link.sever_after_finish = true);
    let device = ProductDevice::new(Arc::new(host.room.clone()), making);
    let (attempt, mut shown) = device.enter(&origin, &code);
    // The host is lost as soon as it answered the finish, so the value may already be shown as
    // reconnecting by the time this looks.
    let state = tokio::time::timeout(
        WATCHDOG,
        shown.wait_for(|state| shows_a_value(state) || matches!(state, AttemptState::Ended { .. })),
    )
    .await
    .expect("the host answers the finish")
    .expect("the attempt runs")
    .clone();
    assert!(shows_a_value(&state), "the value is shown: {state:?}");
    calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
        .await
        .expect("the owner approves");
    device.clock.advance(PAST_THE_DEADLINE);
    let failure = outcome(attempt).await.expect_err("not paired");
    assert_eq!(failure.kind, FailureKind::ApprovalUnknown);
    assert_eq!(failure.tries_left, Some(MAX_CLIENT_ATTEMPTS - 1));
    assert_eq!(
        made(&link).statuses.load(Ordering::SeqCst),
        0,
        "no status answer ever arrived"
    );
    assert!(
        device
            .pairing
            .hosts
            .waiting_attempt()
            .expect("readable")
            .is_none(),
        "the attempt is let go"
    );
    assert!(
        matches!(
            owner_status(&mut client, &invited).await,
            PairStatus::Committed { .. }
        ),
        "the host did commit it, which is why the device says it does not know"
    );
}

/// KR-REQ-10.32: a host that holds the connection open and stops answering does not hold the
/// device past its deadline. Each question has a bound, and once the deadline has passed the
/// device says the approval is unknown.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_that_stops_answering_is_not_waited_on_past_the_deadline() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = invite_code(environment, &mut client, &viewer(), None, &owner).await;
    let (origin, code, _) = code_of(&invited);

    let (link, making) = watching(|link| link.answers_before_silence = Some(1));
    let device = ProductDevice::new(Arc::new(host.room.clone()), making);
    let (attempt, mut shown) = device.enter(&origin, &code);
    awaiting_value(&mut shown).await;
    let link = made(&link);
    tokio::time::timeout(WATCHDOG, async {
        while link.statuses.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the host answered once and was asked again");
    device.clock.advance(PAST_THE_DEADLINE);
    let failure = outcome(attempt).await.expect_err("not paired");
    assert_eq!(failure.kind, FailureKind::ApprovalUnknown);
    assert_eq!(failure.tries_left, Some(MAX_CLIENT_ATTEMPTS - 1));
}

/// KR-REQ-10.19: an attempt taken up again after a restart still says how many tries the device
/// has left when it ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resumed_attempt_says_how_many_tries_are_left() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = invite_code(environment, &mut client, &viewer(), None, &owner).await;
    let (origin, code, _) = code_of(&invited);

    let device = ProductDevice::new(Arc::new(host.room.clone()), |link| Arc::new(link));
    let (attempt, mut shown) = device.enter(&origin, &code);
    awaiting_value(&mut shown).await;
    attempt.abort();
    let _ = attempt.await;

    // The device starts again past its deadline, and cannot reach the host.
    device.clock.advance(PAST_THE_DEADLINE);
    let (_, making) = watching(|link| link.severed.store(true, Ordering::SeqCst));
    let restarted = device.restarted(making);
    let (progress, _shown) = watch::channel(AttemptState::Idle);
    let failure = tokio::time::timeout(WATCHDOG, resumed(&restarted, &progress))
        .await
        .expect("the resumed attempt ends")
        .expect("an attempt was waiting")
        .expect_err("not paired");
    assert_eq!(failure.kind, FailureKind::ApprovalUnknown);
    assert_eq!(failure.tries_left, Some(MAX_CLIENT_ATTEMPTS - 1));
    assert!(
        restarted
            .hosts
            .waiting_attempt()
            .expect("readable")
            .is_none()
    );
}

/// The host's room behind the rendezvous harness's TLS, as the service serves it: each candidate
/// socket is carried into `room`. Returns the origin it answers at.
async fn room_behind_tls(
    authority: &room_tls::Authority,
    room: net_support::room::TestRoom,
) -> RendezvousOrigin {
    room_tls::serve(authority, move |stream, _| {
        let room = room.clone();
        async move {
            let Some((locator, role, end)) = room_tls::upgrade(stream).await else {
                return;
            };
            if role == "candidate" {
                room.until_hosted(&locator).await;
                room_tls::carry(end, room.candidate(&locator)).await;
            }
        }
    })
    .await
}

/// KR-REQ-10.23, KR-REQ-10.19: the room socket the product opens over TLS pairs when a host
/// answers in the room. This is the room harness the failure suite's scripts play their endings
/// through (kr-client `tests/pairing_failures.rs`), so those endings are the room's and not the
/// harness's or the socket's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_pairs_through_a_room_behind_tls() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let authority = room_tls::Authority::new("rendezvous test authority");
    let origin = room_behind_tls(&authority, host.room.clone()).await;
    let invited = invite_code(environment, &mut client, &viewer(), Some(&origin), &owner).await;
    let (named, code, _) = code_of(&invited);
    assert_eq!(named, origin, "the invitation names the room behind TLS");

    let device = ProductDevice::new(Arc::new(authority.connector()), |link| Arc::new(link));
    let (attempt, mut shown) = device.enter(&origin, &code);
    awaiting_value(&mut shown).await;
    let confirmed =
        calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
            .await
            .expect("the owner approves");
    let paired = outcome(attempt).await.expect("paired");
    assert_eq!(paired.device_id, confirmed.device_id);
}

/// A device running the product client redeems a direct invitation the host's owner issued, shows
/// the value the host locked it with, which is the one the owner sees, and pairs once the owner
/// approves.
async fn pairs_directly(host: &Host, owner_keys: &DeviceKeys) -> PairedHost {
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(owner_keys);
    let invited = calls::invite_direct(
        environment,
        &mut client,
        InviteGrantKind::SessionInvitation,
        &viewer(),
        &owner,
    )
    .await
    .expect("a direct invitation");

    let device = ProductDevice::new(Arc::new(host.room.clone()), |link| Arc::new(link));
    let (attempt, mut shown) = device.redeem(&direct_text(&invited));
    let value = awaiting_value(&mut shown).await;
    let PairStatus::AwaitingApproval {
        verification_value, ..
    } = owner_status(&mut client, &invited).await
    else {
        panic!("the owner is asked to approve the device");
    };
    assert_eq!(value, group_verification_value(&verification_value));
    let confirmed =
        calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
            .await
            .expect("the owner approves");
    let paired = outcome(attempt).await.expect("paired");
    assert_eq!(paired.device_id, confirmed.device_id);
    paired
}

/// KR-REQ-10.37: a committed device whose first connection as the device it became is refused as
/// the connection, because the host's authority moved while the host held it, is not told anything
/// about its commitment by that. It connects again and ends paired.
///
/// The host holds the device's connection before it registers it, revokes a third device, which
/// moves the authority the connection was admitted under, and lets it go: the host answers the
/// device's first question with a refusal for request zero.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_committed_device_whose_first_connection_is_refused_as_the_connection_connects_again() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let other = pairs_directly(&host, &owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = calls::invite_direct(
        environment,
        &mut client,
        InviteGrantKind::SessionInvitation,
        &viewer(),
        &owner,
    )
    .await
    .expect("a direct invitation");
    let (link, making) = watching(|_| {});
    let device = ProductDevice::new(Arc::new(host.room.clone()), making);
    let (attempt, mut shown) = device.redeem(&direct_text(&invited));
    awaiting_value(&mut shown).await;

    let (arrived, release) = host.controller().pause_connection_registration();
    calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
        .await
        .expect("the owner approves");
    arrived
        .await
        .expect("the host holds the device's connection before it registers it");
    host.controller()
        .revoke_device_authority(other.device_id, None, None)
        .await
        .expect("the third device's authority is withdrawn");
    release
        .send(())
        .expect("the host is still holding the connection");

    let paired = outcome(attempt).await.expect("the device ends paired");
    assert_ne!(paired.device_id, other.device_id);
    assert!(
        made(&link).paired_connects.load(Ordering::SeqCst) >= 2,
        "the first connection was refused and a second was made"
    );
}

/// KR-REQ-10.36, KR-REQ-10.37: a device running the product client redeems a direct invitation,
/// shows the value the host locked it with, which is the one the owner sees, and pairs once the
/// owner approves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_pairs_directly_through_the_product_client() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let paired = pairs_directly(&host, &owner_keys).await;
    assert_eq!(paired.host_endpoint_id, host.network().endpoint_id());
}

/// KR-REQ-26.42: a person pairs a device with a host that has no account and selects no managed
/// service, and needs neither to do it. Before and after, the host says that no account is signed
/// in and that it names no managed service, and it names each managed integration as one it does
/// without, as optional and not as a fault.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_26_42_a_device_pairs_with_a_host_that_has_no_account_and_no_managed_service() {
    use kr_protocol::host_account::SignInUnavailable;

    let owner_keys = keys();
    let mut document = ConfigurationDocument::empty();
    document.revision = 1;
    let host = Host::start_with_document(&owner_keys, &document).await;
    let names_no_service = async |host: &Host| {
        let report = host.account().await;
        assert_eq!(
            report.unavailable.as_ref(),
            Some(&SignInUnavailable::NoManagedService),
            "{report:?}"
        );
        host.assert_it_needs_no_account().await;
    };
    names_no_service(&host).await;

    let paired = pairs_directly(&host, &owner_keys).await;
    assert_eq!(paired.host_endpoint_id, host.network().endpoint_id());

    names_no_service(&host).await;
}

/// A device running the product client enters a code the host's owner issued, shows the value the
/// host locked it with, and pairs once the owner approves.
async fn pairs_by_code(host: &Host, owner_keys: &DeviceKeys) -> PairedHost {
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(owner_keys);
    let invited = invite_code(environment, &mut client, &viewer(), None, &owner).await;
    let (origin, code, _) = code_of(&invited);
    let device = ProductDevice::new(Arc::new(host.room.clone()), |link| Arc::new(link));
    let (attempt, mut shown) = device.enter(&origin, &code);
    let value = awaiting_value(&mut shown).await;
    let PairStatus::AwaitingApproval {
        verification_value, ..
    } = owner_status(&mut client, &invited).await
    else {
        panic!("the owner is asked to approve the device");
    };
    assert_eq!(value, group_verification_value(&verification_value));
    let confirmed =
        calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
            .await
            .expect("the owner approves");
    let paired = outcome(attempt).await.expect("paired");
    assert_eq!(paired.device_id, confirmed.device_id);
    paired
}

/// KR-REQ-26.42: a person pairs a device by a code with a host that has no account and selects no
/// managed service. The code goes through the rendezvous room, which this suite runs in process; the
/// host holds no account and names each managed integration as one it does without, before and
/// after.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kr_req_26_42_a_device_pairs_by_code_with_a_host_that_has_no_account() {
    let owner_keys = keys();
    let mut document = ConfigurationDocument::empty();
    document.revision = 1;
    let host = Host::start_with_document(&owner_keys, &document).await;
    host.assert_it_needs_no_account().await;

    let paired = pairs_by_code(&host, &owner_keys).await;
    assert_eq!(paired.host_endpoint_id, host.network().endpoint_id());

    host.assert_it_needs_no_account().await;
}

/// KR-REQ-10.36, KR-REQ-10.23: a person takes their time to approve. A host answers an unpaired
/// connection at most four times in any ten seconds and sixteen times in all, which a device that
/// asked once a second would pass within three seconds. The device keeps inside that budget while
/// it waits, moves to a fresh connection before one has no questions left, and pairs once the
/// owner approves, after the host has answered it more times than it answers one connection in
/// all: it is never refused, never ends and never shows that it lost its connection.
///
/// The owner approves when that many answers have come, and not after a time fixed beforehand: a
/// device that had stayed on one connection could not have been answered so often, and how long
/// the device takes to be is how long its questions and answers take on the way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_waits_inside_the_hosts_request_budget_for_an_owner_who_takes_their_time() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = issue_direct(environment, &mut client, &owner).await;

    let (link, making) = watching(|_| {});
    let device = ProductDevice::new(Arc::new(host.room.clone()), making);
    let (attempt, mut shown) = device.redeem(&direct_text(&invited));
    let seen = record(shown.clone());
    awaiting_value(&mut shown).await;
    let watched = made(&link);
    let in_all = PreAuthLimits::default().max_requests;
    tokio::time::timeout(Duration::from_secs(300), async {
        while watched.answered.load(Ordering::SeqCst) <= in_all {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the device is answered more times than one connection allows in all");
    calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
        .await
        .expect("the owner approves");
    let paired = outcome(attempt).await.expect("paired");
    assert_eq!(paired.host_endpoint_id, host.network().endpoint_id());
    let shown: Vec<AttemptState> = seen.lock().expect("the record").clone();
    assert!(
        !shown.iter().any(|state| matches!(
            state,
            AttemptState::Reconnecting { .. } | AttemptState::Ended { .. }
        )),
        "the device waited without losing its connection: {shown:?}"
    );
    assert!(
        made(&link).opened.load(Ordering::SeqCst) >= 2,
        "the device moved to a fresh connection before the first had no questions left"
    );
}

/// KR-REQ-10.36, KR-REQ-10.23: a network that drops every new connection as the device comes to
/// the end of its connection, and an owner who approves only once the device has come to its last
/// question there and three fresh connections have failed in a row. A host serves a committed
/// device no new unpaired connection, so that last question is the device's only way to learn what
/// it became, and a device that had asked it already would have nothing left to hear the approval
/// on. This device keeps it while fresh connections fail and asks it at the connection's last call,
/// before the host ends the connection, and finds itself committed. New connections work again once
/// the owner has approved, and meet a host that has committed the device.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_last_question_waits_for_the_connections_last_call() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = issue_direct(environment, &mut client, &owner).await;

    let (link, making) = watching(|link| {
        link.fresh_dials_fail.store(true, Ordering::SeqCst);
    });
    let device = ProductDevice::new(Arc::new(host.room.clone()), making);
    let (attempt, mut shown) = device.redeem(&direct_text(&invited));
    awaiting_value(&mut shown).await;
    // The device keeps its last question: three fresh connections fail in a row, and nothing is
    // asked on the connection it holds between them.
    let watched = made(&link);
    tokio::time::timeout(Duration::from_secs(90), async {
        let mut since = (
            watched.statuses.load(Ordering::SeqCst),
            watched.dials.load(Ordering::SeqCst),
        );
        loop {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let statuses = watched.statuses.load(Ordering::SeqCst);
            let dials = watched.dials.load(Ordering::SeqCst);
            if statuses != since.0 {
                since = (statuses, dials);
            } else if dials >= since.1 + 3 {
                return;
            }
        }
    })
    .await
    .expect("the device keeps its last question while three fresh connections fail");
    calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
        .await
        .expect("the owner approves");
    made(&link).fresh_dials_fail.store(false, Ordering::SeqCst);
    let paired = outcome(attempt).await.expect("paired");
    assert_eq!(paired.host_endpoint_id, host.network().endpoint_id());
}

/// KR-REQ-10.36, KR-REQ-10.23: the owner approves with seconds left in the attempt, while new
/// connections fail. Those seconds belong to the connection the device holds: it goes on asking
/// there at its usual pace, each answer now final, and finds itself committed, rather than
/// spending them on fresh connections that cannot open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_attempts_last_seconds_go_to_the_connection_the_device_holds() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = issue_direct(environment, &mut client, &owner).await;
    let expires_at_ms = calls::direct_payload(&invited).expires_at_ms.get();

    let (link, making) = watching(|link| {
        link.fresh_dials_fail.store(true, Ordering::SeqCst);
    });
    let device = ProductDevice::new(Arc::new(host.room.clone()), making);
    let (attempt, mut shown) = device.redeem(&direct_text(&invited));
    awaiting_value(&mut shown).await;
    tokio::time::timeout(Duration::from_secs(30), async {
        while made(&link).statuses.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the device asks where its attempt stands");
    // The answer is in, and the device waits its interval before the next question.
    tokio::time::sleep(Duration::from_millis(500)).await;
    calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
        .await
        .expect("the owner approves");
    // The device's clock comes to eight seconds before the attempt's deadline, a minute past the
    // invitation's expiry.
    let late = expires_at_ms + 52_000;
    device.clock.advance(Duration::from_millis(
        late.saturating_sub(device.clock.wall_clock_ms()),
    ));
    let paired = outcome(attempt).await.expect("paired");
    assert_eq!(paired.host_endpoint_id, host.network().endpoint_id());
}

/// KR-REQ-10.23: a slow network. The host's answer to the first connection's handshake reaches the
/// device eight seconds late, every status question takes three seconds to reach the host, and new
/// connections fail. The host ends an unpaired connection a minute after it answered that
/// handshake, so the device counts the connection's time from before it asked, and no question it
/// sends there meets a connection the host has ended: it asks its last one at the connection's last
/// call and then lets the connection go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_question_goes_to_a_connection_the_host_has_ended() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = issue_direct(environment, &mut client, &owner).await;

    let (link, making) = watching(|link| {
        link.first_open_delay = Some(Duration::from_secs(8));
        link.transit.set(Duration::from_secs(3), Duration::ZERO);
        link.fresh_dials_fail.store(true, Ordering::SeqCst);
    });
    let device = ProductDevice::new(Arc::new(host.room.clone()), making);
    let (attempt, mut shown) = device.redeem(&direct_text(&invited));
    let seen = record(shown.clone());
    awaiting_value(&mut shown).await;
    tokio::time::timeout(Duration::from_secs(120), async {
        while !seen
            .lock()
            .expect("the record")
            .iter()
            .any(|state| matches!(state, AttemptState::Reconnecting { .. }))
        {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the device lets the connection go, and no new one opens");
    attempt.abort();
    let watched = made(&link);
    assert!(
        watched.statuses.load(Ordering::SeqCst) >= 6,
        "the device asked where its attempt stood on the connection"
    );
    assert_eq!(
        watched.failed_statuses.load(Ordering::SeqCst),
        0,
        "a question met a connection the host had ended"
    );
}

/// A direct pairing over a slow network, whose owner approves three seconds before the device's
/// first connection comes to its last call. Until then every answer to a status question reaches
/// the device eight seconds after the host gave it; from then on each question takes seven seconds
/// to reach the host. New connections fail, after `dial_stall` when it is set. The first
/// connection's surface reaches the device `open_delay` after the host answered its handshake.
///
/// A device that is not free when the call comes would ask its next question only after the call,
/// too late for a host that ends the connection a minute after its handshake, and the approval
/// would be lost with the connection. The device must pair, with no question meeting a connection
/// the host has ended and no connection shown as lost.
async fn approved_just_before_the_last_call_on_a_slow_network(
    open_delay: Option<Duration>,
    dial_stall: Option<Duration>,
) {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = issue_direct(environment, &mut client, &owner).await;

    let (link, making) = watching(|link| {
        link.first_open_delay = open_delay;
        link.fresh_dial_stall = dial_stall;
        link.transit.set(Duration::ZERO, Duration::from_secs(8));
        link.fresh_dials_fail.store(true, Ordering::SeqCst);
    });
    let device = ProductDevice::new(Arc::new(host.room.clone()), making);
    let (attempt, mut shown) = device.redeem(&direct_text(&invited));
    let seen = record(shown.clone());
    awaiting_value(&mut shown).await;
    let watched = made(&link);
    let opened = watched
        .first_opened()
        .expect("the device opened a connection");
    tokio::time::sleep_until(opened + Duration::from_secs(47)).await;
    watched.transit.set(Duration::from_secs(7), Duration::ZERO);
    calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
        .await
        .expect("the owner approves");
    tokio::time::timeout(WATCHDOG, async {
        while !attempt.is_finished() {
            assert_eq!(
                watched.failed_statuses.load(Ordering::SeqCst),
                0,
                "a question met a connection the host had ended"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the attempt ends");
    let paired = outcome(attempt).await.expect("paired");
    assert_eq!(paired.host_endpoint_id, host.network().endpoint_id());
    assert_eq!(watched.failed_statuses.load(Ordering::SeqCst), 0);
    let shown: Vec<AttemptState> = seen.lock().expect("the record").clone();
    assert!(
        !shown
            .iter()
            .any(|state| matches!(state, AttemptState::Reconnecting { .. })),
        "the device waited without losing its connection: {shown:?}"
    );
}

/// KR-REQ-10.23: status questions go at 0, 11, 22 and 33 seconds, each answered eight seconds
/// later, and fresh connections fail at once. A question at 44 seconds could be answered as late
/// as 54, past the last call at 50, so the device keeps it for the call, asks it on time, and
/// learns of the approval.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_answer_never_carries_the_last_question_past_the_last_call() {
    approved_just_before_the_last_call_on_a_slow_network(None, None).await;
}

/// KR-REQ-10.23: the first connection opens six seconds late, so status questions go at about 6,
/// 17 and 28 seconds, and each fresh connection takes five seconds to fail. The look for a fresh
/// connection at 39 seconds leaves time for a question and its answer before the last call, but it
/// fails at 44, when that time has gone: the device plans again from then, keeps the question for
/// the call, and learns of the approval.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_look_that_took_its_time_is_followed_by_a_new_plan() {
    approved_just_before_the_last_call_on_a_slow_network(
        Some(Duration::from_secs(6)),
        Some(Duration::from_secs(5)),
    )
    .await;
}

/// KR-REQ-10.23: a host may serve an unpaired connection by other limits than the ones a device
/// paces itself by. This one answers one request in any twenty seconds, and counts the ones it
/// refuses too, so a device that asked again every ten seconds would keep that window full and
/// never hear an answer. The device waits longer after each refusal in a row, and pairs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_waits_longer_for_a_host_whose_window_is_longer() {
    let owner_keys = keys();
    // The owner pairs under the limits every host serves, and the host then starts again under
    // the longer window.
    let host = Host::start(&owner_keys)
        .await
        .restart_with(NetworkSettings {
            endpoint: net_support::loopback(),
            preauth_limits: PreAuthLimits {
                max_requests_per_window: 1,
                window: Duration::from_secs(20),
                ..PreAuthLimits::default()
            },
            ..NetworkSettings::default()
        })
        .await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = invite_code(environment, &mut client, &viewer(), None, &owner).await;
    let (origin, code, _) = code_of(&invited);

    let device = ProductDevice::new(Arc::new(host.room.clone()), |link| Arc::new(link));
    let (attempt, mut shown) = device.enter(&origin, &code);
    awaiting_value(&mut shown).await;
    calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
        .await
        .expect("the owner approves");
    let paired = tokio::time::timeout(Duration::from_secs(120), attempt)
        .await
        .expect("the device hears the host's answer")
        .expect("the attempt ran")
        .expect("paired");
    assert_eq!(paired.host_endpoint_id, host.network().endpoint_id());
}

/// KR-REQ-10.36, KR-REQ-10.23: the owner approves just as the device changes to a fresh connection,
/// which it does when the one it has is near the end of the questions a host answers on it. A host
/// that has committed the device serves it no unpaired surface any more, so a device that had let
/// its old connection go first could never learn what it became. This device keeps the old
/// connection's last question until a fresh connection answers, and learns of the approval there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_approval_given_as_the_device_changes_connection_is_learned() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = issue_direct(environment, &mut client, &owner).await;

    let fresh = Gate::closed();
    let (link, making) = watching({
        let fresh = Arc::clone(&fresh);
        move |link| {
            link.reconnect_gate = Some(fresh);
        }
    });
    let device = ProductDevice::new(Arc::new(host.room.clone()), making);
    let (attempt, mut shown) = device.redeem(&direct_text(&invited));
    awaiting_value(&mut shown).await;
    // The device dials again once its connection nears the end of its questions, and that dial
    // waits at the gate.
    tokio::time::timeout(Duration::from_secs(90), async {
        while made(&link).dials.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the device changes connection");
    calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
        .await
        .expect("the owner approves while the device changes connection");
    fresh.open();
    let paired = outcome(attempt).await.expect("paired");
    assert_eq!(paired.host_endpoint_id, host.network().endpoint_id());
}

/// KR-REQ-10.36: a direct invitation whose secret is wrong locks nothing; one redeemed at another
/// host sends no proof; and a lock answered with another value shows no value.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_direct_redemption_proves_nothing_to_the_wrong_host_and_shows_no_wrong_value() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let other = Host::start(&keys()).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);

    // One bit of the secret flipped: the host refuses the proof, and nothing is locked.
    let invited = issue_direct(environment, &mut client, &owner).await;
    let QrPayload::Direct(mut payload) =
        QrPayload::from_text(&direct_text(&invited)).expect("a payload")
    else {
        panic!("a direct payload");
    };
    let mut secret = *payload.secret.expose();
    secret[0] ^= 1;
    payload.secret = SecretBytes32::from_bytes(secret);
    let flipped = QrPayload::Direct(payload)
        .to_text()
        .expect("the payload's text");
    let device = ProductDevice::new(Arc::new(host.room.clone()), |link| Arc::new(link));
    let (attempt, shown) = device.redeem(&flipped);
    assert_eq!(
        outcome(attempt).await.expect_err("refused").kind,
        FailureKind::NotAuthenticated
    );
    // The ending says the attempt was a direct invitation's, which reaches no service.
    assert!(
        matches!(
            &*shown.borrow(),
            AttemptState::Ended {
                mode: AttemptMode::Direct,
                service: None,
                ..
            }
        ),
        "{:?}",
        *shown.borrow()
    );
    assert!(
        matches!(
            owner_status(&mut client, &invited).await,
            PairStatus::Open { .. }
        ),
        "nothing was locked"
    );
    calls::cancel(environment, &mut client, invited.invitation_id, false)
        .await
        .expect("withdrawn");

    // A dialler that reaches another host: the device refuses before it opens anything there.
    let invited = issue_direct(environment, &mut client, &owner).await;
    let elsewhere = (
        other
            .network()
            .network_config()
            .expect("the other host's configuration"),
        other.network().endpoint_id(),
    );
    let watched = Arc::new(Mutex::new(None::<Arc<WatchedLink>>));
    let kept = Arc::clone(&watched);
    let device = ProductDevice::new(Arc::new(host.room.clone()), move |link| {
        let mut link = WatchedLink::new(link);
        link.elsewhere = Some(elsewhere);
        let link = Arc::new(link);
        *kept.lock().expect("the link") = Some(Arc::clone(&link));
        link
    });
    let (attempt, _) = device.redeem(&direct_text(&invited));
    assert_eq!(
        outcome(attempt).await.expect_err("refused").kind,
        FailureKind::HostMismatch
    );
    let link = watched.lock().expect("the link").clone().expect("the link");
    assert_eq!(
        link.opened.load(Ordering::SeqCst),
        0,
        "no proof left the device"
    );
    calls::cancel(environment, &mut client, invited.invitation_id, false)
        .await
        .expect("withdrawn");

    // A lock answered with another value: the device shows none.
    let invited = issue_direct(environment, &mut client, &owner).await;
    let device = ProductDevice::new(Arc::new(host.room.clone()), |link| {
        let mut watched = WatchedLink::new(link);
        watched.alter_value = true;
        Arc::new(watched)
    });
    let (attempt, shown) = device.redeem(&direct_text(&invited));
    let seen = record(shown);
    assert_eq!(
        outcome(attempt).await.expect_err("refused").kind,
        FailureKind::HostMismatch
    );
    assert!(!showed_a_value(&seen), "no value was shown");
}

/// KR-REQ-10.38: what `pair.invite` issues in both modes reads back, through the one reader a
/// device has, as the same invitation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_hosts_invitation_reads_back_in_the_companion_reader() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);

    let invited = invite_code(environment, &mut client, &viewer(), None, &owner).await;
    let (origin, code, text) = code_of(&invited);
    let Invitation::Code(read) = read_invitation(&text, &origin).expect("an invitation") else {
        panic!("a code invitation reads as a code");
    };
    assert_eq!(read.origin, origin);
    assert_eq!(read.code.normalised(), code.replace('-', ""));
    assert!(!read.names_another_origin);
    let Invitation::Code(elsewhere) = read_invitation(
        &text,
        &RendezvousOrigin::new("https://pair.example.org").expect("an origin"),
    )
    .expect("an invitation") else {
        panic!("a code invitation reads as a code");
    };
    assert!(elsewhere.names_another_origin);
    calls::cancel(environment, &mut client, invited.invitation_id, false)
        .await
        .expect("withdrawn");

    let invited = calls::invite_direct(
        environment,
        &mut client,
        InviteGrantKind::SessionInvitation,
        &viewer(),
        &owner,
    )
    .await
    .expect("a direct invitation");
    let Invitation::Direct(read) =
        read_invitation(&direct_text(&invited), &origin).expect("an invitation")
    else {
        panic!("a direct invitation reads as direct");
    };
    assert_eq!(*read, calls::direct_payload(&invited));
}

/// A ceremony that answers the same way every time, and counts what it was asked.
struct StubCeremony {
    answer: CeremonyOutcome,
    asked: Mutex<Vec<String>>,
}

impl StubCeremony {
    fn answering(answer: CeremonyOutcome) -> Self {
        Self {
            answer,
            asked: Mutex::new(Vec::new()),
        }
    }
}

impl Ceremony for StubCeremony {
    fn kind(&self) -> CeremonyKind {
        CeremonyKind::TouchId
    }

    fn verify<'a>(&'a self, reason: &'a str, _within: Duration) -> BoxFuture<'a, CeremonyOutcome> {
        self.asked
            .lock()
            .expect("the record")
            .push(reason.to_owned());
        Box::pin(async move { self.answer })
    }
}

/// A change a test makes to what a host listed, before the owner device reads it.
type Alteration = Box<dyn Fn(&mut OwnerConfirmationPendingResult) + Send>;

/// An owner channel that counts completions, and can alter what the host listed.
struct WatchedChannel {
    inner: SessionChannel,
    alter: Mutex<Option<Alteration>>,
    completions: AtomicUsize,
}

impl OwnerChannel for WatchedChannel {
    fn pending(&self) -> BoxFuture<'_, Result<OwnerConfirmationPendingResult, ClientError>> {
        Box::pin(async move {
            let mut listed = self.inner.pending().await?;
            if let Some(alter) = self.alter.lock().expect("the alteration").as_ref() {
                alter(&mut listed);
            }
            Ok(listed)
        })
    }

    fn complete<'a>(
        &'a self,
        params: &'a OwnerConfirmationCompleteParams,
        wanted: &'a (dyn Fn() -> bool + Send + Sync),
    ) -> BoxFuture<'a, Result<Option<OwnerConfirmationCompleteResult>, ClientError>> {
        self.completions.fetch_add(1, Ordering::SeqCst);
        self.inner.complete(params, wanted)
    }

    fn host_states_placement_reading(&self) -> bool {
        self.inner.host_states_placement_reading()
    }
}

/// The owner device a host was started with, as the product client knows its host.
async fn owner_device(
    host: &Host,
    owner_keys: &DeviceKeys,
) -> (OwnerConfirmations, Arc<WatchedChannel>, ProductDevice) {
    let record = host.owner.clone().expect("the owner device");
    let identity = host.network().pairing().identity();
    let paired = PairedHost {
        host_device_id: identity.device_id,
        host_key_revision: DeviceKeyRevision::new(1),
        host_keys: identity.keys,
        host_endpoint_id: host.network().endpoint_id(),
        network_config: host.network().network_config().expect("the configuration"),
        device_id: record.device_id,
        grant_id: record.grant.grant_id,
        proposed_grant: kr_pairing::grants::personal_owner_grant(),
        name: Some("the test host".to_owned()),
        paired_at_ms: record.paired_at_ms.get(),
        device_key_revision: kr_protocol::ids::DeviceKeyRevision::new(1),
    };
    let device =
        ProductDevice::with_keys(owner_keys.clone(), Arc::new(host.room.clone()), |link| {
            Arc::new(link)
        });
    let session = device
        .pairing
        .link
        .connect_paired(
            &paired.credentials(),
            &device.pairing.paired_identity_for(&paired),
        )
        .await
        .expect("the owner device connects");
    let channel = Arc::new(WatchedChannel {
        inner: SessionChannel::open(Arc::new(session))
            .await
            .expect("the channel"),
        alter: Mutex::new(None),
        completions: AtomicUsize::new(0),
    });
    (
        OwnerConfirmations::new(
            paired,
            owner_keys.authorisation.clone(),
            channel.clone(),
            Arc::new(DeviceClock::current().expect("a clock")),
        ),
        channel,
        device,
    )
}

/// Lists the owner's challenges until the one `request` names appears.
async fn listed(
    confirmations: &OwnerConfirmations,
    request: &kr_protocol::pairing::OwnerConfirmationRequest,
) -> Listed {
    tokio::time::timeout(WATCHDOG, async {
        loop {
            let listed = confirmations.pending().await.expect("the challenges");
            if let Some(found) = listed
                .into_iter()
                .find(|listed| listed.request.confirmation_id == request.confirmation_id)
            {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the challenge is listed")
}

fn issue_subject(grant: &ProposedGrant) -> ConfirmationSubject {
    ConfirmationSubject::IssueInvitation {
        mode: InviteModeKind::Direct,
        rendezvous_origin: Nullable::null(),
        grant_kind: InviteGrantKind::SessionInvitation,
        proposed_grant: grant.clone(),
    }
}

/// KR-REQ-10.05, KR-REQ-10.06, KR-REQ-10.52: an owner device running the product's confirmation
/// service answers the challenges the local owner asked for, after its ceremony and only then: the
/// host records `owner_device_presence` and spends the answer on the effect it confirmed. The host
/// has no terminal, so a separately paired owner device is its route.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_device_answers_through_the_product_client() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let (confirmations, channel, _device) = owner_device(&host, &owner_keys).await;
    let confirming = StubCeremony::answering(CeremonyOutcome::Confirmed);

    // Issuing an invitation.
    let grant = viewer();
    let challenge = calls::request(environment, &mut client, issue_subject(&grant))
        .await
        .expect("the local owner asks");
    let found = listed(&confirmations, &challenge.request).await;
    assert!(matches!(found.subject, Ok(Subject::IssueInvitation { .. })));
    assert_eq!(
        confirmations.review(&found, &confirming).await,
        ReviewOutcome::Confirmed
    );
    assert_eq!(channel.completions.load(Ordering::SeqCst), 1);
    assert!(channel.inner.session().submitted_actions().await.is_empty());
    let invited: PairInviteResult = calls::mutate(
        environment,
        &mut client,
        Method::PairInvite,
        &PairInviteParams {
            mode: InviteMode::Direct,
            grant_kind: InviteGrantKind::SessionInvitation,
            proposed_grant: grant.clone(),
        },
    )
    .await
    .expect("the answer is spent on the invitation it confirmed");
    let acceptance = host
        .network()
        .pairing()
        .rows()
        .acceptance(challenge.request.confirmation_id)
        .expect("readable")
        .expect("the acceptance record");
    assert_eq!(acceptance.channel, "owner_device_presence");
    assert!(acceptance.consumed_at_ms.is_some());

    // Adding the device that answered it.
    let candidate = ProductDevice::new(Arc::new(host.room.clone()), |link| Arc::new(link));
    let (attempt, mut shown) = candidate.redeem(&direct_text(&invited));
    let value = awaiting_value(&mut shown).await;
    let challenge = calls::request(
        environment,
        &mut client,
        ConfirmationSubject::ConfirmDevice {
            invitation_id: invited.invitation_id,
        },
    )
    .await
    .expect("the local owner asks");
    let found = listed(&confirmations, &challenge.request).await;
    let Ok(Subject::ConfirmDevice {
        candidate: shown_candidate,
        ..
    }) = &found.subject
    else {
        panic!(
            "a device confirmation is described as one: {:?}",
            found.subject
        );
    };
    assert_eq!(
        group_verification_value(&shown_candidate.verification_value),
        value,
        "the owner device shows the value the candidate shows"
    );
    assert_eq!(
        confirmations.review(&found, &confirming).await,
        ReviewOutcome::Confirmed
    );
    let status = calls::owner_status(&mut client, invited.invitation_id)
        .await
        .expect("the owner's view");
    let approval = status
        .owner
        .0
        .and_then(|view| view.approval.0)
        .expect("an approval");
    let _: kr_protocol::invitation::PairConfirmResult = calls::mutate(
        environment,
        &mut client,
        Method::PairConfirm,
        &kr_protocol::invitation::PairConfirmParams {
            invitation_id: invited.invitation_id,
            approval,
        },
    )
    .await
    .expect("the answer is spent on the device it confirmed");
    outcome(attempt).await.expect("the device paired");
    let reasons = confirming.asked.lock().expect("the record").clone();
    assert_eq!(reasons.len(), 2);
    assert!(
        reasons[1].contains(&value),
        "the ceremony shows the value: {}",
        reasons[1]
    );
}

/// KR-REQ-10.05, KR-REQ-10.06: nothing is sent without the ceremony, and nothing is signed that the
/// device cannot check. A declined ceremony sends no completion, the host still lists the challenge
/// as unanswered, and the effect is refused; a challenge whose display disagrees with what it would
/// authorise, with the action and rights unchanged, is never signed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_device_signs_nothing_it_did_not_confirm_or_could_not_check() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let (confirmations, channel, _device) = owner_device(&host, &owner_keys).await;

    // Declined.
    let grant = viewer();
    let challenge = calls::request(environment, &mut client, issue_subject(&grant))
        .await
        .expect("the local owner asks");
    let found = listed(&confirmations, &challenge.request).await;
    let declining = StubCeremony::answering(CeremonyOutcome::NotConfirmed);
    assert_eq!(
        confirmations.review(&found, &declining).await,
        ReviewOutcome::NotConfirmed
    );
    assert_eq!(channel.completions.load(Ordering::SeqCst), 0);
    let still = listed(&confirmations, &challenge.request).await;
    assert!(
        !still.answered,
        "the host still holds the challenge unanswered"
    );
    let refused = calls::mutate::<_, PairInviteResult>(
        environment,
        &mut client,
        Method::PairInvite,
        &PairInviteParams {
            mode: InviteMode::Direct,
            grant_kind: InviteGrantKind::SessionInvitation,
            proposed_grant: grant.clone(),
        },
    )
    .await
    .expect_err("no confirmation, no invitation");
    assert_eq!(refused.code, ErrorCode::OwnerConfirmationRequired);

    // Displays that disagree with what the challenge would authorise.
    let confirming = StubCeremony::answering(CeremonyOutcome::Confirmed);
    let described = DescribedAction {
        action: SensitiveAction::EnlargeGrant,
        action_digest: Digest256::from_bytes([7; 32]),
        destination_keys: Nullable::null(),
        destination_rights: [ActionRight::SessionView]
            .into_iter()
            .collect::<CanonicalSet<_>>(),
    };
    let described_challenge = calls::request(
        environment,
        &mut client,
        ConfirmationSubject::Described(described),
    )
    .await
    .expect("the local owner asks");
    let alterations: Vec<(&str, Alteration, CannotCheck)> = vec![
        (
            "another origin",
            Box::new(|listed| {
                for pending in &mut listed.pending {
                    if let ConfirmationDisplay::IssueInvitation {
                        rendezvous_origin, ..
                    } = &mut pending.display
                    {
                        *rendezvous_origin = Nullable::some(
                            RendezvousOrigin::new("https://pair.example.org").expect("an origin"),
                        );
                    }
                }
            }),
            CannotCheck::DigestMismatch,
        ),
        (
            "another grant expiry",
            Box::new(|listed| {
                for pending in &mut listed.pending {
                    if let ConfirmationDisplay::IssueInvitation { proposed_grant, .. } =
                        &mut pending.display
                    {
                        proposed_grant.expiry = GrantExpiry::Never;
                    }
                }
            }),
            CannotCheck::DigestMismatch,
        ),
        (
            "destination keys where none belong",
            Box::new(|listed| {
                for pending in &mut listed.pending {
                    if matches!(pending.display, ConfirmationDisplay::IssueInvitation { .. }) {
                        pending.request.destination_keys =
                            Nullable::some(DeviceKeys::generate().expect("keys").public_keys());
                    }
                }
            }),
            CannotCheck::Destination,
        ),
        (
            "another described digest",
            Box::new(|listed| {
                for pending in &mut listed.pending {
                    if let ConfirmationDisplay::Described(described) = &mut pending.display {
                        described.action_digest = Digest256::from_bytes([8; 32]);
                    }
                }
            }),
            CannotCheck::DigestMismatch,
        ),
    ];
    for (what, alteration, why) in alterations {
        *channel.alter.lock().expect("the alteration") = Some(alteration);
        let request = if what == "another described digest" {
            &described_challenge.request
        } else {
            &challenge.request
        };
        let found = listed(&confirmations, request).await;
        assert_eq!(found.subject.clone().err(), Some(why), "{what}");
        assert_eq!(
            confirmations.review(&found, &confirming).await,
            ReviewOutcome::CannotCheck,
            "{what}"
        );
    }
    assert_eq!(
        channel.completions.load(Ordering::SeqCst),
        0,
        "nothing was sent for any of them"
    );
    assert!(
        confirming.asked.lock().expect("the record").is_empty(),
        "no challenge that could not be checked reached the ceremony"
    );
}

/// A local Pkarr relay: it keeps the record each endpoint publishes, answers a resolver with it,
/// and remembers every endpoint it was asked about.
struct Resolver {
    url: String,
    records: Arc<Mutex<std::collections::BTreeMap<String, Vec<u8>>>>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Resolver {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback port");
        let url = format!(
            "http://127.0.0.1:{}/pkarr",
            listener.local_addr().expect("an address").port()
        );
        let records = Arc::new(Mutex::new(std::collections::BTreeMap::new()));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (kept, recorded) = (Arc::clone(&records), Arc::clone(&asked));
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve_pkarr(
                    stream,
                    Arc::clone(&kept),
                    Arc::clone(&recorded),
                ));
            }
        });
        Self {
            url,
            records,
            asked,
        }
    }

    fn key(endpoint: &EndpointKey) -> String {
        iroh::PublicKey::from_bytes(endpoint.as_bytes())
            .expect("an endpoint key")
            .to_z32()
    }

    /// True when a resolver asked this relay about `endpoint`.
    fn asked_about(&self, endpoint: &EndpointKey) -> bool {
        let key = Self::key(endpoint);
        self.asked.lock().expect("the record").contains(&key)
    }

    /// Waits until `endpoint` has published its record here.
    async fn published(&self, endpoint: &EndpointKey) {
        let key = Self::key(endpoint);
        tokio::time::timeout(WATCHDOG, async {
            while !self.records.lock().expect("the records").contains_key(&key) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the host published its record");
    }

    /// The network configuration of a host that publishes its direct addresses here and resolves
    /// through here.
    fn host_endpoint(&self) -> kr_transport::config::EndpointConfig {
        kr_transport::config::EndpointConfig {
            bind_addr: Some("127.0.0.1:0".parse().expect("loopback")),
            discovery: kr_transport::config::DiscoveryConfig {
                pkarr_publisher_url: Some(self.url.parse().expect("the relay's URL")),
                pkarr_resolver_url: Some(self.url.parse().expect("the relay's URL")),
                publisher: kr_transport::config::PublisherPolicy {
                    published_addresses: kr_transport::config::PublishedAddresses::RelayAndDirect,
                    ..kr_transport::config::PublisherPolicy::default()
                },
                ..kr_transport::config::DiscoveryConfig::default()
            },
            ..kr_transport::config::EndpointConfig::default()
        }
    }
}

/// Serves one connection of the local Pkarr relay: `PUT /pkarr/<key>` keeps a record, and
/// `GET /pkarr/<key>` answers with it.
async fn serve_pkarr(
    stream: tokio::net::TcpStream,
    records: Arc<Mutex<std::collections::BTreeMap<String, Vec<u8>>>>,
    asked: Arc<Mutex<Vec<String>>>,
) {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    loop {
        let mut request = String::new();
        if reader.read_line(&mut request).await.unwrap_or(0) == 0 {
            return;
        }
        let mut length = 0_usize;
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header).await.unwrap_or(0) == 0 {
                return;
            }
            let header = header.trim_end();
            if header.is_empty() {
                break;
            }
            if let Some((name, value)) = header.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap_or(0);
            }
        }
        let mut body = vec![0_u8; length];
        if reader.read_exact(&mut body).await.is_err() {
            return;
        }
        let mut parts = request.split_whitespace();
        let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        let key = path.rsplit('/').next().unwrap_or("").to_owned();
        let answer = match method {
            "PUT" => {
                records.lock().expect("the records").insert(key, body);
                b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n".to_vec()
            }
            "GET" => {
                asked.lock().expect("the record").push(key.clone());
                match records.lock().expect("the records").get(&key) {
                    Some(record) => {
                        let mut answer = format!(
                            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n",
                            record.len()
                        )
                        .into_bytes();
                        answer.extend_from_slice(record);
                        answer
                    }
                    None => b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n".to_vec(),
                }
            }
            _ => b"HTTP/1.1 405 Method Not Allowed\r\ncontent-length: 0\r\n\r\n".to_vec(),
        };
        if write.write_all(&answer).await.is_err() {
            return;
        }
    }
}

/// The record a device keeps of `host`, whose owner it is, with its address hints gone stale.
fn stale_record(host: &Host, network_config: NetworkConfig) -> PairedHost {
    let owner = host.owner.clone().expect("the owner device");
    let identity = host.network().pairing().identity();
    PairedHost {
        host_device_id: identity.device_id,
        host_key_revision: DeviceKeyRevision::new(1),
        host_keys: identity.keys,
        host_endpoint_id: host.network().endpoint_id(),
        network_config: NetworkConfig {
            direct_addresses: vec![NetworkHint::new("127.0.0.1:9").expect("a hint")],
            ..network_config
        },
        device_id: owner.device_id,
        grant_id: owner.grant.grant_id,
        proposed_grant: kr_pairing::grants::personal_owner_grant(),
        name: None,
        paired_at_ms: owner.paired_at_ms.get(),
        device_key_revision: kr_protocol::ids::DeviceKeyRevision::new(1),
    }
}

/// KR-REQ-10.27, KR-REQ-10.02: a device reaches each host it is paired with through the discovery
/// service that host's own configuration selects. Two hosts publish to two different servers, the
/// device's address hints for both have gone stale, and it reaches both; an endpoint bound from
/// the first host's configuration does not reach the second, and while the device reaches the
/// first host the second host's server is never asked about it. A device that has not reached the
/// second host before cannot reach it through the first host's services either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_host_is_reached_through_its_own_network_configuration() {
    let first_resolver = Resolver::start().await;
    let second_resolver = Resolver::start().await;
    let device_keys = keys();
    let first = Host::start_with_endpoint(&device_keys, first_resolver.host_endpoint()).await;
    let second = Host::start_with_endpoint(&device_keys, second_resolver.host_endpoint()).await;
    first_resolver
        .published(&first.network().endpoint_id())
        .await;
    second_resolver
        .published(&second.network().endpoint_id())
        .await;
    let first_config = first.network().network_config().expect("a configuration");
    let second_config = second.network().network_config().expect("a configuration");

    let device =
        ProductDevice::with_keys(device_keys.clone(), Arc::new(first.room.clone()), |link| {
            Arc::new(link)
        });
    let reach = |pairing: &Arc<Pairing>, host: &PairedHost| {
        let pairing = Arc::clone(pairing);
        let host = host.clone();
        async move {
            let identity = pairing.paired_identity_for(&host);
            let session = pairing
                .link
                .connect_paired(&host.credentials(), &identity)
                .await?;
            let info: kr_protocol::hostinfo::HostInfoResult = session
                .read(Method::HostInfo, &EmptyParams {})
                .await
                .map_err(|error| LinkError::Lost(error.to_string()))?;
            session.close();
            Ok::<_, LinkError>(info.environment_id)
        }
    };

    let first_record = stale_record(&first, first_config.clone());
    let reached_first = tokio::time::timeout(WATCHDOG, reach(&device.pairing, &first_record)).await;
    assert_eq!(
        reached_first
            .expect("in time")
            .expect("the first host is reached"),
        first.environment_id
    );
    assert!(
        first_resolver.asked_about(&first.network().endpoint_id()),
        "the first host was found through its own server"
    );
    assert!(
        !second_resolver.asked_about(&first.network().endpoint_id()),
        "the second host's server was never asked about the first"
    );

    let second_record = stale_record(&second, second_config);
    assert_eq!(
        tokio::time::timeout(WATCHDOG, reach(&device.pairing, &second_record))
            .await
            .expect("in time")
            .expect("the second host is reached"),
        second.environment_id
    );

    // The second host, through the first host's configuration, for a device that has not reached it
    // before: nothing there can find it.
    let fresh = ProductDevice::with_keys(device_keys, Arc::new(first.room.clone()), |link| {
        Arc::new(link)
    });
    let misconfigured = stale_record(&second, first_config);
    let reached = tokio::time::timeout(
        Duration::from_secs(20),
        reach(&fresh.pairing, &misconfigured),
    )
    .await;
    assert!(
        !matches!(reached, Ok(Ok(_))),
        "a host is not reached through another host's services"
    );
}

/// A method that takes no parameters.
#[derive(serde::Serialize)]
struct EmptyParams {}

/// A host for a code attempt: one invitation, and the device that is about to enter its code.
async fn attempt_through(
    configure: impl FnOnce(&mut WatchedLink),
) -> Result<PairedHost, kr_client::pairing::PairingFailure> {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = invite_code(environment, &mut client, &viewer(), None, &owner).await;
    let (origin, code, _) = code_of(&invited);
    let (_link, making) = watching(configure);
    let device = ProductDevice::new(Arc::new(host.room.clone()), making);
    let (attempt, _shown) = device.enter(&origin, &code);
    outcome(attempt).await
}

/// KR-REQ-10.19: a code attempt that fails on the way to the host, after the host locked its
/// invitation to the attempt, says so: whichever of the two steps failed (the dial, opening the
/// host's first surface), and whether a managed relay's refusal explains the
/// dial or not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_code_attempt_that_fails_on_the_way_to_the_host_says_its_invitation_is_spent() {
    use kr_client::services::{Alternatives, RelayRefusal};

    let refusal = || RelayRefusal::Capacity {
        alternatives: Alternatives::for_test(&["A path that the service named."]),
        retry_after_seconds: 90,
    };
    type Configure = Box<dyn FnOnce(&mut WatchedLink)>;
    // The kind each site ends as, as it is sent: a relay kind is made only with its figure.
    let sites: [(&str, Configure, &str); 4] = [
        (
            "dial",
            Box::new(|link: &mut WatchedLink| link.severed.store(true, Ordering::SeqCst)),
            "host_unreachable",
        ),
        (
            "open",
            Box::new(|link: &mut WatchedLink| link.fail_open = true),
            "host_unreachable",
        ),
        (
            "relay capacity",
            Box::new(move |link: &mut WatchedLink| {
                link.severed.store(true, Ordering::SeqCst);
                link.relay_refused = Some(refusal());
            }),
            "relay_capacity",
        ),
        (
            "relay fault",
            Box::new(|link: &mut WatchedLink| {
                link.severed.store(true, Ordering::SeqCst);
                link.relay_refused = Some(RelayRefusal::Fault {
                    retry_after_seconds: 600,
                });
            }),
            "relay_fault",
        ),
    ];
    for (site, configure, kind) in sites {
        let failure = attempt_through(configure)
            .await
            .expect_err("the host cannot be reached");
        assert!(failure.invitation_spent, "{site}");
        assert_eq!(failure.tries_left, Some(MAX_CLIENT_ATTEMPTS - 1), "{site}");
        let sent = serde_json::to_value(&failure).expect("sent");
        assert_eq!(sent["kind"], serde_json::json!(kind), "{site}");
        assert_eq!(sent["invitation_spent"], serde_json::json!(true), "{site}");
    }
}

/// Waits until `link` has been asked to dial, which a resumed attempt does as soon as it has no
/// connection to the host.
async fn until_dialled(link: &WatchedLink) {
    tokio::time::timeout(WATCHDOG, async {
        while link.dials.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the resumed attempt dials the host");
}

/// KR-REQ-10.32: a device that starts again while its attempt waits for the owner, and cannot reach
/// the host, keeps trying on its backoff. When the attempt's own time runs out it does not know
/// whether the owner decided: it says so, does not say that the invitation can no longer be used
/// (the host is still holding it for this device), and still says how many tries are left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resume_that_cannot_reach_the_host_does_not_know_whether_the_owner_decided() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = invite_code(environment, &mut client, &viewer(), None, &owner).await;
    let (origin, code, _) = code_of(&invited);

    let device = ProductDevice::new(Arc::new(host.room.clone()), |link| Arc::new(link));
    let (attempt, mut shown) = device.enter(&origin, &code);
    awaiting_value(&mut shown).await;
    attempt.abort();
    let _ = attempt.await;

    let (link, making) = watching(|link| link.severed.store(true, Ordering::SeqCst));
    let restarted = device.restarted(making);
    let link = made(&link);
    let (progress, shown) = watch::channel(AttemptState::Idle);
    let resuming = tokio::spawn({
        let restarted = Arc::clone(&restarted);
        async move { resumed(&restarted, &progress).await }
    });
    until_dialled(&link).await;
    assert!(
        !resuming.is_finished(),
        "the resume keeps trying while the attempt has time"
    );
    assert!(matches!(
        &*shown.borrow(),
        AttemptState::Reconnecting { .. }
    ));

    // The attempt's own time runs out.
    device.clock.advance(Duration::from_secs(60 * 60));
    let failure = tokio::time::timeout(WATCHDOG, resuming)
        .await
        .expect("the resumed attempt ends")
        .expect("the resume ran")
        .expect("an attempt was waiting")
        .expect_err("not paired");
    assert_eq!(failure.kind, FailureKind::ApprovalUnknown);
    assert!(!failure.invitation_spent);
    assert_eq!(failure.tries_left, Some(MAX_CLIENT_ATTEMPTS - 1));
}

/// A device that starts again while its attempt waits for the owner, and cannot reach the host,
/// goes on with the attempt when the host comes back inside the attempt's time: the host answers
/// that its owner has not decided, and the owner's approval then pairs the device.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resume_whose_host_comes_back_inside_the_attempts_time_goes_on_and_is_paired() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = invite_code(environment, &mut client, &viewer(), None, &owner).await;
    let (origin, code, _) = code_of(&invited);

    let device = ProductDevice::new(Arc::new(host.room.clone()), |link| Arc::new(link));
    let (attempt, mut shown) = device.enter(&origin, &code);
    awaiting_value(&mut shown).await;
    attempt.abort();
    let _ = attempt.await;

    let (link, making) = watching(|link| link.severed.store(true, Ordering::SeqCst));
    let restarted = device.restarted(making);
    let link = made(&link);
    let (progress, mut shown) = watch::channel(AttemptState::Idle);
    let resuming = tokio::spawn({
        let restarted = Arc::clone(&restarted);
        async move { resumed(&restarted, &progress).await }
    });
    until_dialled(&link).await;
    assert!(
        !resuming.is_finished(),
        "the resume keeps trying while the host cannot be reached"
    );

    // The host comes back: the attempt reaches it again and waits for the owner.
    link.severed.store(false, Ordering::SeqCst);
    tokio::time::timeout(
        WATCHDOG,
        shown.wait_for(|state| matches!(state, AttemptState::AwaitingApproval { .. })),
    )
    .await
    .expect("the attempt reaches the host again")
    .expect("the attempt runs");
    calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
        .await
        .expect("the owner approves");
    tokio::time::timeout(WATCHDOG, resuming)
        .await
        .expect("the resumed attempt ends")
        .expect("the resume ran")
        .expect("an attempt was waiting")
        .expect("paired");
    assert!(matches!(&*shown.borrow(), AttemptState::Paired { .. }));
}

/// What the identity the host commits a device under is, as the design's formula computes it from
/// the invitation and the device's own authorisation key.
fn derived_identity(invited: &PairInviteResult, keys: &DeviceKeys) -> kr_protocol::ids::DeviceId {
    kr_pairing::identity::committed_device_id(
        invited.invitation_id,
        &keys.public_keys().authorisation,
    )
    .expect("an identity")
}

/// KR-REQ-10.37: a device whose connection went silent after the owner approved is not left
/// without its answer. Its question on a fresh connection is refused in a frame it reads, it
/// connects as the identity it was committed under, learns the commitment there, and keeps no
/// record of the host until the host has answered on that connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_committed_while_its_connection_is_silent_recovers_as_the_device_it_became() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = issue_direct(environment, &mut client, &owner).await;

    let paired_gate = Gate::closed();
    let (link, making) = watching({
        let paired_gate = Arc::clone(&paired_gate);
        move |link| {
            link.first_surface_silence = Some(1);
            link.paired_gate = Some(paired_gate);
        }
    });
    let device = ProductDevice::new(Arc::new(host.room.clone()), making);
    let (attempt, mut shown) = device.redeem(&direct_text(&invited));
    awaiting_value(&mut shown).await;
    let link = made(&link);
    tokio::time::timeout(WATCHDOG, async {
        while link.answered.load(Ordering::SeqCst) < 1 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the host answers the device's first question");
    let confirmed =
        calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
            .await
            .expect("the owner approves");

    // The first connection answers nothing more. The device asks on a fresh one, is refused, and
    // connects as the device it was committed as: that connection waits at the gate.
    tokio::time::timeout(WATCHDOG, async {
        while link.failed_statuses.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the device asks on a fresh connection after the approval");
    assert!(
        link.refused_statuses.load(Ordering::SeqCst) >= 1,
        "the host's refusal of the question reached the device as a refusal"
    );
    tokio::time::timeout(WATCHDOG, async {
        while link.paired_connects.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the device connects as the device it was committed as");
    assert!(
        link.failed_statuses.load(Ordering::SeqCst) >= 1,
        "the host refused the question the device asked on a fresh connection"
    );
    assert!(
        device.pairing.hosts.list().expect("readable").is_empty(),
        "the device keeps no record of the host before the host answered as the device it became"
    );
    paired_gate.open();
    let paired = tokio::time::timeout(WATCHDOG, attempt)
        .await
        .expect("the attempt ends")
        .expect("the attempt ran")
        .expect("the device ends paired");
    assert_eq!(paired.device_id, confirmed.device_id);
    assert_eq!(
        paired.device_id,
        derived_identity(&invited, &device.keys),
        "the device is the one the design's formula names"
    );
    assert_eq!(device.pairing.hosts.list().expect("readable").len(), 1);
}

/// KR-REQ-10.37: the same recovery for a device that pairs by a short code.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_code_device_committed_while_its_connection_is_silent_recovers_as_the_device_it_became() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = invite_code(environment, &mut client, &viewer(), None, &owner).await;
    let (origin, code, _) = code_of(&invited);

    let (link, making) = watching(|link| link.first_surface_silence = Some(1));
    let device = ProductDevice::new(Arc::new(host.room.clone()), making);
    let (attempt, mut shown) = device.enter(&origin, &code);
    awaiting_value(&mut shown).await;
    let link = made(&link);
    tokio::time::timeout(WATCHDOG, async {
        while link.answered.load(Ordering::SeqCst) < 1 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the host answers the device's first question");
    let confirmed =
        calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
            .await
            .expect("the owner approves");
    tokio::time::timeout(WATCHDOG, async {
        while link.failed_statuses.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the device asks on a fresh connection after the approval");
    assert!(
        link.refused_statuses.load(Ordering::SeqCst) >= 1,
        "the host's refusal of the question reached the device as a refusal"
    );
    tokio::time::timeout(WATCHDOG, async {
        while link.paired_connects.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the device connects as the device it was committed as");
    let paired = tokio::time::timeout(WATCHDOG, attempt)
        .await
        .expect("the attempt ends")
        .expect("the attempt ran")
        .expect("the device ends paired");
    assert_eq!(paired.device_id, confirmed.device_id);
    assert_eq!(paired.device_id, derived_identity(&invited, &device.keys));
}

/// KR-REQ-10.37: a device the owner declined is told it was declined, and makes no connection as a
/// device it never became.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_declined_device_is_told_it_was_declined_and_connects_as_nothing() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = issue_direct(environment, &mut client, &owner).await;

    let (link, making) = watching(|_| {});
    let device = ProductDevice::new(Arc::new(host.room.clone()), making);
    let (attempt, mut shown) = device.redeem(&direct_text(&invited));
    awaiting_value(&mut shown).await;
    calls::cancel(environment, &mut client, invited.invitation_id, true)
        .await
        .expect("the owner declines");
    let failure = outcome(attempt).await.expect_err("not paired");
    assert_eq!(failure.kind, FailureKind::Declined);
    assert_eq!(
        made(&link).paired_connects.load(Ordering::SeqCst),
        0,
        "a declined device makes no connection as a device it never became"
    );
    assert!(device.pairing.hosts.list().expect("readable").is_empty());
}

/// KR-REQ-10.37: a device on another endpoint that claims the identity a device was committed under
/// is refused, writes no record, and is told nothing of the device's identity by the refusal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_endpoint_claiming_a_committed_identity_is_refused_and_learns_nothing() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let committed = net_support::Device::create().await;
    let record = net_support::pair_with(&host, &committed, &owner_keys, viewer()).await;
    let before = host.network().devices().devices().expect("readable");

    let impostor = net_support::Device::create().await;
    let claimed = net_support::paired_dial(&host, &impostor, &record);
    let error = tokio::time::timeout(WATCHDOG, claimed.try_dial())
        .await
        .expect("the host answers")
        .expect_err("the host refuses an endpoint it did not pair");
    let told = format!("{error:?}");
    assert!(
        !told.contains(&record.device_id.to_string()),
        "the refusal names no device identity: {told}"
    );
    let after = host.network().devices().devices().expect("readable");
    assert_eq!(after.len(), before.len(), "no record was written");
    assert!(
        after
            .iter()
            .filter(|device| device.device_id == record.device_id)
            .count()
            == 1,
        "the host's list holds the committed device once"
    );
}

/// KR-REQ-10.37: a device whose recovery proves another authorisation key than the one it was
/// committed under, over the same transport key, is refused at the binding in the proof exchange:
/// it ends not knowing, after one connection, and writes no record.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_recovery_that_proves_another_authorisation_key_is_refused_at_the_binding() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = issue_direct(environment, &mut client, &owner).await;

    let (link, making) = watching(|link| {
        link.first_surface_silence = Some(1);
        link.proves_another_key = true;
    });
    let device = ProductDevice::new(Arc::new(host.room.clone()), making);
    let (attempt, mut shown) = device.redeem(&direct_text(&invited));
    awaiting_value(&mut shown).await;
    let link = made(&link);
    tokio::time::timeout(WATCHDOG, async {
        while link.answered.load(Ordering::SeqCst) < 1 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the host answers the device's first question");
    calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
        .await
        .expect("the owner approves");
    tokio::time::timeout(WATCHDOG, async {
        while link.failed_statuses.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the device asks on a fresh connection after the approval");
    assert!(
        link.refused_statuses.load(Ordering::SeqCst) >= 1,
        "the host's refusal of the question reached the device as a refusal"
    );
    tokio::time::timeout(WATCHDOG, async {
        while link.paired_connects.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the device connects as the device it was committed as");
    // The attempt ends at the first refusal; a device that connects again before it ends is the
    // failure, and the case sees that connection as it happens instead of waiting out its end.
    let ended = tokio::time::timeout(WATCHDOG, async {
        tokio::select! {
            ended = attempt => Some(ended),
            () = async {
                while link.paired_connects.load(Ordering::SeqCst) < 2 {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            } => None,
        }
    })
    .await
    .expect("the attempt ends or the device connects again");
    let Some(ended) = ended else {
        panic!("a refusal at the binding is the host's word: the device connected again");
    };
    let failure = ended.expect("the attempt ran").expect_err("not paired");
    assert_eq!(failure.kind, FailureKind::ApprovalUnknown);
    assert_eq!(
        link.paired_connects.load(Ordering::SeqCst),
        1,
        "a refusal at the binding is the host's word: no second connection"
    );
    assert!(device.pairing.hosts.list().expect("readable").is_empty());
}

/// KR-REQ-10.37: a host that restarted after it committed a device, and so holds no invitation in
/// memory, still answers a fresh question of the device in a frame it reads, and the device learns
/// the commitment by connecting as the device it became.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_committed_before_the_host_restarted_recovers_as_the_device_it_became() {
    let owner_keys = keys();
    let mut host = Host::start(&owner_keys).await;
    host.comes_back_at_its_address();
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = issue_direct(environment, &mut client, &owner).await;

    let (link, making) = watching(|link| link.first_surface_silence = Some(1));
    let device = ProductDevice::new(Arc::new(host.room.clone()), making);
    let (attempt, mut shown) = device.redeem(&direct_text(&invited));
    awaiting_value(&mut shown).await;
    let link = made(&link);
    tokio::time::timeout(WATCHDOG, async {
        while link.answered.load(Ordering::SeqCst) < 1 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the host answers the device's first question");
    let confirmed =
        calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
            .await
            .expect("the owner approves");
    drop(client);
    let _restarted = host.restart().await;

    tokio::time::timeout(WATCHDOG, async {
        while link.failed_statuses.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the device asks on a fresh connection after the approval");
    assert!(
        link.refused_statuses.load(Ordering::SeqCst) >= 1,
        "the host's refusal of the question reached the device as a refusal"
    );
    tokio::time::timeout(WATCHDOG, async {
        while link.paired_connects.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the device connects as the device it was committed as");
    let paired = tokio::time::timeout(WATCHDOG, attempt)
        .await
        .expect("the attempt ends")
        .expect("the attempt ran")
        .expect("the device ends paired");
    assert_eq!(paired.device_id, confirmed.device_id);
}

/// KR-REQ-10.37: a recovery that loses its connections does not end the attempt. The first four
/// connections as the device it became fail; the host's refusal of a later question starts another
/// recovery, and the device ends paired.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_recovery_that_reaches_no_connection_is_followed_by_another() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = issue_direct(environment, &mut client, &owner).await;

    let (link, making) = watching(|link| {
        link.first_surface_silence = Some(1);
        link.sever_paired = 4;
    });
    let device = ProductDevice::new(Arc::new(host.room.clone()), making);
    let (attempt, mut shown) = device.redeem(&direct_text(&invited));
    awaiting_value(&mut shown).await;
    let link = made(&link);
    tokio::time::timeout(WATCHDOG, async {
        while link.answered.load(Ordering::SeqCst) < 1 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the host answers the device's first question");
    let confirmed =
        calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
            .await
            .expect("the owner approves");
    tokio::time::timeout(WATCHDOG, async {
        while link.failed_statuses.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the device asks on a fresh connection after the approval");
    assert!(
        link.refused_statuses.load(Ordering::SeqCst) >= 1,
        "the host's refusal of the question reached the device as a refusal"
    );
    tokio::time::timeout(WATCHDOG, async {
        while link.paired_connects.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the device connects as the device it was committed as");
    let ended = tokio::time::timeout(Duration::from_secs(150), attempt)
        .await
        .expect("the attempt ends")
        .expect("the attempt ran");
    let paired = match ended {
        Ok(paired) => paired,
        Err(failure) => panic!("the device ends paired and not unknown: {failure:?}"),
    };
    assert_eq!(paired.device_id, confirmed.device_id);
    assert!(
        link.paired_connects.load(Ordering::SeqCst) >= 5,
        "the four lost connections were followed by a fifth"
    );
    assert!(
        link.failed_statuses.load(Ordering::SeqCst) >= 2,
        "the host refused a question again after the first recovery was lost"
    );
}

/// KR-REQ-10.37: a recovery whose connection never answers is not waited on past the attempt's
/// deadline: the attempt ends not knowing within one step of it, and keeps no record.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_recovery_whose_connection_never_answers_ends_by_the_attempts_deadline() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = issue_direct(environment, &mut client, &owner).await;

    let paired_gate = Gate::closed();
    let (link, making) = watching({
        let paired_gate = Arc::clone(&paired_gate);
        move |link| {
            link.first_surface_silence = Some(1);
            link.paired_gate = Some(paired_gate);
        }
    });
    let device = ProductDevice::new(Arc::new(host.room.clone()), making);
    let (attempt, mut shown) = device.redeem(&direct_text(&invited));
    awaiting_value(&mut shown).await;
    let link = made(&link);
    tokio::time::timeout(WATCHDOG, async {
        while link.answered.load(Ordering::SeqCst) < 1 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the host answers the device's first question");
    calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
        .await
        .expect("the owner approves");
    tokio::time::timeout(WATCHDOG, async {
        while link.failed_statuses.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the device asks on a fresh connection after the approval");
    assert!(
        link.refused_statuses.load(Ordering::SeqCst) >= 1,
        "the host's refusal of the question reached the device as a refusal"
    );
    tokio::time::timeout(WATCHDOG, async {
        while link.paired_connects.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the device enters the connection that never answers");

    device.clock.advance(PAST_THE_DEADLINE);
    let failure = tokio::time::timeout(
        kr_client::pairing::candidate::WAIT_STEP + Duration::from_secs(10),
        attempt,
    )
    .await
    .expect("the attempt ends within one step of its deadline")
    .expect("the attempt ran")
    .expect_err("not paired");
    assert_eq!(failure.kind, FailureKind::ApprovalUnknown);
    assert!(device.pairing.hosts.list().expect("readable").is_empty());
    assert!(
        device
            .pairing
            .hosts
            .waiting_attempt()
            .expect("readable")
            .is_none(),
        "the attempt is let go"
    );
}

/// KR-REQ-10.37: a device that is on a fresh connection when the owner approves is refused there
/// after the commitment, recovers, and meets a refusal of its first connection as the connection
/// the host itself ended; it connects again and ends paired.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_on_another_connection_than_the_one_that_proved_it_recovers_and_connects_again() {
    let owner_keys = keys();
    let host = Host::start(&owner_keys).await;
    let other = pairs_directly(&host, &owner_keys).await;
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(&owner_keys);
    let invited = issue_direct(environment, &mut client, &owner).await;

    let (link, making) = watching(|link| link.first_surface_silence = Some(0));
    let device = ProductDevice::new(Arc::new(host.room.clone()), making);
    let (attempt, mut shown) = device.redeem(&direct_text(&invited));
    awaiting_value(&mut shown).await;
    let link = made(&link);
    // The connection that proved the device never answers, so the device moves to a fresh one, and
    // the host answers it there that the owner has not decided.
    tokio::time::timeout(WATCHDOG, async {
        while link.answered.load(Ordering::SeqCst) < 1 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the host answers the fresh connection");

    let (arrived, release) = host.controller().pause_connection_registration();
    let confirmed =
        calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
            .await
            .expect("the owner approves");
    tokio::time::timeout(WATCHDOG, arrived)
        .await
        .expect("the device connects as the device it was committed as")
        .expect("the host holds the connection before it registers it");
    host.controller()
        .revoke_device_authority(other.device_id, None, None)
        .await
        .expect("the third device's authority is withdrawn");
    release
        .send(())
        .expect("the host is still holding the connection");

    let paired = tokio::time::timeout(WATCHDOG, attempt)
        .await
        .expect("the attempt ends")
        .expect("the attempt ran")
        .expect("the device ends paired");
    assert_eq!(paired.device_id, confirmed.device_id);
    assert!(
        link.failed_statuses.load(Ordering::SeqCst) >= 1,
        "the host refused the question the device asked after the commitment on a connection that did not prove it"
    );
    assert!(
        link.paired_connects.load(Ordering::SeqCst) >= 2,
        "the first connection was refused and a second was made"
    );
}

/// Pairs `device` by a code under `grant`, with the owner's approval, and returns the paired host.
async fn pairs_as(
    host: &Host,
    owner_keys: &DeviceKeys,
    device: &ProductDevice,
    grant: &ProposedGrant,
) -> PairedHost {
    let environment = host.environment_id;
    let mut client = host.client().await;
    let owner = Signer::OwnerDevice(owner_keys);
    let invited = invite_code(environment, &mut client, grant, None, &owner).await;
    let (origin, code, _) = code_of(&invited);
    let (attempt, mut shown) = device.enter(&origin, &code);
    let value = awaiting_value(&mut shown).await;
    let PairStatus::AwaitingApproval {
        verification_value, ..
    } = owner_status(&mut client, &invited).await
    else {
        panic!("the owner is asked to approve the device");
    };
    assert_eq!(value, group_verification_value(&verification_value));
    let confirmed =
        calls::confirm_candidate(environment, &mut client, invited.invitation_id, &owner)
            .await
            .expect("the owner approves");
    let paired = outcome(attempt).await.expect("paired");
    assert_eq!(paired.device_id, confirmed.device_id);
    paired
}

/// KR-REQ-20.12: a device the host commits as an owner keeps the newest backup generation the host
/// published, as the host names it, and the host is not owed again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_device_keeps_the_checkpoint_the_host_names_when_it_is_committed() {
    let owner_keys = keys();
    // The host proves its checkpoint with the key its pairing declares, which is the key it seals
    // with only where the daemon holds one key set, as in the product.
    let host = Host::start_in_one_key_store(&owner_keys).await;
    let service = host.controller().backup();
    let seeded = SeededBackups::set_up(service);
    let published = seeded.publish(service, 3);
    let device = ProductDevice::new(Arc::new(host.room.clone()), |link| Arc::new(link));

    let paired = pairs_as(
        &host,
        &owner_keys,
        &device,
        &proposal(&[ActionRight::HostManage]),
    )
    .await;

    let checkpoints = device.pairing.hosts.checkpoints();
    let Held::Read { entries, owed, .. } = checkpoints.held_checkpoints() else {
        panic!("the checkpoints are readable");
    };
    assert_eq!(owed, 0, "the host has answered");
    assert_eq!(entries.len(), 1, "one archive is held");
    assert_eq!(entries[0].archive_id, SeededBackups::archive_id());
    assert_eq!(entries[0].service_origin, published.service_origin);
    assert_eq!(entries[0].backup_generation, published.backup_generation);
    assert_eq!(
        entries[0].encrypted_manifest_hash,
        published.encrypted_manifest_hash
    );
    assert_eq!(checkpoints.acquisition(&paired), Ok(Acquisition::Told));
    host.stop().await;
}

/// KR-REQ-20.12: a host that has accepted no generation says so, and the device that manages it is
/// not owed an answer; the state needs another read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_device_of_a_host_with_no_backup_is_told_so_and_needs_another_read() {
    let owner_keys = keys();
    let host = Host::start_in_one_key_store(&owner_keys).await;
    let device = ProductDevice::new(Arc::new(host.room.clone()), |link| Arc::new(link));

    let paired = pairs_as(
        &host,
        &owner_keys,
        &device,
        &proposal(&[ActionRight::HostManage]),
    )
    .await;

    let checkpoints = device.pairing.hosts.checkpoints();
    assert_eq!(
        checkpoints.acquisition(&paired),
        Ok(Acquisition::NothingPublished)
    );
    assert!(
        matches!(
            checkpoints.held_checkpoints(),
            Held::Read { ref entries, owed: 0, .. } if entries.is_empty()
        ),
        "nothing is held and nothing is owed"
    );
    host.stop().await;
}

/// KR-REQ-20.12: a device the host commits without the right to manage it asks for nothing and keeps
/// no file, whatever the host has published.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_does_not_manage_the_host_keeps_no_checkpoint() {
    let owner_keys = keys();
    // Started as the cases beside it are, so that a read that was asked for would be proven and
    // kept: the case then shows that none is asked for.
    let host = Host::start_in_one_key_store(&owner_keys).await;
    let service = host.controller().backup();
    let seeded = SeededBackups::set_up(service);
    seeded.publish(service, 1);
    let device = ProductDevice::new(Arc::new(host.room.clone()), |link| Arc::new(link));

    let paired = pairs_as(&host, &owner_keys, &device, &viewer()).await;

    assert!(
        !device
            .pairing
            .hosts
            .directory()
            .join("checkpoints.json")
            .exists(),
        "no file is written"
    );
    assert_eq!(
        device.pairing.hosts.checkpoints().acquisition(&paired),
        Ok(Acquisition::NotAnOwner)
    );
    host.stop().await;
}

/// KR-REQ-20.12: a device that pairs with its host again, and whose first read of the new pairing
/// fails, is owed an answer for that pairing and keeps the checkpoint it held, which no pairing
/// owns.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_that_pairs_again_and_fails_its_first_read_is_owed_and_keeps_its_checkpoint() {
    let owner_keys = keys();
    let host = Host::start_in_one_key_store(&owner_keys).await;
    let service = host.controller().backup();
    let seeded = SeededBackups::set_up(service);
    let published = seeded.publish(service, 1);
    let device = ProductDevice::new(Arc::new(host.room.clone()), |link| Arc::new(link));
    let grant = proposal(&[ActionRight::HostManage]);
    let first = pairs_as(&host, &owner_keys, &device, &grant).await;
    let checkpoints = device.pairing.hosts.checkpoints();
    assert_eq!(checkpoints.acquisition(&first), Ok(Acquisition::Told));

    // A device pairs with a host again after the host revokes it and it forgets the host.
    host.controller()
        .revoke_device_authority(first.device_id, None, None)
        .await
        .expect("the host revokes the device");
    device
        .pairing
        .hosts
        .forget(first.host_device_id)
        .expect("the device can forget its first pairing");
    // The host can no longer read back its newest generation, so its answer is a refusal.
    let backups = host.registry_database().with_file_name("backup.sqlite");
    rusqlite::Connection::open(backups)
        .expect("the backup store")
        .execute(
            "UPDATE generations SET descriptor = NULL WHERE backup_generation = 1",
            [],
        )
        .expect("the row can be damaged");
    let second = pairs_as(&host, &owner_keys, &device, &grant).await;

    assert_ne!(
        second.device_id, first.device_id,
        "the second pairing gives the device a new identity"
    );
    let file: serde_json::Value = serde_json::from_slice(
        &std::fs::read(device.pairing.hosts.directory().join("checkpoints.json"))
            .expect("the checkpoints file"),
    )
    .expect("a checkpoints file");
    assert!(
        file["told"]
            .as_array()
            .is_some_and(|told| told.iter().any(|entry| {
                entry["host_device_id"] == serde_json::json!(first.host_device_id)
                    && entry["device_id"] == serde_json::json!(first.device_id)
            })),
        "the first pairing's answer is on file"
    );
    assert_eq!(
        checkpoints.acquisition(&second),
        Ok(Acquisition::Owed),
        "the old pairing's answer does not settle the new one"
    );
    let Held::Read { entries, owed, .. } = checkpoints.held_checkpoints() else {
        panic!("the checkpoints are readable");
    };
    assert_eq!(owed, 1, "the host owes one answer");
    assert_eq!(entries.len(), 1, "the checkpoint is kept");
    assert_eq!(entries[0].backup_generation, published.backup_generation);
    host.stop().await;
}
